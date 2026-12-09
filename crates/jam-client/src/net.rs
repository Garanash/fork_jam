//! Сетевой слой: REST (reqwest), управляющий WebSocket (tokio-tungstenite),
//! медиа по UDP (tokio UdpSocket, формат jam_core::MediaPacket).
//!
//! Всё крутится на фоновом tokio-runtime; UI общается с сетевым менеджером
//! через два unbounded-канала: команды (NetCmd) и события (NetEvent).

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use jam_core::{
    AuthResponse, ClientMsg, CreateRoomRequest, LoginRequest, MediaKind, MediaPacket, Participant,
    RegisterRequest, RoomId, RoomInfo, ServerMsg, UserId,
};
use tokio::net::UdpSocket;
use tokio::sync::mpsc::{unbounded_channel, Receiver, UnboundedReceiver, UnboundedSender};
use tokio::sync::Mutex;
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::Message;

/// Приёмник Opus-кадров от jam-audio. Канал ограничен несколькими кадрами:
/// при сетевом stall устаревший звук отбрасывается, а не накапливается.
pub type AudioSource = Arc<Mutex<Receiver<Bytes>>>;

/// Прямой приёмник входящего Opus в аудиодвижок, минуя UI-поток и рендеринг видео.
pub type AudioSink = Arc<dyn Fn(UserId, u32, Bytes) + Send + Sync + 'static>;
type SharedAudioSink = Arc<RwLock<Option<AudioSink>>>;

/// Команды от UI к сетевому менеджеру.
pub enum NetCmd {
    /// Восстановить сессию из сохранённого токена (без повторного логина).
    RestoreSession {
        server: String,
        token: String,
    },
    Register {
        server: String,
        username: String,
        password: String,
    },
    Login {
        server: String,
        username: String,
        password: String,
    },
    /// Проверить токен, введённый вручную (OAuth-флоу).
    LoginWithToken {
        server: String,
        token: String,
    },
    /// Сбросить токен (выход из аккаунта).
    Logout,
    ListRooms,
    CreateRoom {
        name: String,
        max_participants: Option<usize>,
    },
    JoinRoom {
        room_id: RoomId,
    },
    LeaveRoom,
    Chat(String),
    SetMuted(bool),
    SetGain(f32),
    /// JPEG-кадр с локальной камеры для отправки участникам.
    SendVideo(Bytes),
    /// Источник Opus-кадров (канал из jam_audio::AudioEngine::start_capture).
    SetAudioSource(AudioSource),
    /// Назначить прямой приёмник сетевого звука без промежуточной UI-очереди.
    SetAudioSink(Option<AudioSink>),
}

/// События от сетевого менеджера к UI.
#[derive(Debug)]
#[allow(dead_code)] // часть полей/вариантов — публичный контракт на будущее (Info, Chat.from)
pub enum NetEvent {
    AuthOk {
        token: String,
        profile: jam_core::UserProfile,
    },
    /// Введённый вручную токен (OAuth) прошёл проверку.
    TokenAccepted {
        token: String,
    },
    /// Токен недействителен (401) — нужно залогиниться заново.
    Unauthorized,
    Error(String),
    Info(String),
    Rooms(Vec<RoomInfo>),
    RoomCreated(RoomInfo),
    JoinedRoom {
        room: RoomInfo,
        you: Participant,
    },
    RoomClosed(String),
    LeftRoom,
    Participants(Vec<Participant>),
    ParticipantJoined(Participant),
    ParticipantLeft(UserId),
    ParticipantState {
        user_id: UserId,
        muted: bool,
    },
    Chat {
        from: UserId,
        from_name: String,
        text: String,
        at: i64,
    },
    /// Входящий JPEG-кадр от участника.
    RemoteVideo {
        user_id: UserId,
        jpeg: Bytes,
    },
}

/// Хэндл сетевого менеджера, живёт в UI-потоке.
pub struct NetHandle {
    cmd_tx: UnboundedSender<NetCmd>,
    evt_rx: UnboundedReceiver<NetEvent>,
}

