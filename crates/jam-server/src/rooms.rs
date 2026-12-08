//! Комнаты: состояние в памяти (DashMap + tokio broadcast) и REST-ручки.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use dashmap::DashMap;
use jam_core::{CreateRoomRequest, Participant, RoomInfo, ServerMsg};
use tokio::sync::broadcast;

use crate::auth::AuthUser;
use crate::error::AppError;
use crate::AppState;

pub const DEFAULT_MAX_PARTICIPANTS: usize = 16;

/// Живая комната: метаданные, участники и broadcast-канал ServerMsg.
pub struct Room {
    pub id: jam_core::RoomId,
    pub name: String,
    pub owner: jam_core::UserId,
    pub max_participants: usize,
    /// Управляющий канал комнаты: всем подписчикам улетают ServerMsg.
    pub tx: broadcast::Sender<ServerMsg>,
    pub participants: DashMap<jam_core::UserId, Participant>,
}

impl Room {
    pub fn new(name: String, owner: jam_core::UserId, max_participants: usize) -> Self {
        let (tx, _rx) = broadcast::channel(256);
        Self {
            id: uuid::Uuid::new_v4(),
            name,
            owner,
            max_participants,
            tx,
            participants: DashMap::new(),
        }
    }

    pub fn info(&self) -> RoomInfo {
        RoomInfo {
            id: self.id,
            name: self.name.clone(),
            owner: self.owner,
            participants: self.participants.len(),
            max_participants: self.max_participants,
        }
    }
}

pub type RoomStore = Arc<DashMap<jam_core::RoomId, Arc<Room>>>;

/// GET /rooms — список активных комнат (защищено).
pub async fn list_rooms(
    State(state): State<AppState>,
    _user: AuthUser,
) -> Json<Vec<RoomInfo>> {
    let rooms = state
        .rooms
        .iter()
        .map(|e| e.value().info())
        .collect::<Vec<_>>();
    Json(rooms)
}

/// POST /rooms — создать комнату (защищено), owner = текущий пользователь.
pub async fn create_room(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateRoomRequest>,
) -> Result<(StatusCode, Json<RoomInfo>), AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 128 {
        return Err(AppError::bad_request("название комнаты обязательно (1..128 символов)"));
    }
    let max = req
        .max_participants
        .unwrap_or(DEFAULT_MAX_PARTICIPANTS)
        .clamp(2, 64);

    let room = Arc::new(Room::new(name, user.id, max));
    let info = room.info();
    state.rooms.insert(room.id, room);
    tracing::info!(room_id = %info.id, owner = %user.username, "создана комната");
    Ok((StatusCode::CREATED, Json(info)))
}
