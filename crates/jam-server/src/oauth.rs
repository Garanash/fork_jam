//! OAuth-вход через Google, Яндекс и VK.
//!
//! GET /auth/oauth/{provider}/start    -> 302 на страницу авторизации провайдера
//! GET /auth/oauth/{provider}/callback -> обмен кода на токен, профиль, JWT
//! Callback возвращает HTML-страницу с JWT (десктопный flow: скопировать в приложение).

use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use jam_core::OAuthExchangeRequest;
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::auth;
use crate::config::OauthCreds;
use crate::db::{self, UserRow};
use crate::error::AppError;
use crate::AppState;

const STATE_TTL: Duration = Duration::from_secs(600);
const GRANT_TTL: Duration = Duration::from_secs(60);

/// Состояние одной OAuth-попытки. Для VK ID дополнительно хранит PKCE verifier.
pub struct OauthState {
    provider: String,
    created_at: Instant,
    vk_code_verifier: Option<String>,
    pub web: bool,
}

/// Право один раз получить JWT в web flow. Сам JWT здесь не хранится.
pub struct OauthGrant {
    user_id: String,
    created_at: Instant,
}

fn validate_provider(provider: &str) -> Result<(), AppError> {
    if jam_core::auth::OAUTH_PROVIDERS.contains(&provider) {
        Ok(())
    } else {
        Err(AppError::bad_request(format!(
            "неизвестный OAuth-провайдер: {provider}"
        )))
    }
}

fn creds<'a>(state: &'a AppState, provider: &str) -> Result<&'a OauthCreds, AppError> {
    state.config.oauth(provider).ok_or_else(|| {
        AppError::not_implemented(format!(
            "OAuth-провайдер {provider} не настроен: задайте {}_CLIENT_ID и {}_CLIENT_SECRET",
            provider.to_uppercase(),
            provider.to_uppercase()
        ))
    })
}

#[derive(Deserialize)]
pub struct StartQuery {
    pub client: Option<String>,
}

