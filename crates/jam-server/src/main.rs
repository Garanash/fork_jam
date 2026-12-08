//! jam-server — сервер JamSpace (онлайн-репетиции музыкантов).
//!
//! HTTP (REST + WebSocket) на порту JAM_HTTP_PORT (8080),
//! UDP медиа-релей на порту JAM_MEDIA_PORT (9000).

mod auth;
mod config;
mod db;
mod error;
mod media_ws;
mod oauth;
mod relay;
mod rooms;
mod ws;

use std::sync::Arc;

use axum::routing::{get, patch, post};
use axum::Router;
use dashmap::DashMap;
use tower_http::cors::CorsLayer;

use crate::config::Config;
use crate::relay::RelayTable;
use crate::rooms::RoomStore;

/// Разделяемое состояние приложения.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: sqlx::SqlitePool,
    pub rooms: RoomStore,
    /// Одноразовые OAuth state с временем создания и PKCE-данными VK ID.
    pub oauth_states: Arc<DashMap<String, oauth::OauthState>>,
    /// Одноразовые web grants, TTL 60 секунд.
    pub oauth_grants: Arc<DashMap<String, oauth::OauthGrant>>,
    pub relay: RelayTable,
    pub http: reqwest::Client,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Подхватываем .env рядом с рабочим каталогом (OAuth-ключи и пр.).
    let _ = dotenvy::dotenv();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "jam_server=info".into()),
        )
        .init();

    let config = Config::from_env();
    tracing::info!(
        http_port = config.http_port,
        media_port = config.media_port,
        db = %config.db_path,
        public_url = %config.public_url,
        "запуск jam-server"
    );

    let pool = db::init(&config.db_path).await?;

    let rooms = rooms::load(&pool).await?;
    let state = AppState {
        config: Arc::new(config),
        db: pool,
        rooms,
        oauth_states: Arc::new(DashMap::new()),
        oauth_grants: Arc::new(DashMap::new()),
        relay: RelayTable::default(),
        http: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()?,
    };

    // UDP медиа-релей — фоновой задачей, живёт всё время работы сервера.
    {
        let rooms = state.rooms.clone();
        let table = state.relay.clone();
        let port = state.config.media_port;
        tokio::spawn(async move {
            if let Err(e) = relay::run(port, rooms, table).await {
                tracing::error!(error = %e, "UDP медиа-релей завершился с ошибкой");
            }
        });
    }

    let app = app(state.clone());

    let listener = tokio::net::TcpListener::bind(("0.0.0.0", state.config.http_port)).await?;
    tracing::info!(port = state.config.http_port, "HTTP слушает");
    axum::serve(listener, app).await?;
    Ok(())
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/auth/register", post(auth::register))
        .route("/auth/login", post(auth::login))
        .route("/auth/me", get(auth::me))
        .route("/auth/oauth/exchange", post(oauth::exchange))
        .route("/auth/oauth/{provider}/start", get(oauth::start))
        .route("/auth/oauth/{provider}/callback", get(oauth::callback))
        .route("/profile", patch(auth::update_profile))
        .route("/rooms", get(rooms::list_rooms).post(rooms::create_room))
        .route("/rooms/{id}", get(rooms::get_room_info))
        .route("/rooms/{id}/join", post(rooms::join_room))
        .route("/rooms/{id}/invitations", post(rooms::create_invitation))
        .route("/invitations", get(rooms::list_invitations))
        .route("/ws/room/{id}", get(ws::ws_handler))
        .route("/ws/media/{id}", get(media_ws::ws_handler))
        // Веб-клиент использует Bearer-токены, а не cookies; разрешаем запросы с localhost.
        .layer(CorsLayer::permissive())
        .with_state(state)
}

#[cfg(test)]
mod tests;
