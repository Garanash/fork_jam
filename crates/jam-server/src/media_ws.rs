//! WebSocket→UDP мост медиа для клиентов без прямого доступа к UDP.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use jam_core::packet::{MediaKind, MediaPacket};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

use crate::auth;
use crate::error::AppError;
use crate::relay::RelayTable;
use crate::ws::WsQuery;
use crate::AppState;

const HELLO_INTERVAL: Duration = Duration::from_secs(5);
/// При переполнении новые пакеты отбрасываются: очередь не накапливает задержку.
/// Не более ~60 мс аудио в очереди: при перегрузке лучше потерять устаревший
/// пакет, чем накапливать слышимое отставание от других участников.
const OUTBOUND_QUEUE_CAPACITY: usize = 12;
const MAX_AUDIO_PAYLOAD: usize = 1024;
const MAX_VIDEO_PAYLOAD: usize = 1300;
const UDP_BUFFER_SIZE: usize = 64 * 1024;

/// GET /ws/media/{id}?token=<jwt> — медиа-мост для активного участника комнаты.
pub async fn ws_handler(
    State(state): State<AppState>,
    Path(room_id): Path<uuid::Uuid>,
    Query(q): Query<WsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let claims = auth::verify_token(&state.config.jwt_secret, &q.token)?;
    let row = crate::db::find_by_id(&state.db, &claims.sub)
        .await?
        .ok_or_else(|| AppError::unauthorized("пользователь не найден"))?;
    let user_id = uuid::Uuid::parse_str(&row.id)
        .map_err(|e| AppError::internal(format!("битый UUID в БД: {e}")))?;

    let is_active_participant = {
        let room = state
            .rooms
            .get(&room_id)
            .ok_or_else(|| AppError::not_found("комната не найдена"))?;
        room.participants.contains_key(&user_id)
    };
    if !is_active_participant {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "медиа-канал доступен только активному участнику комнаты",
        ));
    }

    Ok(ws.on_upgrade(move |socket| handle_socket(socket, state, room_id, user_id)))
}

async fn handle_socket(
    socket: WebSocket,
    state: AppState,
    room_id: uuid::Uuid,
    user_id: uuid::Uuid,
) {
    let udp = match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await {
        Ok(socket) => socket,
        Err(error) => {
            tracing::warn!(%room_id, %user_id, %error, "не удалось создать UDP-сокет медиа-моста");
            return;
        }
    };
    let relay_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, state.config.media_port));
    if let Err(error) = udp.connect(relay_addr).await {
        tracing::warn!(%room_id, %user_id, %error, "не удалось подключить UDP-сокет медиа-моста");
        return;
    }
    let local_addr = match udp.local_addr() {
        Ok(addr) => addr,
        Err(error) => {
            tracing::warn!(%room_id, %user_id, %error, "не удалось получить адрес UDP-сокета медиа-моста");
            return;
        }
    };
    let _relay_cleanup = RelayCleanupGuard {
        relay: state.relay.clone(),
        key: (room_id, user_id),
        local_addr,
    };

    let hello = hello_packet(room_id, user_id);
    if let Err(error) = udp.send(&hello).await {
        tracing::warn!(%room_id, %user_id, %error, "не удалось отправить начальный Hello медиа-моста");
        return;
    }

    tracing::info!(%room_id, %user_id, %local_addr, "медиа-мост подключён");

    let (mut ws_sender, mut ws_receiver) = socket.split();
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<Bytes>(OUTBOUND_QUEUE_CAPACITY);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        while let Some(packet) = outbound_rx.recv().await {
            if let Err(error) = ws_sender.send(Message::Binary(packet)).await {
                tracing::debug!(%room_id, %user_id, %error, "WebSocket медиа-моста закрыт при отправке");
                break;
            }
        }
    });

    let mut hello_timer = tokio::time::interval_at(Instant::now() + HELLO_INTERVAL, HELLO_INTERVAL);
    hello_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut udp_buf = vec![0u8; UDP_BUFFER_SIZE];

    loop {
        tokio::select! {
            item = ws_receiver.next() => {
                match item {
                    Some(Ok(Message::Binary(raw))) => {
                        if let Err(reason) = validate_client_packet(&raw, room_id, user_id) {
                            tracing::debug!(%room_id, %user_id, ?reason, "отброшен медиа-пакет из WebSocket");
                            continue;
                        }
                        if let Err(error) = udp.send(&raw).await {
                            tracing::warn!(%room_id, %user_id, %error, "ошибка отправки UDP медиа-мостом");
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Text(_))) => {
                        tracing::debug!(%room_id, %user_id, "текстовое сообщение в медиа-канале проигнорировано");
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Err(error)) => {
                        tracing::debug!(%room_id, %user_id, %error, "ошибка чтения WebSocket медиа-моста");
                        break;
                    }
                }
            }
            received = udp.recv(&mut udp_buf) => {
                let n = match received {
                    Ok(n) => n,
                    Err(error) => {
                        tracing::warn!(%room_id, %user_id, %error, "ошибка чтения UDP медиа-мостом");
                        break;
                    }
                };
                let raw = &udp_buf[..n];
                let packet = match MediaPacket::decode(raw) {
                    Ok(packet) => packet,
                    Err(error) => {
                        tracing::trace!(%room_id, %user_id, %error, "отброшен битый UDP-пакет медиа-моста");
                        continue;
                    }
                };
                if !should_forward_to_ws(&packet, room_id, user_id) {
                    tracing::trace!(%room_id, %user_id, "отброшен чужой или собственный UDP-пакет медиа-моста");
                    continue;
                }
                match outbound_tx.try_send(Bytes::copy_from_slice(raw)) {
                    Ok(()) => {}
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        tracing::trace!(%room_id, %user_id, "очередь медиа-моста переполнена, пакет отброшен");
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                }
            }
            _ = hello_timer.tick() => {
                if let Err(error) = udp.send(&hello).await {
                    tracing::warn!(%room_id, %user_id, %error, "ошибка периодического Hello медиа-моста");
                    break;
                }
            }
            result = tasks.join_next() => {
                if let Some(Err(error)) = result {
                    tracing::debug!(%room_id, %user_id, %error, "задача отправки медиа-моста завершилась с ошибкой");
                }
                break;
            }
        }
    }

    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    tracing::info!(%room_id, %user_id, %local_addr, "медиа-мост отключён");
}

