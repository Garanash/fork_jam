//! SQLite-хранилище пользователей, комнат и постоянного членства.

use std::collections::HashSet;

use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};

pub const MEMBER_OWNER: &str = "owner";
pub const MEMBER_MEMBER: &str = "member";
pub const MEMBER_INVITED: &str = "invited";

/// Запись пользователя в таблице users.
#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: String,
    pub username: String,
    pub display_name: String,
    /// NULL для OAuth-аккаунтов.
    pub password_hash: Option<String>,
    pub provider: String,
    pub oauth_id: Option<String>,
    pub nickname: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RoomRow {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub password_hash: Option<String>,
    pub max_participants: i64,
    pub created_at: i64,
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn nickname_is_valid(nickname: &str) -> bool {
    (3..=32).contains(&nickname.len())
        && nickname
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Нормализует необязательный ведущий `@` и проверяет ник.
pub fn normalize_nickname(nickname: &str) -> Option<String> {
    let nickname = nickname.trim();
    let nickname = nickname.strip_prefix('@').unwrap_or(nickname);
    nickname_is_valid(nickname).then(|| nickname.to_string())
}

/// Открыть (и при необходимости создать) БД и применить схему.
pub async fn init(db_path: &str) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(opts)
        .await
        .with_context(|| format!("не удалось открыть SQLite БД {db_path}"))?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS users (
            id            TEXT PRIMARY KEY,
            username      TEXT NOT NULL UNIQUE,
            display_name  TEXT NOT NULL,
            password_hash TEXT,
            provider      TEXT NOT NULL,
            oauth_id      TEXT,
            nickname      TEXT,
            avatar_url    TEXT
        )
        "#,
    )
    .execute(&pool)
    .await
    .context("миграция схемы users не удалась")?;

    ensure_user_column(&pool, "nickname", "TEXT").await?;
    ensure_user_column(&pool, "avatar_url", "TEXT").await?;
    backfill_nicknames(&pool).await?;

    sqlx::query("CREATE INDEX IF NOT EXISTS idx_users_oauth ON users(provider, oauth_id)")
        .execute(&pool)
        .await
        .context("миграция индекса idx_users_oauth не удалась")?;
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_nickname_ci ON users(lower(nickname))",
    )
    .execute(&pool)
    .await
    .context("миграция индекса idx_users_nickname_ci не удалась")?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS rooms (
            id               TEXT PRIMARY KEY,
            name             TEXT NOT NULL,
            owner            TEXT NOT NULL,
            password_hash    TEXT,
            max_participants INTEGER NOT NULL,
            created_at       INTEGER NOT NULL
        )
        "#,
    )
    .execute(&pool)
    .await
    .context("миграция схемы rooms не удалась")?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS room_members (
            room_id    TEXT NOT NULL,
            user_id    TEXT NOT NULL,
            status     TEXT NOT NULL CHECK(status IN ('owner', 'member', 'invited')),
            created_at INTEGER NOT NULL,
            PRIMARY KEY (room_id, user_id),
            FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE,
            FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
        )
        "#,
    )
    .execute(&pool)
    .await
    .context("миграция схемы room_members не удалась")?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_room_members_user ON room_members(user_id, status)",
    )
    .execute(&pool)
    .await
    .context("миграция индекса idx_room_members_user не удалась")?;

    Ok(pool)
}

async fn ensure_user_column(pool: &SqlitePool, name: &str, kind: &str) -> Result<()> {
    let rows = sqlx::query("PRAGMA table_info(users)")
        .fetch_all(pool)
        .await?;
    let exists = rows
        .iter()
        .map(|row| row.try_get::<String, _>("name"))
        .collect::<std::result::Result<Vec<_>, _>>()?
        .iter()
        .any(|column| column == name);
    if !exists {
        sqlx::query(&format!("ALTER TABLE users ADD COLUMN {name} {kind}"))
            .execute(pool)
            .await
            .with_context(|| format!("миграция users.{name} не удалась"))?;
    }
    Ok(())
}

