//! Проверка реального аудиотракта на звуковой карте:
//! захват с дефолтного входа → подмес тестового синуса → Opus → декодирование
//! → измерение RMS. Никакого звука в колонки — только измерения.
//!
//! Запуск: cargo run --release -p jam-audio --example audio_hw_check

use std::time::{Duration, Instant};

use jam_audio::{AudioEngine, LatencyProfile};
use jam_core::{FRAME_SIZE, SAMPLE_RATE};

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let engine = AudioEngine::new()?;

    let inputs = engine.input_devices();
    println!("Входные устройства:");
    for d in &inputs {
        println!(
            "  - {}{}",
            d.name,
            if d.is_default {
                " (по умолчанию)"
            } else {
                ""
            }
        );
    }
    if inputs.is_empty() {
        anyhow::bail!("на машине нет входных аудиоустройств");
    }
    let outputs = engine.output_devices();
    println!("Выходные устройства: {} шт.", outputs.len());

    // Захват с устройства по умолчанию; Opus-кадры приходят в канал.
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    engine.start_capture(None, tx, LatencyProfile::Auto)?;
    println!("Захват запущен. Подмешиваю синус 440 Гц в отправляемый поток…");

    // Поток, который 3 секунды подмешивает синус 440 Гц через push_local_pcm
    // (тот же путь, что используют семплер и лупер).
    let eng2 = std::sync::Arc::new(engine);
    let eng3 = eng2.clone();
    let feeder = std::thread::spawn(move || {
        let mut phase = 0f32;
        let step = 2.0 * std::f32::consts::PI * 440.0 / SAMPLE_RATE as f32;
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            let mut block = [0f32; FRAME_SIZE * 2];
            for i in 0..FRAME_SIZE {
                phase += step;
                if phase > 2.0 * std::f32::consts::PI {
                    phase -= 2.0 * std::f32::consts::PI;
                }
                let s = phase.sin() * 0.3;
                block[2 * i] = s;
                block[2 * i + 1] = s;
            }
            eng3.push_local_pcm(&block);
            std::thread::sleep(Duration::from_millis(5));
        }
    });

    // Принимаем Opus-кадры 5 секунд, декодируем, меряем RMS.
    let mut dec = opus::Decoder::new(SAMPLE_RATE, opus::Channels::Stereo)?;
    let mut pcm = vec![0f32; FRAME_SIZE * 2];
    let mut frames = 0u32;
    let mut sum_sq = 0f64;
    let mut samples = 0u64;
    let mut sizes = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(frame) => {
                sizes.push(frame.len());
                let n = dec.decode_float(&frame, &mut pcm, false)?;
                sum_sq += pcm[..n * 2]
                    .iter()
                    .map(|s| (*s as f64) * (*s as f64))
                    .sum::<f64>();
                samples += (n * 2) as u64;
                frames += 1;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    feeder.join().ok();

    let rms = if samples > 0 {
        (sum_sq / samples as f64).sqrt()
    } else {
        0.0
    };
    let avg_size = if !sizes.is_empty() {
        sizes.iter().sum::<usize>() / sizes.len()
    } else {
        0
    };
    println!("---");
    println!("Декодировано кадров: {frames} (ожидалось ~1000 за 5 с)");
    println!("Средний размер Opus-кадра: {avg_size} байт");
    println!("RMS декодированного сигнала: {rms:.4}");
    println!("Уровень входа (микрофон/лайн): {:.4}", eng2.input_level());
    if let Some(t) = eng2.capture_telemetry() {
        println!(
            "Callback: {:?} кадров / {:?} мс; запрошено: {:?}; overflows: {}; outgoing drops: {}",
            t.last_callback_frames,
            t.last_callback_ms,
            t.requested_frames,
            t.ring_overflows,
            t.outgoing_drops
        );
    }

    if frames < 900 {
        anyhow::bail!("кадров слишком мало — тракт захвата работает нестабильно");
    }
    if rms < 0.05 {
        anyhow::bail!("синус не дошёл через тракт (RMS слишком низкий)");
    }
    println!("OK: аудиотракт захват→Opus→декодирование работает на реальной звуковой карте.");
    Ok(())
}
