//! Простейший линейный ресемплер (stereo interleaved), без внешних зависимостей.
//!
//! Качество базовое: без антиалиасинг-фильтра. Для репетиций/голоса приемлемо,
//! но это не Hi-Fi. Если устройство работает на 48 кГц — включается fast-path
//! без интерполяции.

/// Потоковый конвертер частоты дискретизации для interleaved stereo f32.
pub struct RateConverter {
    /// in_rate / out_rate — шаг по входному буферу на один выходной кадр.
    step: f64,
    /// Дробная позиция во входном буфере (в кадрах).
    pos: f64,
    /// Входной staging: интерлив стерео при in_rate, с одним «хвостовым» кадром
    /// для непрерывности интерполяции между чанками.
    staging: Vec<f32>,
}

impl RateConverter {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            step: in_rate as f64 / out_rate as f64,
            pos: 0.0,
            staging: Vec::new(),
        }
    }

    /// Добавить входные сэмплы (interleaved stereo при in_rate).
    pub fn push(&mut self, input: &[f32]) {
        self.staging.extend_from_slice(input);
    }

    /// Снять до `output.len()/2` выходных стерео-кадров.
    /// Возвращает число реально записанных кадров.
    pub fn pop_frames(&mut self, output: &mut [f32]) -> usize {
        let in_frames = self.staging.len() / 2;
        let out_frames = output.len() / 2;

        // Fast-path: частоты совпадают — просто копируем.
        if self.step == 1.0 {
            let n = in_frames.min(out_frames);
            output[..n * 2].copy_from_slice(&self.staging[..n * 2]);
            self.staging.drain(..n * 2);
            return n;
        }

        let mut produced = 0;
        // Оставляем минимум один входной кадр «в хвосте» для интерполяции
        // на стыке со следующим чанком.
        while produced < out_frames && self.pos + 1.0 < in_frames as f64 {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            let (l0, r0) = (self.staging[2 * i], self.staging[2 * i + 1]);
            let (l1, r1) = (self.staging[2 * i + 2], self.staging[2 * i + 3]);
            output[2 * produced] = l0 + (l1 - l0) * frac;
            output[2 * produced + 1] = r0 + (r1 - r0) * frac;
            produced += 1;
            self.pos += self.step;
        }

        let consumed = (self.pos as usize).min(in_frames.saturating_sub(1));
        if consumed > 0 {
            self.staging.drain(..consumed * 2);
            self.pos -= consumed as f64;
        }
        produced
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_passthrough() {
        let mut c = RateConverter::new(48_000, 48_000);
        let input: Vec<f32> = (0..960).map(|i| i as f32).collect();
        c.push(&input);
        let mut out = vec![0.0f32; 960];
        assert_eq!(c.pop_frames(&mut out), 480);
        assert_eq!(out, input);
    }

    #[test]
    fn downsample_ratio() {
        // 48k -> 24k: из 480 входных кадров должно выйти ~240.
        let mut c = RateConverter::new(48_000, 24_000);
        let input: Vec<f32> = (0..960).map(|i| (i as f32 * 0.001).sin()).collect();
        c.push(&input);
        let mut out = vec![0.0f32; 960];
        let n = c.pop_frames(&mut out);
        assert!((235..=241).contains(&n), "получено {n} кадров");
    }
}
