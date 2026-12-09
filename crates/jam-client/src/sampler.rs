//! Семплер: 8 пэдов, загрузка WAV (hound) и MP3 (symphonia, feature `mp3`),
//! ресемплинг в 48 кГц при загрузке, микширование в шину push_local_pcm.
//!
//! Здесь же — `Bus`: объединяет семплер и лупер, выдаёт блоки
//! f32 interleaved stereo 48k для jam_audio::AudioEngine::push_local_pcm.

use std::path::Path;

use anyhow::{anyhow, bail, Context};
use jam_core::SAMPLE_RATE;

use crate::looper::Looper;

pub const PAD_COUNT: usize = 8;

pub struct Pad {
    pub label: String,
    /// Сэмпл: f32 interleaved stereo, 48 кГц.
    pub pcm: Vec<f32>,
    pub volume: f32,
    /// Текущая позиция воспроизведения (None = не играет).
    pos: Option<usize>,
}

impl Pad {
    fn new(n: usize) -> Self {
        Self {
            label: format!("Пэд {n}"),
            pcm: Vec::new(),
            volume: 0.8,
            pos: None,
        }
    }

    pub fn is_loaded(&self) -> bool {
        !self.pcm.is_empty()
    }
}

pub struct Sampler {
    pub pads: Vec<Pad>,
}

impl Sampler {
    pub fn new() -> Self {
        Self {
            pads: (1..=PAD_COUNT).map(Pad::new).collect(),
        }
    }

    pub fn trigger(&mut self, i: usize) {
        if let Some(p) = self.pads.get_mut(i) {
            if p.is_loaded() {
                p.pos = Some(0);
            }
        }
    }

    #[allow(dead_code)] // API на будущее (кнопка «стоп» у пэда)
    pub fn stop(&mut self, i: usize) {
        if let Some(p) = self.pads.get_mut(i) {
            p.pos = None;
        }
    }

    /// Загрузить файл в пэд. Возвращает подпись для пэда.
    pub fn load(&mut self, i: usize, path: &Path) -> anyhow::Result<String> {
        let stereo = load_audio_file(path)?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("сэмпл")
            .to_string();
        let pad = self
            .pads
            .get_mut(i)
            .ok_or_else(|| anyhow!("нет такого пэда"))?;
        pad.pcm = stereo;
        pad.label = name.clone();
        pad.pos = None;
        Ok(name)
    }

    /// Домикшировать играющие пэды в выходной блок (interleaved stereo).
    pub fn render_into(&mut self, out: &mut [f32]) {
        for pad in &mut self.pads {
            let Some(mut pos) = pad.pos else { continue };
            let vol = pad.volume;
            for s in out.iter_mut() {
                if pos >= pad.pcm.len() {
                    break;
                }
                *s += pad.pcm[pos] * vol;
                pos += 1;
            }
            pad.pos = if pos >= pad.pcm.len() {
                None
            } else {
                Some(pos)
            };
        }
    }
}

/// Шина локального звука: семплер + лупер → push_local_pcm.
pub struct Bus {
    pub sampler: Sampler,
    pub looper: Looper,
}

impl Bus {
    pub fn new() -> Self {
        Self {
            sampler: Sampler::new(),
            looper: Looper::new(),
        }
    }

    /// Отрендерить блок из `frames` кадров (frames*2 сэмплов f32 stereo).
    pub fn render_block(&mut self, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; frames * 2];
        self.sampler.render_into(&mut out);
        self.looper.render_into(&mut out);
        // В режиме «С шины» лупер записывает семплер + играющий луп
        // («овердуб»). В режиме «С входа» этот вызов ничего не пишет:
        // входной PCM поступает отдельно через tap jam-audio до подмеса шины.
        self.looper.capture(&out);
        for s in &mut out {
            *s = s.clamp(-1.0, 1.0);
        }
        out
    }
}

/// Загрузить аудиофайл и привести к f32 stereo interleaved 48 кГц.
pub fn load_audio_file(path: &Path) -> anyhow::Result<Vec<f32>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    let (mono, src_rate) = match ext.as_str() {
        "wav" | "wave" => decode_wav(path)?,
        _ => decode_compressed(path)?,
    };
    if mono.is_empty() {
        bail!("файл не содержит звука");
    }
    let resampled = resample_linear(&mono, src_rate, SAMPLE_RATE);
    Ok(mono_to_stereo(&resampled))
}

fn to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks(channels)
        .map(|f| f.iter().sum::<f32>() / channels as f32)
        .collect()
}

fn mono_to_stereo(mono: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(mono.len() * 2);
    for &s in mono {
        out.push(s);
        out.push(s);
    }
    out
}

/// Простой линейный ресемплинг моно-сигнала.
pub fn resample_linear(mono: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate || mono.is_empty() || src_rate == 0 {
        return mono.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = (mono.len() as f64 / ratio) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let i0 = pos.floor() as usize;
        let frac = (pos - i0 as f64) as f32;
        let a = mono[i0];
        let b = mono.get(i0 + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

/// WAV через hound (PCM int/float, любое число каналов).
fn decode_wav(path: &Path) -> anyhow::Result<(Vec<f32>, u32)> {
    let mut reader = hound::WavReader::open(path)
        .with_context(|| format!("не открыть WAV {}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1) as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().map_while(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let shift = spec.bits_per_sample.saturating_sub(1).min(31);
            let scale = (1i64 << shift) as f32;
            reader
                .samples::<i32>()
                .map_while(Result::ok)
                .map(|s| (s as f32 / scale).clamp(-1.0, 1.0))
                .collect()
        }
    };
    Ok((to_mono(&samples, channels), spec.sample_rate))
}

/// Сжатые форматы (MP3 и др.) через symphonia 0.6.
#[cfg(feature = "mp3")]
fn decode_compressed(path: &Path) -> anyhow::Result<(Vec<f32>, u32)> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let file =
        std::fs::File::open(path).with_context(|| format!("не открыть {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("в файле нет аудиодорожки"))?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| anyhow!("не удалось определить параметры аудиокодека"))?;
    let src_rate = params.sample_rate.unwrap_or(44_100);
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())?;

    let mut mono: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            _ => break,
        };
        if packet.track_id != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(_) => continue, // битый пакет — пропускаем
        };
        let channels = decoded.spec().channels().count().max(1);
        let mut interleaved: Vec<f32> = Vec::new();
        decoded.copy_to_vec_interleaved(&mut interleaved);
        for frame in interleaved.chunks(channels) {
            mono.push(frame.iter().sum::<f32>() / channels as f32);
        }
    }
    Ok((mono, src_rate))
}

#[cfg(not(feature = "mp3"))]
fn decode_compressed(path: &Path) -> anyhow::Result<(Vec<f32>, u32)> {
    bail!(
        "формат {} не поддерживается (собрано без feature `mp3`; поддерживается WAV)",
        path.display()
    )
}
