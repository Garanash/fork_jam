//! jam-audio — реалтайм-аудио тракт клиента JamSpace.
//!
//! Передача: cpal input → lock-free ring (`ringbuf`) → поток `jam-capture`
//! (маппинг каналов → линейный ресемплинг в 48 кГц → gain/mute → подмес
//! локального PCM → монитор-кольцо → Opus 5 мс) → bounded `mpsc::Sender<Bytes>`.
//!
//! Приём: [`AudioEngine::submit_remote_frame`] → джиттер-буфер участника
//! (цель 2 кадра = 10 мс) → Opus-декодер с PLC → микшер (+ локальный PCM
//! семплера/лупера, + монитор собственного входа) → мягкий лимитер (tanh)
//! → cpal output.
//!
//! Известные архитектурные компромиссы:
//! - микширование идёт в output-колбэке под `parking_lot::Mutex` (короткие
//!   секции, без аллокаций в steady-state) — вариант с отдельным потоком
//!   микшера добавил бы лишний буфер задержки;
//! - ресемплер линейный, без антиалиасинга — качество «для репетиций»;
//! - WASAPI loopback cpal 0.15 не предоставляет: для захвата «звука системы»
//!   используйте Stereo Mix / линейный вход (они видны как обычные входы).

mod capture;
mod error;
mod playback;
mod resample;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{BufferSize, SampleFormat, StreamConfig};
use parking_lot::Mutex;
use ringbuf::{HeapProducer, HeapRb};
use tokio::sync::mpsc::{Sender, UnboundedSender};
use uuid::Uuid;

use jam_core::{CHANNELS, FRAME_SIZE, SAMPLE_RATE};

pub use error::AudioError;

/// Сэмплов f32 в одном кадре (interleaved stereo).
pub(crate) const FRAME_SAMPLES: usize = FRAME_SIZE * CHANNELS as usize;
/// Ёмкость кольца локального PCM (семплер/лупер): 100 мс стерео.
pub(crate) const LOCAL_RING: usize = SAMPLE_RATE as usize * CHANNELS as usize / 10;
/// Ёмкость кольца мониторинга собственного входа: 50 мс стерео.
pub(crate) const MONITOR_RING: usize = SAMPLE_RATE as usize * CHANNELS as usize / 20;
const MAX_INPUT_GAIN: f32 = 2.0;

/// Профиль запрашиваемых размеров буфера для аудиопотоков.
///
/// `Fixed` в CPAL — только запрос драйверу, а не гарантия hardware buffer или
/// размера колбэка. В частности, WASAPI может проигнорировать малый fixed buffer;
/// фактический последний размер колбэка доступен в телеметрии.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LatencyProfile {
    #[default]
    Auto,
    Low,
    Stable,
}

impl LatencyProfile {
    fn buffer_candidates(self) -> &'static [u32] {
        match self {
            Self::Auto => &[240, 480],
            Self::Low => &[64, 128, 240, 480],
            Self::Stable => &[480, 960],
        }
    }
}

/// Общий план попыток: для каждой подходящей конфигурации все buffer candidates
/// выбранного профиля, затем `Default`; после них — default config устройства.
pub(crate) fn config_candidates(
    profile: LatencyProfile,
    preferred: Vec<(StreamConfig, SampleFormat)>,
    default: (StreamConfig, SampleFormat),
) -> Vec<(StreamConfig, SampleFormat)> {
    let buffers = profile.buffer_candidates();
    let mut candidates = Vec::with_capacity((preferred.len() + 1) * (buffers.len() + 1));
    for (cfg, format) in preferred.into_iter().chain(std::iter::once(default)) {
        for &frames in buffers {
            let mut candidate = cfg.clone();
            candidate.buffer_size = BufferSize::Fixed(frames);
            push_unique_config(&mut candidates, candidate, format);
        }
        let mut driver_buffer = cfg;
        driver_buffer.buffer_size = BufferSize::Default;
        push_unique_config(&mut candidates, driver_buffer, format);
    }
    candidates
}

