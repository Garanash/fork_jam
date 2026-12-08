//! SQLite-хранилище пользователей (sqlx, без sqlx-cli: схема создаётся при старте).

use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::SqlitePool;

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
            oauth_id      TEXT
        )
        "#,
    )
    .execute(&pool)
    .await
    .context("миграция схемы users не удалась")?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_users_oauth ON users(provider, oauth_id)",
    )
    .execute(&pool)
    .await
    .context("миграция индекса idx_users_oauth не удалась")?;

    Ok(pool)
}

pub async fn find_by_username(pool: &SqlitePool, username: &str) -> Result<Option<UserRow>> {
    let row = sqlx::query_as::<_, UserRowSql>(
        "SELECT id, username, display_name, password_hash, provider, oauth_id
         FROM users WHERE username = ?",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(Into::into))
}

pub async fn find_by_id(pool: &SqlitePool, id: &str) -> Result<Option<UserRow>> {
    let row = sqlx::query_as::<_, UserRowSql>(
        "SELECT id, username, display_name, password_hash, provider, oauth_id
         FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(Into::into))
}

pub async fn find_by_oauth(
    pool: &SqlitePool,
    provider: &str,
    oauth_id: &str,
) -> Result<Option<UserRow>> {
    let row = sqlx::query_as::<_, UserRowSql>(
        "SELECT id, username, display_name, password_hash, provider, oauth_id
         FROM users WHERE provider = ? AND oauth_id = ?",
    )
    .bind(provider)
    .bind(oauth_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(Into::into))
}

pub async fn insert_user(pool: &SqlitePool, user: &UserRow) -> Result<()> {
    sqlx::query(
        "INSERT INTO users (id, username, display_name, password_hash, provider, oauth_id)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&user.id)
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.password_hash)
    .bind(&user.provider)
    .bind(&user.oauth_id)
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct UserRowSql {
    id: String,
    username: String,
    display_name: String,
    password_hash: Option<String>,
    provider: String,
    oauth_id: Option<String>,
}

impl From<UserRowSql> for UserRow {
    fn from(r: UserRowSql) -> Self {
        Self {
            id: r.id,
            username: r.username,
            display_name: r.display_name,
            password_hash: r.password_hash,
            provider: r.provider,
            oauth_id: r.oauth_id,
        }
    }
}
