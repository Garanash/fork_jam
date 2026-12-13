//! Захват камеры (nokhwa, MSMF на Windows) в потоке `jam-camera`, вне UI.
//! Максимальный FPS у камеры не запрашивается: из реально перечисленных
//! режимов выбирается MJPEG около 640×480 при 15 fps. Превью 320×240
//! (фильтр Nearest), в сеть уходит один JPEG ≤1300 байт, около 10 кадров/с.
//! Устройство отпускается, когда окно комнаты закрыто или камера выключена.
//!
//! Собирается за feature `video`; без неё фаза сразу Failed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Превью-кадр камеры для отрисовки в egui.
pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Состояние захвата. UI читает его каждый кадр и не ждёт устройство.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraPhase {
    Starting,
    Live { summary: String },
    Failed(String),
}

pub struct CameraSystem {
    phase: Arc<Mutex<CameraPhase>>,
    /// Поднимается в Drop: поток захвата отпускает USB и выходит.
    stop: Arc<AtomicBool>,
    /// Последний кадр для локального превью. UI берёт его через try_lock.
    pub preview: Arc<Mutex<Option<PreviewFrame>>>,
    /// Один последний JPEG (ёмкость 1). Старый кадр вытесняется, пачки нет.
    pub jpeg_rx: std::sync::mpsc::Receiver<bytes::Bytes>,
}

impl CameraSystem {
    pub fn phase(&self) -> CameraPhase {
        self.phase.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for CameraSystem {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Максимальный размер JPEG-кадра: полезная нагрузка UDP без фрагментации.
const MAX_JPEG: usize = 1300;
const PREVIEW_W: u32 = 320;
const PREVIEW_H: u32 = 240;
/// Около 10 кадров/с, без гонки с аудио.
const FRAME_INTERVAL: Duration = Duration::from_millis(100);
const ERROR_BACKOFF: Duration = Duration::from_millis(200);
const FAILURES_BEFORE_SWITCH: u32 = 8;

/// Сетевые профили: начинаем с маленького 160×120 и только шагаем вниз.
/// На кадр не больше двух кодирований, затем остаёмся на том, что влезло.
const NET_PROFILES: &[(u32, u32, u8)] = &[
    (160, 120, 40),
    (160, 120, 22),
    (96, 72, 28),
    (80, 60, 18),
    (48, 36, 14),
];

/// Запустить захват. Возвращает управление сразу: устройство открывается
/// в фоне, UI-поток не делает recv и не ждёт join.
pub fn start_camera() -> CameraSystem {
    let phase = Arc::new(Mutex::new(CameraPhase::Starting));
    let stop = Arc::new(AtomicBool::new(false));
    let preview = Arc::new(Mutex::new(None));
    let (jpeg_tx, jpeg_rx) = std::sync::mpsc::sync_channel(1);

    #[cfg(feature = "video")]
    {
        let shared = Shared {
            stop: stop.clone(),
            phase: phase.clone(),
            preview: preview.clone(),
            jpeg_tx,
        };
        if let Err(e) = std::thread::Builder::new()
            .name("jam-camera".to_string())
            .spawn(move || camera_thread(shared))
        {
            set_phase(
                &phase,
                CameraPhase::Failed(format!("Не удалось запустить поток камеры: {e}")),
            );
        }
    }
    #[cfg(not(feature = "video"))]
    {
        let _ = jpeg_tx;
        tracing::info!("собрано без feature `video`: камера недоступна");
        set_phase(
            &phase,
            CameraPhase::Failed("Сборка без поддержки камеры".to_string()),
        );
    }

    CameraSystem {
        phase,
        stop,
        preview,
        jpeg_rx,
    }
}

fn set_phase(phase: &Mutex<CameraPhase>, next: CameraPhase) {
    *phase.lock().unwrap_or_else(|e| e.into_inner()) = next;
}

/// Распаковать входящий JPEG в egui::ColorImage (вызывается из UI).
pub fn decode_jpeg(jpeg: &[u8]) -> Option<eframe::egui::ColorImage> {
    let img = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?;
    let rgb = img.to_rgb8();
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    Some(eframe::egui::ColorImage::from_rgb([w, h], rgb.as_raw()))
}

/// Пиксельный формат, который камера реально объявила.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelKind {
    Mjpeg,
    Yuyv,
    Nv12,
    Rgb,
    Gray,
}

impl PixelKind {
    fn label(self) -> &'static str {
        match self {
            Self::Mjpeg => "MJPEG",
            Self::Yuyv => "YUYV",
            Self::Nv12 => "NV12",
            Self::Rgb => "RGB",
            Self::Gray => "GRAY",
        }
    }
}

/// Режим, взятый из списка камеры. Сами режимы не выдумываем.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CaptureMode {
    width: u32,
    height: u32,
    kind: PixelKind,
    fps: u32,
}