fn push_unique_config(
    candidates: &mut Vec<(StreamConfig, SampleFormat)>,
    cfg: StreamConfig,
    format: SampleFormat,
) {
    if !candidates
        .iter()
        .any(|(existing, existing_format)| *existing == cfg && *existing_format == format)
    {
        candidates.push((cfg, format));
    }
}

pub(crate) fn normalize_input_gain(gain: f32) -> f32 {
    if gain.is_nan() {
        1.0
    } else {
        gain.clamp(0.0, MAX_INPUT_GAIN)
    }
}

/// Информация об аудиоустройстве.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
}

/// Параметры открытого потока захвата.
///
/// Они могут отличаться от 48 кГц stereo: несовпадающие частота и число каналов
/// нормализуются в потоке `jam-capture` до кодирования Opus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureInfo {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Запрошенный размер буфера в кадрах на канал; `None` — `BufferSize::Default`.
    /// Это не подтверждённый hardware buffer и не измеренный размер колбэка.
    pub buffer_frames: Option<u32>,
}

/// Атомарно обновляемые данные захвата, собранные в снимок для периодического UI poll.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureTelemetry {
    /// Последний запрошенный `BufferSize::Fixed`; не обещание драйвера/WASAPI.
    pub requested_frames: Option<u32>,
    /// Измеренное число sample frames в последнем input-колбэке.
    pub last_callback_frames: Option<u32>,
    /// Длительность последнего колбэка по фактической частоте входа.
    pub last_callback_ms: Option<f32>,
    /// Число input-колбэков, в которых кольцо не приняло всю порцию.
    pub ring_overflows: u64,
    /// Число Opus-кадров, отброшенных из-за полного bounded outgoing channel.
    pub outgoing_drops: u64,
}

/// Снимок состояния воспроизведения для периодического UI poll.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlaybackTelemetry {
    /// Последний запрошенный `BufferSize::Fixed`; не обещание драйвера/WASAPI.
    pub requested_frames: Option<u32>,
    /// Измеренное число sample frames в последнем output-колбэке.
    pub last_callback_frames: Option<u32>,
    /// Длительность последнего колбэка по фактической частоте выхода.
    pub last_callback_ms: Option<f32>,
    /// Число ошибок, сообщённых error-колбэком текущего output stream.
    pub stream_errors: u64,
}

/// Хэндл аудиопотока cpal.
///
/// cpal помечает `Stream` как `!Send`/`!Sync` из-за ограничений части бэкендов
/// (ALSA/CoreAudio). На целевой платформе (WASAPI/Windows) хэндл потока можно
/// передавать между потоками, если соблюдать правила: аудио-данные ходят
/// только через lock-free ring'и и `Arc`-состояние, а управление хэндлом
/// (`play`/`drop`) выполняется снаружи аудио-колбэка и под мьютексом —
/// именно так устроен этот crate.
#[allow(dead_code)] // поле не читается напрямую — хэндл живёт ради ownership и Drop
pub(crate) struct SendSyncStream(pub cpal::Stream);
unsafe impl Send for SendSyncStream {}
unsafe impl Sync for SendSyncStream {}

/// Разделяемое состояние движка. Атомики — для UI-потока; мьютексы никогда
/// не удерживаются RT-колбэком захвата (там только lock-free ring).
pub(crate) struct Shared {
    playback: Mutex<playback::PlaybackShared>,
    playback_telemetry: Arc<playback::PlaybackTelemetryState>,
    /// Продюсер локального PCM в тракт отправки (заменяется при start_capture).
    local_capture_prod: Mutex<HeapProducer<f32>>,
    /// Продюсер локального PCM в локальный вывод.
    local_playback_prod: Mutex<HeapProducer<f32>>,
    muted: AtomicBool,
    input_gain: AtomicU32,
    monitor_enabled: AtomicBool,
    input_level: AtomicU32,
    /// Подписчик на входной PCM (лупер «запись с входа» и т.п.).
    tap_tx: Mutex<Option<UnboundedSender<Vec<f32>>>>,
}

/// Реалтайм-аудио движок клиента. `Send + Sync`.
pub struct AudioEngine {
    host: cpal::Host,
    shared: Arc<Shared>,
    capture: Mutex<Option<capture::CaptureHandle>>,
    playback_stream: Mutex<Option<SendSyncStream>>,
}

