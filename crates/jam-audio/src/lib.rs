//! jam-audio — реалтайм-аудио тракт клиента JamSpace.
//!
//! Передача: cpal input → lock-free ring (`ringbuf`) → поток `jam-capture`
//! (маппинг каналов → линейный ресемплинг в 48 кГц → gain/mute → подмес
//! локального PCM → монитор-кольцо → Opus 5 мс) → `UnboundedSender<Bytes>`.
//!
//! Приём: [`AudioEngine::submit_remote_frame`] → джиттер-буфер участника
//! (цель 3 кадра = 15 мс) → Opus-декодер с PLC → микшер (+ локальный PCM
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
use parking_lot::Mutex;
use ringbuf::{HeapProducer, HeapRb};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

use jam_core::{CHANNELS, FRAME_SIZE, SAMPLE_RATE};

pub use error::AudioError;

/// Сэмплов f32 в одном кадре (interleaved stereo).
pub(crate) const FRAME_SAMPLES: usize = FRAME_SIZE * CHANNELS as usize;
/// Ёмкость кольца локального PCM (семплер/лупер): ~1 с стерео.
pub(crate) const LOCAL_RING: usize = SAMPLE_RATE as usize * CHANNELS as usize;
/// Ёмкость кольца мониторинга собственного входа: ~0.5 с стерео.
pub(crate) const MONITOR_RING: usize = SAMPLE_RATE as usize * CHANNELS as usize / 2;
const MAX_INPUT_GAIN: f32 = 2.0;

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

/// Фактические параметры открытого потока захвата.
///
/// Они могут отличаться от 48 кГц stereo: несовпадающие частота и число каналов
/// нормализуются в потоке `jam-capture` до кодирования Opus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureInfo {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Размер буфера в кадрах на канал; `None` — выбран драйвером.
    pub buffer_frames: Option<u32>,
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

    /// Запустить захват + кодирование; Opus-кадры (5 мс) приходят в `tx`.
    /// Повторный вызов останавливает предыдущий захват.
    pub fn start_capture(
        &mut self,
        device_name: Option<&str>,
        tx: UnboundedSender<Bytes>,
    ) -> anyhow::Result<()> {
        self.stop_capture();
        let handle = capture::start(&self.host, device_name, self.shared.clone(), tx)?;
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
    pub fn start_playback(&mut self, device_name: Option<&str>) -> anyhow::Result<()> {
        self.stop_playback();
        let stream = playback::start(&self.host, device_name, self.shared.clone())?;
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
    /// переполнении кольца (~1 с) новые данные обрезаются.
    pub fn push_local_pcm(&self, samples: &[f32]) {
        self.shared.local_capture_prod.lock().push_slice(samples);
        self.shared.local_playback_prod.lock().push_slice(samples);
    }

    /// Параметры фактически открытого входа; `None`, если захват остановлен.
    pub fn capture_info(&self) -> Option<CaptureInfo> {
        self.capture.lock().as_ref().map(|h| h.info.clone())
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
