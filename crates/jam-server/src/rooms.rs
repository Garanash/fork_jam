//! Постоянные комнаты и членство в SQLite; online-присутствие остаётся в DashMap.

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use dashmap::DashMap;
use jam_core::{
    CreateInvitationRequest, CreateRoomRequest, InvitationInfo, JoinRoomRequest, Participant,
    RoomInfo, ServerMsg,
};
use tokio::sync::broadcast;

use crate::auth::{self, AuthUser};
use crate::db::{self, RoomRow};
use crate::error::AppError;
use crate::AppState;

pub const DEFAULT_MAX_PARTICIPANTS: usize = 16;

/// Живая комната: постоянные метаданные, online-участники и broadcast-канал.
pub struct Room {
    pub id: jam_core::RoomId,
    pub name: String,
    pub owner: jam_core::UserId,
    pub password_hash: Option<String>,
    pub max_participants: usize,
    pub created_at: i64,
    /// Управляющий канал комнаты: всем подписчикам улетают ServerMsg.
    pub tx: broadcast::Sender<ServerMsg>,
    /// Только активные WS-подключения, а не всё постоянное членство.
    pub participants: DashMap<jam_core::UserId, Participant>,
}

impl Room {
    pub fn new(
        name: String,
        owner: jam_core::UserId,
        password_hash: Option<String>,
        max_participants: usize,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            name,
            owner,
            password_hash,
            max_participants,
            created_at: db::unix_now(),
            tx: broadcast::channel(256).0,
            participants: DashMap::new(),
        }
    }

    fn from_row(row: RoomRow) -> Result<Self> {
        let (tx, _rx) = broadcast::channel(256);
        Ok(Self {
            id: uuid::Uuid::parse_str(&row.id).context("битый UUID комнаты в БД")?,
            name: row.name,
            owner: uuid::Uuid::parse_str(&row.owner).context("битый UUID владельца в БД")?,
            password_hash: row.password_hash,
            max_participants: usize::try_from(row.max_participants)
                .context("битый max_participants в БД")?,
            created_at: row.created_at,
            tx,
            participants: DashMap::new(),
        })
    }

    fn row(&self) -> RoomRow {
        RoomRow {
            id: self.id.to_string(),
            name: self.name.clone(),
            owner: self.owner.to_string(),
            password_hash: self.password_hash.clone(),
            max_participants: self.max_participants as i64,
            created_at: self.created_at,
        }
    }

    pub fn info(&self) -> RoomInfo {
        RoomInfo {
            id: self.id,
            name: self.name.clone(),
            owner: self.owner,
            participants: self.participants.len(),
            max_participants: self.max_participants,
            password_protected: self.password_hash.is_some(),
        }
    }
}

pub type RoomStore = Arc<DashMap<jam_core::RoomId, Arc<Room>>>;

/// Восстанавливает все комнаты из SQLite при запуске сервера.
pub async fn load(pool: &sqlx::SqlitePool) -> Result<RoomStore> {
    let store = RoomStore::default();
    for row in db::list_rooms(pool).await? {
        let room = Arc::new(Room::from_row(row)?);
        store.insert(room.id, room);
    }
    Ok(store)
}

fn get_room(state: &AppState, room_id: jam_core::RoomId) -> Result<Arc<Room>, AppError> {
    state
        .rooms
        .get(&room_id)
        .map(|entry| Arc::clone(entry.value()))
        .ok_or_else(|| AppError::not_found("комната не найдена"))
}

/// GET /rooms — публичные метаданные без хэшей и паролей.
pub async fn list_rooms(State(state): State<AppState>, _user: AuthUser) -> Json<Vec<RoomInfo>> {
    let rooms = state
        .rooms
        .iter()
        .map(|entry| entry.value().info())
        .collect::<Vec<_>>();
    Json(rooms)
}

/// GET /rooms/{id} — доступен любому authenticated пользователю для join по ссылке.
pub async fn get_room_info(
    State(state): State<AppState>,
    _user: AuthUser,
    Path(room_id): Path<jam_core::RoomId>,
) -> Result<Json<RoomInfo>, AppError> {
    Ok(Json(get_room(&state, room_id)?.info()))
}

