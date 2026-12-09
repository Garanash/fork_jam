//! UDP медиа-релей: один сокет, минимум копирований, fan-out по комнате.

use std::net::SocketAddr;
use std::sync::Arc;

use dashmap::DashMap;
use jam_core::packet::{MediaKind, MediaPacket};
use tokio::net::UdpSocket;

use crate::rooms::RoomStore;

/// Таблица релея: (room_id, user_id) -> UDP-адрес клиента.
/// Заполняется по Hello-пакетам клиентов.
pub type RelayTable = Arc<DashMap<(jam_core::RoomId, jam_core::UserId), SocketAddr>>;

/// Запустить UDP-релей на порту `media_port`. Работает бесконечно; ошибки
/// отдельных пакетов только логируются (релей не должен падать из-за мусора).
pub async fn run(media_port: u16, rooms: RoomStore, table: RelayTable) -> anyhow::Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", media_port)).await?;
    tracing::info!(port = media_port, "UDP медиа-релей слушает");

    let mut buf = vec![0u8; 64 * 1024];
    let mut targets: Vec<SocketAddr> = Vec::with_capacity(8);
    loop {
        let (n, src) = socket.recv_from(&mut buf).await?;
        let raw = &buf[..n];

        let pkt = match MediaPacket::decode(raw) {
            Ok(p) => p,
            Err(e) => {
                tracing::trace!(%src, error = %e, "отброшен битый UDP-пакет");
                continue;
            }
        };

        // Комната должна существовать — иначе пакет не релеим.
        if !rooms.contains_key(&pkt.room_id) {
            tracing::trace!(%src, room_id = %pkt.room_id, "пакет для несуществующей комнаты");
            continue;
        }

        match pkt.kind {
            MediaKind::Hello => {
                // Нельзя зарегистрировать адрес без активного управляющего WS.
                let is_active = rooms
                    .get(&pkt.room_id)
                    .is_some_and(|room| room.participants.contains_key(&pkt.user_id));
                if !is_active {
                    tracing::trace!(%src, room_id = %pkt.room_id, user_id = %pkt.user_id, "Hello постороннего участника отброшен");
                    continue;
                }
                // Регистрация/обновление адреса клиента (и keepalive).
                let key = (pkt.room_id, pkt.user_id);
                if table.get(&key).map(|a| *a) != Some(src) {
                    table.insert(key, src);
                    tracing::debug!(%src, room_id = %pkt.room_id, user_id = %pkt.user_id, "зарегистрирован UDP-адрес");
                }
            }
            MediaKind::Audio | MediaKind::Video => {
                // Медиа принимается только с адреса, зарегистрированного через Hello.
                let key = (pkt.room_id, pkt.user_id);
                if table.get(&key).map(|address| *address) != Some(src) {
                    tracing::trace!(%src, room_id = %pkt.room_id, user_id = %pkt.user_id, "медиа с незарегистрированного UDP-адреса отброшено");
                    continue;
                }
                // Fan-out сырых байтов всем известным участникам комнаты,
                // кроме отправителя. Без перекодирования — zero-copy ретрансляция.
                // Не ждём готовности сокета: для live-звука свежий пакет лучше,
                // чем очередь устаревших пакетов за медленным видео.
                targets.clear();
                targets.extend(
                    table
                        .iter()
                        .filter(|e| e.key().0 == pkt.room_id && e.key().1 != pkt.user_id)
                        .map(|e| *e.value()),
                );
                for &dst in &targets {
                    if let Err(e) = socket.try_send_to(raw, dst) {
                        tracing::trace!(%dst, error = %e, "UDP-пакет отброшен без ожидания сокета");
                    }
                }
            }
        }
    }
}