/// Меньше — лучше. None — режим пропускаем (нулевой размер или GRAY).
fn mode_cost(mode: &CaptureMode) -> Option<u64> {
    if mode.width == 0 || mode.height == 0 || mode.kind == PixelKind::Gray {
        return None;
    }
    let mut cost = 0u64;
    if mode.kind != PixelKind::Mjpeg {
        // Несжатый кадр на USB легко забивает шину и процессор.
        cost += 80_000;
    }
    let pixels = u64::from(mode.width) * u64::from(mode.height);
    let target = 640u64 * 480;
    cost += pixels.abs_diff(target) / 64;
    // Выше 720p (1080p/4K) штраф большой: даже MJPEG там тяжёлый для USB.
    if mode.width > 1280 || mode.height > 720 {
        cost += 200_000;
    }
    cost += u64::from(mode.fps.abs_diff(15)) * 20;
    if mode.fps > 30 {
        cost += 150_000;
    }
    Some(cost)
}

fn is_heavy(mode: &CaptureMode) -> bool {
    mode.kind != PixelKind::Mjpeg || mode.width > 1280 || mode.height > 720 || mode.fps > 30
}

/// Лучший из объявленных режимов. Пустой список и одни серые/пустые — None.
fn choose_mode(modes: &[CaptureMode]) -> Option<CaptureMode> {
    modes
        .iter()
        .enumerate()
        .filter_map(|(i, mode)| mode_cost(mode).map(|cost| (cost, i, *mode)))
        .min_by_key(|(cost, i, _)| (*cost, *i))
        .map(|(_, _, mode)| mode)
}

fn format_summary(device: &str, mode: &CaptureMode) -> String {
    let line = format!(
        "{device} · {} {}×{} @ {} fps",
        mode.kind.label(),
        mode.width,
        mode.height,
        mode.fps
    );
    if is_heavy(mode) {
        format!("{line} — тяжёлый режим, камера не предложила легче")
    } else {
        line
    }
}

/// Меньше — лучше. Внешняя USB-камера выше встроенной, виртуальная — в конце.
fn device_score(name: &str) -> i32 {
    let n = name.to_lowercase();
    let mut score = 0i32;
    if n.contains("virtual") || name_tokens(&n).any(|t| t == "obs") {
        score += 10_000;
    }
    if n.contains("integrated")
        || n.contains("built-in")
        || n.contains("built in")
        || n.contains("builtin")
        || n.contains("facetime")
        || n.contains("face time")
        || n.contains("depth")
        || n.contains("infrared")
        || name_tokens(&n).any(|t| t == "ir")
    {
        score += 1_000;
    }
    if !n.contains("usb") {
        score += 5;
    }
    score
}

fn name_tokens(name: &str) -> impl Iterator<Item = &str> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
}

fn choose_device_name<'a>(names: &[&'a str]) -> Option<&'a str> {
    names
        .iter()
        .enumerate()
        .min_by_key(|(i, name)| (device_score(name), *i))
        .map(|(_, name)| *name)
}

struct NetCursor {
    index: usize,
    locked: bool,
}