impl NetHandle {
    pub fn spawn(rt: &tokio::runtime::Handle) -> Self {
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (evt_tx, evt_rx) = unbounded_channel();
        rt.spawn(manager_main(cmd_rx, evt_tx));
        Self { cmd_tx, evt_rx }
    }

    pub fn send(&self, cmd: NetCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Неблокирующий приём событий (вызывается из eframe update).
    pub fn try_recv(&mut self) -> Option<NetEvent> {
        self.evt_rx.try_recv().ok()
    }
}

/// Активная сессия комнаты: WS + UDP таски.
struct Session {
    ws_tx: UnboundedSender<String>,
    udp: Arc<UdpSocket>,
    room_id: RoomId,
    user_id: UserId,
    t0: Instant,
    tasks: Vec<AbortHandle>,
}

/// Внутренние сообщения (например, «комната подключена, вот сессия»).
enum InternalMsg {
    SessionEstablished(Session),
}

struct Manager {
    http: reqwest::Client,
    server: String,
    token: Option<String>,
    session: Option<Session>,
    audio_rx: Option<AudioSource>,
    audio_sink: SharedAudioSink,
    /// Таск, вычитывающий аудиоканал вхолостую, пока мы вне комнаты,
    /// чтобы буфер захвата не рос бесконечно.
    drain: Option<AbortHandle>,
    /// Пользователь хочет быть в комнате (защита от гонки Join/Leave).
    want_room: bool,
    seq_video: u32,
    internal_tx: UnboundedSender<InternalMsg>,
    internal_rx: UnboundedReceiver<InternalMsg>,
    evt: UnboundedSender<NetEvent>,
}

async fn manager_main(cmd_rx: UnboundedReceiver<NetCmd>, evt: UnboundedSender<NetEvent>) {
    let (internal_tx, internal_rx) = unbounded_channel();
    let http = reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let mut m = Manager {
        http,
        server: "http://127.0.0.1:8080".to_string(),
        token: None,
        session: None,
        audio_rx: None,
        audio_sink: Arc::new(RwLock::new(None)),
        drain: None,
        want_room: false,
        seq_video: 0,
        internal_tx,
        internal_rx,
        evt,
        // cmd_rx забираем ниже
    };
    m.run(cmd_rx).await;
}

impl Manager {
    async fn run(&mut self, mut cmd_rx: UnboundedReceiver<NetCmd>) {
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(cmd) => self.handle_cmd(cmd).await,
                    None => break,
                },
                msg = self.internal_rx.recv() => match msg {
                    Some(InternalMsg::SessionEstablished(s)) => {
                        self.stop_drain();
                        if let Some(old) = self.session.replace(s) {
                            for h in &old.tasks {
                                h.abort();
                            }
                        }
                        // Пока шло подключение, пользователь уже вышел — гасим сессию.
                        if !self.want_room {
                            if let Some(s) = self.session.take() {
                                for h in &s.tasks {
                                    h.abort();
                                }
                            }
                            self.start_drain();
                        }
                    }
                    None => {}
                },
            }
        }
    }

    fn evt(&self, e: NetEvent) {
        let _ = self.evt.send(e);
    }

    fn stop_drain(&mut self) {
        if let Some(h) = self.drain.take() {
            h.abort();
        }
    }

    fn start_drain(&mut self) {
        if self.drain.is_none() {
            if let Some(rx) = &self.audio_rx {
                let rx = rx.clone();
                let h = tokio::spawn(async move {
                    loop {
                        let frame = { rx.lock().await.recv().await };
                        if frame.is_none() {
                            break;
                        }
                    }
                })
                .abort_handle();
                self.drain = Some(h);
            }
        }
    }

    async fn handle_cmd(&mut self, cmd: NetCmd) {
        match cmd {
            NetCmd::RestoreSession { server, token } => {
                self.server = normalize_server(&server);
                self.token = Some(token);
            }
            NetCmd::Register {
                server,
                username,
                password,
            } => {
                self.server = normalize_server(&server);
                let http = self.http.clone();
                let url = format!("{}/auth/register", self.server);
                let evt = self.evt.clone();
                tokio::spawn(async move {
                    let body = RegisterRequest {
                        username,
                        password,
                        display_name: None,
                    };
                    match rest_post::<_, AuthResponse>(&http, &url, &body, None).await {
                        Ok(r) => {
                            let _ = evt.send(NetEvent::AuthOk {
                                token: r.token,
                                profile: r.user,
                            });
                        }
                        Err(e) => {
                            let _ =
                                evt.send(NetEvent::Error(format!("Регистрация: {}", e.message())));
                        }
                    }
                });
            }
            NetCmd::Login {
                server,
                username,
                password,
            } => {
                self.server = normalize_server(&server);
                let http = self.http.clone();
                let url = format!("{}/auth/login", self.server);
                let evt = self.evt.clone();
                tokio::spawn(async move {
                    let body = LoginRequest { username, password };
                    match rest_post::<_, AuthResponse>(&http, &url, &body, None).await {
                        Ok(r) => {
                            let _ = evt.send(NetEvent::AuthOk {
                                token: r.token,
                                profile: r.user,
                            });
                        }
                        Err(e) => {
                            let _ = evt.send(NetEvent::Error(format!("Вход: {}", e.message())));
                        }
                    }
                });
            }
            NetCmd::LoginWithToken { server, token } => {
                self.server = normalize_server(&server);
                self.token = Some(token.clone());
                // Проверяем токен, запрашивая список комнат.
                let http = self.http.clone();
                let url = format!("{}/rooms", self.server);
                let evt = self.evt.clone();
                tokio::spawn(async move {
                    match rest_get::<Vec<RoomInfo>>(&http, &url, Some(&token)).await {
                        Ok(rooms) => {
                            let _ = evt.send(NetEvent::TokenAccepted { token });
                            let _ = evt.send(NetEvent::Rooms(rooms));
                        }
                        Err(RestError::Unauthorized) => {
                            let _ = evt.send(NetEvent::Unauthorized);
                        }
                        Err(e) => {
                            let _ = evt
                                .send(NetEvent::Error(format!("Проверка токена: {}", e.message())));
                        }
                    }
                });
            }
            NetCmd::Logout => {
                self.leave_room_internal().await;
                self.token = None;
            }
            NetCmd::ListRooms => {
                let Some(token) = self.token.clone() else {
                    self.evt(NetEvent::Unauthorized);
                    return;
                };
                let http = self.http.clone();
                let url = format!("{}/rooms", self.server);
                let evt = self.evt.clone();
                tokio::spawn(async move {
                    match rest_get::<Vec<RoomInfo>>(&http, &url, Some(&token)).await {
                        Ok(rooms) => {
                            let _ = evt.send(NetEvent::Rooms(rooms));
                        }
                        Err(RestError::Unauthorized) => {
                            let _ = evt.send(NetEvent::Unauthorized);
                        }
                        Err(e) => {
                            let _ = evt
                                .send(NetEvent::Error(format!("Список комнат: {}", e.message())));
                        }
                    }
                });
            }
            NetCmd::CreateRoom {
                name,
                max_participants,
            } => {
                let Some(token) = self.token.clone() else {
                    self.evt(NetEvent::Unauthorized);
                    return;
                };
                let http = self.http.clone();
                let url = format!("{}/rooms", self.server);
                let evt = self.evt.clone();
                tokio::spawn(async move {
                    let body = CreateRoomRequest {
                        name,
                        max_participants,
                        password: None,
                    };
                    match rest_post::<_, RoomInfo>(&http, &url, &body, Some(&token)).await {
                        Ok(room) => {
                            let _ = evt.send(NetEvent::RoomCreated(room));
                        }
                        Err(RestError::Unauthorized) => {
                            let _ = evt.send(NetEvent::Unauthorized);
                        }
                        Err(e) => {
                            let _ = evt.send(NetEvent::Error(format!(
                                "Создание комнаты: {}",
                                e.message()
                            )));
                        }
                    }
                });
            }
            NetCmd::JoinRoom { room_id } => {
                let Some(token) = self.token.clone() else {
                    self.evt(NetEvent::Unauthorized);
                    return;
                };
                self.leave_room_internal().await;
                let server = self.server.clone();
                let evt = self.evt.clone();
                let internal = self.internal_tx.clone();
                let audio_rx = self.audio_rx.clone();
                let audio_sink = self.audio_sink.clone();
                self.want_room = true;
                tokio::spawn(join_room(
                    server, token, room_id, evt, internal, audio_rx, audio_sink,
                ));
            }
            NetCmd::LeaveRoom => {
                self.want_room = false;
                self.leave_room_internal().await;
                self.evt(NetEvent::LeftRoom);
            }
            NetCmd::Chat(text) => {
                self.ws_send(ClientMsg::Chat { text });
            }
            NetCmd::SetMuted(muted) => {
                self.ws_send(ClientMsg::SetMuted { muted });
            }
            NetCmd::SetGain(gain) => {
                self.ws_send(ClientMsg::SetGain { gain });
            }
            NetCmd::SendVideo(jpeg) => {
                if let Some(s) = &self.session {
                    self.seq_video = self.seq_video.wrapping_add(1);
                    let pkt = MediaPacket {
                        kind: MediaKind::Video,
                        room_id: s.room_id,
                        user_id: s.user_id,
                        seq: self.seq_video,
                        timestamp_us: s.t0.elapsed().as_micros() as u64,
                        payload: jpeg,
                    };
                    let buf = pkt.encode();
                    let _ = s.udp.send(&buf).await;
                }
            }
            NetCmd::SetAudioSource(rx) => {
                self.stop_drain();
                self.audio_rx = Some(rx);
                if self.session.is_none() {
                    self.start_drain();
                }
            }
            NetCmd::SetAudioSink(sink) => {
                *self.audio_sink.write().unwrap_or_else(|e| e.into_inner()) = sink;
            }
        }
    }

    fn ws_send(&self, msg: ClientMsg) {
        if let Some(s) = &self.session {
            if let Ok(json) = serde_json::to_string(&msg) {
                let _ = s.ws_tx.send(json);
            }
        }
    }

    async fn leave_room_internal(&mut self) {
        if let Some(s) = self.session.take() {
            if let Ok(json) = serde_json::to_string(&ClientMsg::Leave) {
                let _ = s.ws_tx.send(json);
            }
            for h in &s.tasks {
                h.abort();
            }
        }
        self.start_drain();
    }
}