/// GET /auth/oauth/{provider}/start?client=web
pub async fn start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<StartQuery>,
) -> Result<Redirect, AppError> {
    validate_provider(&provider)?;
    let creds = creds(&state, &provider)?;
    if provider == "vk" && state.config.vk_service_token.is_none() {
        return Err(AppError::not_implemented(
            "VK ID не настроен: задайте VK_SERVICE_TOKEN",
        ));
    }
    let redirect_uri = state.config.redirect_uri(&provider);

    // Защита от CSRF: случайный state, проверяется в callback.
    let oauth_state = uuid::Uuid::new_v4().to_string();
    let (vk_code_verifier, vk_code_challenge) = if provider == "vk" {
        let (verifier, challenge) = generate_vk_pkce();
        (Some(verifier), Some(challenge))
    } else {
        (None, None)
    };
    state.oauth_states.insert(
        oauth_state.clone(),
        OauthState {
            provider: provider.clone(),
            created_at: Instant::now(),
            vk_code_verifier,
            web: query.client.as_deref() == Some("web"),
        },
    );

    let url = match provider.as_str() {
        "google" => format!(
            "https://accounts.google.com/o/oauth2/v2/auth?response_type=code\
             &client_id={}&redirect_uri={}&scope={}&state={}",
            urlenc(&creds.client_id),
            urlenc(&redirect_uri),
            urlenc("openid email profile"),
            urlenc(&oauth_state),
        ),
        "yandex" => format!(
            "https://oauth.yandex.ru/authorize?response_type=code\
             &client_id={}&redirect_uri={}&state={}",
            urlenc(&creds.client_id),
            urlenc(&redirect_uri),
            urlenc(&oauth_state),
        ),
        "vk" => format!(
            "https://id.vk.ru/authorize?response_type=code\
             &client_id={}&redirect_uri={}&state={}\
             &code_challenge={}&code_challenge_method=S256",
            urlenc(&creds.client_id),
            urlenc(&redirect_uri),
            urlenc(&oauth_state),
            urlenc(vk_code_challenge.as_deref().expect("VK PKCE challenge")),
        ),
        _ => unreachable!(),
    };
    Ok(Redirect::temporary(&url))
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub device_id: Option<String>,
    pub payload: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

#[derive(Deserialize)]
struct VkCallbackPayload {
    code: Option<String>,
    state: Option<String>,
    device_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// GET /auth/oauth/{provider}/callback?code=...&state=...
pub async fn callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(mut q): Query<CallbackQuery>,
) -> Result<Response, AppError> {
    validate_provider(&provider)?;

    // VK ID для Web возвращает payload с URL-encoded JSON; прямую query-форму
    // оставляем как совместимый вариант.
    if provider == "vk" {
        if let Some(payload) = q.payload.take() {
            let parsed: VkCallbackPayload = serde_json::from_str(&payload)
                .map_err(|_| AppError::bad_request("некорректный payload VK ID"))?;
            if parsed.kind.as_deref() != Some("code_v2") {
                return Err(AppError::unauthorized("неожиданный тип ответа VK ID"));
            }
            q.code = parsed.code;
            q.state = parsed.state;
            q.device_id = parsed.device_id;
        }
        if q.kind.as_deref().is_some_and(|kind| kind != "code_v2") {
            return Err(AppError::unauthorized("неожиданный тип ответа VK ID"));
        }
    }

    if let Some(err) = q.error {
        let desc = q.error_description.unwrap_or_default();
        return Err(AppError::unauthorized(format!(
            "провайдер вернул ошибку: {err} {desc}"
        )));
    }
    let code = q
        .code
        .ok_or_else(|| AppError::bad_request("отсутствует параметр code"))?;
    let oauth_state = q
        .state
        .ok_or_else(|| AppError::bad_request("отсутствует параметр state"))?;

    // Проверка state (одноразовый, с TTL).
    let oauth_attempt = match state.oauth_states.remove(&oauth_state) {
        Some((_, attempt))
            if attempt.provider == provider && attempt.created_at.elapsed() < STATE_TTL =>
        {
            attempt
        }
        _ => {
            return Err(AppError::unauthorized(
                "недействительный или истёкший state",
            ))
        }
    };

    let creds = creds(&state, &provider)?;
    let client = &state.http;
    let redirect_uri = state.config.redirect_uri(&provider);

    // Обмен кода на access_token + получение профиля.
    let (oauth_id, display_name, avatar_url) = match provider.as_str() {
        "google" => {
            let token: TokenResp = client
                .post("https://oauth2.googleapis.com/token")
                .form(&[
                    ("client_id", creds.client_id.as_str()),
                    ("client_secret", creds.client_secret.as_str()),
                    ("code", code.as_str()),
                    ("grant_type", "authorization_code"),
                    ("redirect_uri", redirect_uri.as_str()),
                ])
                .send()
                .await
                .map_err(AppError::internal)?
                .error_for_status()
                .map_err(|e| AppError::unauthorized(format!("обмен кода у google: {e}")))?
                .json()
                .await
                .map_err(AppError::internal)?;

            let info: GoogleUserInfo = client
                .get("https://openidconnect.googleapis.com/v1/userinfo")
                .bearer_auth(&token.access_token)
                .send()
                .await
                .map_err(AppError::internal)?
                .error_for_status()
                .map_err(|e| AppError::unauthorized(format!("google userinfo: {e}")))?
                .json()
                .await
                .map_err(AppError::internal)?;

            let name = info
                .name
                .or(info.email)
                .unwrap_or_else(|| format!("google-{}", info.sub));
            (info.sub, name, info.picture)
        }
        "yandex" => {
            let token: TokenResp = client
                .post("https://oauth.yandex.ru/token")
                .form(&[
                    ("client_id", creds.client_id.as_str()),
                    ("client_secret", creds.client_secret.as_str()),
                    ("code", code.as_str()),
                    ("grant_type", "authorization_code"),
                    ("redirect_uri", redirect_uri.as_str()),
                ])
                .send()
                .await
                .map_err(AppError::internal)?
                .error_for_status()
                .map_err(|e| AppError::unauthorized(format!("обмен кода у yandex: {e}")))?
                .json()
                .await
                .map_err(AppError::internal)?;

            let info: YandexUserInfo = client
                .get("https://login.yandex.ru/info?format=json")
                .header("Authorization", format!("OAuth {}", token.access_token))
                .send()
                .await
                .map_err(AppError::internal)?
                .error_for_status()
                .map_err(|e| AppError::unauthorized(format!("yandex info: {e}")))?
                .json()
                .await
                .map_err(AppError::internal)?;

            let name = info
                .display_name
                .or(info.real_name)
                .or(info.login)
                .unwrap_or_else(|| format!("yandex-{}", info.id));
            // В уже используемом ответе нет проверенного URL аватара.
            (info.id, name, None)
        }
        "vk" => {
            let code_verifier = oauth_attempt
                .vk_code_verifier
                .as_deref()
                .ok_or_else(|| AppError::unauthorized("отсутствует PKCE verifier VK ID"))?;
            let device_id = q
                .device_id
                .as_deref()
                .ok_or_else(|| AppError::bad_request("отсутствует device_id VK ID"))?;
            let service_token = state
                .config
                .vk_service_token
                .as_deref()
                .ok_or_else(|| AppError::not_implemented("задайте VK_SERVICE_TOKEN"))?;

            let token: VkTokenResp = client
                .post("https://id.vk.ru/oauth2/auth")
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code.as_str()),
                    ("code_verifier", code_verifier),
                    ("client_id", creds.client_id.as_str()),
                    ("device_id", device_id),
                    ("redirect_uri", redirect_uri.as_str()),
                    ("state", oauth_state.as_str()),
                    ("service_token", service_token),
                ])
                .send()
                .await
                .map_err(AppError::internal)?
                .json()
                .await
                .map_err(AppError::internal)?;
            if let Some(err) = token.error {
                let desc = token.error_description.unwrap_or_default();
                return Err(AppError::unauthorized(format!(
                    "обмен кода у vk: {err} {desc}"
                )));
            }
            if token.state.as_deref() != Some(oauth_state.as_str()) {
                return Err(AppError::unauthorized("VK ID не подтвердил state"));
            }
            let access_token = token
                .access_token
                .ok_or_else(|| AppError::unauthorized("vk не вернул access_token"))?;
            let user_id = token
                .user_id
                .ok_or_else(|| AppError::unauthorized("vk не вернул user_id"))?;

            let info: VkUserInfoResp = client
                .post("https://id.vk.ru/oauth2/user_info")
                .form(&[
                    ("client_id", creds.client_id.as_str()),
                    ("access_token", access_token.as_str()),
                ])
                .send()
                .await
                .map_err(AppError::internal)?
                .json()
                .await
                .map_err(AppError::internal)?;
            if let Some(err) = info.error {
                let desc = info.error_description.unwrap_or_default();
                return Err(AppError::unauthorized(format!(
                    "vk user_info: {err} {desc}"
                )));
            }
            let user = info
                .user
                .ok_or_else(|| AppError::unauthorized("vk не вернул профиль"))?;
            let full_name = format!("{} {}", user.first_name, user.last_name);
            let full_name = full_name.trim();
            let name = if full_name.is_empty() {
                user.email
                    .clone()
                    .unwrap_or_else(|| format!("vk-{user_id}"))
            } else {
                full_name.to_string()
            };
            let oauth_id = if user.user_id.is_empty() {
                user_id.to_string()
            } else {
                user.user_id
            };
            // Не угадываем URL аватара по непроверенным полям VK ID.
            (oauth_id, name, None)
        }
        _ => unreachable!(),
    };

    // Поиск или создание пользователя по (provider, oauth_id).
    let row = match db::find_by_oauth(&state.db, &provider, &oauth_id).await? {
        Some(row) => {
            db::update_oauth_profile(&state.db, &row.id, &display_name, avatar_url.as_deref())
                .await?;
            UserRow {
                display_name,
                avatar_url,
                ..row
            }
        }
        None => {
            let nickname =
                db::generate_unique_nickname(&state.db, &format!("{provider}_{oauth_id}")).await?;
            let row = UserRow {
                id: uuid::Uuid::new_v4().to_string(),
                username: format!("{provider}:{oauth_id}"),
                display_name: display_name.clone(),
                password_hash: None,
                provider: provider.clone(),
                oauth_id: Some(oauth_id.clone()),
                nickname,
                avatar_url,
            };
            db::insert_user(&state.db, &row).await?;
            tracing::info!(provider = %provider, name = %display_name, "создан OAuth-пользователь");
            row
        }
    };

    tracing::info!(provider = %provider, user = %row.username, "успешный OAuth-вход");
    if oauth_attempt.web {
        let grant = issue_web_grant(&state, &row.id);
        return Ok(Redirect::temporary(&format!("/#oauth={grant}")).into_response());
    }

    // Legacy desktop flow намеренно сохранён без изменений для старых клиентов.
    let resp = auth::auth_response(&state, &row)?;
    Ok(Html(success_page(&resp.user.display_name, &resp.token)).into_response())
}

