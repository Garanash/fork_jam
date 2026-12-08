//! Видео: захват камеры (nokhwa, MSMF на Windows) в отдельном потоке,
//! даунскейл до 320x240, JPEG ~60 качества, строго <= ~1300 байт на кадр
//! (UDP-фрагментация недопустима — большой пакет потеряется целиком).
//!
//! Собирается за feature `video`; без неё — заглушка (камера недоступна).

use std::sync::{Arc, Mutex};

/// Превью-кадр камеры для отрисовки в egui.
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

pub struct CameraSystem {
    /// Последний кадр для локального превью.
    pub preview: Arc<Mutex<Option<PreviewFrame>>>,
    /// JPEG-кадры для отправки (забирается UI и уходит в NetCmd::SendVideo).
    pub jpeg_rx: std::sync::mpsc::Receiver<bytes::Bytes>,
}

/// Максимальный размер JPEG-кадра: полезная нагрузка UDP без фрагментации.
const MAX_JPEG: usize = 1300;
const PREVIEW_W: u32 = 320;
const PREVIEW_H: u32 = 240;
const SMALL_W: u32 = 160;
const SMALL_H: u32 = 120;

/// Запустить захват камеры. None — камера недоступна или собрано без видео.
pub fn start_camera() -> Option<CameraSystem> {
    start_camera_impl()
}

#[cfg(feature = "video")]
fn start_camera_impl() -> Option<CameraSystem> {
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{CameraIndex, RequestedFormat, RequestedFormatType};

    let preview: Arc<Mutex<Option<PreviewFrame>>> = Arc::new(Mutex::new(None));
    let (jpeg_tx, jpeg_rx) = std::sync::mpsc::channel::<bytes::Bytes>();
    let (init_tx, init_rx) = std::sync::mpsc::channel::<bool>();

    {
        let preview = preview.clone();
        std::thread::spawn(move || {
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || -> anyhow::Result<nokhwa::Camera> {
                    let requested = RequestedFormat::new::<RgbFormat>(
                        RequestedFormatType::AbsoluteHighestFrameRate,
                    );
                    let mut cam = nokhwa::Camera::new(CameraIndex::Index(0), requested)?;
                    cam.open_stream()?;
                    Ok(cam)
                },
            ));
            let mut cam = match run {
                Ok(Ok(cam)) => {
                    let _ = init_tx.send(true);
                    cam
                }
                Ok(Err(e)) => {
                    tracing::warn!("камера недоступна: {e}");
                    let _ = init_tx.send(false);
                    return;
                }
                Err(_) => {
                    tracing::warn!("паника при открытии камеры");
                    let _ = init_tx.send(false);
                    return;
                }
            };

            loop {
                let frame = match cam.frame() {
                    Ok(f) => f,
                    Err(e) => {
                        tracing::warn!("кадр камеры: {e}");
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        continue;
                    }
                };
                let img = match frame.decode_image::<RgbFormat>() {
                    Ok(i) => i,
                    Err(_) => continue,
                };
                let (w, h) = (img.width(), img.height());
                let raw = img.into_raw();
                let Some(src) = image::RgbImage::from_raw(w, h, raw) else {
                    continue;
                };
                let scaled = image::imageops::resize(
                    &src,
                    PREVIEW_W,
                    PREVIEW_H,
                    image::imageops::FilterType::Triangle,
                );
                let scaled_raw = scaled.into_raw();

                if let Ok(mut p) = preview.lock() {
                    *p = Some(PreviewFrame {
                        width: PREVIEW_W,
                        height: PREVIEW_H,
                        rgb: scaled_raw.clone(),
                    });
                }

                if let Some(jpeg) = encode_jpeg_fit(&scaled_raw, PREVIEW_W, PREVIEW_H) {
                    let _ = jpeg_tx.send(bytes::Bytes::from(jpeg));
                }

                // ~10 fps
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
    }

    match init_rx.recv_timeout(std::time::Duration::from_secs(8)) {
        Ok(true) => Some(CameraSystem { preview, jpeg_rx }),
        _ => None,
    }
}

#[cfg(not(feature = "video"))]
fn start_camera_impl() -> Option<CameraSystem> {
    tracing::info!("собрано без feature `video`: камера недоступна");
    None
}

/// JPEG, гарантированно влезающий в MAX_JPEG: снижаем качество,
/// при необходимости — разрешение до 160x120.
#[cfg(feature = "video")]
fn encode_jpeg_fit(rgb: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    for quality in [60u8, 45, 30] {
        if let Some(j) = encode_jpeg(rgb, w, h, quality) {
            if j.len() <= MAX_JPEG {
                return Some(j);
            }
        }
    }
    // Последняя мера — уменьшить кадр.
    let img = image::RgbImage::from_raw(w, h, rgb.to_vec())?;
    let small = image::imageops::resize(
        &img,
        SMALL_W,
        SMALL_H,
        image::imageops::FilterType::Triangle,
    );
    let raw = small.into_raw();
    for quality in [40u8, 25, 15] {
        if let Some(j) = encode_jpeg(&raw, SMALL_W, SMALL_H, quality) {
            if j.len() <= MAX_JPEG {
                return Some(j);
            }
        }
    }
    None
}

#[cfg(feature = "video")]
fn encode_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8).ok()?;
    Some(out)
}

/// Распаковать входящий JPEG в egui::ColorImage (вызывается из UI).
pub fn decode_jpeg(jpeg: &[u8]) -> Option<eframe::egui::ColorImage> {
    let img = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?;
    let rgb = img.to_rgb8();
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    Some(eframe::egui::ColorImage::from_rgb([w, h], rgb.as_raw()))
}