impl Default for NetCursor {
    fn default() -> Self {
        Self {
            index: 0,
            locked: false,
        }
    }
}

#[cfg(test)]
thread_local! {
    static JPEG_ENCODES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Не больше двух JPEG на кадр. Как только профиль влезает в MAX_JPEG — остаёмся на нём.
fn encode_network_frame(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    cursor: &mut NetCursor,
) -> Option<Vec<u8>> {
    encode_with_profiles(rgb, src_w, src_h, NET_PROFILES, cursor)
}

fn encode_with_profiles(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    profiles: &[(u32, u32, u8)],
    cursor: &mut NetCursor,
) -> Option<Vec<u8>> {
    if profiles.is_empty() {
        return None;
    }
    if cursor.index >= profiles.len() {
        cursor.index = profiles.len() - 1;
    }
    if cursor.locked {
        let jpeg = encode_profile(rgb, src_w, src_h, profiles, cursor.index)?;
        if jpeg.len() <= MAX_JPEG {
            return Some(jpeg);
        }
        if cursor.index + 1 >= profiles.len() {
            return None;
        }
        cursor.index += 1;
        let jpeg = encode_profile(rgb, src_w, src_h, profiles, cursor.index)?;
        if jpeg.len() <= MAX_JPEG {
            return Some(jpeg);
        }
        cursor.locked = false;
        return None;
    }

    let mut attempts = 0;
    while cursor.index < profiles.len() && attempts < 2 {
        let idx = cursor.index;
        attempts += 1;
        if let Some(jpeg) = encode_profile(rgb, src_w, src_h, profiles, idx) {
            if jpeg.len() <= MAX_JPEG {
                cursor.locked = true;
                return Some(jpeg);
            }
        }
        cursor.index += 1;
    }
    None
}

fn encode_profile(
    rgb: &[u8],
    src_w: u32,
    src_h: u32,
    profiles: &[(u32, u32, u8)],
    index: usize,
) -> Option<Vec<u8>> {
    let (w, h, quality) = profiles.get(index).copied()?;
    let src = image::RgbImage::from_raw(src_w, src_h, rgb.to_vec())?;
    let scaled = if src_w == w && src_h == h {
        src
    } else {
        image::imageops::resize(&src, w, h, image::imageops::FilterType::Nearest)
    };
    encode_jpeg(scaled.as_raw(), w, h, quality)
}

fn encode_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Option<Vec<u8>> {
    #[cfg(test)]
    JPEG_ENCODES.with(|c| c.set(c.get() + 1));
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8).ok()?;
    Some(out)
}

#[cfg(feature = "video")]
struct Shared {
    stop: Arc<AtomicBool>,
    phase: Arc<Mutex<CameraPhase>>,
    preview: Arc<Mutex<Option<PreviewFrame>>>,
    jpeg_tx: std::sync::mpsc::SyncSender<bytes::Bytes>,
}

#[cfg(feature = "video")]
impl Shared {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn set_phase(&self, next: CameraPhase) {
        set_phase(&self.phase, next);
    }
}

#[cfg(feature = "video")]
enum SessionError {
    Cancelled,
    Failed(String),
}

/// Одна сессия захвата на процесс: второй поток ждёт, пока первый отпустит USB.
#[cfg(feature = "video")]
static CAPTURE_SESSION: Mutex<()> = Mutex::new(());

#[cfg(feature = "video")]
fn camera_thread(shared: Shared) {
    let _session = CAPTURE_SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if shared.stopped() {
        return;
    }
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match run_session(&shared) {
            Ok(()) | Err(SessionError::Cancelled) => {}
            Err(SessionError::Failed(msg)) => shared.set_phase(CameraPhase::Failed(msg)),
        }
    }));
    if run.is_err() {
        tracing::warn!("паника в потоке камеры");
        shared.set_phase(CameraPhase::Failed(
            "Камера завершилась аварийно".to_string(),
        ));
    }
}

