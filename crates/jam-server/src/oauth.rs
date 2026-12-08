//! OAuth-вход через Google, Яндекс и VK.
//!
//! GET /auth/oauth/{provider}/start    -> 302 на страницу авторизации провайдера
//! GET /auth/oauth/{provider}/callback -> обмен кода на токен, профиль, JWT
//! Callback возвращает HTML-страницу с JWT (десктопный flow: скопировать в приложение).

use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::response::{Html, IntoResponse, Redirect};
use serde::Deserialize;

use crate::auth;
use crate::config::OauthCreds;
use crate::db::{self, UserRow};
use crate::error::AppError;
use crate::AppState;

const STATE_TTL: Duration = Duration::from_secs(600);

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

/// GET /auth/oauth/{provider}/start
pub async fn start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
) -> Result<Redirect, AppError> {
    validate_provider(&provider)?;
    let creds = creds(&state, &provider)?;
    let redirect_uri = state.config.redirect_uri(&provider);

    // Защита от CSRF: случайный state, проверяется в callback.
    let oauth_state = uuid::Uuid::new_v4().to_string();
    state
        .oauth_states
        .insert(oauth_state.clone(), (provider.clone(), Instant::now()));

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
            "https://oauth.vk.com/authorize?response_type=code\
             &client_id={}&redirect_uri={}&scope=email&state={}",
            urlenc(&creds.client_id),
            urlenc(&redirect_uri),
            urlenc(&oauth_state),
        ),
        _ => unreachable!(),
    };
    Ok(Redirect::temporary(&url))
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

/// GET /auth/oauth/{provider}/callback?code=...&state=...
pub async fn callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> Result<impl IntoResponse, AppError> {
    validate_provider(&provider)?;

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
    match state.oauth_states.remove(&oauth_state) {
        Some((_, (p, at))) if p == provider && at.elapsed() < STATE_TTL => {}
        _ => return Err(AppError::unauthorized("недействительный или истёкший state")),
    }

    let creds = creds(&state, &provider)?;
    let client = &state.http;
    let redirect_uri = state.config.redirect_uri(&provider);

    // Обмен кода на access_token + получение профиля.
    let (oauth_id, display_name) = match provider.as_str() {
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
            (info.sub, name)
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
            (info.id, name)
        }
        "vk" => {
            let token: VkTokenResp = client
                .get("https://oauth.vk.com/access_token")
                .query(&[
                    ("client_id", creds.client_id.as_str()),
                    ("client_secret", creds.client_secret.as_str()),
                    ("code", code.as_str()),
                    ("redirect_uri", redirect_uri.as_str()),
                ])
                .send()
                .await
                .map_err(AppError::internal)?
                .json::<VkTokenResp>()
                .await
                .map_err(AppError::internal)?;
            if let Some(err) = token.error {
                let desc = token.error_description.unwrap_or_default();
                return Err(AppError::unauthorized(format!("обмен кода у vk: {err} {desc}")));
            }
            let access_token = token
                .access_token
                .ok_or_else(|| AppError::unauthorized("vk не вернул access_token"))?;
            let user_id = token
                .user_id
                .ok_or_else(|| AppError::unauthorized("vk не вернул user_id"))?;

            let info: VkUsersGetResp = client
                .get("https://api.vk.com/method/users.get")
                .query(&[
                    ("user_ids", user_id.to_string()),
                    ("access_token", access_token),
                    ("v", "5.131".to_string()),
                ])
                .send()
                .await
                .map_err(AppError::internal)?
                .json()
                .await
                .map_err(AppError::internal)?;

            let name = info
                .response
                .and_then(|mut v| {
                    v.drain(..).next().map(|u| {
                        format!("{} {}", u.first_name, u.last_name).trim().to_string()
                    })
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("vk-{user_id}"));
            (user_id.to_string(), name)
        }
        _ => unreachable!(),
    };

    // Поиск или создание пользователя по (provider, oauth_id).
    let row = match db::find_by_oauth(&state.db, &provider, &oauth_id).await? {
        Some(row) => row,
        None => {
            let row = UserRow {
                id: uuid::Uuid::new_v4().to_string(),
                username: format!("{provider}:{oauth_id}"),
                display_name: display_name.clone(),
                password_hash: None,
                provider: provider.clone(),
                oauth_id: Some(oauth_id.clone()),
            };
            db::insert_user(&state.db, &row).await?;
            tracing::info!(provider = %provider, name = %display_name, "создан OAuth-пользователь");
            row
        }
    };

    let resp = auth::auth_response(&state, &row)?;
    tracing::info!(provider = %provider, user = %row.username, "успешный OAuth-вход");
    Ok(Html(success_page(&resp.user.display_name, &resp.token)))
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
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct VkUsersGetResp {
    response: Option<Vec<VkUser>>,
}

#[derive(Deserialize)]
struct VkUser {
    first_name: String,
    last_name: String,
}