/// Заполняет ники в старой БД до создания уникального индекса.
async fn backfill_nicknames(pool: &SqlitePool) -> Result<()> {
    let users = sqlx::query_as::<_, (String, String, String, Option<String>)>(
        "SELECT id, username, provider, nickname FROM users ORDER BY rowid",
    )
    .fetch_all(pool)
    .await?;
    let mut used = HashSet::new();

    for (id, username, provider, nickname) in users {
        let existing = nickname.as_deref().and_then(normalize_nickname);
        if let Some(existing) = existing {
            if used.insert(existing.to_lowercase()) {
                if nickname.as_deref() != Some(existing.as_str()) {
                    sqlx::query("UPDATE users SET nickname = ? WHERE id = ?")
                        .bind(existing)
                        .bind(id)
                        .execute(pool)
                        .await?;
                }
                continue;
            }
        }

        let local_default = (provider == "local")
            .then(|| normalize_nickname(&username))
            .flatten()
            .filter(|candidate| !used.contains(&candidate.to_lowercase()));
        let nickname = local_default.unwrap_or_else(|| offline_unique_nickname(&id, &used));
        used.insert(nickname.to_lowercase());
        sqlx::query("UPDATE users SET nickname = ? WHERE id = ?")
            .bind(nickname)
            .bind(id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

fn offline_unique_nickname(id: &str, used: &HashSet<String>) -> String {
    let compact: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(20)
        .collect();
    let compact = if compact.is_empty() {
        "account".to_string()
    } else {
        compact
    };
    for attempt in 0_u32.. {
        let suffix = (attempt > 0)
            .then(|| format!("_{attempt}"))
            .unwrap_or_default();
        let keep = 32_usize.saturating_sub(suffix.len());
        let base = format!("user_{compact}");
        let candidate = format!("{}{}", &base[..base.len().min(keep)], suffix);
        if !used.contains(&candidate.to_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Генерирует безопасный ник, проверяя фактическую уникальность в БД.
pub async fn generate_unique_nickname(pool: &SqlitePool, seed: &str) -> Result<String> {
    let sanitized: String = seed
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .take(32)
        .collect();
    if nickname_is_valid(&sanitized) && find_by_nickname(pool, &sanitized).await?.is_none() {
        return Ok(sanitized);
    }

    loop {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let candidate = format!("user_{}", &id[..12]);
        if find_by_nickname(pool, &candidate).await?.is_none() {
            return Ok(candidate);
        }
    }
}

const USER_COLUMNS: &str =
    "id, username, display_name, password_hash, provider, oauth_id, nickname, avatar_url";

pub async fn find_by_username(pool: &SqlitePool, username: &str) -> Result<Option<UserRow>> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE username = ?");
    let row = sqlx::query_as::<_, UserRowSql>(&sql)
        .bind(username)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(Into::into))
}

pub async fn find_by_id(pool: &SqlitePool, id: &str) -> Result<Option<UserRow>> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?");
    let row = sqlx::query_as::<_, UserRowSql>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(Into::into))
}

pub async fn find_by_nickname(pool: &SqlitePool, nickname: &str) -> Result<Option<UserRow>> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE lower(nickname) = lower(?)");
    let row = sqlx::query_as::<_, UserRowSql>(&sql)
        .bind(nickname)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(Into::into))
}

pub async fn find_by_oauth(
    pool: &SqlitePool,
    provider: &str,
    oauth_id: &str,
) -> Result<Option<UserRow>> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE provider = ? AND oauth_id = ?");
    let row = sqlx::query_as::<_, UserRowSql>(&sql)
        .bind(provider)
        .bind(oauth_id)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(Into::into))
}