#[cfg(feature = "video")]
fn run_session(shared: &Shared) -> Result<(), SessionError> {
    use nokhwa::utils::ApiBackend;

    if shared.stopped() {
        return Err(SessionError::Cancelled);
    }
    let infos = nokhwa::query(ApiBackend::Auto)
        .map_err(|e| SessionError::Failed(format!("Не удалось получить список камер: {e}")))?;
    if infos.is_empty() {
        return Err(SessionError::Failed("Камеры не найдены".to_string()));
    }

    let mut order: Vec<usize> = (0..infos.len()).collect();
    order.sort_by_key(|&i| (device_score(&infos[i].human_name()), i));

    let mut last_err = "Камеры не найдены".to_string();
    for (attempt, idx) in order.into_iter().enumerate() {
        if shared.stopped() {
            return Err(SessionError::Cancelled);
        }
        if attempt > 0 {
            sleep_until_stop(&shared.stop, ERROR_BACKOFF);
            if shared.stopped() {
                return Err(SessionError::Cancelled);
            }
        }
        let name = infos[idx].human_name();
        let index = infos[idx].index().clone();
        match open_device(&name, index, shared) {
            Ok(()) => return Ok(()),
            Err(SessionError::Cancelled) => return Err(SessionError::Cancelled),
            Err(SessionError::Failed(msg)) => {
                tracing::warn!("{msg}");
                last_err = msg;
            }
        }
    }
    Err(SessionError::Failed(last_err))
}

#[cfg(feature = "video")]
fn open_device(
    name: &str,
    index: nokhwa::utils::CameraIndex,
    shared: &Shared,
) -> Result<(), SessionError> {
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{RequestedFormat, RequestedFormatType};

    if shared.stopped() {
        return Err(SessionError::Cancelled);
    }
    // None — только чтобы перечислить режимы. Поток не открываем, пока не выбран свой.
    let requested = RequestedFormat::new::<RgbFormat>(RequestedFormatType::None);
    let mut cam = nokhwa::Camera::new(index, requested)
        .map_err(|e| SessionError::Failed(format!("Не удалось открыть камеру «{name}»: {e}")))?;
    if shared.stopped() {
        return Err(SessionError::Cancelled);
    }

    let advertised = cam
        .compatible_camera_formats()
        .map_err(|e| SessionError::Failed(format!("Камера «{name}» не сообщила режимы: {e}")))?;
    let ranked = rank_formats(&advertised);
    if ranked.is_empty() {
        return Err(SessionError::Failed(format!(
            "Камера «{name}» не предложила подходящий режим"
        )));
    }

    let mut mode_idx = 0;
    let mut opened = false;
    let mut last_err = String::new();
    for (i, (_, fmt)) in ranked.iter().enumerate() {
        if shared.stopped() {
            return Err(SessionError::Cancelled);
        }
        if i > 0 {
            sleep_until_stop(&shared.stop, ERROR_BACKOFF);
            if shared.stopped() {
                return Err(SessionError::Cancelled);
            }
        }
        if let Err(e) = apply_format(&mut cam, fmt) {
            last_err = e;
            continue;
        }
        if shared.stopped() {
            return Err(SessionError::Cancelled);
        }
        match cam.open_stream() {
            Ok(()) => {
                mode_idx = i;
                opened = true;
                break;
            }
            Err(e) => {
                last_err = e.to_string();
                if cam.is_stream_open() {
                    let _ = cam.stop_stream();
                }
            }
        }
    }
    if !opened {
        return Err(SessionError::Failed(format!(
            "Не удалось запустить камеру «{name}»: {last_err}"
        )));
    }

    let summary = format_summary(name, &ranked[mode_idx].0);
    tracing::info!("камера: {summary}");
    shared.set_phase(CameraPhase::Live { summary });
    capture_loop(&mut cam, &ranked, mode_idx, name, shared)
}

