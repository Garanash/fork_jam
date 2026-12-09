//! Тракт захвата: cpal input → lock-free ring → поток кодирования → Opus → tx.
//!
//! В RT-колбэке cpal только конвертация сэмплов в f32 и push в lock-free
//! ring buffer (без аллокаций и локов). Вся обработка — маппинг каналов,
//! ресемплинг в 48 кГц, gain/mute, подмес локального PCM, кодирование Opus —
//! выполняется в отдельном потоке `jam-capture`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, SampleRate, SizedSample, StreamConfig};
use ringbuf::{HeapConsumer, HeapProducer, HeapRb};
use tokio::sync::mpsc::{error::TrySendError, Sender};

use jam_core::{FRAME_SIZE, SAMPLE_RATE};

use crate::resample::RateConverter;
use crate::{
    config_candidates, normalize_input_gain, AudioError, CaptureInfo, CaptureTelemetry,
    LatencyProfile, SendSyncStream, Shared, FRAME_SAMPLES, LOCAL_RING, MONITOR_RING,
};

/// Не накапливаем больше 75 мс необработанного входа при любом числе каналов.
const CAPTURE_RING_MS: u32 = 75;

fn capture_ring_capacity(sample_rate: u32, channels: u16) -> usize {
    (sample_rate as usize)
        .saturating_mul(channels.max(1) as usize)
        .saturating_mul(CAPTURE_RING_MS as usize)
        / 1000
}

pub struct CaptureHandle {
    pub stop: Arc<AtomicBool>,
    pub stream: SendSyncStream,
    pub worker: JoinHandle<()>,
    pub info: CaptureInfo,
    pub telemetry: Arc<CaptureTelemetryState>,
}

pub struct CaptureTelemetryState {
    sample_rate: u32,
    requested_frames: Option<u32>,
    last_callback_frames: AtomicU32,
    ring_overflows: AtomicU64,
    outgoing_drops: AtomicU64,
}

impl CaptureTelemetryState {
    fn new(cfg: &StreamConfig) -> Self {
        Self {
            sample_rate: cfg.sample_rate.0,
            requested_frames: requested_frames(cfg),
            last_callback_frames: AtomicU32::new(0),
            ring_overflows: AtomicU64::new(0),
            outgoing_drops: AtomicU64::new(0),
        }
    }

    pub fn snapshot(&self) -> CaptureTelemetry {
        let frames = self.last_callback_frames.load(Ordering::Relaxed);
        CaptureTelemetry {
            requested_frames: self.requested_frames,
            last_callback_frames: (frames != 0).then_some(frames),
            last_callback_ms: (frames != 0 && self.sample_rate != 0)
                .then_some(frames as f32 * 1000.0 / self.sample_rate as f32),
            ring_overflows: self.ring_overflows.load(Ordering::Relaxed),
            outgoing_drops: self.outgoing_drops.load(Ordering::Relaxed),
        }
    }
}

fn requested_frames(cfg: &StreamConfig) -> Option<u32> {
    match cfg.buffer_size {
        BufferSize::Fixed(frames) => Some(frames),
        BufferSize::Default => None,
    }
}

