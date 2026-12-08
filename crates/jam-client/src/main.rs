// На Windows собираем как GUI-приложение, без консольного окна.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! JamSpace — десктопный клиент онлайн-репетиций музыкантов.
//!
//! Главная цель — минимальная задержка аудио: Opus-кадры по 5 мс ходят
//! по UDP через сервер-релей, управляющий канал — WebSocket (JSON),
//! регистрация/комнаты — REST.

mod app;
mod looper;
mod net;
mod sampler;
mod settings;
mod video;

use eframe::egui;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "jam_client=info,warn".into()),
        )
        .init();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("fork_jam — онлайн-репетиции")
            .with_icon(load_icon())
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([920.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "fork_jam",
        options,
        Box::new(|cc| Ok(Box::new(app::JamApp::new(cc)))),
    )
}

/// Иконка окна из встроенного логотипа.
fn load_icon() -> egui::IconData {
    let img = image::load_from_memory(app::LOGO_BYTES)
        .expect("логотип должен декодироваться")
        .into_rgba8();
    let (w, h) = img.dimensions();
    egui::IconData {
        rgba: img.into_raw(),
        width: w,
        height: h,
    }
}