#[cfg(feature = "video")]
fn rank_formats(
    formats: &[nokhwa::utils::CameraFormat],
) -> Vec<(CaptureMode, nokhwa::utils::CameraFormat)> {
    let mut ranked: Vec<(u64, usize, CaptureMode, nokhwa::utils::CameraFormat)> = formats
        .iter()
        .enumerate()
        .filter_map(|(i, fmt)| {
            let mode = capture_mode_from_format(fmt);
            mode_cost(&mode).map(|cost| (cost, i, mode, fmt.clone()))
        })
        .collect();
    ranked.sort_by_key(|(cost, i, _, _)| (*cost, *i));
    ranked
        .into_iter()
        .map(|(_, _, mode, fmt)| (mode, fmt))
        .collect()
}

#[cfg(feature = "video")]
fn capture_mode_from_format(fmt: &nokhwa::utils::CameraFormat) -> CaptureMode {
    use nokhwa::utils::FrameFormat;
    let kind = match fmt.format() {
        FrameFormat::MJPEG => PixelKind::Mjpeg,
        FrameFormat::YUYV => PixelKind::Yuyv,
        FrameFormat::NV12 => PixelKind::Nv12,
        FrameFormat::GRAY => PixelKind::Gray,
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => PixelKind::Rgb,
    };
    CaptureMode {
        width: fmt.width(),
        height: fmt.height(),
        kind,
        fps: fmt.frame_rate(),
    }
}

#[cfg(feature = "video")]
fn apply_format(cam: &mut nokhwa::Camera, fmt: &nokhwa::utils::CameraFormat) -> Result<(), String> {
    if cam.is_stream_open() {
        let _ = cam.stop_stream();
    }
    #[allow(deprecated)]
    cam.set_camera_format(fmt.clone())
        .map_err(|e| e.to_string())
}

#[cfg(feature = "video")]
fn capture_loop(
    cam: &mut nokhwa::Camera,
    ranked: &[(CaptureMode, nokhwa::utils::CameraFormat)],
    mut mode_idx: usize,
    name: &str,
    shared: &Shared,
) -> Result<(), SessionError> {
    use nokhwa::pixel_format::RgbFormat;

    let mut failures = 0u32;
    let mut cursor = NetCursor::default();
    while !shared.stopped() {
        let started = std::time::Instant::now();
        match cam.frame() {
            Ok(frame) => match frame.decode_image::<RgbFormat>() {
                Ok(img) => {
                    failures = 0;
                    if !publish_decoded(&img, &mut cursor, shared) {
                        break;
                    }
                }
                Err(e) => {
                    tracing::warn!("декод кадра камеры: {e}");
                    on_capture_error(&mut failures, &mut mode_idx, cam, ranked, name, shared)?;
                    continue;
                }
            },
            Err(e) => {
                tracing::warn!("кадр камеры: {e}");
                on_capture_error(&mut failures, &mut mode_idx, cam, ranked, name, shared)?;
                continue;
            }
        }
        let elapsed = started.elapsed();
        if elapsed < FRAME_INTERVAL {
            sleep_until_stop(&shared.stop, FRAME_INTERVAL - elapsed);
        }
    }
    if cam.is_stream_open() {
        let _ = cam.stop_stream();
    }
    Ok(())
}

