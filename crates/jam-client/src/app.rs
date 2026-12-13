//! Корневой eframe::App: экраны «Вход» → «Комнаты» → «Комната»,
//! прокачка аудиошины (семплер+лупер) в jam-audio и приём сетевых событий.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use eframe::egui;
use jam_core::{Participant, RoomInfo, UserId, FRAME_SIZE, SAMPLE_RATE};

use crate::net::{NetCmd, NetEvent, NetHandle};
use crate::sampler::Bus;
use crate::settings::{LatencyMode, Settings};
use crate::video::{self, CameraSystem};

/// Встроенная эмблема приложения (PNG с прозрачным фоном: вилка + гриф-сердце).
pub const LOGO_BYTES: &[u8] = include_bytes!("../../../assets/emblem.png");
/// Иконки OAuth-провайдеров.
pub const GOOGLE_ICON: &[u8] = include_bytes!("../../../assets/google.png");
pub const YANDEX_ICON: &[u8] = include_bytes!("../../../assets/yandex.png");
pub const VK_ICON: &[u8] = include_bytes!("../../../assets/vk.png");

/// Палитра тёмной рабочей темы экрана входа.
mod theme {
    use eframe::egui::Color32;
    pub const BG: Color32 = Color32::from_rgb(16, 17, 21); // фон окна
    pub const CARD: Color32 = Color32::from_rgb(27, 28, 34); // карточка
    pub const CARD_BORDER: Color32 = Color32::from_rgb(48, 50, 60);
    pub const TEXT: Color32 = Color32::from_rgb(235, 236, 242);
    pub const MUTED: Color32 = Color32::from_rgb(148, 150, 163);
    pub const ACCENT: Color32 = Color32::from_rgb(126, 34, 206); // приглушённый фиолетовый
    pub const BTN_NEUTRAL: Color32 = Color32::from_rgb(38, 40, 48);
    pub const BTN_NEUTRAL_HOVER: Color32 = Color32::from_rgb(48, 50, 60);
    pub const BTN_NEUTRAL_BORDER: Color32 = Color32::from_rgb(62, 64, 76);
    pub const BTN_NEUTRAL_BORDER_HI: Color32 = Color32::from_rgb(88, 90, 104);
    pub const INPUT_BG: Color32 = Color32::from_rgb(23, 24, 30);
    pub const PANEL: Color32 = Color32::from_rgb(20, 21, 27); // верхняя/боковая панель
    pub const DANGER: Color32 = Color32::from_rgb(153, 27, 27);
    pub const GREEN: Color32 = Color32::from_rgb(74, 222, 128);
    pub const RED: Color32 = Color32::from_rgb(248, 113, 113);
}

/// Основной сервер (Москва).
const MAIN_SERVER_URL: &str = "https://forkjam.ru";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Login,
    Rooms,
    Room,
}

pub struct JamApp {
    // tokio живёт, пока живёт приложение
    _rt: tokio::runtime::Runtime,
    net: NetHandle,
    settings: Settings,
    screen: Screen,
    status: String,

    // --- экран входа ---
    login_tab_token: bool,
    username: String,
    password: String,
    token_input: String,
    /// false — «Москва (основной)», true — пользовательский адрес сервера.
    server_custom: bool,

    // --- экран комнат ---
    profile_name: String,
    rooms: Vec<RoomInfo>,
    rooms_loading: bool,
    new_room_name: String,
    new_room_max: usize,

    // --- комната ---
    room: Option<RoomInfo>,
    me: Option<Participant>,
    participants: HashMap<UserId, Participant>,
    order: Vec<UserId>,
    chat: Vec<(String, String, String)>,
    chat_input: String,

    // --- аудио ---
    engine: Option<Arc<jam_audio::AudioEngine>>,
    audio_error: Option<String>,
    audio_tx: Option<tokio::sync::mpsc::Sender<Bytes>>,
    input_devices: Vec<jam_audio::DeviceInfo>,
    output_devices: Vec<jam_audio::DeviceInfo>,
    muted: bool,
    input_gain: f32,
    monitor: bool,
    remote_gains: HashMap<UserId, f32>,
    levels: HashMap<UserId, f32>,
    input_level: f32,
    last_level_poll: Instant,

    // --- семплер + лупер ---
    bus: Bus,
    last_pump: Instant,
    pump_acc: f64,
    /// Канал tap входного PCM (лупер «запись с входа»).
    tap_rx: Option<tokio::sync::mpsc::UnboundedReceiver<Vec<f32>>>,

    // --- видео ---
    camera: Option<CameraSystem>,
    /// Пока false, USB-камеру не открываем. По умолчанию включена.
    camera_enabled: bool,
    own_tex: Option<egui::TextureHandle>,
    remote_tex: HashMap<UserId, egui::TextureHandle>,

    // --- брендинг ---
    textures: HashMap<&'static str, egui::TextureHandle>,

    /// Отладка: автоматически войти в первую комнату (env FJ_AUTOJOIN=1).
    autojoin: bool,
}

