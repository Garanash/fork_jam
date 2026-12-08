//! Управляющий WebSocket-канал комнаты: JSON-сообщения ClientMsg/ServerMsg.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use futures_util::{SinkExt, StreamExt};
use jam_core::{ClientMsg, Participant, ServerMsg};
use serde::Deserialize;
use tokio::sync::broadcast;

use crate::auth;
use crate::error::AppError;
use crate::rooms::Room;
use crate::AppState;

#[derive(Deserialize)]
pub struct WsQuery {
    pub token: String,
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// GET /ws/room/{id}?token=<jwt> — вход в управляющий канал комнаты.
pub async fn ws_handler(
    State(state): State<AppState>,
    Path(room_id): Path<uuid::Uuid>,
    Query(q): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<axum::response::Response, AppError> {
    // Авторизация по JWT из query-параметра (WS не умеет заголовки в браузере/десктопе).
    let claims = auth::verify_token(&state.config.jwt_secret, &q.token)?;
    let row = crate::db::find_by_id(&state.db, &claims.sub)
        .await?
        .ok_or_else(|| AppError::unauthorized("пользователь не найден"))?;
    let user_id = uuid::Uuid::parse_str(&row.id)
        .map_err(|e| AppError::internal(format!("битый UUID в БД: {e}")))?;

    let room = state
        .rooms
        .get(&room_id)
        .map(|r| Arc::clone(r.value()))
        .ok_or_else(|| AppError::not_found("комната не найдена"))?;
    crate::rooms::authorize_ws(&state, &room, user_id).await?;

    let display_name = row.display_name.clone();
    let media_port = state.config.media_port;
    Ok(ws.on_upgrade(move |socket| {
        handle_socket(socket, state, room, user_id, display_name, media_port)
    }))
}

async fn handle_socket(
    socket: WebSocket,
    _state: AppState,
    room: Arc<Room>,
    user_id: jam_core::UserId,
    display_name: String,
    media_port: u16,
) {
    // Повторный вход: вытесняем старую сессию этого пользователя.
    if room.participants.len() >= room.max_participants && !room.participants.contains_key(&user_id)
    {
        let mut socket = socket;
        let _ = send_json(
            &mut socket,
            &ServerMsg::Error {
                message: "комната заполнена".to_string(),
            },
        )
        .await;
        return;
    }

    let participant = Participant {
        user_id,
        display_name: display_name.clone(),
        muted: false,
        gain: 1.0,
    };
    room.participants.insert(user_id, participant.clone());

    // Подписка до отправки снапшота — не теряем сообщения между join и welcome.
    let mut rx = room.tx.subscribe();

    let (mut sender, mut receiver) = socket.split();

    // Welcome + снапшот участников.
    let welcome = ServerMsg::Welcome {
        room: room.info(),
        you: participant.clone(),
        media_port,
    };
    let snapshot = ServerMsg::Participants {
        list: room
            .participants
            .iter()
            .map(|e| e.value().clone())
            .collect(),
    };
    if sender
        .send(Message::Text(
            serde_json::to_string(&welcome).unwrap().into(),
        ))
        .await
        .is_err()
        || sender
            .send(Message::Text(
                serde_json::to_string(&snapshot).unwrap().into(),
            ))
            .await
            .is_err()
    {
        room.participants.remove(&user_id);
        return;
    }

    // Всем остальным — ParticipantJoined.
    let _ = room.tx.send(ServerMsg::ParticipantJoined {
        participant: participant.clone(),
    });
    tracing::info!(room_id = %room.id, %user_id, name = %display_name, "участник вошёл в комнату");

    // Задача-пересыльщик: broadcast комнаты -> этот WebSocket.
    let fwd = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    let text = serde_json::to_string(&msg).unwrap();
                    if sender.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    let text = serde_json::to_string(&ServerMsg::Error {
                        message: format!("пропущено сообщений: {n}"),
                    })
                    .unwrap();
                    if sender.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // Приём сообщений клиента.
    let mut leave = false;
    while let Some(item) = receiver.next().await {
        let msg = match item {
            Ok(m) => m,
            Err(_) => break, // транспортная ошибка — считаем отключением
        };
        match msg {
            Message::Text(text) => match serde_json::from_str::<ClientMsg>(&text) {
                Ok(client_msg) => {
                    if handle_client_msg(&room, user_id, &display_name, client_msg) {
                        leave = true;
                        break;
                    }
                }
                Err(_) => {
                    let _ = room.tx.send(ServerMsg::Error {
                        message: format!("неизвестное сообщение от {user_id}"),
                    });
                }
            },
            Message::Ping(_) | Message::Pong(_) => {} // axum сам отвечает на ping
            Message::Close(_) => break,
            Message::Binary(_) => {} // управляющий канал — только JSON
        }
    }
    let _ = leave;

    // Отключение: убираем участника и оповещаем остальных.
    room.participants.remove(&user_id);
    let _ = room.tx.send(ServerMsg::ParticipantLeft { user_id });
    fwd.abort();
    tracing::info!(room_id = %room.id, %user_id, "участник покинул комнату");
}

/// Обработать ClientMsg. Возвращает true, если надо завершать соединение (Leave).
fn handle_client_msg(
    room: &Arc<Room>,
    user_id: jam_core::UserId,
    display_name: &str,
    msg: ClientMsg,
) -> bool {
    match msg {
        ClientMsg::Chat { text } => {
            let _ = room.tx.send(ServerMsg::Chat {
                from: user_id,
                from_name: display_name.to_string(),
                text,
                at: unix_now(),
            });
            false
        }
        ClientMsg::SetGain { gain } => {
            let gain = gain.clamp(0.0, 1.0);
            if let Some(mut p) = room.participants.get_mut(&user_id) {
                p.gain = gain;
            }
            false
        }
        ClientMsg::SetMuted { muted } => {
            if let Some(mut p) = room.participants.get_mut(&user_id) {
                p.muted = muted;
            }
            let _ = room.tx.send(ServerMsg::ParticipantState { user_id, muted });
            false
        }
        ClientMsg::Leave => true,
    }
}

async fn send_json(socket: &mut WebSocket, msg: &ServerMsg) -> Result<(), axum::Error> {
    socket
        .send(Message::Text(serde_json::to_string(msg).unwrap().into()))
        .await
}
