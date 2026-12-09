//! Тракт воспроизведения: джиттер-буферы участников → Opus-декодеры (с PLC)
//! → микшер (+ локальный PCM семплера/лупера, + монитор собственного входа)
//! → мягкий лимитер → cpal output.
//!
//! Микширование выполняется внутри output-колбэка под `parking_lot::Mutex`
//! (см. README ограничений в lib.rs): критические секции короткие и без
//! аллокаций в steady-state, а архитектура «рендер в отдельном потоке +
//! ring к колбэку» добавила бы лишний буфер задержки.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Sample, SampleFormat, SampleRate, SizedSample, StreamConfig};
use ringbuf::HeapConsumer;
use uuid::Uuid;

use jam_core::{FRAME_SIZE, SAMPLE_RATE};

use crate::resample::RateConverter;
use crate::{
    config_candidates, AudioError, LatencyProfile, PlaybackTelemetry, Shared, FRAME_SAMPLES,
};

/// Целевая глубина джиттер-буфера: 2 кадра × 5 мс = 10 мс.
const JITTER_TARGET: usize = 2;
/// Защитный потолок буфера: 8 кадров × 5 мс = 40 мс.
const JITTER_MAX: usize = 8;
/// Скачок seq больше этого значения = ресинхронизация потока.
const RESYNC_JUMP: i32 = 64;

enum Pop {
    /// Есть кадр — декодировать.
    Frame(Bytes),
    /// Кадра нет, буфер уже стартовал — нужен PLC.
    Plc,
    /// Буфер ещё набирается до целевой глубины — тишина.
    Wait,
}

/// Джиттер-буфер фиксированной глубины с упорядочиванием по seq.
struct JitterBuffer {
    frames: BTreeMap<u32, Bytes>,
    started: bool,
    /// Следующий ожидаемый к воспроизведению seq (для отбрасывания опоздавших).
    next_seq: Option<u32>,
}

impl JitterBuffer {
    fn new() -> Self {
        Self {
            frames: BTreeMap::new(),
            started: false,
            next_seq: None,
        }
    }

    fn reset(&mut self) {
        self.frames.clear();
        self.started = false;
        self.next_seq = None;
    }

    fn push(&mut self, seq: u32, payload: Bytes) {
        if let Some(next) = self.next_seq {
            let diff = seq.wrapping_sub(next) as i32;
            if diff > RESYNC_JUMP || diff < -RESYNC_JUMP {
                // Большой скачок в любую сторону (рестарт отправителя?) — ресинк.
                self.reset();
            } else if diff < 0 {
                if self.started {
                    // Небольшое отставание: момент уже проигран/пропущен.
                    return;
                }
                // До старта более ранний seq — это reorder, а не late packet.
                self.next_seq = Some(seq);
            }
        }
        if self.next_seq.is_none() {
            self.next_seq = Some(seq);
        }

        // Повтор уже ожидающегося кадра не должен вытеснять соседние.
        if self.frames.contains_key(&seq) {
            self.frames.insert(seq, payload);
            return;
        }
        if self.frames.len() >= JITTER_MAX {
            // Переполнение: выбрасываем ближайший к ожидаемому seq, чтобы не
            // накапливать задержку. Пропуск ожидаемого будет закрыт PLC.
            let next = self.next_seq.unwrap_or(seq);
            let oldest = self
                .frames
                .keys()
                .min_by_key(|candidate| candidate.wrapping_sub(next))
                .copied();
            if let Some(oldest) = oldest {
                self.frames.remove(&oldest);
                if oldest == next {
                    self.next_seq = Some(next.wrapping_add(1));
                }
            }
        }
        self.frames.insert(seq, payload);
    }

    fn pop(&mut self) -> Pop {
        if !self.started {
            if self.frames.len() >= JITTER_TARGET {
                self.started = true;
            } else {
                return Pop::Wait;
            }
        }

        let expected = self.next_seq.expect("started buffer has next_seq");
        // Строго ожидаемый seq: более поздний кадр не может перескочить gap.
        // После PLC next_seq всё равно продвигается, поэтому pop не может
        // воспроизвести будущий кадр раньше времени и вызвать щелчок/сдвиг.
        let result = self
            .frames
            .remove(&expected)
            .map(Pop::Frame)
            .unwrap_or(Pop::Plc);
        self.next_seq = Some(expected.wrapping_add(1));
        result
    }
}

