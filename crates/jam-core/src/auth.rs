//! DTO для регистрации и входа (логин/пароль + OAuth: Google, Яндекс, VK).

use serde::{Deserialize, Serialize};

/// Запрос регистрации по логину и паролю.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub password: String,
    /// Отображаемое имя (опционально, по умолчанию = username).
    pub display_name: Option<String>,
}

/// Запрос входа по логину и паролю.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Ответ сервера после успешной регистрации/логина/OAuth.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    /// JWT доступа; передаётся в `Authorization: Bearer ...` и при подключении к WS.
    pub token: String,
    pub user: UserProfile,
}

/// Публичный профиль пользователя.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: crate::UserId,
    pub username: String,
    pub display_name: String,
    /// Провайдер, через которого создан аккаунт (local/google/yandex/vk).
    pub provider: AuthProvider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthProvider {
    Local,
    Google,
    Yandex,
    Vk,
}

/// Ошибка авторизации (тело ответа с кодом 4xx).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthError {
    pub error: String,
}

/// Провайдеры OAuth, поддерживаемые сервером (для построения URL редиректа).
pub const OAUTH_PROVIDERS: [&str; 3] = ["google", "yandex", "vk"];