#[cfg(feature = "video")]
fn on_capture_error(
    failures: &mut u32,
    mode_idx: &mut usize,
    cam: &mut nokhwa::Camera,
    ranked: &[(CaptureMode, nokhwa::utils::CameraFormat)],
    name: &str,
    shared: &Shared,
) -> Result<(), SessionError> {
    *failures += 1;
    if *failures < FAILURES_BEFORE_SWITCH {
        sleep_until_stop(&shared.stop, ERROR_BACKOFF);
        return if shared.stopped() {
            Err(SessionError::Cancelled)
        } else {
            Ok(())
        };
    }
    *failures = 0;
    sleep_until_stop(&shared.stop, ERROR_BACKOFF);
    if shared.stopped() {
        return Err(SessionError::Cancelled);
    }

    let mut next = *mode_idx + 1;
    while next < ranked.len() {
        if shared.stopped() {
            return Err(SessionError::Cancelled);
        }
        match apply_format(cam, &ranked[next].1)
            .and_then(|_| cam.open_stream().map_err(|e| e.to_string()))
        {
            Ok(()) => {
                *mode_idx = next;
                let summary = format_summary(name, &ranked[next].0);
                tracing::warn!("камера: смена режима после ошибок — {summary}");
                shared.set_phase(CameraPhase::Live { summary });
                return Ok(());
            }
            Err(e) => {
                tracing::warn!("не удалось переключить режим камеры: {e}");
                if cam.is_stream_open() {
                    let _ = cam.stop_stream();
                }
                next += 1;
                sleep_until_stop(&shared.stop, ERROR_BACKOFF);
            }
        }
    }
    Err(SessionError::Failed(
        "Камера перестала отдавать кадры".to_string(),
    ))
}

#[cfg(feature = "video")]
fn publish_decoded(
    img: &image::ImageBuffer<image::Rgb<u8>, Vec<u8>>,
    cursor: &mut NetCursor,
    shared: &Shared,
) -> bool {
    // Nearest: Triangle на полном кадре (1080p/4K) сам по себе вешает машину.
    let preview = image::imageops::resize(
        img,
        PREVIEW_W,
        PREVIEW_H,
        image::imageops::FilterType::Nearest,
    );
    let preview_raw = preview.into_raw();
    if let Some(jpeg) = encode_network_frame(&preview_raw, PREVIEW_W, PREVIEW_H, cursor) {
        if !send_latest(&shared.jpeg_tx, jpeg) {
            shared.stop.store(true, Ordering::Release);
            return false;
        }
    }
    let frame = PreviewFrame {
        width: PREVIEW_W,
        height: PREVIEW_H,
        rgb: preview_raw,
    };
    match shared.preview.try_lock() {
        Ok(mut slot) => *slot = Some(frame),
        Err(std::sync::TryLockError::Poisoned(p)) => *p.into_inner() = Some(frame),
        Err(std::sync::TryLockError::WouldBlock) => {}
    }
    true
}

#[cfg(feature = "video")]
fn send_latest(tx: &std::sync::mpsc::SyncSender<bytes::Bytes>, jpeg: Vec<u8>) -> bool {
    // Ёмкость канала — 1. Если слот занят, новый кадр не копим: UI заберёт
    // единственный уже лежащий JPEG, пачки в сетевой задаче не будет.
    match tx.try_send(bytes::Bytes::from(jpeg)) {
        Ok(()) => true,
        Err(std::sync::mpsc::TrySendError::Full(_)) => true,
        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
    }
}