struct Participant {
    jitter: JitterBuffer,
    decoder: opus::Decoder,
    gain: f32,
    /// Сглаженный уровень (RMS с peak-hold затуханием) для UI.
    level: f32,
    /// Переиспользуемый буфер декодирования (без аллокаций в steady-state).
    scratch: Vec<f32>,
}

impl Participant {
    fn new(decoder: opus::Decoder) -> Self {
        Self {
            jitter: JitterBuffer::new(),
            decoder,
            gain: 1.0,
            level: 0.0,
            scratch: vec![0.0; FRAME_SAMPLES * 2],
        }
    }
}

/// Общее состояние тракта воспроизведения (живёт под `Arc<Mutex<_>>`).
pub struct PlaybackShared {
    participants: HashMap<Uuid, Participant>,
    /// Локальный PCM семплера/лупера → локальный вывод.
    pub local_cons: HeapConsumer<f32>,
    /// Монитор собственного входа (заменяется при каждом start_capture).
    pub monitor_cons: HeapConsumer<f32>,
    /// 48 кГц → частота устройства вывода.
    conv: RateConverter,
    out_channels: usize,
    /// Стерео-буфер на частоте устройства (переиспользуется).
    scratch: Vec<f32>,
    /// Буфер подмеса локальных источников (переиспользуется).
    mix_buf: Vec<f32>,
}

impl PlaybackShared {
    pub fn new(local_cons: HeapConsumer<f32>, monitor_cons: HeapConsumer<f32>) -> Self {
        Self {
            participants: HashMap::new(),
            local_cons,
            monitor_cons,
            conv: RateConverter::new(SAMPLE_RATE, SAMPLE_RATE),
            out_channels: 2,
            scratch: Vec::new(),
            mix_buf: vec![0.0; FRAME_SAMPLES],
        }
    }

    pub fn set_output_format(&mut self, dev_rate: u32, channels: usize) {
        self.conv = RateConverter::new(SAMPLE_RATE, dev_rate);
        self.out_channels = channels.max(1);
    }

    /// Выбросить накопленный мониторный звук (при старте вывода/выключении монитора).
    pub fn clear_monitor(&mut self) {
        let n = self.monitor_cons.len();
        if n > 0 {
            let mut buf = vec![0f32; n];
            self.monitor_cons.pop_slice(&mut buf);
        }
    }