pub fn issue_web_grant(state: &AppState, user_id: &str) -> String {
    let mut random = [0_u8; 32];
    OsRng.fill_bytes(&mut random);
    let grant = URL_SAFE_NO_PAD.encode(random);
    state.oauth_grants.insert(
        grant.clone(),
        OauthGrant {
            user_id: user_id.to_string(),
            created_at: Instant::now(),
        },
    );
    grant
}

/// POST /auth/oauth/exchange — атомарно изымает grant, поэтому повтор невозможен.
pub async fn exchange(
    State(state): State<AppState>,
    Json(req): Json<OAuthExchangeRequest>,
) -> Result<Json<jam_core::AuthResponse>, AppError> {
    let grant = match state.oauth_grants.remove(&req.grant) {
        Some((_, grant)) if grant.created_at.elapsed() < GRANT_TTL => grant,
        _ => {
            return Err(AppError::unauthorized(
                "недействительный, истёкший или уже использованный grant",
            ))
        }
    };
    let row = db::find_by_id(&state.db, &grant.user_id)
        .await?
        .ok_or_else(|| AppError::unauthorized("пользователь не найден"))?;
    Ok(Json(auth::auth_response(&state, &row)?))
}

/// HTML-страница для десктопного flow: крупно JWT и имя, просьба скопировать в приложение.
fn success_page(display_name: &str, token: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<title>JamSpace — вход выполнен</title>
<style>
  body {{ font-family: system-ui, sans-serif; background: #14161a; color: #eee;
         display: flex; justify-content: center; padding: 48px 16px; }}
  .card {{ max-width: 720px; width: 100%; background: #1e2128; border-radius: 12px; padding: 32px; }}
  h1 {{ margin-top: 0; color: #6cf; }}
  .token {{ font-family: monospace; font-size: 15px; word-break: break-all;
           background: #0d0f12; border: 1px solid #333; border-radius: 8px;
           padding: 16px; user-select: all; }}
  .hint {{ color: #aaa; margin-top: 16px; }}
</style>
</head>
<body>
<div class="card">
  <h1>Вход выполнен, {name}!</h1>
  <p>Скопируйте токен ниже и вставьте его в приложение JamSpace:</p>
  <div class="token">{token}</div>
  <p class="hint">Токен действует 30 дней. Эту вкладку можно закрыть.</p>
</div>
</body>
</html>"#,
        name = html_escape(display_name),
        token = html_escape(token),
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// PKCE для VK ID: 32 случайных байта -> 43-символьный verifier и S256 challenge.
fn generate_vk_pkce() -> (String, String) {
    let mut random = [0_u8; 32];
    OsRng.fill_bytes(&mut random);
    let verifier = URL_SAFE_NO_PAD.encode(random);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// Минимальное percent-encoding (без лишней зависимости).
fn urlenc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
}

#[derive(Deserialize)]
struct GoogleUserInfo {
    sub: String,
    name: Option<String>,
    email: Option<String>,
    picture: Option<String>,
}

#[derive(Deserialize)]
struct YandexUserInfo {
    id: String,
    display_name: Option<String>,
    real_name: Option<String>,
    login: Option<String>,
}

#[derive(Deserialize)]
struct VkTokenResp {
    access_token: Option<String>,
    user_id: Option<i64>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct VkUserInfoResp {
    user: Option<VkUser>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct VkUser {
    user_id: String,
    first_name: String,
    last_name: String,
    email: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vk_pkce_uses_random_verifier_and_s256_challenge() {
        let (verifier, challenge) = generate_vk_pkce();
        let (other_verifier, _) = generate_vk_pkce();

        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge.len(), 43);
        assert_ne!(verifier, other_verifier);
        assert_eq!(URL_SAFE_NO_PAD.decode(&challenge).unwrap().len(), 32);
        assert_eq!(
            challenge,
            URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
        );
    }
}