fn hello_packet(room_id: uuid::Uuid, user_id: uuid::Uuid) -> Bytes {
    MediaPacket {
        kind: MediaKind::Hello,
        room_id,
        user_id,
        seq: 0,
        timestamp_us: 0,
        payload: Bytes::new(),
    }
    .encode()
    .freeze()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PacketRejection {
    Malformed,
    UnsupportedKind,
    WrongRoom,
    WrongUser,
    PayloadTooLarge,
}

fn payload_limit(kind: MediaKind) -> Option<usize> {
    match kind {
        MediaKind::Audio => Some(MAX_AUDIO_PAYLOAD),
        MediaKind::Video => Some(MAX_VIDEO_PAYLOAD),
        MediaKind::Hello => None,
    }
}

fn validate_client_packet(
    raw: &[u8],
    expected_room: uuid::Uuid,
    expected_user: uuid::Uuid,
) -> Result<(), PacketRejection> {
    let packet = MediaPacket::decode(raw).map_err(|_| PacketRejection::Malformed)?;
    if packet.room_id != expected_room {
        return Err(PacketRejection::WrongRoom);
    }
    if packet.user_id != expected_user {
        return Err(PacketRejection::WrongUser);
    }
    let limit = payload_limit(packet.kind).ok_or(PacketRejection::UnsupportedKind)?;
    if packet.payload.len() > limit {
        return Err(PacketRejection::PayloadTooLarge);
    }
    Ok(())
}

fn should_forward_to_ws(
    packet: &MediaPacket,
    expected_room: uuid::Uuid,
    own_user: uuid::Uuid,
) -> bool {
    packet.room_id == expected_room
        && packet.user_id != own_user
        && payload_limit(packet.kind).is_some_and(|limit| packet.payload.len() <= limit)
}

/// Удаляет регистрацию только если релей всё ещё указывает на этот UDP-сокет.
struct RelayCleanupGuard {
    relay: RelayTable,
    key: (uuid::Uuid, uuid::Uuid),
    local_addr: SocketAddr,
}

impl Drop for RelayCleanupGuard {
    fn drop(&mut self) {
        self.relay
            .remove_if(&self.key, |_, address| *address == self.local_addr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(kind: MediaKind, room_id: uuid::Uuid, user_id: uuid::Uuid, size: usize) -> Bytes {
        MediaPacket {
            kind,
            room_id,
            user_id,
            seq: 7,
            timestamp_us: 123,
            payload: Bytes::from(vec![42; size]),
        }
        .encode()
        .freeze()
    }

    #[test]
    fn client_packet_accepts_audio_and_video_at_limits() {
        let room_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        for (kind, limit) in [
            (MediaKind::Audio, MAX_AUDIO_PAYLOAD),
            (MediaKind::Video, MAX_VIDEO_PAYLOAD),
        ] {
            let raw = packet(kind, room_id, user_id, limit);
            assert_eq!(validate_client_packet(&raw, room_id, user_id), Ok(()));
        }
    }

    #[test]
    fn client_packet_rejects_spoofing_bad_kind_and_oversize() {
        let room_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let other_id = uuid::Uuid::new_v4();

        assert_eq!(
            validate_client_packet(b"not-a-packet", room_id, user_id),
            Err(PacketRejection::Malformed)
        );
        assert_eq!(
            validate_client_packet(
                &packet(MediaKind::Hello, room_id, user_id, 0),
                room_id,
                user_id
            ),
            Err(PacketRejection::UnsupportedKind)
        );
        assert_eq!(
            validate_client_packet(
                &packet(MediaKind::Audio, other_id, user_id, 1),
                room_id,
                user_id
            ),
            Err(PacketRejection::WrongRoom)
        );
        assert_eq!(
            validate_client_packet(
                &packet(MediaKind::Audio, room_id, other_id, 1),
                room_id,
                user_id
            ),
            Err(PacketRejection::WrongUser)
        );
        assert_eq!(
            validate_client_packet(
                &packet(MediaKind::Audio, room_id, user_id, MAX_AUDIO_PAYLOAD + 1),
                room_id,
                user_id,
            ),
            Err(PacketRejection::PayloadTooLarge)
        );
        assert_eq!(
            validate_client_packet(
                &packet(MediaKind::Video, room_id, user_id, MAX_VIDEO_PAYLOAD + 1),
                room_id,
                user_id,
            ),
            Err(PacketRejection::PayloadTooLarge)
        );
    }

    #[test]
    fn udp_forwarding_filters_room_sender_kind_and_size() {
        let room_id = uuid::Uuid::new_v4();
        let user_id = uuid::Uuid::new_v4();
        let other_user = uuid::Uuid::new_v4();
        let other_room = uuid::Uuid::new_v4();

        for raw in [
            packet(MediaKind::Audio, other_room, other_user, 1),
            packet(MediaKind::Audio, room_id, user_id, 1),
            packet(MediaKind::Hello, room_id, other_user, 0),
            packet(MediaKind::Audio, room_id, other_user, MAX_AUDIO_PAYLOAD + 1),
            packet(MediaKind::Video, room_id, other_user, MAX_VIDEO_PAYLOAD + 1),
        ] {
            let decoded = MediaPacket::decode(&raw).unwrap();
            assert!(!should_forward_to_ws(&decoded, room_id, user_id));
        }
        let valid = MediaPacket::decode(&packet(MediaKind::Audio, room_id, other_user, 1)).unwrap();
        assert!(should_forward_to_ws(&valid, room_id, user_id));
    }

    #[test]
    fn relay_cleanup_does_not_remove_newer_registration() {
        let relay = RelayTable::default();
        let key = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let old_addr: SocketAddr = "127.0.0.1:20001".parse().unwrap();
        let new_addr: SocketAddr = "127.0.0.1:20002".parse().unwrap();

        relay.insert(key, old_addr);
        drop(RelayCleanupGuard {
            relay: relay.clone(),
            key,
            local_addr: old_addr,
        });
        assert!(relay.get(&key).is_none());

        relay.insert(key, new_addr);
        drop(RelayCleanupGuard {
            relay: relay.clone(),
            key,
            local_addr: old_addr,
        });
        assert_eq!(relay.get(&key).map(|entry| *entry.value()), Some(new_addr));
    }
}