/// Запустить захват с указанного (или дефолтного) устройства.
pub fn start(
    host: &cpal::Host,
    device_name: Option<&str>,
    shared: Arc<Shared>,
    tx: Sender<Bytes>,
    latency: LatencyProfile,
) -> anyhow::Result<CaptureHandle> {
    let device = find_input_device(host, device_name)?;
    let dname = device.name().unwrap_or_else(|_| "<unknown>".into());

    let default_sc = device.default_input_config()?;
    let preferred = choose_supported_configs(&device, default_sc.sample_format());

    // Сначала 48 кГц (предпочтительно stereo) с малым и драйверным буфером,
    // затем фактический default config устройства. Не требуем от звуковой карты
    // stereo/48 кГц: каналы и частота нормализуются после RT-колбэка.
    let candidates = config_candidates(
        latency,
        preferred,
        (default_sc.config(), default_sc.sample_format()),
    );

    let mut last_err: Option<AudioError> = None;
    let mut built: Option<(
        (cpal::Stream, HeapConsumer<f32>),
        StreamConfig,
        Arc<CaptureTelemetryState>,
    )> = None;
    for (cfg, fmt) in candidates {
        let telemetry = Arc::new(CaptureTelemetryState::new(&cfg));
        match try_build(&device, &cfg, fmt, telemetry.clone()) {
            Ok(pair) => {
                built = Some((pair, cfg, telemetry));
                break;
            }
            Err(e) => {
                tracing::warn!(error = %e, requested_buffer = ?cfg.buffer_size, "input stream build failed, retrying");
                last_err = Some(e);
            }
        }
    }
    let ((stream, cons), cfg, telemetry) = built.ok_or_else(|| {
        anyhow::anyhow!(
            "не удалось открыть вход '{dname}': {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "неизвестная ошибка".into())
        )
    })?;

    // Свежие кольца: монитор собственного входа и локальный PCM в отправку.
    let (monitor_prod, monitor_cons) = HeapRb::<f32>::new(MONITOR_RING).split();
    let (local_prod, local_cons) = HeapRb::<f32>::new(LOCAL_RING).split();
    shared.playback.lock().monitor_cons = monitor_cons;
    *shared.local_capture_prod.lock() = local_prod;

    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let stop = stop.clone();
        let shared = shared.clone();
        let dev_channels = cfg.channels as usize;
        let dev_rate = cfg.sample_rate.0;
        let telemetry = telemetry.clone();
        std::thread::Builder::new()
            .name("jam-capture".into())
            .spawn(move || {
                worker_loop(
                    cons,
                    monitor_prod,
                    local_cons,
                    dev_channels,
                    dev_rate,
                    shared,
                    tx,
                    telemetry,
                    stop,
                );
            })
            .context("не удалось запустить поток кодирования")?
    };

    stream.play()?;
    tracing::info!(
        device = %dname,
        rate = cfg.sample_rate.0,
        channels = cfg.channels,
        requested_buffer = ?cfg.buffer_size,
        "capture started"
    );
    let info = CaptureInfo {
        device_name: dname,
        sample_rate: cfg.sample_rate.0,
        channels: cfg.channels,
        buffer_frames: requested_frames(&cfg),
    };
    Ok(CaptureHandle {
        stop,
        stream: SendSyncStream(stream),
        worker,
        info,
        telemetry,
    })
}

fn normalize_device_name(name: Option<&str>) -> Option<&str> {
    name.filter(|name| !name.trim().is_empty())
}

fn find_input_device(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device, AudioError> {
    match normalize_device_name(name) {
        Some(want) => host
            .input_devices()?
            .find(|d| d.name().map(|n| n == want).unwrap_or(false))
            .ok_or_else(|| AudioError::DeviceNotFound(want.to_string())),
        None => host
            .default_input_device()
            .ok_or(AudioError::NoDefaultDevice("input")),
    }
}

/// Все пригодные конфигурации 48 кГц, а не только первая в списке драйвера.
/// Это важно для устройств, у которых разные SampleFormat объявлены отдельными
/// диапазонами: неподдерживаемый нами формат не должен блокировать остальные.
fn choose_supported_configs(
    device: &cpal::Device,
    default_format: SampleFormat,
) -> Vec<(StreamConfig, SampleFormat)> {
    let mut ranges: Vec<_> = match device.supported_input_configs() {
        Ok(ranges) => ranges
            .filter(|r| is_supported_sample_format(r.sample_format()))
            .collect(),
        Err(_) => return Vec::new(),
    };
    // Сначала stereo, затем формат default config, затем по числу каналов.
    ranges.sort_by_key(|r| {
        (
            r.channels() != 2,
            r.sample_format() != default_format,
            r.channels(),
        )
    });
    ranges
        .iter()
        .filter(|r| r.min_sample_rate().0 <= SAMPLE_RATE && SAMPLE_RATE <= r.max_sample_rate().0)
        .map(|r| {
            let sc = r.with_sample_rate(SampleRate(SAMPLE_RATE));
            (sc.config(), sc.sample_format())
        })
        .collect()
}

fn is_supported_sample_format(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16
    )
}

