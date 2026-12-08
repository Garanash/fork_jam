//! Сквозной тест: живой сервер + два клиента-«бота».
//!
//! Сценарий: регистрация двух пользователей → создание комнаты → вход обоих
//! по WebSocket → регистрация UDP-адресов (Hello) → релея аудио-кадра от
//! одного участника другому → текстовый чат → аудио через WebSocket→UDP мост.

use std::process::{Child, Command};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use jam_core::{
    ClientMsg, CreateRoomRequest, MediaKind, MediaPacket, RegisterRequest, RoomInfo, ServerMsg,
};
use tokio::net::UdpSocket;
use tokio::time::{sleep, timeout};

const HTTP_PORT: u16 = 18081;
const MEDIA_PORT: u16 = 19001;
const T: Duration = Duration::from_secs(10);

struct ServerGuard(Child);
impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start_server() -> ServerGuard {
    let db_path = std::env::temp_dir().join(format!("jamspace-e2e-{}.db", uuid::Uuid::new_v4()));
    let child = Command::new(env!("CARGO_BIN_EXE_jam-server"))
        .env("JAM_HTTP_PORT", HTTP_PORT.to_string())
        .env("JAM_MEDIA_PORT", MEDIA_PORT.to_string())
        .env("JAM_DB_PATH", &db_path)
        .env("JAM_SECRET", "e2e-secret")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("запуск jam-server");
    let guard = ServerGuard(child);

    // Ждём готовности HTTP (на /rooms без токена сервер отвечает 401).
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{HTTP_PORT}/rooms");
    let mut ready = false;
    for _ in 0..100 {
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
                ready = true;
                break;
            }
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(ready, "сервер не поднялся за 10 с");
    guard
}