pub async fn insert_user(pool: &SqlitePool, user: &UserRow) -> Result<()> {
    sqlx::query(
        "INSERT INTO users
         (id, username, display_name, password_hash, provider, oauth_id, nickname, avatar_url)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&user.id)
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.password_hash)
    .bind(&user.provider)
    .bind(&user.oauth_id)
    .bind(&user.nickname)
    .bind(&user.avatar_url)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_profile(
    pool: &SqlitePool,
    id: &str,
    display_name: &str,
    nickname: &str,
) -> Result<()> {
    sqlx::query("UPDATE users SET display_name = ?, nickname = ? WHERE id = ?")
        .bind(display_name)
        .bind(nickname)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_oauth_profile(
    pool: &SqlitePool,
    id: &str,
    display_name: &str,
    avatar_url: Option<&str>,
) -> Result<()> {
    sqlx::query("UPDATE users SET display_name = ?, avatar_url = ? WHERE id = ?")
        .bind(display_name)
        .bind(avatar_url)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn insert_room(pool: &SqlitePool, room: &RoomRow) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO rooms (id, name, owner, password_hash, max_participants, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&room.id)
    .bind(&room.name)
    .bind(&room.owner)
    .bind(&room.password_hash)
    .bind(room.max_participants)
    .bind(room.created_at)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO room_members (room_id, user_id, status, created_at)
         VALUES (?, ?, 'owner', ?)",
    )
    .bind(&room.id)
    .bind(&room.owner)
    .bind(room.created_at)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn list_rooms(pool: &SqlitePool) -> Result<Vec<RoomRow>> {
    let rooms = sqlx::query_as::<_, RoomRowSql>(
        "SELECT id, name, owner, password_hash, max_participants, created_at
         FROM rooms ORDER BY created_at",
    )
    .fetch_all(pool)
    .await?;
    Ok(rooms.into_iter().map(Into::into).collect())
}

pub async fn membership(pool: &SqlitePool, room_id: &str, user_id: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT status FROM room_members WHERE room_id = ? AND user_id = ?")
        .bind(room_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

/// Добавляет активного участника; приглашение становится member, owner не понижается.
pub async fn set_member(pool: &SqlitePool, room_id: &str, user_id: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO room_members (room_id, user_id, status, created_at)
         VALUES (?, ?, 'member', ?)
         ON CONFLICT(room_id, user_id) DO UPDATE SET status =
             CASE WHEN room_members.status = 'owner' THEN 'owner' ELSE 'member' END",
    )
    .bind(room_id)
    .bind(user_id)
    .bind(unix_now())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn invite_member(pool: &SqlitePool, room_id: &str, user_id: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO room_members (room_id, user_id, status, created_at)
         VALUES (?, ?, 'invited', ?)
         ON CONFLICT(room_id, user_id) DO NOTHING",
    )
    .bind(room_id)
    .bind(user_id)
    .bind(unix_now())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn list_invitations(pool: &SqlitePool, user_id: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT room_id, status FROM room_members
         WHERE user_id = ? AND status = 'invited' ORDER BY created_at DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .map_err(Into::into)
}

#[derive(sqlx::FromRow)]
struct UserRowSql {
    id: String,
    username: String,
    display_name: String,
    password_hash: Option<String>,
    provider: String,
    oauth_id: Option<String>,
    nickname: String,
    avatar_url: Option<String>,
}

impl From<UserRowSql> for UserRow {
    fn from(row: UserRowSql) -> Self {
        Self {
            id: row.id,
            username: row.username,
            display_name: row.display_name,
            password_hash: row.password_hash,
            provider: row.provider,
            oauth_id: row.oauth_id,
            nickname: row.nickname,
            avatar_url: row.avatar_url,
        }
    }
}

#[derive(sqlx::FromRow)]
struct RoomRowSql {
    id: String,
    name: String,
    owner: String,
    password_hash: Option<String>,
    max_participants: i64,
    created_at: i64,
}

impl From<RoomRowSql> for RoomRow {
    fn from(row: RoomRowSql) -> Self {
        Self {
            id: row.id,
            name: row.name,
            owner: row.owner,
            password_hash: row.password_hash,
            max_participants: row.max_participants,
            created_at: row.created_at,
        }
    }
}