/// POST /rooms — создать комнату, владельца и его постоянное членство.
pub async fn create_room(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<CreateRoomRequest>,
) -> Result<(StatusCode, Json<RoomInfo>), AppError> {
    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 128 {
        return Err(AppError::bad_request(
            "название комнаты обязательно (1..128 символов)",
        ));
    }
    let max = req
        .max_participants
        .unwrap_or(DEFAULT_MAX_PARTICIPANTS)
        .clamp(2, 64);
    let password_hash = req
        .password
        .as_deref()
        .filter(|password| !password.is_empty())
        .map(auth::hash_password)
        .transpose()?;

    let room = Arc::new(Room::new(name, user.id, password_hash, max));
    db::insert_room(&state.db, &room.row()).await?;
    let info = room.info();
    state.rooms.insert(room.id, room);
    tracing::info!(room_id = %info.id, owner = %user.username, "создана комната");
    Ok((StatusCode::CREATED, Json(info)))
}

/// POST /rooms/{id}/join — пароль не нужен owner, member и invited.
pub async fn join_room(
    State(state): State<AppState>,
    user: AuthUser,
    Path(room_id): Path<jam_core::RoomId>,
    Json(req): Json<JoinRoomRequest>,
) -> Result<Json<RoomInfo>, AppError> {
    let room = get_room(&state, room_id)?;
    let user_id = user.id.to_string();
    let status = db::membership(&state.db, &room_id.to_string(), &user_id).await?;
    let membership_allows = user.id == room.owner
        || matches!(
            status.as_deref(),
            Some(db::MEMBER_OWNER | db::MEMBER_MEMBER | db::MEMBER_INVITED)
        );

    if room.password_hash.is_some() && !membership_allows {
        let password = req.password.as_deref().unwrap_or_default();
        let valid = room
            .password_hash
            .as_deref()
            .is_some_and(|hash| auth::verify_password(password, hash));
        if !valid {
            return Err(AppError::forbidden("неверный или отсутствующий пароль"));
        }
    }

    if user.id != room.owner {
        db::set_member(&state.db, &room_id.to_string(), &user_id).await?;
    }
    Ok(Json(room.info()))
}

/// Проверка перед WS. Открытая комната автоматически принимает desktop-клиента.
pub async fn authorize_ws(
    state: &AppState,
    room: &Room,
    user_id: jam_core::UserId,
) -> Result<(), AppError> {
    if user_id == room.owner {
        return Ok(());
    }

    let room_id = room.id.to_string();
    let user_id = user_id.to_string();
    let status = db::membership(&state.db, &room_id, &user_id).await?;
    match status.as_deref() {
        Some(db::MEMBER_OWNER | db::MEMBER_MEMBER) => Ok(()),
        Some(db::MEMBER_INVITED) => {
            db::set_member(&state.db, &room_id, &user_id).await?;
            Ok(())
        }
        _ if room.password_hash.is_none() => {
            db::set_member(&state.db, &room_id, &user_id).await?;
            Ok(())
        }
        _ => Err(AppError::forbidden(
            "сначала войдите в защищённую комнату с паролем или по приглашению",
        )),
    }
}

/// POST /rooms/{id}/invitations — приглашение по нику без выдачи профиля.
pub async fn create_invitation(
    State(state): State<AppState>,
    user: AuthUser,
    Path(room_id): Path<jam_core::RoomId>,
    Json(req): Json<CreateInvitationRequest>,
) -> Result<StatusCode, AppError> {
    let room = get_room(&state, room_id)?;
    if room.owner != user.id {
        return Err(AppError::forbidden(
            "приглашения может создавать только владелец комнаты",
        ));
    }
    let nickname = db::normalize_nickname(&req.nickname)
        .ok_or_else(|| AppError::not_found("пользователь с таким nickname не найден"))?;
    let invited = db::find_by_nickname(&state.db, &nickname)
        .await?
        .ok_or_else(|| AppError::not_found("пользователь с таким nickname не найден"))?;
    db::invite_member(&state.db, &room.id.to_string(), &invited.id).await?;
    Ok(StatusCode::CREATED)
}

/// GET /invitations — только приглашения текущего пользователя.
pub async fn list_invitations(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Json<Vec<InvitationInfo>>, AppError> {
    let invitations = db::list_invitations(&state.db, &user.id.to_string()).await?;
    let mut result = Vec::with_capacity(invitations.len());
    for (room_id, status) in invitations {
        let room_id = uuid::Uuid::parse_str(&room_id)
            .map_err(|error| AppError::internal(format!("битый UUID комнаты в БД: {error}")))?;
        let room = get_room(&state, room_id)?;
        result.push(InvitationInfo {
            room: room.info(),
            status,
        });
    }
    Ok(Json(result))
}
