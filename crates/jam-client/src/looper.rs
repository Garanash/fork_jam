//! Лупер: запись (с входа микрофона через tap jam-audio ИЛИ с локальной шины
//! семплер+лупер), зацикленное воспроизведение, хранение в памяти
//! (Vec<f32> stereo 48k).

use jam_core::SAMPLE_RATE;

/// Максимальная длина лупа, секунд.
pub const MAX_LOOP_SECONDS: f32 = 120.0;

/// Источник записи лупа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordSource {
    /// Вход микрофона/линейного входа (tap из jam-audio, до подмеса шины).
    Input,
    /// Локальная шина (семплер + играющий луп — «овердуб»).
    Bus,
}

pub struct Looper {
    /// Записанный луп: f32 interleaved stereo 48k.
    pub buffer: Vec<f32>,
    pub recording: bool,
    pub playing: bool,
    /// Источник записи (по умолчанию — вход: так ждёт музыкант).
    pub source: RecordSource,
    pos: usize,
    max_len: usize,
}

impl Looper {
    pub fn new() -> Self {
        Self {
            buffer: Vec::new(),
            recording: false,
            playing: false,
            source: RecordSource::Input,
            pos: 0,
            max_len: (SAMPLE_RATE as usize) * 2 * MAX_LOOP_SECONDS as usize,
        }
    }

    pub fn has_loop(&self) -> bool {
        !self.buffer.is_empty()
    }

    pub fn len_seconds(&self) -> f32 {
        self.buffer.len() as f32 / (SAMPLE_RATE as f32 * 2.0)
    }

    /// Кнопка Record: начать запись (буфер очищается).
    pub fn start_record(&mut self) {
        self.buffer.clear();
        self.pos = 0;
        self.recording = true;
        self.playing = false;
    }

    /// Кнопка Stop: остановить запись; если что-то записалось — сразу играть.
    pub fn stop_record(&mut self) {
        self.recording = false;
        if self.has_loop() {
            self.playing = true;
            self.pos = 0;
        }
    }

    /// Кнопка Play/Pause.
    pub fn toggle_play(&mut self) {
        if self.has_loop() {
            self.playing = !self.playing;
        }
    }

    /// Кнопка Clear.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.recording = false;
        self.playing = false;
        self.pos = 0;
    }

    /// Дописать блок шины в буфер (вызывается из Bus::render_block),
    /// только если источник записи — шина.
    pub fn capture(&mut self, block: &[f32]) {
        if self.source == RecordSource::Bus {
            self.append(block);
        }
    }

    /// Дописать блок входного PCM (tap jam-audio), только если источник — вход.
    pub fn capture_input(&mut self, block: &[f32]) {
        if self.source == RecordSource::Input {
            self.append(block);
        }
    }

    fn append(&mut self, block: &[f32]) {
        if !self.recording {
            return;
        }
        let room = self.max_len.saturating_sub(self.buffer.len());
        let n = block.len().min(room);
        self.buffer.extend_from_slice(&block[..n]);
        if self.buffer.len() >= self.max_len {
            self.stop_record();
        }
    }

    /// Домикшировать играющий луп (зациклено) в выходной блок.
    pub fn render_into(&mut self, out: &mut [f32]) {
        if !self.playing || self.buffer.is_empty() {
            return;
        }
        let len = self.buffer.len();
        for s in out.iter_mut() {
            *s += self.buffer[self.pos];
            self.pos += 1;
            if self.pos >= len {
                self.pos = 0;
            }
        }
    }

    /// Текстовый статус для UI.
    pub fn status(&self) -> String {
        if self.recording {
            format!("Запись… {:.1} с", self.len_seconds())
        } else if self.has_loop() {
            let state = if self.playing {
                "играет"
            } else {
                "пауза"
            };
            format!("Луп {:.1} с — {state}", self.len_seconds())
        } else {
            "Луп пуст".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_recording_does_not_duplicate_local_bus() {
        let mut looper = Looper::new();
        looper.source = RecordSource::Input;
        looper.start_record();
        looper.capture_input(&[0.1, -0.1]);
        looper.capture(&[0.8, 0.8]);
        assert_eq!(looper.buffer, vec![0.1, -0.1]);
    }

    #[test]
    fn bus_recording_does_not_include_input_tap() {
        let mut looper = Looper::new();
        looper.source = RecordSource::Bus;
        looper.start_record();
        looper.capture_input(&[0.1, -0.1]);
        looper.capture(&[0.8, 0.8]);
        assert_eq!(looper.buffer, vec![0.8, 0.8]);
    }
}