fn normalize_server(s: &str) -> String {
    let s = s.trim().trim_end_matches('/');
    if s.is_empty() {
        "http://127.0.0.1:8080".to_string()
    } else {
        s.to_string()
    }
}

/// ws(s):// URL управляющего канала комнаты.
fn ws_url(server: &str, room_id: RoomId, token: &str) -> String {
    let base = server
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    format!("{base}/ws/room/{room_id}?token={token}")
}

/// Хост сервера для UDP (без схемы и порта REST).
fn server_host(server: &str) -> String {
    reqwest::Url::parse(server)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

// ---------- REST helpers ----------

enum RestError {
    Unauthorized,
    Other(String),
}

impl RestError {
    fn message(&self) -> String {
        match self {
            RestError::Unauthorized => "требуется вход".to_string(),
            RestError::Other(m) => m.clone(),
        }
    }
}

async fn rest_get<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<T, RestError> {
    let mut req = http.get(url);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    finish(req).await
}

async fn rest_post<B: serde::Serialize, T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    body: &B,
    token: Option<&str>,
) -> Result<T, RestError> {
    let mut req = http.post(url).json(body);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    finish(req).await
}

async fn finish<T: serde::de::DeserializeOwned>(
    req: reqwest::RequestBuilder,
) -> Result<T, RestError> {
    let resp = req
        .send()
        .await
        .map_err(|e| RestError::Other(format!("нет связи: {e}")))?;
    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(RestError::Unauthorized);
    }
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(RestError::Other(format!("HTTP {status}: {text}")));
    }
    resp.json::<T>()
        .await
        .map_err(|e| RestError::Other(format!("неверный ответ сервера: {e}")))
}