fn try_build(
    device: &cpal::Device,
    cfg: &StreamConfig,
    fmt: SampleFormat,
    telemetry: Arc<CaptureTelemetryState>,
) -> Result<(cpal::Stream, HeapConsumer<f32>), AudioError> {
    let capacity = capture_ring_capacity(cfg.sample_rate.0, cfg.channels);
    let (prod, cons) = HeapRb::<f32>::new(capacity).split();
    let stream = match fmt {
        SampleFormat::F32 => build_typed::<f32>(device, cfg, prod, telemetry)?,
        SampleFormat::I16 => build_typed::<i16>(device, cfg, prod, telemetry)?,
        SampleFormat::U16 => build_typed::<u16>(device, cfg, prod, telemetry)?,
        other => return Err(AudioError::UnsupportedFormat(format!("{other:?}"))),
    };
    Ok((stream, cons))
}

/// RT-колбэк: только конвертация в f32 и push в lock-free ring.
fn build_typed<T>(
    device: &cpal::Device,
    cfg: &StreamConfig,
    mut prod: HeapProducer<f32>,
    telemetry: Arc<CaptureTelemetryState>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = cfg.channels.max(1) as usize;
    device.build_input_stream(
        cfg,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            let frames = (data.len() / channels).min(u32::MAX as usize) as u32;
            telemetry
                .last_callback_frames
                .store(frames, Ordering::Relaxed);
            for &s in data {
                if prod.push(s.to_sample::<f32>()).is_err() {
                    let overflows = telemetry.ring_overflows.fetch_add(1, Ordering::Relaxed) + 1;
                    if overflows % 1000 == 1 {
                        tracing::warn!(overflows, "capture ring overflow, данные теряются");
                    }
                    break;
                }
            }
        },
        |e| tracing::error!("capture stream error: {e}"),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    mut cons: HeapConsumer<f32>,
    mut monitor_prod: HeapProducer<f32>,
    mut local_cons: HeapConsumer<f32>,
    dev_channels: usize,
    dev_rate: u32,
    shared: Arc<Shared>,
    tx: Sender<Bytes>,
    telemetry: Arc<CaptureTelemetryState>,
    stop: Arc<AtomicBool>,
) {
    let mut enc = match opus::Encoder::new(
        SAMPLE_RATE,
        opus::Channels::Stereo,
        opus::Application::LowDelay,
    ) {
        Ok(mut e) => {
            let _ = e.set_bitrate(opus::Bitrate::Bits(128_000));
            if let Err(err) = e.set_complexity(5) {
                tracing::warn!("opus set_complexity: {err}");
            }
            if let Err(err) = e.set_signal(opus::Signal::Music) {
                tracing::warn!("opus set_signal: {err}");
            }
            match e.get_lookahead() {
                Ok(samples) => tracing::info!(
                    lookahead_samples = samples,
                    lookahead_ms = samples as f32 * 1000.0 / SAMPLE_RATE as f32,
                    "opus LowDelay encoder initialized"
                ),
                Err(err) => tracing::warn!("opus get_lookahead: {err}"),
            }
            e
        }
        Err(e) => {
            tracing::error!("opus encoder init failed: {e}");
            return;
        }
    };

    let mut conv = RateConverter::new(dev_rate, SAMPLE_RATE);
    let mut raw = vec![0f32; 16_384];
    let mut stereo: Vec<f32> = Vec::with_capacity(16_384);
    let mut frame = [0f32; FRAME_SAMPLES];
    let mut local = [0f32; FRAME_SAMPLES];
    let mut packet = vec![0u8; 1024];

    loop {
        let avail = cons.len();
        if avail == 0 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let n = avail.min(raw.len() / dev_channels * dev_channels);
        cons.pop_slice(&mut raw[..n]);

        // Маппинг каналов в стерео без выделений в steady-state.
        map_channels_to_stereo(&raw[..n], dev_channels, &mut stereo);
        conv.push(&stereo);

        // Нарезка на кадры FRAME_SIZE и кодирование.
        while conv.pop_frames(&mut frame) == FRAME_SIZE {
            encode_and_send(
                &mut enc,
                &mut frame,
                &mut local,
                &mut packet,
                &shared,
                &mut monitor_prod,
                &mut local_cons,
                &tx,
                &telemetry,
            );
        }
    }
    tracing::debug!("capture worker exit");
}

