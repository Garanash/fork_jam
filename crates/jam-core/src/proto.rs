//! Управляющий протокол (JSON поверх WebSocket) + REST DTO для комнат.

use serde::{Deserialize, Serialize};

/// Сообщение клиент → сервер по WebSocket комнаты.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Текстовое сообщение в чат комнаты.
    Chat { text: String },
    /// Сменить громкость отправки своего потока (0.0..=1.0).
    SetGain { gain: f32 },
    /// Заглушить/включить свой микрофон/лайн.
    SetMuted { muted: bool },
    /// Покинуть комнату.
    Leave,
}

/// Сообщение сервер → клиент по WebSocket комнаты.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Приветствие: подтверждение входа в комнату.
    Welcome {
        room: RoomInfo,
        you: Participant,
        /// UDP-порт сервера, куда слать медиа-пакеты.
        media_port: u16,
    },
    /// В комнату вошёл участник.
    ParticipantJoined { participant: Participant },
    /// Участник вышел.
    ParticipantLeft { user_id: crate::UserId },
    /// Полный снапшот участников (при входе).
    Participants { list: Vec<Participant> },
    /// Сообщение чата.
    Chat {
        from: crate::UserId,
        from_name: String,
        text: String,
        /// unix-время в секундах.
        at: i64,
    },
    /// Изменение состояния участника (mute и т.п.).
    ParticipantState { user_id: crate::UserId, muted: bool },
    /// Ошибка протокола.
    Error { message: String },
}

/// Участник комнаты (как его видят остальные).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Participant {
    pub user_id: crate::UserId,
    pub display_name: String,
    pub muted: bool,
    pub gain: f32,
}

/// Информация о комнате.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomInfo {
    pub id: crate::RoomId,
    pub name: String,
    pub owner: crate::UserId,
    pub participants: usize,
    pub max_participants: usize,
    #[serde(default)]
    pub password_protected: bool,
}

/// Запрос создания комнаты (REST POST /rooms).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    pub name: String,
    #[serde(default)]
    pub max_participants: Option<usize>,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRoomRequest {
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateInvitationRequest {
    pub nickname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvitationInfo {
    pub room: RoomInfo,
    pub status: String,
}
