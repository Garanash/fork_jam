//! Регистрация/логин по паролю (argon2) и JWT (jsonwebtoken, 30 дней).

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::FromRequestParts;
use axum::extract::State;
use axum::http::request::Parts;
use axum::http::{header::AUTHORIZATION, StatusCode};
use axum::Json;
use jam_core::{
    AuthProvider, AuthResponse, LoginRequest, RegisterRequest, UpdateProfileRequest, UserProfile,
};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

use crate::db::{self, UserRow};
use crate::error::AppError;
use crate::AppState;

/// Срок жизни JWT — 30 дней.
const JWT_TTL_SECS: u64 = 30 * 24 * 3600;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    /// id пользователя (UUID строкой).
    pub sub: String,
    pub username: String,
    pub exp: u64,
    pub iat: u64,
}

/// Аутентифицированный пользователь (extractor для защищённых ручек).
/// Требует заголовок `Authorization: Bearer <jwt>`.
#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: jam_core::UserId,
    pub username: String,
    /// Зарезервировано для будущих ручек (профиль, смена имени).
    #[allow(dead_code)]
    pub display_name: String,
}

pub fn provider_to_str(p: AuthProvider) -> &'static str {
    match p {
        AuthProvider::Local => "local",
        AuthProvider::Google => "google",
        AuthProvider::Yandex => "yandex",
        AuthProvider::Vk => "vk",
    }
}

pub fn provider_from_str(s: &str) -> AuthProvider {
    match s {
        "google" => AuthProvider::Google,
        "yandex" => AuthProvider::Yandex,
        "vk" => AuthProvider::Vk,
        _ => AuthProvider::Local,
    }
}

pub fn profile_from_row(row: &UserRow) -> Result<UserProfile, AppError> {
    let id = uuid::Uuid::parse_str(&row.id)
        .map_err(|e| AppError::internal(format!("битый UUID в БД: {e}")))?;
    Ok(UserProfile {
        id,
        username: row.username.clone(),
        display_name: row.display_name.clone(),
        provider: provider_from_str(&row.provider),
        nickname: row.nickname.clone(),
        avatar_url: row.avatar_url.clone(),
    })
}

/// Выпустить JWT для пользователя.
pub fn issue_token(secret: &str, user_id: &str, username: &str) -> Result<String, AppError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| AppError::internal(e))?
        .as_secs();
    let claims = Claims {
        sub: user_id.to_string(),
        username: username.to_string(),
        iat: now,
        exp: now + JWT_TTL_SECS,
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(AppError::internal)
}

/// Проверить JWT и вернуть claims.
pub fn verify_token(secret: &str, token: &str) -> Result<Claims, AppError> {
    let data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )
    .map_err(|_| AppError::unauthorized("недействительный или истёкший токен"))?;
    Ok(data.claims)
}

/// Собрать AuthResponse (JWT + профиль) из строки БД.
pub fn auth_response(state: &AppState, row: &UserRow) -> Result<AuthResponse, AppError> {
    let token = issue_token(&state.config.jwt_secret, &row.id, &row.username)?;
    Ok(AuthResponse {
        token,
        user: profile_from_row(row)?,
    })
}

pub(crate) fn hash_password(password: &str) -> Result<String, AppError> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| AppError::internal(format!("argon2: {e}")))
}

