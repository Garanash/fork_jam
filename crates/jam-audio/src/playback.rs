//! Тракт воспроизведения: джиттер-буферы участников → Opus-декодеры (с PLC)
//! → микшер (+ локальный PCM семплера/лупера, + монитор собственного входа)
//! → мягкий лимитер → cpal output.
//!
//! Микширование выполняется внутри output-колбэка под `parking_lot::Mutex`
//! (см. README ограничений в lib.rs): критические секции короткие и без
//! аллокаций в steady-state, а архитектура «рендер в отдельном потоке +
//! ring к колбэку» добавила бы лишний буфер задержки.

use std::collections::{BTreeMap, HashMap};

use bytes::Bytes;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Sample, SampleFormat, SampleRate, SizedSample, StreamConfig};
use ringbuf::HeapConsumer;
use uuid::Uuid;

use jam_core::{FRAME_SIZE, SAMPLE_RATE};

use crate::resample::RateConverter;
use crate::{AudioError, Shared, FRAME_SAMPLES};

/// Целевая глубина джиттер-буфера: 3 кадра × 5 мс = 15 мс.
const JITTER_TARGET: usize = 3;
/// Защитный потолок буфера (80 мс) — ограничивает накопление задержки.
const JITTER_MAX: usize = 16;
/// Скачок seq больше этого значения = ресинхронизация потока.
const RESYNC_JUMP: i32 = 64;
/// Желаемый размер буфера устройства (сэмплов на канал) = 10 мс при 48 кГц.
const DESIRED_BUFFER: u32 = 480;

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
            if diff < 0 {
                // Опоздал: этот момент уже проигран/пропущен.
                return;
            }
            if diff > RESYNC_JUMP {
                // Большой скачок (рестарт отправителя?) — ресинк.
                self.reset();
            }
        }
        if self.frames.len() >= JITTER_MAX {
            // Переполнение: выбрасываем самый старый кадр, чтобы не растить
            // задержку; дыра будет закрыта PLC.
            if let Some(&first) = self.frames.keys().next() {
                self.frames.remove(&first);
                self.next_seq = Some(first.wrapping_add(1));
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
        match self.frames.keys().next().copied() {
            Some(seq) => {
                let payload = self.frames.remove(&seq).expect("key exists");
                self.next_seq = Some(seq.wrapping_add(1));
                Pop::Frame(payload)
            }
            None => Pop::Plc,
        }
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

/// Запустить воспроизведение на указанном (или дефолтном) устройстве.
pub fn start(
    host: &cpal::Host,
    device_name: Option<&str>,
    shared: std::sync::Arc<Shared>,
) -> anyhow::Result<cpal::Stream> {
    let device = find_output_device(host, device_name)?;
    let dname = device.name().unwrap_or_else(|_| "<unknown>".into());

    let default_sc = device.default_output_config()?;
    let chosen = choose_supported_config(&device)
        .unwrap_or_else(|| (default_sc.config(), default_sc.sample_format()));

    let mut candidates: Vec<(StreamConfig, SampleFormat)> = Vec::with_capacity(3);
    let mut fixed = chosen.0.clone();
    fixed.buffer_size = BufferSize::Fixed(DESIRED_BUFFER);
    candidates.push((fixed, chosen.1));
    candidates.push(chosen);
    candidates.push((default_sc.config(), default_sc.sample_format()));

    let mut last_err: Option<AudioError> = None;
    let mut built: Option<(cpal::Stream, StreamConfig)> = None;
    for (cfg, fmt) in candidates {
        match build_stream(&device, &cfg, fmt, &shared) {
            Ok(stream) => {
                built = Some((stream, cfg));
                break;
            }
            Err(e) => {
                tracing::warn!(error = %e, buffer = ?cfg.buffer_size, "output stream build failed, retrying");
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

    stream.play()?;
    tracing::info!(
        device = %dname,
        rate = cfg.sample_rate.0,
        channels = cfg.channels,
        buffer = ?cfg.buffer_size,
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

fn choose_supported_config(device: &cpal::Device) -> Option<(StreamConfig, SampleFormat)> {
    let mut ranges: Vec<_> = device.supported_output_configs().ok()?.collect();
    ranges.sort_by_key(|r| (r.channels() != 2, r.channels()));
    ranges
        .iter()
        .find(|r| r.min_sample_rate().0 <= SAMPLE_RATE && SAMPLE_RATE <= r.max_sample_rate().0)
        .map(|r| {
            let sc = r.with_sample_rate(SampleRate(SAMPLE_RATE));
            (sc.config(), sc.sample_format())
        })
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
    device.build_output_stream(
        cfg,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            shared.playback.lock().render(data);
        },
        |e| tracing::error!("playback stream error: {e}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Bytes {
        Bytes::copy_from_slice(s.as_bytes())
    }

    #[test]
    fn jitter_orders_out_of_order() {
        let mut j = JitterBuffer::new();
        j.push(2, b("c"));
        j.push(0, b("a"));
        j.push(1, b("b"));
        // Буфер набран (3 кадра) — пошло воспроизведение по порядку.
        match j.pop() {
            Pop::Frame(p) => assert_eq!(&p[..], b"a"),
            _ => panic!("ожидался кадр"),
        }
        match j.pop() {
            Pop::Frame(p) => assert_eq!(&p[..], b"b"),
            _ => panic!("ожидался кадр"),
        }
    }

    #[test]
    fn jitter_drops_late() {
        let mut j = JitterBuffer::new();
        for s in 0..3 {
            j.push(s, b("x"));
        }
        let _ = j.pop(); // seq 0 -> next_seq = 1
        let _ = j.pop(); // seq 1 -> next_seq = 2
        j.push(0, b("late")); // опоздал — должен быть отброшен
        j.push(2, b("y"));
        match j.pop() {
            Pop::Frame(p) => assert_eq!(&p[..], b"y"),
            _ => panic!("ожидался кадр seq=2"),
        }
        assert!(matches!(j.pop(), Pop::Plc));
    }

    #[test]
    fn jitter_waits_for_target() {
        let mut j = JitterBuffer::new();
        j.push(0, b("a"));
        assert!(matches!(j.pop(), Pop::Wait));
        j.push(1, b("b"));
        j.push(2, b("c"));
        assert!(matches!(j.pop(), Pop::Frame(_)));
    }

    #[test]
    fn jitter_resync_on_jump() {
        let mut j = JitterBuffer::new();
        for s in 0..3 {
            j.push(s, b("x"));
        }
        let _ = j.pop();
        j.push(1000, b("z")); // скачок -> ресинк
        assert!(matches!(j.pop(), Pop::Wait)); // буфер снова набирается
    }
}