    fn participant(&mut self, user: Uuid) -> Option<&mut Participant> {
        if !self.participants.contains_key(&user) {
            match opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo) {
                Ok(dec) => {
                    self.participants.insert(user, Participant::new(dec));
                }
                Err(e) => {
                    tracing::warn!(error = %e, %user, "opus decoder init failed");
                    return None;
                }
            }
        }
        self.participants.get_mut(&user)
    }

    pub fn submit(&mut self, user: Uuid, seq: u32, frame: Bytes) {
        if let Some(p) = self.participant(user) {
            p.jitter.push(seq, frame);
        }
    }

    pub fn remove(&mut self, user: &Uuid) {
        self.participants.remove(user);
    }

    pub fn set_gain(&mut self, user: &Uuid, gain: f32) {
        if let Some(p) = self.participant(*user) {
            p.gain = gain.clamp(0.0, 1.0);
        }
    }

    pub fn levels(&self) -> Vec<(Uuid, f32)> {
        self.participants
            .iter()
            .map(|(u, p)| (*u, p.level))
            .collect()
    }

    /// Рендер одного кадра 5 мс (48 кГц stereo interleaved) в `out`.
    fn mix_frame(&mut self, out: &mut [f32; FRAME_SAMPLES]) {
        out.fill(0.0);

        // Участники: джиттер-буфер → декодер (+PLC) → сумма с gain.
        for p in self.participants.values_mut() {
            let n = match p.jitter.pop() {
                Pop::Frame(bytes) => p
                    .decoder
                    .decode_float(&bytes, &mut p.scratch, false)
                    .unwrap_or_else(|e| {
                        tracing::warn!("opus decode: {e}");
                        0
                    }),
                Pop::Plc => {
                    // Потерянный кадр: PLC (пустой вход, fec=false).
                    p.decoder
                        .decode_float(&[], &mut p.scratch, false)
                        .unwrap_or(0)
                }
                Pop::Wait => 0,
            };
            let n = n.min(FRAME_SIZE);
            if n == 0 {
                p.level *= 0.9;
                continue;
            }
            let mut energy = 0f32;
            for (i, &s) in p.scratch[..n * 2].iter().enumerate() {
                let s = s * p.gain;
                out[i] += s;
                energy += s * s;
            }
            let rms = (energy / (n * 2) as f32).sqrt();
            p.level = if rms > p.level { rms } else { p.level * 0.9 };
        }

        // Локальный PCM (семплер/лупер) — всегда звучит в локальном выводе.
        let m = self.local_cons.len().min(FRAME_SAMPLES);
        if m > 0 {
            self.local_cons.pop_slice(&mut self.mix_buf[..m]);
            for (i, &s) in self.mix_buf[..m].iter().enumerate() {
                out[i] += s;
            }
        }

        // Монитор собственного входа (если включён — данные поступают).
        let m = self.monitor_cons.len().min(FRAME_SAMPLES);
        if m > 0 {
            self.monitor_cons.pop_slice(&mut self.mix_buf[..m]);
            for (i, &s) in self.mix_buf[..m].iter().enumerate() {
                out[i] += s;
            }
        }

        // Мягкий лимитер.
        for s in out.iter_mut() {
            *s = s.tanh();
        }
    }

    /// Заполнить выходной буфер cpal (частота/каналы устройства, тип T).
    pub fn render<T>(&mut self, data: &mut [T])
    where
        T: SizedSample + cpal::FromSample<f32>,
    {
        let ch = self.out_channels;
        let frames = data.len() / ch;

        self.scratch.clear();
        self.scratch.resize(frames * 2, 0.0);

        // Конвертер выдаёт стерео на частоте устройства; при нехватке входа
        // домиксируем очередной 5-мс кадр на 48 кГц.
        let mut produced = 0usize;
        while produced < frames {
            produced += self.conv.pop_frames(&mut self.scratch[produced * 2..]);
            if produced < frames {
                let mut frame = [0f32; FRAME_SAMPLES];
                self.mix_frame(&mut frame);
                self.conv.push(&frame);
            }
        }

        // Маппинг стерео → каналы устройства и конвертация в T.
        for f in 0..frames {
            let l = self.scratch[2 * f];
            let r = self.scratch[2 * f + 1];
            for (c, dst) in data[f * ch..(f + 1) * ch].iter_mut().enumerate() {
                let v = if ch == 1 {
                    (l + r) * 0.5
                } else if c == 0 {
                    l
                } else if c == 1 {
                    r
                } else {
                    0.0
                };
                *dst = v.to_sample::<T>();
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct PlaybackTelemetryState {
    requested_frames: AtomicU32,
    sample_rate: AtomicU32,
    last_callback_frames: AtomicU32,
    stream_errors: AtomicU64,
}

impl PlaybackTelemetryState {
    fn configure(&self, cfg: &StreamConfig) {
        let requested = match cfg.buffer_size {
            BufferSize::Fixed(frames) => frames,
            BufferSize::Default => 0,
        };
        self.requested_frames.store(requested, Ordering::Relaxed);
        self.sample_rate.store(cfg.sample_rate.0, Ordering::Relaxed);
        self.last_callback_frames.store(0, Ordering::Relaxed);
        self.stream_errors.store(0, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> PlaybackTelemetry {
        let requested = self.requested_frames.load(Ordering::Relaxed);
        let sample_rate = self.sample_rate.load(Ordering::Relaxed);
        let frames = self.last_callback_frames.load(Ordering::Relaxed);
        PlaybackTelemetry {
            requested_frames: (requested != 0).then_some(requested),
            last_callback_frames: (frames != 0).then_some(frames),
            last_callback_ms: (frames != 0 && sample_rate != 0)
                .then_some(frames as f32 * 1000.0 / sample_rate as f32),
            stream_errors: self.stream_errors.load(Ordering::Relaxed),
        }
    }
}

/// Запустить воспроизведение на указанном (или дефолтном) устройстве.
pub fn start(
    host: &cpal::Host,
    device_name: Option<&str>,
    shared: std::sync::Arc<Shared>,
    latency: LatencyProfile,
) -> anyhow::Result<cpal::Stream> {
    let device = find_output_device(host, device_name)?;
    let dname = device.name().unwrap_or_else(|_| "<unknown>".into());

    let default_sc = device.default_output_config()?;
    let preferred = choose_supported_configs(&device, default_sc.sample_format());
    let candidates = config_candidates(
        latency,
        preferred,
        (default_sc.config(), default_sc.sample_format()),
    );

    let mut last_err: Option<AudioError> = None;
    let mut built: Option<(cpal::Stream, StreamConfig)> = None;
    for (cfg, fmt) in candidates {
        match build_stream(&device, &cfg, fmt, &shared) {
            Ok(stream) => {
                built = Some((stream, cfg));
                break;
            }
            Err(e) => {
                tracing::warn!(error = %e, requested_buffer = ?cfg.buffer_size, "output stream build failed, retrying");
                last_err = Some(e);
            }
        }
    }
    let (stream, cfg) = built.ok_or_else(|| {
        anyhow::anyhow!(
            "не удалось открыть выход '{dname}': {}",
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "неизвестная ошибка".into())
        )
    })?;

    {
        let mut pb = shared.playback.lock();
        pb.set_output_format(cfg.sample_rate.0, cfg.channels as usize);
        // Пока вывод был выключен, мониторное кольцо могло наполниться старым.
        pb.clear_monitor();
    }

    shared.playback_telemetry.configure(&cfg);
    stream.play()?;
    tracing::info!(
        device = %dname,
        rate = cfg.sample_rate.0,
        channels = cfg.channels,
        requested_buffer = ?cfg.buffer_size,
        "playback started"
    );
    Ok(stream)
}

fn find_output_device(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device, AudioError> {
    match name {
        Some(want) => host
            .output_devices()?
            .find(|d| d.name().map(|n| n == want).unwrap_or(false))
            .ok_or_else(|| AudioError::DeviceNotFound(want.to_string())),
        None => host
            .default_output_device()
            .ok_or(AudioError::NoDefaultDevice("output")),
    }
}

/// Все поддерживаемые нами F32/I16/U16 конфигурации на 48 кГц.
/// Непригодный формат одного диапазона не отсекает остальные диапазоны драйвера.
fn choose_supported_configs(
    device: &cpal::Device,
    default_format: SampleFormat,
) -> Vec<(StreamConfig, SampleFormat)> {
    let mut ranges: Vec<_> = match device.supported_output_configs() {
        Ok(ranges) => ranges
            .filter(|r| is_supported_sample_format(r.sample_format()))
            .collect(),
        Err(_) => return Vec::new(),
    };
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

fn build_stream(
    device: &cpal::Device,
    cfg: &StreamConfig,
    fmt: SampleFormat,
    shared: &std::sync::Arc<Shared>,
) -> Result<cpal::Stream, AudioError> {
    match fmt {
        SampleFormat::F32 => Ok(build_typed::<f32>(device, cfg, shared)?),
        SampleFormat::I16 => Ok(build_typed::<i16>(device, cfg, shared)?),
        SampleFormat::U16 => Ok(build_typed::<u16>(device, cfg, shared)?),
        other => Err(AudioError::UnsupportedFormat(format!("{other:?}"))),
    }
}

fn build_typed<T>(
    device: &cpal::Device,
    cfg: &StreamConfig,
    shared: &std::sync::Arc<Shared>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + cpal::FromSample<f32>,
{
    let shared = shared.clone();
    let error_shared = shared.clone();
    let channels = cfg.channels.max(1) as usize;
    device.build_output_stream(
        cfg,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let frames = (data.len() / channels).min(u32::MAX as usize) as u32;
            shared
                .playback_telemetry
                .last_callback_frames
                .store(frames, Ordering::Relaxed);
            shared.playback.lock().render(data);
        },
        move |e| {
            error_shared
                .playback_telemetry
                .stream_errors
                .fetch_add(1, Ordering::Relaxed);
            tracing::error!("playback stream error: {e}");
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Bytes {
        Bytes::copy_from_slice(s.as_bytes())
    }

    fn assert_frame(pop: Pop, expected: &[u8]) {
        match pop {
            Pop::Frame(payload) => assert_eq!(&payload[..], expected),
            _ => panic!("ожидался кадр {expected:?}"),
        }
    }

    #[test]
    fn jitter_orders_out_of_order() {
        let mut j = JitterBuffer::new();
        j.push(2, b("c"));
        j.push(0, b("a"));
        j.push(1, b("b"));
        assert_frame(j.pop(), b"a");
        assert_frame(j.pop(), b"b");
        assert_frame(j.pop(), b"c");
    }

    #[test]
    fn jitter_gap_uses_plc_and_advances_expected_seq() {
        let mut j = JitterBuffer::new();
        j.push(0, b("a"));
        j.push(2, b("c"));
        assert_frame(j.pop(), b"a");
        // seq=2 уже есть, но ожидается seq=1: нельзя перескакивать через gap.
        assert!(matches!(j.pop(), Pop::Plc));
        assert_frame(j.pop(), b"c");
    }

    #[test]
    fn jitter_drops_late() {
        let mut j = JitterBuffer::new();
        j.push(0, b("a"));
        j.push(1, b("b"));
        assert_frame(j.pop(), b"a");
        assert_frame(j.pop(), b"b"); // next_seq = 2
        j.push(0, b("late"));
        j.push(2, b("y"));
        assert_frame(j.pop(), b"y");
        assert!(matches!(j.pop(), Pop::Plc));
    }

    #[test]
    fn jitter_waits_for_two_frame_target() {
        let mut j = JitterBuffer::new();
        j.push(0, b("a"));
        assert!(matches!(j.pop(), Pop::Wait));
        j.push(1, b("b"));
        assert_frame(j.pop(), b"a");
    }

    #[test]
    fn jitter_handles_u32_wrap_and_reorder() {
        let mut j = JitterBuffer::new();
        j.push(0, b("zero"));
        j.push(u32::MAX, b("max"));
        j.push(1, b("one"));
        assert_frame(j.pop(), b"max");
        assert_frame(j.pop(), b"zero");
        assert_frame(j.pop(), b"one");
    }

    #[test]
    fn jitter_resync_on_jump() {
        let mut j = JitterBuffer::new();
        j.push(0, b("a"));
        j.push(1, b("b"));
        assert_frame(j.pop(), b"a");
        j.push(1000, b("z"));
        assert!(matches!(j.pop(), Pop::Wait));
        j.push(1001, b("next"));
        assert_frame(j.pop(), b"z");

        j.push(3, b("restart"));
        assert!(matches!(j.pop(), Pop::Wait));
        j.push(4, b("after-restart"));
        assert_frame(j.pop(), b"restart");
    }

    #[test]
    fn jitter_never_exceeds_max_depth() {
        let mut j = JitterBuffer::new();
        for seq in 0..20 {
            j.push(seq, b("x"));
            assert!(j.frames.len() <= JITTER_MAX);
        }
        assert_eq!(j.frames.len(), JITTER_MAX);
        assert_frame(j.pop(), b"x");
    }

    #[test]
    fn playback_telemetry_distinguishes_requested_and_measured_frames() {
        let state = PlaybackTelemetryState::default();
        state.configure(&StreamConfig {
            channels: 2,
            sample_rate: SampleRate(48_000),
            buffer_size: BufferSize::Fixed(64),
        });
        state.last_callback_frames.store(480, Ordering::Relaxed);
        let snapshot = state.snapshot();
        assert_eq!(snapshot.requested_frames, Some(64));
        assert_eq!(snapshot.last_callback_frames, Some(480));
        assert_eq!(snapshot.last_callback_ms, Some(10.0));
    }
}