impl JamApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Строгая тёмная тема во всём приложении — принудительно,
        // независимо от системной темы ОС (иначе поля ввода белые).
        cc.egui_ctx.set_theme(egui::ThemePreference::Dark);
        let mut v = egui::Visuals::dark();
        v.panel_fill = theme::BG;
        v.window_fill = theme::CARD;
        v.extreme_bg_color = theme::INPUT_BG; // фон полей ввода
        v.faint_bg_color = egui::Color32::from_rgb(30, 31, 38);
        v.widgets.inactive.weak_bg_fill = theme::INPUT_BG;
        v.widgets.inactive.bg_fill = theme::BTN_NEUTRAL;
        v.widgets.inactive.fg_stroke.color = theme::TEXT;
        v.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(30, 31, 38);
        v.widgets.hovered.bg_fill = theme::BTN_NEUTRAL_HOVER;
        v.widgets.active.bg_fill = theme::BTN_NEUTRAL_HOVER;
        v.selection.bg_fill = theme::ACCENT;
        cc.egui_ctx.set_visuals_of(egui::Theme::Dark, v.clone());
        cc.egui_ctx.set_visuals_of(egui::Theme::Light, v);
        let rt = tokio::runtime::Runtime::new().expect("не удалось создать tokio runtime");
        let net = NetHandle::spawn(rt.handle());
        let settings = Settings::load();

        // Не больше четырёх Opus-кадров (20 мс): при stall сети свежий звук
        // важнее архива устаревших кадров. Переполнение учитывает jam-audio.
        let (audio_tx, audio_rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        net.send(NetCmd::SetAudioSource(Arc::new(tokio::sync::Mutex::new(
            audio_rx,
        ))));

        let has_token = !settings.token.trim().is_empty();
        let screen = if has_token {
            Screen::Rooms
        } else {
            Screen::Login
        };
        if has_token {
            net.send(NetCmd::RestoreSession {
                server: MAIN_SERVER_URL.to_string(),
                token: settings.token.clone(),
            });
            net.send(NetCmd::ListRooms);
        }

        Self {
            _rt: rt,
            net,
            username: settings.username.clone(),
            profile_name: settings.username.clone(),
            settings,
            screen,
            status: String::new(),
            login_tab_token: false,
            password: String::new(),
            token_input: String::new(),
            server_custom: false,
            rooms: Vec::new(),
            rooms_loading: has_token,
            new_room_name: String::new(),
            new_room_max: 8,
            room: None,
            me: None,
            participants: HashMap::new(),
            order: Vec::new(),
            chat: Vec::new(),
            chat_input: String::new(),
            engine: None,
            audio_error: None,
            audio_tx: Some(audio_tx),
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            muted: false,
            input_gain: 1.0,
            monitor: false,
            remote_gains: HashMap::new(),
            levels: HashMap::new(),
            input_level: 0.0,
            last_level_poll: Instant::now(),
            bus: Bus::new(),
            last_pump: Instant::now(),
            pump_acc: 0.0,
            tap_rx: None,
            camera: None,
            camera_enabled: true,
            own_tex: None,
            remote_tex: HashMap::new(),
            textures: HashMap::new(),
            autojoin: std::env::var("FJ_AUTOJOIN").as_deref() == Ok("1"),
        }
    }

    // ---------- сетевые события ----------

    fn handle_event(&mut self, ctx: &egui::Context, e: NetEvent) {
        match e {
            NetEvent::AuthOk { token, profile } => {
                self.settings.token = token;
                self.settings.username = profile.username.clone();
                self.settings.save();
                self.profile_name = profile.display_name.clone();
                self.status = format!("Вы вошли как {}", profile.display_name);
                self.screen = Screen::Rooms;
                self.rooms_loading = true;
                self.net.send(NetCmd::ListRooms);
            }
            NetEvent::TokenAccepted { token } => {
                self.settings.token = token;
                self.settings.save();
                self.status = "Токен принят, вход выполнен".to_string();
                self.screen = Screen::Rooms;
            }
            NetEvent::Unauthorized => {
                self.settings.token.clear();
                self.settings.save();
                self.screen = Screen::Login;
                self.status = "Сессия истекла — войдите снова".to_string();
            }
            NetEvent::Error(m) | NetEvent::Info(m) => {
                self.status = m;
            }
            NetEvent::Rooms(list) => {
                // Отладочный автовход: FJ_AUTOJOIN=1 → сразу в первую комнату.
                if self.autojoin && !list.is_empty() {
                    self.autojoin = false;
                    let id = list[0].id;
                    self.rooms = list;
                    self.rooms_loading = false;
                    self.net.send(NetCmd::JoinRoom { room_id: id });
                    return;
                }
                self.rooms = list;
                self.rooms_loading = false;
            }
            NetEvent::RoomCreated(room) => {
                self.status = format!("Комната «{}» создана", room.name);
                self.net.send(NetCmd::JoinRoom { room_id: room.id });
            }
            NetEvent::JoinedRoom { room, you } => {
                self.enter_room(room, you);
            }
            NetEvent::RoomClosed(m) => {
                if self.screen == Screen::Room {
                    self.leave_room_local();
                    self.status = m;
                }
            }
            NetEvent::LeftRoom => {
                self.leave_room_local();
            }
            NetEvent::Participants(list) => {
                self.participants.clear();
                self.order.clear();
                for p in list {
                    self.order.push(p.user_id);
                    self.participants.insert(p.user_id, p);
                }
            }
            NetEvent::ParticipantJoined(p) => {
                if !self.order.contains(&p.user_id) {
                    self.order.push(p.user_id);
                }
                self.participants.insert(p.user_id, p);
            }
            NetEvent::ParticipantLeft(id) => {
                self.participants.remove(&id);
                self.order.retain(|x| *x != id);
                self.levels.remove(&id);
                self.remote_gains.remove(&id);
                self.remote_tex.remove(&id);
                if let Some(e) = &self.engine {
                    e.remove_participant(&id);
                }
            }
            NetEvent::ParticipantState { user_id, muted } => {
                if let Some(p) = self.participants.get_mut(&user_id) {
                    p.muted = muted;
                }
                if let Some(me) = &mut self.me {
                    if me.user_id == user_id {
                        me.muted = muted;
                        self.muted = muted;
                    }
                }
            }
            NetEvent::Chat {
                from_name,
                text,
                at,
                ..
            } => {
                self.chat.push((fmt_time(at), from_name, text));
                if self.chat.len() > 500 {
                    self.chat.drain(..self.chat.len() - 500);
                }
            }
            NetEvent::RemoteVideo { user_id, jpeg } => {
                if let Some(img) = video::decode_jpeg(&jpeg) {
                    match self.remote_tex.get_mut(&user_id) {
                        Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                        None => {
                            let name = format!("cam-{user_id}");
                            self.remote_tex.insert(
                                user_id,
                                ctx.load_texture(name, img, egui::TextureOptions::LINEAR),
                            );
                        }
                    }
                }
            }
        }
    }

    // ---------- комната ----------

    fn enter_room(&mut self, room: RoomInfo, you: Participant) {
        self.status = format!("Вы в комнате «{}»", room.name);
        self.room = Some(room);
        self.me = Some(you);
        self.chat.clear();
        self.participants.clear();
        self.order.clear();
        self.screen = Screen::Room;

        self.start_audio();
    }

    fn leave_room_local(&mut self) {
        self.room = None;
        self.me = None;
        self.participants.clear();
        self.order.clear();
        self.levels.clear();
        self.remote_gains.clear();
        self.remote_tex.clear();
        self.screen = Screen::Rooms;
        self.rooms_loading = true;
        self.net.send(NetCmd::ListRooms);
    }

    fn start_audio(&mut self) {
        if self.engine.is_none() && self.audio_error.is_none() {
            match jam_audio::AudioEngine::new() {
                Ok(e) => {
                    let e = Arc::new(e);
                    self.input_devices = e.input_devices();
                    self.output_devices = e.output_devices();
                    let sink = e.clone();
                    self.net.send(NetCmd::SetAudioSink(Some(Arc::new(
                        move |user_id, seq, payload| {
                            sink.submit_remote_frame(user_id, seq, payload);
                        },
                    ))));
                    self.engine = Some(e);
                }
                Err(e) => {
                    self.audio_error = Some(format!("Аудиодвижок недоступен: {e}"));
                    return;
                }
            }
        }
        if let (Some(e), Some(tx)) = (&mut self.engine, &self.audio_tx) {
            match e.start_capture(
                self.settings.input_device.as_deref(),
                tx.clone(),
                self.settings.latency.into(),
            ) {
                Ok(()) => {
                    if let Some(info) = e.capture_info() {
                        self.status = format!(
                            "Прямой захват: {} · {} Гц · {} кан.",
                            info.device_name, info.sample_rate, info.channels
                        );
                    }
                }
                Err(err) => self.status = format!("Захват звука: {err}"),
            }
            if let Err(err) = e.start_playback(
                self.settings.output_device.as_deref(),
                self.settings.latency.into(),
            ) {
                self.status = format!("Вывод звука: {err}");
            }
            e.set_muted(self.muted);
            e.set_input_gain(self.input_gain);
            e.set_monitor_enabled(self.monitor);
        }
    }

    /// UI-тактовая задача (~каждые 5 мс из eframe update): генерирует блоки
    /// f32 stereo 48k (семплер + лупер) и зовёт engine.push_local_pcm.
    fn pump_audio_bus(&mut self) {
        // Сначала дренируем tap входного PCM (запись лупа «с входа»).
        if let Some(rx) = &mut self.tap_rx {
            while let Ok(block) = rx.try_recv() {
                self.bus.looper.capture_input(&block);
            }
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_pump);
        self.last_pump = now;
        if self.screen != Screen::Room {
            self.pump_acc = 0.0;
            return;
        }
        self.pump_acc += dt.as_secs_f64() * SAMPLE_RATE as f64;
        // После UI stall не проигрываем накопленные 250 мс старого материала.
        let cap = (SAMPLE_RATE / 20) as usize; // не более 50 мс за проход
        let mut frames = self.pump_acc as usize;
        if frames > cap {
            frames = cap;
            self.pump_acc = cap as f64;
        }
        frames -= frames % FRAME_SIZE;
        if frames == 0 {
            return;
        }
        self.pump_acc -= frames as f64;
        let block = self.bus.render_block(frames);
        if let Some(e) = &self.engine {
            e.push_local_pcm(&block);
        }
    }

    fn poll_levels(&mut self) {
        if self.last_level_poll.elapsed() < Duration::from_millis(100) {
            return;
        }
        self.last_level_poll = Instant::now();
        if let Some(e) = &self.engine {
            self.input_level = e.input_level().clamp(0.0, 1.0);
            for (id, l) in e.remote_levels() {
                self.levels.insert(id, l.clamp(0.0, 1.0));
            }
        }
    }

    /// Камера жива только на экране комнаты и только если её не выключили.
    fn sync_camera(&mut self) {
        let should = self.screen == Screen::Room && self.camera_enabled;
        if should && self.camera.is_none() {
            self.camera = Some(video::start_camera());
        } else if !should && (self.camera.is_some() || self.own_tex.is_some()) {
            self.camera = None;
            self.own_tex = None;
        }
    }

    fn set_camera_enabled(&mut self, enabled: bool) {
        self.camera_enabled = enabled;
        self.camera = None;
        self.own_tex = None;
        if self.screen == Screen::Room && self.camera_enabled {
            self.camera = Some(video::start_camera());
        }
    }

    fn retry_camera(&mut self) {
        self.camera_enabled = true;
        self.camera = None;
        self.own_tex = None;
        if self.screen == Screen::Room {
            self.camera = Some(video::start_camera());
        }
    }

    fn camera_status_line(&self) -> String {
        if !self.camera_enabled {
            return "Камера выключена".to_string();
        }
        match self.camera.as_ref().map(|c| c.phase()) {
            Some(video::CameraPhase::Live { summary }) => summary,
            Some(video::CameraPhase::Failed(err)) => err,
            Some(video::CameraPhase::Starting) | None => "Подключение камеры…".to_string(),
        }
    }

    fn camera_placeholder(&self) -> &'static str {
        if !self.camera_enabled {
            "камера выключена"
        } else {
            match self.camera.as_ref().map(|c| c.phase()) {
                Some(video::CameraPhase::Failed(_)) => "камера недоступна",
                Some(video::CameraPhase::Live { .. }) => "ожидание кадра",
                Some(video::CameraPhase::Starting) | None => "подключение…",
            }
        }
    }

    fn pump_camera(&mut self, ctx: &egui::Context) {
        if self.screen != Screen::Room {
            return;
        }
        // try_lock и один JPEG: окно не ждёт поток камеры и не выплёскивает пачку в сеть.
        let (frame, jpeg) = {
            let Some(cam) = &self.camera else {
                return;
            };
            let frame = match cam.preview.try_lock() {
                Ok(mut guard) => guard.take(),
                Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().take(),
                Err(std::sync::TryLockError::WouldBlock) => None,
            };
            let mut latest = None;
            while let Ok(packet) = cam.jpeg_rx.try_recv() {
                latest = Some(packet);
            }
            (frame, latest)
        };
        if let Some(fr) = frame {
            let img = egui::ColorImage::from_rgb([fr.width as usize, fr.height as usize], &fr.rgb);
            match &mut self.own_tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => {
                    self.own_tex = Some(ctx.load_texture("me", img, egui::TextureOptions::LINEAR));
                }
            }
        }
        if let Some(jpeg) = jpeg {
            self.net.send(NetCmd::SendVideo(jpeg));
        }
    }

    // ---------- экраны ----------

    /// Текстура из встроенных байтов (ленивая загрузка, кэш по имени).
    fn tex(&mut self, ui: &egui::Ui, name: &'static str, bytes: &[u8]) -> egui::TextureHandle {
        self.textures
            .entry(name)
            .or_insert_with(|| {
                let img = image::load_from_memory(bytes)
                    .expect("встроенная картинка должна декодироваться")
                    .to_rgba8();
                let (w, h) = (img.width() as usize, img.height() as usize);
                let color = egui::ColorImage::from_rgba_unmultiplied([w, h], &img.into_raw());
                ui.ctx()
                    .load_texture(name, color, egui::TextureOptions::LINEAR)
            })
            .clone()
    }

    /// OAuth-кнопка, нарисованная вручную: иконка слева, текст по центру.
    /// (в egui 0.38 `Button::image_and_text` не рисует иконку надёжно,
    /// поэтому берём painter — полный контроль над результатом.)
    fn oauth_button(
        &mut self,
        ui: &mut egui::Ui,
        tex_name: &'static str,
        icon: &[u8],
        label: &str,
        size: egui::Vec2,
    ) -> bool {
        let tex = self.tex(ui, tex_name, icon);
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let fill = if resp.hovered() {
            theme::BTN_NEUTRAL_HOVER
        } else {
            theme::BTN_NEUTRAL
        };
        let border = if resp.hovered() {
            theme::BTN_NEUTRAL_BORDER_HI
        } else {
            theme::BTN_NEUTRAL_BORDER
        };
        let p = ui.painter();
        p.rect(
            rect,
            egui::CornerRadius::same(8),
            fill,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let icon_side = 20.0;
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 16.0 + icon_side / 2.0, rect.center().y),
            egui::Vec2::splat(icon_side),
        );
        p.image(
            tex.id(),
            icon_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        // Текст по центру кнопки с небольшим сдвигом вправо под иконку.
        p.text(
            rect.center() + egui::vec2(10.0, 0.0),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.5),
            theme::TEXT,
        );
        resp.clicked()
    }

    /// Разделитель «─── или войти через ───» на всю ширину w.
    fn oauth_divider(ui: &mut egui::Ui, w: f32) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 18.0), egui::Sense::hover());
        let p = ui.painter();
        let galley = p.layout_no_wrap(
            "или войти через".to_string(),
            egui::FontId::proportional(12.0),
            theme::MUTED,
        );
        let tw = galley.size().x;
        let cy = rect.center().y;
        let mid = rect.center().x;
        let gap = 10.0;
        let stroke = egui::Stroke::new(1.0, theme::CARD_BORDER);
        p.line_segment(
            [
                egui::pos2(rect.left(), cy),
                egui::pos2(mid - tw / 2.0 - gap, cy),
            ],
            stroke,
        );
        p.line_segment(
            [
                egui::pos2(mid + tw / 2.0 + gap, cy),
                egui::pos2(rect.right(), cy),
            ],
            stroke,
        );
        p.galley(
            egui::pos2(mid - tw / 2.0, cy - galley.size().y / 2.0),
            galley,
            theme::MUTED,
        );
    }

    /// Акцентная кнопка — основное действие (фиолетовая).
    fn btn_primary(text: impl Into<String>) -> egui::Button<'static> {
        egui::Button::new(
            egui::RichText::new(text.into())
                .strong()
                .color(egui::Color32::WHITE),
        )
        .fill(theme::ACCENT)
        .corner_radius(egui::CornerRadius::same(8))
    }

    /// Нейтральная кнопка — второстепенное действие.
    fn btn_neutral(text: impl Into<String>) -> egui::Button<'static> {
        egui::Button::new(egui::RichText::new(text.into()).color(theme::TEXT))
            .fill(theme::BTN_NEUTRAL)
            .stroke(egui::Stroke::new(1.0, theme::BTN_NEUTRAL_BORDER))
            .corner_radius(egui::CornerRadius::same(8))
    }

    /// Кнопка опасного/активного состояния (мьют, стоп запись).
    fn btn_danger(text: impl Into<String>) -> egui::Button<'static> {
        egui::Button::new(
            egui::RichText::new(text.into())
                .strong()
                .color(egui::Color32::WHITE),
        )
        .fill(theme::DANGER)
        .corner_radius(egui::CornerRadius::same(8))
    }

    /// Заголовок секции в фирменном стиле.
    fn heading(ui: &mut egui::Ui, text: &str) {
        ui.label(
            egui::RichText::new(text)
                .size(16.0)
                .strong()
                .color(theme::TEXT),
        );
    }

    /// Приглушённый поясняющий текст.
    fn muted(ui: &mut egui::Ui, text: impl Into<String>) {
        ui.label(
            egui::RichText::new(text.into())
                .size(12.0)
                .color(theme::MUTED),
        );
    }

    /// Актуальный адрес сервера: «Москва» или пользовательский.
    fn server_url(&self) -> String {
        if self.server_custom {
            self.settings.server_url.clone()
        } else {
            MAIN_SERVER_URL.to_string()
        }
    }

    /// Цветной кружок статуса (шрифтовых глифов ●/■ в egui нет — рисуем).
    fn status_dot(ui: &mut egui::Ui, color: egui::Color32) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.5, color);
    }

    /// Рамка-карточка в фирменном стиле.
    fn card() -> egui::Frame {
        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0, theme::CARD_BORDER))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(14, 12))
    }

    fn ui_login(&mut self, ui: &mut egui::Ui) {
        let frame = egui::Frame::new().fill(theme::BG);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(30.0);

                // Эмблема без фона.
                let emblem = self.tex(ui, "emblem", LOGO_BYTES);
                ui.add(egui::Image::new(&emblem).max_width(130.0));
                ui.add_space(10.0);

                // Название: строго, одним цветом.
                ui.label(
                    egui::RichText::new("ForkJam")
                        .size(26.0)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("Онлайн-репетиции с минимальной задержкой")
                        .size(12.5)
                        .color(theme::MUTED),
                );
                ui.add_space(20.0);

                // Карточка входа: фиксированная ширина, строго по центру окна.
                const CARD_W: f32 = 340.0;
                let pad = ((ui.available_width() - CARD_W - 44.0) / 2.0).max(0.0);
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    egui::Frame::new()
                        .fill(theme::CARD)
                        .stroke(egui::Stroke::new(1.0, theme::CARD_BORDER))
                        .corner_radius(egui::CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(22, 20))
                        .show(ui, |ui| {
                            ui.set_width(CARD_W);
                            // Внутри карточки — выравнивание влево (по умолчанию в
                            // egui дочерние виджеты центрируются, отсюда «прыгающие» лейблы).
                            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                                // Сервер: основной (Москва) или свой адрес.
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("Сервер")
                                            .color(theme::MUTED)
                                            .size(12.0),
                                    );
                                    let selected = if self.server_custom {
                                        "Свой адрес"
                                    } else {
                                        "Москва (основной)"
                                    };
                                    egui::ComboBox::from_id_salt("server_select")
                                        .selected_text(
                                            egui::RichText::new(selected)
                                                .size(12.5)
                                                .color(theme::TEXT),
                                        )
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_label(
                                                    !self.server_custom,
                                                    "Москва (основной)",
                                                )
                                                .clicked()
                                            {
                                                self.server_custom = false;
                                                self.settings.server_url =
                                                    MAIN_SERVER_URL.to_string();
                                                self.settings.save();
                                            }
                                            if ui
                                                .selectable_label(self.server_custom, "Свой адрес")
                                                .clicked()
                                            {
                                                self.server_custom = true;
                                            }
                                        });
                                });
                                if self.server_custom {
                                    ui.add_space(4.0);
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(
                                                &mut self.settings.server_url,
                                            )
                                            .hint_text("http://адрес:порт")
                                            .desired_width(f32::INFINITY)
                                            .text_color(theme::TEXT),
                                        )
                                        .changed()
                                    {
                                        self.settings.save();
                                    }
                                }
                                ui.add_space(12.0);

                                // Вкладки-сегменты.
                                ui.horizontal(|ui| {
                                    let seg = |ui: &mut egui::Ui, text: &str, active: bool| {
                                        let btn =
                                            egui::Button::new(
                                                egui::RichText::new(text).size(12.5).color(
                                                    if active { theme::TEXT } else { theme::MUTED },
                                                ),
                                            )
                                            .fill(if active {
                                                theme::BTN_NEUTRAL
                                            } else {
                                                egui::Color32::TRANSPARENT
                                            })
                                            .stroke(egui::Stroke::new(
                                                1.0,
                                                if active {
                                                    theme::BTN_NEUTRAL_BORDER
                                                } else {
                                                    egui::Color32::TRANSPARENT
                                                },
                                            ))
                                            .corner_radius(egui::CornerRadius::same(7));
                                        ui.add_sized([167.0, 28.0], btn)
                                    };
                                    if seg(ui, "Логин / пароль", !self.login_tab_token).clicked()
                                    {
                                        self.login_tab_token = false;
                                    }
                                    if seg(ui, "Вход по токену", self.login_tab_token).clicked()
                                    {
                                        self.login_tab_token = true;
                                    }
                                });
                                ui.add_space(12.0);

                                if !self.login_tab_token {
                                    // Поля.
                                    ui.label(
                                        egui::RichText::new("Логин").color(theme::MUTED).size(12.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.username)
                                            .desired_width(f32::INFINITY)
                                            .text_color(theme::TEXT)
                                            .margin(egui::Margin::symmetric(10, 8)),
                                    );
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new("Пароль")
                                            .color(theme::MUTED)
                                            .size(12.0),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.password)
                                            .password(true)
                                            .desired_width(f32::INFINITY)
                                            .text_color(theme::TEXT)
                                            .margin(egui::Margin::symmetric(10, 8)),
                                    );
                                    ui.add_space(14.0);

                                    let primary = egui::Button::new(
                                        egui::RichText::new("Войти")
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(theme::ACCENT)
                                    .corner_radius(egui::CornerRadius::same(8));
                                    if ui.add_sized([CARD_W, 34.0], primary).clicked() {
                                        self.settings.username = self.username.clone();
                                        self.settings.save();
                                        self.status = "Вход…".to_string();
                                        self.net.send(NetCmd::Login {
                                            server: self.server_url(),
                                            username: self.username.clone(),
                                            password: self.password.clone(),
                                        });
                                    }
                                    ui.add_space(6.0);
                                    let secondary = egui::Button::new(
                                        egui::RichText::new("Регистрация").color(theme::TEXT),
                                    )
                                    .fill(theme::BTN_NEUTRAL)
                                    .stroke(egui::Stroke::new(1.0, theme::BTN_NEUTRAL_BORDER))
                                    .corner_radius(egui::CornerRadius::same(8));
                                    if ui.add_sized([CARD_W, 34.0], secondary).clicked() {
                                        self.settings.username = self.username.clone();
                                        self.settings.save();
                                        self.status = "Регистрация…".to_string();
                                        self.net.send(NetCmd::Register {
                                            server: self.server_url(),
                                            username: self.username.clone(),
                                            password: self.password.clone(),
                                        });
                                    }
                                } else {
                                    ui.label(
                                egui::RichText::new(
                                    "Завершите вход в браузере, скопируйте токен и вставьте его:",
                                )
                                .color(theme::MUTED)
                                .size(12.5),
                            );
                                    ui.add(
                                        egui::TextEdit::multiline(&mut self.token_input)
                                            .desired_rows(3)
                                            .desired_width(f32::INFINITY)
                                            .text_color(theme::TEXT),
                                    );
                                    ui.add_space(8.0);
                                    let primary = egui::Button::new(
                                        egui::RichText::new("Войти по токену")
                                            .strong()
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(theme::ACCENT)
                                    .corner_radius(egui::CornerRadius::same(8));
                                    if ui.add_sized([CARD_W, 34.0], primary).clicked() {
                                        let token = self.token_input.trim().to_string();
                                        if token.is_empty() {
                                            self.status = "Вставьте токен".to_string();
                                        } else {
                                            self.status = "Проверка токена…".to_string();
                                            self.net.send(NetCmd::LoginWithToken {
                                                server: self.server_url(),
                                                token,
                                            });
                                        }
                                    }
                                }

                                ui.add_space(16.0);
                                Self::oauth_divider(ui, CARD_W);
                                ui.add_space(10.0);

                                // OAuth-кнопки с иконками провайдеров (ручная отрисовка).
                                for (id, label, icon, tex_name) in [
                                    ("google", "Google", GOOGLE_ICON, "ic_google"),
                                    ("yandex", "Яндекс", YANDEX_ICON, "ic_yandex"),
                                    ("vk", "ВКонтакте", VK_ICON, "ic_vk"),
                                ] {
                                    if self.oauth_button(
                                        ui,
                                        tex_name,
                                        icon,
                                        label,
                                        egui::vec2(CARD_W, 36.0),
                                    ) {
                                        let url = format!(
                                            "{}/auth/oauth/{id}/start",
                                            self.server_url().trim_end_matches('/').to_string()
                                        );
                                        match open::that(&url) {
                                            Ok(()) => {
                                                self.login_tab_token = true;
                                                self.status =
                                            "Завершите вход в браузере, затем вставьте токен"
                                                .to_string();
                                            }
                                            Err(e) => {
                                                self.status =
                                                    format!("Не удалось открыть браузер: {e}");
                                            }
                                        }
                                    }
                                    ui.add_space(6.0);
                                }
                            });
                        });
                });

                ui.add_space(10.0);
                if !self.status.is_empty() {
                    ui.label(
                        egui::RichText::new(&self.status)
                            .color(theme::MUTED)
                            .size(12.5),
                    );
                }
            });
        });
    }

    fn ui_rooms(&mut self, ui: &mut egui::Ui) {
        // Верхняя панель: бренд + пользователь + выход.
        egui::Panel::top("top_rooms")
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let emblem = self.tex(ui, "emblem", LOGO_BYTES);
                    ui.add(egui::Image::new(&emblem).max_height(24.0));
                    ui.label(
                        egui::RichText::new("ForkJam")
                            .size(16.5)
                            .strong()
                            .color(theme::TEXT),
                    );
                    ui.separator();
                    ui.label(
                        egui::RichText::new(format!("Вы: {}", self.profile_name))
                            .size(12.5)
                            .color(theme::MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(Self::btn_neutral("Выйти из аккаунта")).clicked() {
                            self.net.send(NetCmd::Logout);
                            self.settings.token.clear();
                            self.settings.save();
                            self.screen = Screen::Login;
                            self.status = String::new();
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::symmetric(18, 14)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.add(Self::btn_neutral("Обновить список")).clicked() {
                        self.rooms_loading = true;
                        self.net.send(NetCmd::ListRooms);
                    }
                    if self.rooms_loading {
                        ui.spinner();
                    }
                    if !self.status.is_empty() {
                        ui.label(
                            egui::RichText::new(&self.status)
                                .size(12.5)
                                .color(theme::MUTED),
                        );
                    }
                });
                ui.add_space(12.0);

                ui.columns(2, |cols| {
                    // --- список комнат ---
                    let ui = &mut cols[0];
                    Self::heading(ui, "Комнаты");
                    ui.add_space(8.0);
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if self.rooms.is_empty() && !self.rooms_loading {
                            Self::muted(ui, "Комнат пока нет — создайте свою справа.");
                        }
                        let mut join: Option<jam_core::RoomId> = None;
                        for room in &self.rooms {
                            Self::card().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            egui::RichText::new(&room.name)
                                                .size(14.5)
                                                .strong()
                                                .color(theme::TEXT),
                                        );
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Участники: {}/{}",
                                                room.participants, room.max_participants
                                            ))
                                            .size(12.0)
                                            .color(theme::MUTED),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.add(Self::btn_primary("Войти")).clicked() {
                                                join = Some(room.id);
                                            }
                                        },
                                    );
                                });
                            });
                            ui.add_space(8.0);
                        }
                        if let Some(id) = join {
                            self.status = "Вход в комнату…".to_string();
                            self.net.send(NetCmd::JoinRoom { room_id: id });
                        }
                    });

                    // --- создание комнаты ---
                    let ui = &mut cols[1];
                    Self::heading(ui, "Создать комнату");
                    ui.add_space(8.0);
                    Self::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        Self::muted(ui, "Название");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_room_name)
                                .hint_text("Например: Репетиция квартета")
                                .desired_width(f32::INFINITY)
                                .text_color(theme::TEXT)
                                .margin(egui::Margin::symmetric(10, 8)),
                        );
                        ui.add_space(10.0);
                        Self::muted(ui, "Максимум участников");
                        ui.add_space(2.0);
                        ui.add(egui::Slider::new(&mut self.new_room_max, 2..=16));
                        ui.add_space(12.0);
                        let can_create = !self.new_room_name.trim().is_empty();
                        if ui
                            .add_enabled(can_create, Self::btn_primary("Создать комнату"))
                            .clicked()
                        {
                            self.net.send(NetCmd::CreateRoom {
                                name: self.new_room_name.trim().to_string(),
                                max_participants: Some(self.new_room_max),
                            });
                        }
                    });
                });
            });
    }

    fn ui_room(&mut self, ui: &mut egui::Ui) {
        // Верхняя панель
        egui::Panel::top("top_room")
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let name = self
                        .room
                        .as_ref()
                        .map(|r| r.name.clone())
                        .unwrap_or_else(|| "Комната".to_string());
                    ui.label(
                        egui::RichText::new(name)
                            .size(16.5)
                            .strong()
                            .color(theme::TEXT),
                    );
                    if !self.status.is_empty() {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(&self.status)
                                .size(12.5)
                                .color(theme::MUTED),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(Self::btn_neutral("Покинуть комнату")).clicked() {
                            self.net.send(NetCmd::LeaveRoom);
                        }
                    });
                });
            });

        // Левая панель: мои настройки + участники
        let mut input_device_changed = false;
        let mut output_device_changed = false;
        let mut latency_changed = false;
        let mut refresh_devices = false;
        egui::Panel::left("left_room")
            .default_size(300.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 12)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    Self::heading(ui, "Мой звук");
                    ui.add_space(6.0);
                    if let Some(err) = &self.audio_error {
                        ui.colored_label(theme::RED, err);
                    }

                    ui.horizontal(|ui| {
                        Self::muted(ui, "Вход в эфир");
                        let btn = if self.muted {
                            Self::btn_danger("выключен")
                        } else {
                            Self::btn_neutral("включён")
                        };
                        if ui.add(btn).clicked() {
                            self.muted = !self.muted;
                            if let Some(e) = &self.engine {
                                e.set_muted(self.muted);
                            }
                            self.net.send(NetCmd::SetMuted(self.muted));
                        }
                    });

                    ui.add_space(4.0);
                    Self::muted(ui, "Громкость входа");
                    if ui
                        .add(egui::Slider::new(&mut self.input_gain, 0.0..=2.0))
                        .changed()
                    {
                        if let Some(e) = &self.engine {
                            e.set_input_gain(self.input_gain);
                        }
                        self.net.send(NetCmd::SetGain(self.input_gain));
                    }

                    ui.add_space(4.0);
                    Self::muted(ui, "Уровень входа");
                    ui.add(
                        egui::ProgressBar::new(self.input_level)
                            .desired_width(ui.available_width())
                            .fill(theme::ACCENT)
                            .show_percentage(),
                    );

                    ui.add_space(6.0);
                    if ui
                        .checkbox(&mut self.monitor, "Слышать свой вход (мониторинг)")
                        .changed()
                    {
                        if let Some(e) = &self.engine {
                            e.set_monitor_enabled(self.monitor);
                        }
                    }
                    Self::muted(
                        ui,
                        "По умолчанию выключен, чтобы не было эха и самовозбуждения.",
                    );

                    ui.add_space(8.0);
                    if Self::device_combo(
                        ui,
                        "Вход звуковой карты (прямой захват)",
                        &self.input_devices,
                        &mut self.settings.input_device,
                    ) {
                        input_device_changed = true;
                    }
                    Self::muted(
                        ui,
                        "Line In, драйверная пара или Stereo Mix — если Windows показывает их как входы.",
                    );
                    if let Some(info) = self.engine.as_ref().and_then(|e| e.capture_info()) {
                        Self::muted(
                            ui,
                            &format!(
                                "Открыт: {} · {} Гц · {} кан.",
                                info.device_name, info.sample_rate, info.channels
                            ),
                        );
                    }
                    if let Some(t) = self.engine.as_ref().and_then(|e| e.capture_telemetry()) {
                        let requested = t
                            .requested_frames
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "драйвер".to_string());
                        let callback = match (t.last_callback_frames, t.last_callback_ms) {
                            (Some(frames), Some(ms)) => format!("{frames} кадров · {ms:.1} мс"),
                            _ => "ожидание данных".to_string(),
                        };
                        Self::muted(
                            ui,
                            &format!(
                                "Вход: запрошено {requested}; callback {callback}; переполнения {} · сетевые дропы {}",
                                t.ring_overflows, t.outgoing_drops
                            ),
                        );
                    }
                    if Self::device_combo(
                        ui,
                        "Устройство воспроизведения",
                        &self.output_devices,
                        &mut self.settings.output_device,
                    ) {
                        output_device_changed = true;
                    }
                    if let Some(t) = self.engine.as_ref().and_then(|e| e.playback_telemetry()) {
                        let requested = t
                            .requested_frames
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "драйвер".to_string());
                        let callback = match (t.last_callback_frames, t.last_callback_ms) {
                            (Some(frames), Some(ms)) => format!("{frames} кадров · {ms:.1} мс"),
                            _ => "ожидание данных".to_string(),
                        };
                        Self::muted(
                            ui,
                            &format!(
                                "Выход: запрошено {requested}; callback {callback}; ошибки потока {}",
                                t.stream_errors
                            ),
                        );
                    }

                    ui.add_space(6.0);
                    Self::muted(ui, "Профиль задержки");
                    let latency_before = self.settings.latency;
                    egui::ComboBox::from_id_salt("audio-latency-profile")
                        .selected_text(match self.settings.latency {
                            LatencyMode::Auto => "Авто — низкая",
                            LatencyMode::Low => "Минимальная — тестировать",
                            LatencyMode::Stable => "Стабильная",
                        })
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.settings.latency,
                                LatencyMode::Auto,
                                "Авто — низкая",
                            );
                            ui.selectable_value(
                                &mut self.settings.latency,
                                LatencyMode::Low,
                                "Минимальная — тестировать",
                            );
                            ui.selectable_value(
                                &mut self.settings.latency,
                                LatencyMode::Stable,
                                "Стабильная",
                            );
                        });
                    latency_changed = self.settings.latency != latency_before;
                    Self::muted(
                        ui,
                        "Авто пробует 240 кадров, затем 480 и режим драйвера. Минимальная начинает с 64: при треске выберите Стабильную.",
                    );
                    Self::muted(
                        ui,
                        "Callback — измеренный блок WASAPI, не полная задержка карты, сети и акустики.",
                    );
                    if ui.button("Обновить список устройств").clicked() {
                        refresh_devices = true;
                    }
                    Self::muted(
                        ui,
                        "WASAPI output loopback не поддерживается: выберите реальный вход, а не устройство вывода.",
                    );

                    ui.add_space(14.0);
                    Self::heading(ui, "Участники");
                    ui.add_space(6.0);

                    let ids: Vec<UserId> = self.order.clone();
                    let mut gain_updates: Vec<(UserId, f32)> = Vec::new();
                    for id in ids {
                        let Some(p) = self.participants.get(&id).cloned() else { continue };
                        let is_me = self.me.as_ref().map(|m| m.user_id) == Some(id);
                        let level = self.levels.get(&id).copied().unwrap_or(0.0);
                        let gain = self.remote_gains.get(&id).copied().unwrap_or(1.0);
                        Self::card().show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let color = if p.muted { theme::RED } else { theme::GREEN };
                                Self::status_dot(ui, color);
                                ui.label(
                                    egui::RichText::new(&p.display_name)
                                        .strong()
                                        .color(theme::TEXT),
                                );
                                if is_me {
                                    ui.label(
                                        egui::RichText::new("(вы)")
                                            .size(12.0)
                                            .color(theme::MUTED),
                                    );
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::ProgressBar::new(level)
                                        .desired_width(90.0)
                                        .fill(theme::ACCENT),
                                );
                                if !is_me {
                                    let mut g = gain;
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut g, 0.0..=1.5)
                                                .show_value(false),
                                        )
                                        .changed()
                                    {
                                        gain_updates.push((id, g));
                                    }
                                }
                            });
                        });
                        ui.add_space(6.0);
                    }
                    for (id, g) in gain_updates {
                        self.remote_gains.insert(id, g);
                        if let Some(e) = &self.engine {
                            e.set_remote_gain(&id, g);
                        }
                    }
                });
            });

        if refresh_devices {
            if let Some(e) = &self.engine {
                self.input_devices = e.input_devices();
                self.output_devices = e.output_devices();
            }
        }
        if input_device_changed {
            self.settings.save();
            if let (Some(e), Some(tx)) = (&mut self.engine, &self.audio_tx) {
                match e.start_capture(
                    self.settings.input_device.as_deref(),
                    tx.clone(),
                    self.settings.latency.into(),
                ) {
                    Ok(()) => {
                        if let Some(info) = e.capture_info() {
                            self.status = format!(
                                "Выбран вход: {} · {} Гц · {} кан.",
                                info.device_name, info.sample_rate, info.channels
                            );
                        }
                    }
                    Err(err) => self.status = format!("Захват звука: {err}"),
                }
            }
        }
        if output_device_changed {
            self.settings.save();
            if let Some(e) = &mut self.engine {
                if let Err(err) = e.start_playback(
                    self.settings.output_device.as_deref(),
                    self.settings.latency.into(),
                ) {
                    self.status = format!("Вывод звука: {err}");
                }
            }
        }
        if latency_changed {
            self.settings.save();
            self.start_audio();
            self.status = "Профиль задержки применён: вход и вывод перезапущены".to_string();
        }

        // Центральная панель: видео, семплер/лупер, чат
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    Self::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.ui_video_panel(ui);
                    });
                    ui.add_space(10.0);
                    Self::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.ui_sampler_panel(ui);
                    });
                    ui.add_space(10.0);
                    Self::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.ui_looper_panel(ui);
                    });
                    ui.add_space(10.0);
                    Self::card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.ui_chat_panel(ui);
                    });
                    ui.add_space(10.0);
                });
            });
    }

    fn ui_video_panel(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, "Видео");
        ui.add_space(4.0);
        let phase = self.camera.as_ref().map(|c| c.phase());
        let enabled = self.camera_enabled;
        let mut toggle = false;
        let mut retry = false;
        ui.horizontal(|ui| {
            let label = if enabled {
                "Выключить камеру"
            } else {
                "Включить камеру"
            };
            if ui.add(Self::btn_neutral(label)).clicked() {
                toggle = true;
            }
            if matches!(phase, Some(video::CameraPhase::Failed(_)))
                && ui.add(Self::btn_neutral("Повторить")).clicked()
            {
                retry = true;
            }
        });
        if toggle {
            self.set_camera_enabled(!enabled);
        }
        if retry {
            self.retry_camera();
        }
        Self::muted(ui, self.camera_status_line());
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            // Собственная камера
            ui.vertical(|ui| {
                Self::muted(ui, "Вы");
                match &self.own_tex {
                    Some(t) => {
                        ui.image((t.id(), egui::vec2(160.0, 120.0)));
                    }
                    None => {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(160.0, 120.0), egui::Sense::hover());
                        ui.painter().rect(
                            rect,
                            egui::CornerRadius::same(8),
                            theme::INPUT_BG,
                            egui::Stroke::new(1.0, theme::CARD_BORDER),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            self.camera_placeholder(),
                            egui::FontId::proportional(12.0),
                            theme::MUTED,
                        );
                    }
                }
            });
            // Участники
            let ids: Vec<UserId> = self.order.clone();
            for id in ids {
                if self.me.as_ref().map(|m| m.user_id) == Some(id) {
                    continue;
                }
                let name = self
                    .participants
                    .get(&id)
                    .map(|p| p.display_name.clone())
                    .unwrap_or_else(|| "участник".to_string());
                let tex = self
                    .remote_tex
                    .get(&id)
                    .map(|t| (t.id(), t.resolution_vec2()));
                ui.vertical(|ui| {
                    Self::muted(ui, name);
                    match tex {
                        Some((tid, _sz)) => {
                            ui.image((tid, egui::vec2(160.0, 120.0)));
                        }
                        None => {
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(160.0, 120.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect(
                                rect,
                                egui::CornerRadius::same(8),
                                theme::INPUT_BG,
                                egui::Stroke::new(1.0, theme::CARD_BORDER),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                });
            }
        });
    }

    fn ui_sampler_panel(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, "Семплер");
        ui.add_space(4.0);
        let mut trigger: Option<usize> = None;
        let mut load: Option<usize> = None;
        egui::Grid::new("sampler_grid")
            .num_columns(4)
            .show(ui, |ui| {
                for i in 0..self.bus.sampler.pads.len() {
                    let pad = &mut self.bus.sampler.pads[i];
                    ui.vertical(|ui| {
                        let loaded = pad.is_loaded();
                        let label = if loaded {
                            pad.label.clone()
                        } else {
                            format!("{} (пусто)", pad.label)
                        };
                        let btn = egui::Button::new(egui::RichText::new(label).color(if loaded {
                            theme::TEXT
                        } else {
                            theme::MUTED
                        }))
                        .fill(theme::BTN_NEUTRAL)
                        .stroke(egui::Stroke::new(
                            1.0,
                            if loaded {
                                theme::ACCENT
                            } else {
                                theme::BTN_NEUTRAL_BORDER
                            },
                        ))
                        .corner_radius(egui::CornerRadius::same(8))
                        .min_size(egui::vec2(140.0, 42.0));
                        if ui.add(btn).clicked() {
                            trigger = Some(i);
                        }
                        ui.horizontal(|ui| {
                            if ui.small_button("загрузить").clicked() {
                                load = Some(i);
                            }
                            ui.add_sized(
                                [64.0, 18.0],
                                egui::Slider::new(&mut pad.volume, 0.0..=1.5).show_value(false),
                            );
                        });
                    });
                    if i % 4 == 3 {
                        ui.end_row();
                    }
                }
            });
        if let Some(i) = trigger {
            self.bus.sampler.trigger(i);
        }
        if let Some(i) = load {
            let file = rfd::FileDialog::new()
                .add_filter("Аудио", &["wav", "wave", "mp3"])
                .pick_file();
            if let Some(path) = file {
                match self.bus.sampler.load(i, &path) {
                    Ok(name) => self.status = format!("Пэд {}: загружен «{}»", i + 1, name),
                    Err(e) => self.status = format!("Не удалось загрузить сэмпл: {e}"),
                }
            }
        }
    }

    fn ui_looper_panel(&mut self, ui: &mut egui::Ui) {
        use crate::looper::RecordSource;
        Self::heading(ui, "Лупер");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let rec_btn = if self.bus.looper.recording {
                Self::btn_neutral("■ Стоп запись")
            } else {
                Self::btn_danger("● Запись")
            };
            if ui.add(rec_btn).clicked() {
                if self.bus.looper.recording {
                    self.bus.looper.stop_record();
                    self.stop_input_tap();
                } else {
                    self.bus.looper.start_record();
                    if self.bus.looper.source == RecordSource::Input {
                        self.start_input_tap();
                    }
                }
            }
            let play_label = if self.bus.looper.playing {
                "Пауза"
            } else {
                "Пуск"
            };
            if ui
                .add_enabled(self.bus.looper.has_loop(), Self::btn_neutral(play_label))
                .clicked()
            {
                self.bus.looper.toggle_play();
            }
            if ui
                .add_enabled(self.bus.looper.has_loop(), Self::btn_neutral("Очистить"))
                .clicked()
            {
                self.bus.looper.clear();
            }
            ui.label(
                egui::RichText::new(self.bus.looper.status())
                    .size(12.5)
                    .color(theme::MUTED),
            );
        });
        ui.horizontal(|ui| {
            Self::muted(ui, "Источник записи:");
            ui.selectable_value(
                &mut self.bus.looper.source,
                RecordSource::Input,
                "С выбранного входа (line-in / Stereo Mix)",
            );
            ui.selectable_value(
                &mut self.bus.looper.source,
                RecordSource::Bus,
                "С шины (семплер/луп)",
            );
        });
        Self::muted(
            ui,
            "Запись с входа берёт только сигнал выбранного устройства, без дублирования семплера и лупа.",
        );
    }

    /// Подписаться на tap входного PCM (лупер пишет «с входа»).
    fn start_input_tap(&mut self) {
        if let Some(e) = &self.engine {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            e.set_input_tap(Some(tx));
            self.tap_rx = Some(rx);
        }
    }

    /// Отписаться от tap входного PCM.
    fn stop_input_tap(&mut self) {
        if let Some(e) = &self.engine {
            e.set_input_tap(None);
        }
        self.tap_rx = None;
    }

    fn ui_chat_panel(&mut self, ui: &mut egui::Ui) {
        Self::heading(ui, "Чат");
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("chat_scroll")
            .max_height(160.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for (t, name, text) in &self.chat {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            egui::RichText::new(format!("[{t}] {name}:"))
                                .size(12.5)
                                .color(theme::MUTED),
                        );
                        ui.label(egui::RichText::new(text).size(12.5).color(theme::TEXT));
                    });
                }
            });
        ui.add_space(6.0);
        let mut send = false;
        ui.horizontal(|ui| {
            // Ширина поля — вся строка минус кнопка «Отправить» и отступы.
            let w = (ui.available_width() - 120.0).max(120.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.chat_input)
                    .hint_text("Сообщение…")
                    .desired_width(w)
                    .margin(egui::Margin::symmetric(10, 8)),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                send = true;
            }
            if ui.add(Self::btn_primary("Отправить")).clicked() {
                send = true;
            }
        });
        if send {
            let text = self.chat_input.trim().to_string();
            if !text.is_empty() {
                self.net.send(NetCmd::Chat(text));
                self.chat_input.clear();
            }
        }
    }

    fn device_combo(
        ui: &mut egui::Ui,
        label: &str,
        devices: &[jam_audio::DeviceInfo],
        selected: &mut Option<String>,
    ) -> bool {
        let mut changed = false;
        let current = selected
            .clone()
            .unwrap_or_else(|| "По умолчанию".to_string());
        egui::ComboBox::from_label(label)
            .selected_text(current)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(selected.is_none(), "По умолчанию")
                    .clicked()
                {
                    *selected = None;
                    changed = true;
                }
                for d in devices {
                    let name = d.name.clone();
                    let sel = selected.as_deref() == Some(name.as_str());
                    let suffix = if d.is_default {
                        " (по умолчанию)"
                    } else {
                        ""
                    };
                    if ui
                        .selectable_label(sel, format!("{name}{suffix}"))
                        .clicked()
                    {
                        *selected = Some(name);
                        changed = true;
                    }
                }
            });
        changed
    }
}

impl eframe::App for JamApp {
    /// Не-UI логика: сетевые события, аудиошина, телеметрия, камера.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Some(e) = self.net.try_recv() {
            self.handle_event(ctx, e);
        }
        self.sync_camera();
        self.pump_audio_bus();
        self.poll_levels();
        self.pump_camera(ctx);

        let delay = if self.screen == Screen::Room { 5 } else { 50 };
        ctx.request_repaint_after(Duration::from_millis(delay));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        match self.screen {
            Screen::Login => self.ui_login(ui),
            Screen::Rooms => self.ui_rooms(ui),
            Screen::Room => self.ui_room(ui),
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.settings.save();
    }
}

/// unix-секунды → "ЧЧ:ММ" (МСК, UTC+3).
fn fmt_time(at: i64) -> String {
    let t = (at + 3 * 3600).rem_euclid(86_400);
    format!("{:02}:{:02}", t / 3600, (t / 60) % 60)
}