async fn register(client: &reqwest::Client, username: &str) -> (String, jam_core::UserProfile) {
    let resp = client
        .post(format!("http://127.0.0.1:{HTTP_PORT}/auth/register"))
        .json(&RegisterRequest {
            username: username.into(),
            password: "secret-pass-123".into(),
            display_name: Some(username.into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::CREATED,
        "register {username}"
    );
    let auth: jam_core::AuthResponse = resp.json().await.unwrap();
    assert!(!auth.token.is_empty());
    (auth.token, auth.user)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_two_users_room_chat_and_audio_relay() {
    let _server = start_server().await;
    let client = reqwest::Client::new();

    // 1. Регистрация двух пользователей + логин первого повторно.
    let (token_a, user_a) = register(&client, "alice-e2e").await;
    let (token_b, _user_b) = register(&client, "bob-e2e").await;

    let login = client
        .post(format!("http://127.0.0.1:{HTTP_PORT}/auth/login"))
        .json(&jam_core::LoginRequest {
            username: "alice-e2e".into(),
            password: "secret-pass-123".into(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), reqwest::StatusCode::OK);

    // 2. Создание комнаты.
    let resp = client
        .post(format!("http://127.0.0.1:{HTTP_PORT}/rooms"))
        .bearer_auth(&token_a)
        .json(&CreateRoomRequest {
            name: "Репетиция".into(),
            max_participants: Some(8),
            password: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let room: RoomInfo = resp.json().await.unwrap();

    // Список комнат содержит созданную.
    let rooms: Vec<RoomInfo> = client
        .get(format!("http://127.0.0.1:{HTTP_PORT}/rooms"))
        .bearer_auth(&token_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(rooms.iter().any(|r| r.id == room.id));

    // 3. Оба входят по WS.
    let ws_url = |token: &str| {
        format!(
            "ws://127.0.0.1:{HTTP_PORT}/ws/room/{}?token={token}",
            room.id
        )
    };
    let (mut ws_a, _) = timeout(T, tokio_tungstenite::connect_async(ws_url(&token_a)))
        .await
        .unwrap()
        .unwrap();
    let (mut ws_b, _) = timeout(T, tokio_tungstenite::connect_async(ws_url(&token_b)))
        .await
        .unwrap()
        .unwrap();

    // Читаем сообщения, пока не получим Welcome; возвращаем media_port.
    async fn read_welcome(
        ws: &mut (impl StreamExt<
            Item = Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + Unpin),
    ) -> u16 {
        loop {
            let msg = timeout(T, ws.next()).await.unwrap().unwrap().unwrap();
            if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
                let parsed: ServerMsg = serde_json::from_str(&text).unwrap();
                if let ServerMsg::Welcome { media_port, .. } = parsed {
                    return media_port;
                }
            }
        }
    }
    let port_a = read_welcome(&mut ws_a).await;
    let port_b = read_welcome(&mut ws_b).await;
    assert_eq!(port_a, MEDIA_PORT);
    assert_eq!(port_b, MEDIA_PORT);

    // A должен увидеть вход B (ParticipantJoined).
    timeout(T, async {
        loop {
            let msg = ws_a.next().await.unwrap().unwrap();
            if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
                let parsed: ServerMsg = serde_json::from_str(&text).unwrap();
                if let ServerMsg::ParticipantJoined { participant } = parsed {
                    // Сервер шлёт ParticipantJoined всем, включая собственный вход A —
                    // ждём именно вход bob.
                    if participant.display_name == "bob-e2e" {
                        return;
                    }
                }
            }
        }
    })
    .await
    .expect("alice не увидела вход bob");

    // 4. UDP: оба шлют Hello (регистрация адреса на релее), затем B шлёт аудио.
    let udp_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay = format!("127.0.0.1:{MEDIA_PORT}");

    let hello = |uid: uuid::Uuid| MediaPacket {
        kind: MediaKind::Hello,
        room_id: room.id,
        user_id: uid,
        seq: 0,
        timestamp_us: 0,
        payload: Bytes::new(),
    };
    // Нужен user_id B — берём из профиля: регистрировали bob вторым.
    // Проще: парсим из WS-снапшота A? Используем Participants после входа B.
    // Но у нас уже есть user_a; для B получим профиль через повторный запрос? —
    // Берём из чата ниже не надо: user id B известен из register.
    // (register вернул user_b; мы его отбросили — достанем заново через login.)
    let login_b = client
        .post(format!("http://127.0.0.1:{HTTP_PORT}/auth/login"))
        .json(&jam_core::LoginRequest {
            username: "bob-e2e".into(),
            password: "secret-pass-123".into(),
        })
        .send()
        .await
        .unwrap();
    let auth_b: jam_core::AuthResponse = login_b.json().await.unwrap();
    let user_b_id = auth_b.user.id;

    udp_a
        .send_to(&hello(user_a.id).encode(), &relay)
        .await
        .unwrap();
    udp_b
        .send_to(&hello(user_b_id).encode(), &relay)
        .await
        .unwrap();
    // Даём релею обработать Hello.
    sleep(Duration::from_millis(300)).await;

    let audio = MediaPacket {
        kind: MediaKind::Audio,
        room_id: room.id,
        user_id: user_b_id,
        seq: 1,
        timestamp_us: 12345,
        payload: Bytes::from_static(b"fake-opus-frame"),
    };
    udp_b.send_to(&audio.encode(), &relay).await.unwrap();

    // A получает ровно этот кадр.
    let mut buf = [0u8; 2048];
    let (n, _from) = timeout(T, udp_a.recv_from(&mut buf))
        .await
        .expect("alice не получила аудио-кадр")
        .unwrap();
    let got = MediaPacket::decode(&buf[..n]).unwrap();
    assert_eq!(got.kind, MediaKind::Audio);
    assert_eq!(got.user_id, user_b_id);
    assert_eq!(&got.payload[..], b"fake-opus-frame");

    // B НЕ должен получать собственный кадр обратно (проверяем тишиной 500 мс).
    let echo = timeout(Duration::from_millis(500), udp_b.recv_from(&mut buf)).await;
    assert!(echo.is_err(), "отправитель получил свой кадр обратно");

    // 5. Чат: B отправляет, A получает.
    let chat = serde_json::to_string(&ClientMsg::Chat {
        text: "Привет, репетируем!".into(),
    })
    .unwrap();
    ws_b.send(tokio_tungstenite::tungstenite::Message::Text(chat.into()))
        .await
        .unwrap();
    timeout(T, async {
        loop {
            let msg = ws_a.next().await.unwrap().unwrap();
            if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
                let parsed: ServerMsg = serde_json::from_str(&text).unwrap();
                if let ServerMsg::Chat {
                    text, from_name, ..
                } = parsed
                {
                    assert_eq!(text, "Привет, репетируем!");
                    assert_eq!(from_name, "bob-e2e");
                    return;
                }
            }
        }
    })
    .await
    .expect("alice не получила сообщение чата");

    // 6. WebSocket→UDP медиа-мост: оба участника уже вошли в комнату выше.
    let media_ws_url = |token: &str| {
        format!(
            "ws://127.0.0.1:{HTTP_PORT}/ws/media/{}?token={token}",
            room.id
        )
    };
    let (mut media_a, _) = timeout(T, tokio_tungstenite::connect_async(media_ws_url(&token_a)))
        .await
        .unwrap()
        .unwrap();
    let (mut media_b, _) = timeout(T, tokio_tungstenite::connect_async(media_ws_url(&token_b)))
        .await
        .unwrap()
        .unwrap();
    // on_upgrade отправляет начальный Hello; ждём регистрации обоих UDP-адресов.
    sleep(Duration::from_millis(300)).await;

    let bridged_audio = MediaPacket {
        kind: MediaKind::Audio,
        room_id: room.id,
        user_id: user_a.id,
        seq: 99,
        timestamp_us: 54321,
        payload: Bytes::from_static(b"websocket-opus-frame"),
    };
    media_a
        .send(tokio_tungstenite::tungstenite::Message::Binary(
            bridged_audio.encode().freeze(),
        ))
        .await
        .unwrap();

    let bridged = timeout(T, async {
        loop {
            match media_b.next().await.unwrap().unwrap() {
                tokio_tungstenite::tungstenite::Message::Binary(raw) => return raw,
                _ => {}
            }
        }
    })
    .await
    .expect("bob не получил аудио через медиа-мост");
    let bridged = MediaPacket::decode(&bridged).unwrap();
    assert_eq!(bridged.kind, MediaKind::Audio);
    assert_eq!(bridged.room_id, room.id);
    assert_eq!(bridged.user_id, user_a.id);
    assert_eq!(bridged.seq, 99);
    assert_eq!(&bridged.payload[..], b"websocket-opus-frame");

    // Отправитель не получает собственный пакет обратно через мост.
    let media_echo = timeout(Duration::from_millis(500), media_a.next()).await;
    assert!(media_echo.is_err(), "медиа-мост вернул собственный кадр");

    // JWT сам по себе недостаточен: нужно активное участие через /ws/room.
    let (outsider_token, _) = register(&client, "charlie-e2e").await;
    let outsider_error = match tokio_tungstenite::connect_async(media_ws_url(&outsider_token)).await
    {
        Err(error) => error,
        Ok(_) => panic!("посторонний пользователь смог открыть медиа-канал"),
    };
    match outsider_error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status().as_u16(), 403);
        }
        other => panic!("неожиданная ошибка подключения постороннего: {other}"),
    }

    // В защищённой комнате посторонний не может открыть ни управляющий, ни медиа WS.
    let protected = client
        .post(format!("http://127.0.0.1:{HTTP_PORT}/rooms"))
        .bearer_auth(&token_a)
        .json(&CreateRoomRequest {
            name: "Закрытая репетиция".into(),
            max_participants: None,
            password: Some("room-secret".into()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(protected.status(), reqwest::StatusCode::CREATED);
    let protected: RoomInfo = protected.json().await.unwrap();
    assert!(protected.password_protected);

    for path in ["room", "media"] {
        let url = format!(
            "ws://127.0.0.1:{HTTP_PORT}/ws/{path}/{}?token={outsider_token}",
            protected.id
        );
        let error = match tokio_tungstenite::connect_async(url).await {
            Err(error) => error,
            Ok(_) => panic!("посторонний пользователь смог открыть {path} WebSocket"),
        };
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status().as_u16(), 403);
            }
            other => panic!("неожиданная ошибка подключения постороннего: {other}"),
        }
    }
}