pub(crate) fn verify_password(password: &str, hash: &str) -> bool {
    let parsed = match PasswordHash::new(hash) {
        Ok(p) => p,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// POST /auth/register
pub async fn register(
    State(state): State<AppState>,
    Json(req): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<AuthResponse>), AppError> {
    let username = req.username.trim();
    if username.is_empty() || username.len() > 64 {
        return Err(AppError::bad_request("username обязателен (1..64 символа)"));
    }
    if req.password.len() < 6 {
        return Err(AppError::bad_request(
            "пароль должен быть не короче 6 символов",
        ));
    }
    if db::find_by_username(&state.db, username).await?.is_some() {
        return Err(AppError::conflict(
            "пользователь с таким username уже существует",
        ));
    }

    let display_name = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(username)
        .to_string();

    let nickname = db::generate_unique_nickname(&state.db, username).await?;
    let row = UserRow {
        id: uuid::Uuid::new_v4().to_string(),
        username: username.to_string(),
        display_name,
        password_hash: Some(hash_password(&req.password)?),
        provider: provider_to_str(AuthProvider::Local).to_string(),
        oauth_id: None,
        nickname,
        avatar_url: None,
    };
    db::insert_user(&state.db, &row).await?;

    let resp = auth_response(&state, &row)?;
    tracing::info!(username, "зарегистрирован пользователь");
    Ok((StatusCode::CREATED, Json(resp)))
}

/// POST /auth/login
pub async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    let invalid = || AppError::unauthorized("неверный логин или пароль");
    let row = db::find_by_username(&state.db, req.username.trim())
        .await?
        .ok_or_else(invalid)?;
    let hash = row.password_hash.as_deref().ok_or_else(|| {
        AppError::unauthorized("этот аккаунт создан через OAuth — войдите через провайдера")
    })?;
    if !verify_password(&req.password, hash) {
        return Err(invalid());
    }
    tracing::info!(username = %row.username, "успешный вход");
    Ok(Json(auth_response(&state, &row)?))
}

/// GET /auth/me — актуальный профиль, а не снимок полей из JWT.
pub async fn me(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Json<UserProfile>, AppError> {
    let row = db::find_by_id(&state.db, &user.id.to_string())
        .await?
        .ok_or_else(|| AppError::unauthorized("пользователь не найден"))?;
    Ok(Json(profile_from_row(&row)?))
}

/// PATCH /profile — меняет только display_name и nickname.
pub async fn update_profile(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<UpdateProfileRequest>,
) -> Result<Json<UserProfile>, AppError> {
    let mut row = db::find_by_id(&state.db, &user.id.to_string())
        .await?
        .ok_or_else(|| AppError::unauthorized("пользователь не найден"))?;

    let display_name = match req.display_name {
        Some(value) => {
            let value = value.trim();
            if value.is_empty() || value.len() > 128 {
                return Err(AppError::bad_request(
                    "display_name обязателен (1..128 символов)",
                ));
            }
            value.to_string()
        }
        None => row.display_name.clone(),
    };
    let nickname = match req.nickname {
        Some(value) => db::normalize_nickname(&value).ok_or_else(|| {
            AppError::bad_request("nickname должен соответствовать ^[A-Za-z0-9_]{3,32}$")
        })?,
        None => row.nickname.clone(),
    };

    if let Some(existing) = db::find_by_nickname(&state.db, &nickname).await? {
        if existing.id != row.id {
            return Err(AppError::conflict("этот nickname уже занят"));
        }
    }
    if let Err(error) = db::update_profile(&state.db, &row.id, &display_name, &nickname).await {
        if error
            .downcast_ref::<sqlx::Error>()
            .and_then(sqlx::Error::as_database_error)
            .is_some_and(|error| error.is_unique_violation())
        {
            return Err(AppError::conflict("этот nickname уже занят"));
        }
        return Err(AppError::internal(error));
    }

    row.display_name = display_name;
    row.nickname = nickname;
    Ok(Json(profile_from_row(&row)?))
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                AppError::unauthorized("требуется заголовок Authorization: Bearer <token>")
            })?;
        let token = header
            .strip_prefix("Bearer ")
            .ok_or_else(|| AppError::unauthorized("ожидается схема Bearer"))?;
        let claims = verify_token(&state.config.jwt_secret, token)?;

        let row = db::find_by_id(&state.db, &claims.sub)
            .await?
            .ok_or_else(|| AppError::unauthorized("пользователь не найден"))?;
        let id = uuid::Uuid::parse_str(&row.id)
            .map_err(|e| AppError::internal(format!("битый UUID в БД: {e}")))?;
        Ok(AuthUser {
            id,
            username: row.username,
            display_name: row.display_name,
        })
    }
}