/// Нормализация межканального PCM устройства в interleaved stereo.
/// Mono дублируется, stereo сохраняется, у multichannel берутся первые L/R.
/// Неполный кадр в конце игнорируется, а не смешивается со следующим каналом.
fn map_channels_to_stereo(input: &[f32], channels: usize, output: &mut Vec<f32>) {
    output.clear();
    match channels {
        0 => {}
        1 => {
            output.reserve(input.len() * 2);
            for &sample in input {
                output.push(sample);
                output.push(sample);
            }
        }
        2 => output.extend_from_slice(input),
        channels => {
            output.reserve(input.len() / channels * 2);
            for frame in input.chunks_exact(channels) {
                output.push(frame[0]);
                output.push(frame[1]);
            }
        }
    }
}

fn mix_local_bus(frame: &mut [f32], local: &[f32]) {
    for (destination, source) in frame.iter_mut().zip(local) {
        *destination += source;
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_and_send(
    enc: &mut opus::Encoder,
    frame: &mut [f32; FRAME_SAMPLES],
    local: &mut [f32; FRAME_SAMPLES],
    packet: &mut [u8],
    shared: &Shared,
    monitor_prod: &mut HeapProducer<f32>,
    local_cons: &mut HeapConsumer<f32>,
    tx: &Sender<Bytes>,
    telemetry: &CaptureTelemetryState,
) {
    // Gain и mute микрофона.
    let muted = shared.muted.load(Ordering::Relaxed);
    let gain = normalize_input_gain(f32::from_bits(shared.input_gain.load(Ordering::Relaxed)));
    if muted {
        frame.fill(0.0);
    } else if gain != 1.0 {
        for s in frame.iter_mut() {
            *s *= gain;
        }
    }

    // Уровень входа для UI (микрофон, до подмеса локального PCM), с затуханием.
    let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
    let prev = f32::from_bits(shared.input_level.load(Ordering::Relaxed));
    let lvl = if rms > prev { rms } else { prev * 0.9 };
    shared.input_level.store(lvl.to_bits(), Ordering::Relaxed);

    // Мониторинг собственного входа (микрофон без локального PCM).
    if shared.monitor_enabled.load(Ordering::Relaxed) {
        monitor_prod.push_slice(frame);
    }

    // Tap входного сигнала (лупер «запись с входа» и др.). Это НЕ RT-поток,
    // поэтому короткий лок и аллокация здесь допустимы.
    if let Some(tap) = shared.tap_tx.lock().as_ref() {
        let _ = tap.send(frame.to_vec());
    }

    // Локальные источники (семплер/лупер) в отправляемый поток.
    let m = local_cons.len().min(FRAME_SAMPLES);
    if m > 0 {
        local_cons.pop_slice(&mut local[..m]);
        mix_local_bus(frame, &local[..m]);
    }

    match enc.encode_float(frame, packet) {
        Ok(len) => {
            let bytes = Bytes::copy_from_slice(&packet[..len]);
            match tx.try_send(bytes) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    telemetry.outgoing_drops.fetch_add(1, Ordering::Relaxed);
                }
                // Приёмник отключился — роняем кадр, это нормально при остановке.
                Err(TrySendError::Closed(_)) => {}
            }
        }
        Err(e) => tracing::warn!("opus encode: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(channels: u16, sample_rate: u32) -> StreamConfig {
        StreamConfig {
            channels,
            sample_rate: SampleRate(sample_rate),
            buffer_size: BufferSize::Default,
        }
    }

    #[test]
    fn explicit_non_default_name_is_not_replaced() {
        assert_eq!(
            normalize_device_name(Some("Line In (USB Audio)")),
            Some("Line In (USB Audio)")
        );
        assert_eq!(normalize_device_name(None), None);
        assert_eq!(normalize_device_name(Some("  ")), None);
    }

    #[test]
    fn config_plan_tries_low_latency_then_driver_defaults() {
        let preferred = config(2, 48_000);
        let default = config(1, 44_100);
        let candidates = config_candidates(
            LatencyProfile::Auto,
            vec![(preferred.clone(), SampleFormat::F32)],
            (default.clone(), SampleFormat::I16),
        );

        assert_eq!(candidates.len(), 6);
        assert_eq!(candidates[0].0.channels, 2);
        assert_eq!(candidates[0].0.sample_rate.0, 48_000);
        assert_eq!(candidates[0].0.buffer_size, BufferSize::Fixed(240));
        assert_eq!(candidates[1].0.buffer_size, BufferSize::Fixed(480));
        assert_eq!(candidates[2].0.buffer_size, BufferSize::Default);
        assert_eq!(candidates[3].0.channels, default.channels);
        assert_eq!(candidates[3].0.sample_rate, default.sample_rate);
        assert_eq!(candidates[3].0.buffer_size, BufferSize::Fixed(240));
        assert_eq!(candidates[4].0.buffer_size, BufferSize::Fixed(480));
        assert_eq!(candidates[5].0, default);
        assert_eq!(candidates[5].1, SampleFormat::I16);
    }

    #[test]
    fn config_plan_preserves_default_when_no_preferred_config() {
        let default = config(6, 96_000);
        let candidates = config_candidates(
            LatencyProfile::Auto,
            Vec::new(),
            (default.clone(), SampleFormat::U16),
        );
        assert_eq!(candidates.len(), 3);
        assert_eq!(candidates[0].0.channels, 6);
        assert_eq!(candidates[0].0.sample_rate.0, 96_000);
        assert_eq!(candidates[2].0, default);
    }

    #[test]
    fn config_plan_removes_duplicate_attempts() {
        let same = config(2, 48_000);
        let candidates = config_candidates(
            LatencyProfile::Auto,
            vec![(same.clone(), SampleFormat::F32)],
            (same, SampleFormat::F32),
        );
        assert_eq!(candidates.len(), 3);
    }

    #[test]
    fn low_and_stable_profiles_use_their_ordered_buffer_candidates() {
        let cfg = config(2, 48_000);
        let low = config_candidates(
            LatencyProfile::Low,
            Vec::new(),
            (cfg.clone(), SampleFormat::F32),
        );
        let low_buffers: Vec<_> = low.iter().map(|(cfg, _)| cfg.buffer_size).collect();
        assert_eq!(
            low_buffers,
            vec![
                BufferSize::Fixed(64),
                BufferSize::Fixed(128),
                BufferSize::Fixed(240),
                BufferSize::Fixed(480),
                BufferSize::Default,
            ]
        );

        let stable =
            config_candidates(LatencyProfile::Stable, Vec::new(), (cfg, SampleFormat::F32));
        let stable_buffers: Vec<_> = stable.iter().map(|(cfg, _)| cfg.buffer_size).collect();
        assert_eq!(
            stable_buffers,
            vec![
                BufferSize::Fixed(480),
                BufferSize::Fixed(960),
                BufferSize::Default,
            ]
        );
    }

    #[test]
    fn capture_ring_is_bounded_by_time_and_channel_count() {
        assert_eq!(capture_ring_capacity(48_000, 1), 3_600);
        assert_eq!(capture_ring_capacity(48_000, 2), 7_200);
        assert_eq!(capture_ring_capacity(44_100, 2), 6_615);
    }

    #[test]
    fn mono_is_duplicated_to_stereo() {
        let mut output = Vec::new();
        map_channels_to_stereo(&[0.25, -0.5], 1, &mut output);
        assert_eq!(output, vec![0.25, 0.25, -0.5, -0.5]);
    }

    #[test]
    fn stereo_is_preserved_without_duplication() {
        let input = [0.1, -0.1, 0.2, -0.2];
        let mut output = Vec::new();
        map_channels_to_stereo(&input, 2, &mut output);
        assert_eq!(output, input);
    }

    #[test]
    fn multichannel_uses_first_left_right_and_ignores_partial_frame() {
        let input = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
        let mut output = Vec::new();
        map_channels_to_stereo(&input, 4, &mut output);
        assert_eq!(output, vec![1.0, 2.0, 5.0, 6.0]);
    }

    #[test]
    fn local_bus_is_added_exactly_once() {
        let mut frame = [0.25, -0.25, 0.5, -0.5];
        mix_local_bus(&mut frame, &[0.1, 0.1, -0.2, -0.2]);
        assert_eq!(frame, [0.35, -0.15, 0.3, -0.7]);
    }
}