impl AudioEngine {
    pub fn new() -> anyhow::Result<Self> {
        let host = cpal::default_host();

        let (local_playback_prod, local_cons) = HeapRb::<f32>::new(LOCAL_RING).split();
        // Продюсер в тракт отправки будет заменён свежим кольцом при start_capture.
        let (local_capture_prod, _unused_cons) = HeapRb::<f32>::new(LOCAL_RING).split();
        // Продюсер мониторного кольца появится в потоке захвата.
        let (_unused_prod, monitor_cons) = HeapRb::<f32>::new(MONITOR_RING).split();

        let shared = Arc::new(Shared {
            playback: Mutex::new(playback::PlaybackShared::new(local_cons, monitor_cons)),
            playback_telemetry: Arc::new(playback::PlaybackTelemetryState::default()),
            local_capture_prod: Mutex::new(local_capture_prod),
            local_playback_prod: Mutex::new(local_playback_prod),
            muted: AtomicBool::new(false),
            input_gain: AtomicU32::new(1.0f32.to_bits()),
            monitor_enabled: AtomicBool::new(false),
            input_level: AtomicU32::new(0),
            tap_tx: Mutex::new(None),
        });

        Ok(Self {
            host,
            shared,
            capture: Mutex::new(None),
            playback_stream: Mutex::new(None),
        })
    }

    /// Устройства захвата: микрофоны, линейные входы, Stereo Mix.
    pub fn input_devices(&self) -> Vec<DeviceInfo> {
        let default = self.host.default_input_device().and_then(|d| d.name().ok());
        self.host
            .input_devices()
            .map(|it| {
                it.filter_map(|d| {
                    let name = d.name().ok()?;
                    Some(DeviceInfo {
                        is_default: default.as_deref() == Some(name.as_str()),
                        name,
                    })
                })
                .collect()
            })
            .unwrap_or_default()
    }

    /// Устройства вывода.
    pub fn output_devices(&self) -> Vec<DeviceInfo> {
        let default = self
            .host
            .default_output_device()
            .and_then(|d| d.name().ok());
        self.host
            .output_devices()
            .map(|it| {
                it.filter_map(|d| {
                    let name = d.name().ok()?;
                    Some(DeviceInfo {
                        is_default: default.as_deref() == Some(name.as_str()),
                        name,
                    })
                })
                .collect()
            })
            .unwrap_or_default()
    }

    /// Запустить захват + кодирование; Opus-кадры (5 мс) приходят в bounded `tx`.
    /// Если канал заполнен, кадр отбрасывается и увеличивается `outgoing_drops`.
    /// Повторный вызов останавливает предыдущий захват.
    pub fn start_capture(
        &self,
        device_name: Option<&str>,
        tx: Sender<Bytes>,
        latency: LatencyProfile,
    ) -> anyhow::Result<()> {
        self.stop_capture();
        let handle = capture::start(&self.host, device_name, self.shared.clone(), tx, latency)?;
        *self.capture.lock() = Some(handle);
        Ok(())
    }

    /// Остановить захват (idempotent).
    pub fn stop_capture(&self) {
        if let Some(h) = self.capture.lock().take() {
            let capture::CaptureHandle {
                stop,
                stream,
                worker,
                ..
            } = h;
            stop.store(true, Ordering::SeqCst);
            drop(stream); // прекращаем приток данных в ring
            let _ = worker.join(); // поток дочитает остаток и завершится
        }
    }

    /// Запустить воспроизведение. Повторный вызов перезапускает вывод.
    pub fn start_playback(
        &self,
        device_name: Option<&str>,
        latency: LatencyProfile,
    ) -> anyhow::Result<()> {
        self.stop_playback();
        let stream = playback::start(&self.host, device_name, self.shared.clone(), latency)?;
        *self.playback_stream.lock() = Some(SendSyncStream(stream));
        Ok(())
    }

    /// Остановить воспроизведение (idempotent).
    pub fn stop_playback(&self) {
        self.playback_stream.lock().take();
    }

