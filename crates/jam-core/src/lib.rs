//! jam-core — общие типы протокола JamSpace (онлайн-репетиции).
//!
//! Каналы связи:
//! - HTTP REST  — регистрация/логин/OAuth, список комнат;
//! - WebSocket  — управляющий канал комнаты (join/leave, чат, состояние);
//! - UDP        — медиа-поток (аудио Opus-кадры, видео JPEG-кадры) через релей сервера.

pub mod auth;
pub mod packet;
pub mod proto;

pub use auth::*;
pub use packet::*;
pub use proto::*;

/// Тип идентификатора пользователя.
pub type UserId = uuid::Uuid;
/// Тип идентификатора комнаты.
pub type RoomId = uuid::Uuid;

/// Частота дискретизации аудио по всему приложению (Opus требует 48 кГц).
pub const SAMPLE_RATE: u32 = 48_000;
/// Размер аудио-кадра в сэмплах на канал: 5 мс при 48 кГц.
/// Маленький кадр = минимальная алгоритмическая задержка.
pub const FRAME_SIZE: usize = 240;
/// Число аудиоканалов по умолчанию (стерео).
pub const CHANNELS: u16 = 2;