// ---------- Вход в комнату: WS + UDP ----------

async fn join_room(
    server: String,
    token: String,
    room_id: RoomId,
    evt: UnboundedSender<NetEvent>,
    internal: UnboundedSender<InternalMsg>,
    audio_rx: Option<AudioSource>,
    audio_sink: SharedAudioSink,
) {
    let url = ws_url(&server, room_id, &token);
    let (ws, _resp) = match tokio_tungstenite::connect_async(&url).await {
        Ok(v) => v,
        Err(e) => {
            let _ = evt.send(NetEvent::Error(format!(
                "Не удалось войти в комнату (WS): {e}"
            )));
            return;
        }
    };
    let (mut write, mut read) = ws.split();

    // Писатель WS: JSON-команды из канала.
    let (ws_tx, mut ws_rx) = unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(txt) = ws_rx.recv().await {
            if write.send(Message::text(txt)).await.is_err() {
                break;
            }
        }
    });
    let mut tasks = vec![writer.abort_handle()];

    // Ждём Welcome (сервер шлёт его первым при входе).
    let welcome = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(msg) = read.next().await {
            match msg {
                Ok(Message::Text(t)) => {
                    if let Ok(sm) = serde_json::from_str::<ServerMsg>(&t) {
                        if matches!(sm, ServerMsg::Welcome { .. }) {
                            return Some(sm);
                        }
                        forward_server_msg(sm, &evt);
                    }
                }
                Ok(Message::Binary(b)) => {
                    if let Ok(sm) = serde_json::from_slice::<ServerMsg>(&b) {
                        if matches!(sm, ServerMsg::Welcome { .. }) {
                            return Some(sm);
                        }
                        forward_server_msg(sm, &evt);
                    }
                }
                Ok(Message::Close(_)) => return None,
                Err(_) => return None,
                _ => {}
            }
        }
        None
    })
    .await;

    let Some(ServerMsg::Welcome {
        room,
        you,
        media_port,
    }) = welcome.ok().flatten()
    else {
        let _ = evt.send(NetEvent::Error(
            "Сервер не подтвердил вход в комнату (таймаут Welcome)".to_string(),
        ));
        for h in &tasks {
            h.abort();
        }
        return;
    };

    let user_id = you.user_id;
    let _ = evt.send(NetEvent::JoinedRoom {
        room: room.clone(),
        you,
    });

    // UDP-сокет для медиа.
    let udp = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(e) => {
            let _ = evt.send(NetEvent::Error(format!("UDP bind: {e}")));
            for h in &tasks {
                h.abort();
            }
            return;
        }
    };
    let host = server_host(&server);
    let peer = format!("{host}:{media_port}");
    if let Err(e) = udp.connect(&peer).await {
        let _ = evt.send(NetEvent::Error(format!("UDP connect {peer}: {e}")));
        for h in &tasks {
            h.abort();
        }
        return;
    }
    let udp = Arc::new(udp);
    let t0 = Instant::now();

    let hello = MediaPacket {
        kind: MediaKind::Hello,
        room_id,
        user_id,
        seq: 0,
        timestamp_us: 0,
        payload: Bytes::new(),
    }
    .encode();
    let _ = udp.send(&hello).await;

    // Keepalive: Hello каждые 5 секунд.
    let ka = {
        let udp = udp.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(5));
            loop {
                iv.tick().await;
                let pkt = MediaPacket {
                    kind: MediaKind::Hello,
                    room_id,
                    user_id,
                    seq: 0,
                    timestamp_us: t0.elapsed().as_micros() as u64,
                    payload: Bytes::new(),
                };
                if udp.send(&pkt.encode()).await.is_err() {
                    break;
                }
            }
        })
        .abort_handle()
    };
    tasks.push(ka);

    // Таск B: приём медиа-пакетов.
    let recv_task = {
        let udp = udp.clone();
        let evt = evt.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                match udp.recv(&mut buf).await {
                    Ok(n) => {
                        let Ok(pkt) = MediaPacket::decode(&buf[..n]) else {
                            continue;
                        };
                        if pkt.user_id == user_id {
                            continue; // собственное эхо не нужно
                        }
                        match pkt.kind {
                            MediaKind::Audio => {
                                let sink =
                                    audio_sink.read().unwrap_or_else(|e| e.into_inner()).clone();
                                if let Some(sink) = sink {
                                    sink(pkt.user_id, pkt.seq, pkt.payload);
                                }
                            }
                            MediaKind::Video => {
                                let _ = evt.send(NetEvent::RemoteVideo {
                                    user_id: pkt.user_id,
                                    jpeg: pkt.payload,
                                });
                            }
                            MediaKind::Hello => {}
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .abort_handle()
    };
    tasks.push(recv_task);

    // Таск A: отправка Opus-кадров из канала jam-audio.
    if let Some(rx) = audio_rx {
        let audio_task = {
            let udp = udp.clone();
            tokio::spawn(async move {
                let mut seq: u32 = 0;
                loop {
                    let frame = { rx.lock().await.recv().await };
                    let Some(frame) = frame else { break };
                    seq = seq.wrapping_add(1);
                    let pkt = MediaPacket {
                        kind: MediaKind::Audio,
                        room_id,
                        user_id,
                        seq,
                        timestamp_us: t0.elapsed().as_micros() as u64,
                        payload: frame,
                    };
                    if udp.send(&pkt.encode()).await.is_err() {
                        break;
                    }
                }
            })
            .abort_handle()
        };
        tasks.push(audio_task);
    }

    // Читатель WS: пересылает ServerMsg в UI до конца соединения.
    let reader_evt = evt.clone();
    let reader = tokio::spawn(async move {
        while let Some(msg) = read.next().await {
            match msg {
                Ok(Message::Text(t)) => {
                    if let Ok(sm) = serde_json::from_str::<ServerMsg>(&t) {
                        forward_server_msg(sm, &reader_evt);
                    }
                }
                Ok(Message::Binary(b)) => {
                    if let Ok(sm) = serde_json::from_slice::<ServerMsg>(&b) {
                        forward_server_msg(sm, &reader_evt);
                    }
                }
                Ok(Message::Close(_)) => break,
                Err(e) => {
                    let _ = reader_evt.send(NetEvent::Error(format!("WS: {e}")));
                    break;
                }
                _ => {}
            }
        }
        let _ = reader_evt.send(NetEvent::RoomClosed(
            "Соединение с комнатой закрыто".to_string(),
        ));
    });
    tasks.push(reader.abort_handle());

    let session = Session {
        ws_tx,
        udp,
        room_id,
        user_id,
        t0,
        tasks,
    };
    let _ = internal.send(InternalMsg::SessionEstablished(session));
}

fn forward_server_msg(sm: ServerMsg, evt: &UnboundedSender<NetEvent>) {
    let e = match sm {
        ServerMsg::Welcome { .. } => return, // обрабатывается при входе
        ServerMsg::ParticipantJoined { participant } => NetEvent::ParticipantJoined(participant),
        ServerMsg::ParticipantLeft { user_id } => NetEvent::ParticipantLeft(user_id),
        ServerMsg::Participants { list } => NetEvent::Participants(list),
        ServerMsg::Chat {
            from,
            from_name,
            text,
            at,
        } => NetEvent::Chat {
            from,
            from_name,
            text,
            at,
        },
        ServerMsg::ParticipantState { user_id, muted } => {
            NetEvent::ParticipantState { user_id, muted }
        }
        ServerMsg::Error { message } => NetEvent::Error(format!("Сервер: {message}")),
    };
    let _ = evt.send(e);
}