    /// Подать входящий сетевой кадр участника (Opus, 5 мс).
    pub fn submit_remote_frame(&self, user: Uuid, seq: u32, frame: Bytes) {
        self.shared.playback.lock().submit(user, seq, frame);
    }

    /// Удалить участника из микшера (вышел из комнаты).
    pub fn remove_participant(&self, user: &Uuid) {
        self.shared.playback.lock().remove(user);
    }

    /// Подмешать локальный PCM (семплер/лупер), f32 interleaved stereo 48 кГц.
    /// Идёт по одному разу в отправляемый поток и в локальный вывод. При
    /// переполнении кольца (100 мс) новые данные обрезаются.
    pub fn push_local_pcm(&self, samples: &[f32]) {
        self.shared.local_capture_prod.lock().push_slice(samples);
        self.shared.local_playback_prod.lock().push_slice(samples);
    }

    /// Параметры фактически открытого входа; `None`, если захват остановлен.
    pub fn capture_info(&self) -> Option<CaptureInfo> {
        self.capture.lock().as_ref().map(|h| h.info.clone())
    }

    /// Снимок телеметрии текущего захвата; `None`, если захват остановлен.
    pub fn capture_telemetry(&self) -> Option<CaptureTelemetry> {
        self.capture.lock().as_ref().map(|h| h.telemetry.snapshot())
    }

    /// Снимок телеметрии текущего вывода; `None`, если воспроизведение остановлено.
    pub fn playback_telemetry(&self) -> Option<PlaybackTelemetry> {
        self.playback_stream.lock().as_ref()?;
        Some(self.shared.playback_telemetry.snapshot())
    }

    /// Mute собственного отправляемого потока (отправляются кадры тишины).
    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
    }

    /// Gain собственного входа, 0.0..=2.0 (соответствует UI 0–200 %).
    pub fn set_input_gain(&self, gain: f32) {
        self.shared
            .input_gain
            .store(normalize_input_gain(gain).to_bits(), Ordering::Relaxed);
    }

    /// Локальный мониторинг собственного входа. По умолчанию ВЫКЛ
    /// (защита от самовозбуждения).
    pub fn set_monitor_enabled(&self, on: bool) {
        self.shared.monitor_enabled.store(on, Ordering::Relaxed);
        if !on {
            self.shared.playback.lock().clear_monitor();
        }
    }

    /// Gain удалённого участника, 0.0..=1.0.
    pub fn set_remote_gain(&self, user: &Uuid, gain: f32) {
        self.shared.playback.lock().set_gain(user, gain);
    }

    /// Подписка на входной PCM: блоки f32 interleaved stereo 48 кГц по 5 мс
    /// (сигнал входа после gain/mute, ДО подмеса локальной шины семплера/лупера).
    /// Нужен луперу для «записи с входа». `None` — отписаться.
    pub fn set_input_tap(&self, tx: Option<UnboundedSender<Vec<f32>>>) {
        *self.shared.tap_tx.lock() = tx;
    }

    /// Текущий уровень собственного входа (RMS с затуханием), для UI.
    pub fn input_level(&self) -> f32 {
        f32::from_bits(self.shared.input_level.load(Ordering::Relaxed))
    }

    /// Уровни удалённых участников (RMS с затуханием), для UI.
    pub fn remote_levels(&self) -> Vec<(Uuid, f32)> {
        self.shared.playback.lock().levels()
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop_capture();
        self.stop_playback();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AudioEngine>();
    }

    #[test]
    fn input_gain_matches_ui_range_and_rejects_nan() {
        assert_eq!(normalize_input_gain(-1.0), 0.0);
        assert_eq!(normalize_input_gain(0.5), 0.5);
        assert_eq!(normalize_input_gain(1.5), 1.5);
        assert_eq!(normalize_input_gain(3.0), 2.0);
        assert_eq!(normalize_input_gain(f32::NAN), 1.0);
    }

    #[test]
    fn local_monitor_is_disabled_on_engine_creation() {
        let engine = AudioEngine::new().expect("cpal host должен создаваться без устройств");
        assert!(!engine.shared.monitor_enabled.load(Ordering::Relaxed));
    }
}
