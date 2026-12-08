//! Бинарный формат UDP медиа-пакетов.
//!
//! Аудио и видео ходят по UDP через сервер-релей (минимальная задержка,
//! нет проблем с NAT). Потери пакетов компенсируются на приёмнике (PLC Opus
//! для аудио, пропуск кадра для видео) — повторная передача не нужна.

use bytes::{Buf, BufMut, Bytes, BytesMut};
use thiserror::Error;

/// Магия протокола — 4 байта "JAM1" (версия формата — последний символ).
pub const MAGIC: [u8; 4] = *b"JAM1";

/// Тип полезной нагрузки пакета.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MediaKind {
    /// Пакет-метка (keepalive + регистрация UDP-адреса клиента на сервере).
    Hello = 0,
    /// Аудио: один Opus-кадр (5 мс, 48 кГц).
    Audio = 1,
    /// Видео: один JPEG-кадр (низкий приоритет, ограниченный FPS).
    Video = 2,
}

impl MediaKind {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hello),
            1 => Some(Self::Audio),
            2 => Some(Self::Video),
            _ => None,
        }
    }
}

/// Медиа-пакет. Заголовок фиксированный, 27 байт:
/// magic(4) | kind(1) | room_id(16) | user_id(16→seq?) — см. encode().
///
/// Фактическая раскладка:
/// ```text
///  0..4   magic "JAM1"
///  4      kind (u8)
///  5..21  room_id (UUID, 16 байт)
/// 21..37  user_id (UUID, 16 байт)
/// 37..41  seq (u32 BE) — порядковый номер, для джиттер-буфера
/// 41..49  timestamp (u64 BE, мкс) — метка захвата, для синхронизации
/// 49..    payload
/// ```
#[derive(Debug, Clone)]
pub struct MediaPacket {
    pub kind: MediaKind,
    pub room_id: crate::RoomId,
    pub user_id: crate::UserId,
    pub seq: u32,
    /// Метка времени захвата в микросекундах (монотонные часы отправителя).
    pub timestamp_us: u64,
    pub payload: Bytes,
}

pub const HEADER_LEN: usize = 4 + 1 + 16 + 16 + 4 + 8;

#[derive(Debug, Error)]
pub enum PacketError {
    #[error("пакет короче заголовка")]
    TooShort,
    #[error("неверная магия протокола")]
    BadMagic,
    #[error("неизвестный тип пакета")]
    BadKind,
}

impl MediaPacket {
    pub fn encode(&self) -> BytesMut {
        let mut buf = BytesMut::with_capacity(HEADER_LEN + self.payload.len());
        buf.put_slice(&MAGIC);
        buf.put_u8(self.kind as u8);
        buf.put_slice(self.room_id.as_bytes());
        buf.put_slice(self.user_id.as_bytes());
        buf.put_u32(self.seq);
        buf.put_u64(self.timestamp_us);
        buf.put_slice(&self.payload);
        buf
    }

    pub fn decode(mut buf: &[u8]) -> Result<Self, PacketError> {
        if buf.len() < HEADER_LEN {
            return Err(PacketError::TooShort);
        }
        if buf[..4] != MAGIC {
            return Err(PacketError::BadMagic);
        }
        buf.advance(4);
        let kind = MediaKind::from_u8(buf.get_u8()).ok_or(PacketError::BadKind)?;
        let mut room = [0u8; 16];
        buf.copy_to_slice(&mut room);
        let mut user = [0u8; 16];
        buf.copy_to_slice(&mut user);
        let seq = buf.get_u32();
        let timestamp_us = buf.get_u64();
        let payload = Bytes::copy_from_slice(buf);
        Ok(Self {
            kind,
            room_id: uuid::Uuid::from_bytes(room),
            user_id: uuid::Uuid::from_bytes(user),
            seq,
            timestamp_us,
            payload,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let p = MediaPacket {
            kind: MediaKind::Audio,
            room_id: uuid::Uuid::new_v4(),
            user_id: uuid::Uuid::new_v4(),
            seq: 42,
            timestamp_us: 123_456_789,
            payload: Bytes::from_static(b"opus-bytes"),
        };
        let enc = p.encode();
        let dec = MediaPacket::decode(&enc).unwrap();
        assert_eq!(dec.kind, MediaKind::Audio);
        assert_eq!(dec.seq, 42);
        assert_eq!(dec.timestamp_us, 123_456_789);
        assert_eq!(&dec.payload[..], b"opus-bytes");
    }
}