fn sleep_until_stop(stop: &AtomicBool, total: Duration) {
    let slice = Duration::from_millis(50);
    let mut left = total;
    while !left.is_zero() && !stop.load(Ordering::Acquire) {
        let step = if left < slice { left } else { slice };
        std::thread::sleep(step);
        left = left.saturating_sub(step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, kind: PixelKind, fps: u32) -> CaptureMode {
        CaptureMode {
            width,
            height,
            kind,
            fps,
        }
    }

    #[test]
    fn light_mjpeg_beats_4k_1080p60_and_fast_yuyv() {
        let light = mode(640, 480, PixelKind::Mjpeg, 15);
        let four_k = mode(3840, 2160, PixelKind::Yuyv, 15);
        let full_hd_60 = mode(1920, 1080, PixelKind::Mjpeg, 60);
        let tiny_fast = mode(320, 240, PixelKind::Yuyv, 120);
        let modes = [four_k, full_hd_60, tiny_fast, light];
        assert_eq!(choose_mode(&modes), Some(light));
        let best = mode_cost(&light).unwrap();
        assert!(best < mode_cost(&four_k).unwrap());
        assert!(best < mode_cost(&full_hd_60).unwrap());
        assert!(best < mode_cost(&tiny_fast).unwrap());
    }

    #[test]
    fn heavy_mode_is_kept_when_it_is_the_only_real_one() {
        let heavy = mode(3840, 2160, PixelKind::Yuyv, 30);
        let skipped = [
            mode(0, 0, PixelKind::Mjpeg, 15),
            mode(0, 480, PixelKind::Mjpeg, 15),
            mode(640, 480, PixelKind::Gray, 15),
            heavy,
        ];
        assert!(mode_cost(&skipped[0]).is_none());
        assert!(mode_cost(&skipped[2]).is_none());
        assert_eq!(choose_mode(&skipped), Some(heavy));
        assert!(choose_mode(&[]).is_none());
        assert!(choose_mode(&[mode(640, 480, PixelKind::Gray, 30)]).is_none());
        let summary = format_summary("USB Camera", &heavy);
        assert!(summary.contains("USB Camera"));
        assert!(summary.contains("YUYV"));
        assert!(summary.contains("3840"));
        assert!(summary.contains("тяжёл"));
        let light = format_summary("USB Camera", &mode(640, 480, PixelKind::Mjpeg, 15));
        assert!(light.contains("MJPEG"));
        assert!(light.contains("640"));
        assert!(!light.contains("тяжёл"));
    }

    #[test]
    fn usb_name_beats_integrated_which_beats_obs() {
        assert!(device_score("USB Camera") < device_score("Integrated Camera"));
        assert!(device_score("Integrated Camera") < device_score("OBS Virtual Camera"));
        let names = ["OBS Virtual Camera", "Integrated Camera", "HD USB Camera"];
        assert_eq!(choose_device_name(&names), Some("HD USB Camera"));
        assert!(device_score("HD USB Camera") < device_score("Built-in Camera"));
        assert!(device_score("HD USB Camera") < device_score("FaceTime HD Camera"));
        assert!(device_score("HD USB Camera") < device_score("IR Camera"));
        assert!(device_score("HD USB Camera") < device_score("Depth Camera"));
        assert!(device_score("Integrated Camera") < device_score("OBS Virtual Camera"));
    }

    #[test]
    fn network_jpeg_starts_small_and_stays_under_mtu() {
        let flat = vec![40u8; (PREVIEW_W * PREVIEW_H * 3) as usize];
        let mut cursor = NetCursor::default();
        JPEG_ENCODES.with(|c| c.set(0));
        let jpeg = encode_network_frame(&flat, PREVIEW_W, PREVIEW_H, &mut cursor).unwrap();
        assert!(jpeg.len() <= MAX_JPEG);
        assert!(cursor.locked);
        assert_eq!(cursor.index, 0);
        assert_eq!(JPEG_ENCODES.with(|c| c.get()), 1);
        let decoded = decode_jpeg(&jpeg).unwrap();
        assert_eq!(decoded.resolution(), [160, 120]);

        let mut noise = vec![0u8; flat.len()];
        for (i, byte) in noise.iter_mut().enumerate() {
            *byte = ((i.wrapping_mul(17)) ^ (i.wrapping_mul(91))) as u8;
        }
        let profiles = [(160u32, 120u32, 95u8), (32, 24, 10)];
        let mut stepped = NetCursor::default();
        JPEG_ENCODES.with(|c| c.set(0));
        let jpeg = encode_with_profiles(&noise, PREVIEW_W, PREVIEW_H, &profiles, &mut stepped)
            .expect("меньший профиль должен влезть в 1300 байт");
        assert!(jpeg.len() <= MAX_JPEG);
        assert!(stepped.locked);
        assert!(stepped.index > 0);
        assert!(JPEG_ENCODES.with(|c| c.get()) <= 2);

        JPEG_ENCODES.with(|c| c.set(0));
        let again =
            encode_with_profiles(&noise, PREVIEW_W, PREVIEW_H, &profiles, &mut stepped).unwrap();
        assert!(again.len() <= MAX_JPEG);
        assert_eq!(JPEG_ENCODES.with(|c| c.get()), 1);
    }
}
