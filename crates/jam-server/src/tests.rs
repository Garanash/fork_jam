use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use jam_core::{
    AuthProvider, AuthResponse, InvitationInfo, RegisterRequest, RoomInfo, UserProfile,
};
use serde::de::DeserializeOwned;
use tower::ServiceExt;

use crate::config::Config;
use crate::{app, db, oauth, rooms, AppState};

async fn test_state() -> AppState {
    let db_path = std::env::temp_dir()
        .join(format!("jam-server-test-{}.db", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();
    let config = Config {
        http_port: 0,
        media_port: 0,
        jwt_secret: "test-secret".to_string(),
        db_path: db_path.clone(),
        public_url: "http://localhost".to_string(),
        google: None,
        yandex: None,
        vk: None,
        vk_service_token: None,
    };
    let pool = db::init(&db_path).await.unwrap();
    let rooms = rooms::load(&pool).await.unwrap();
    AppState {
        config: std::sync::Arc::new(config),
        db: pool,
        rooms,
        oauth_states: Default::default(),
        oauth_grants: Default::default(),
        relay: Default::default(),
        http: reqwest::Client::new(),
    }
}

async fn response(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, Vec<u8>, Option<String>) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, body, location)
}

async fn json_response<T: DeserializeOwned>(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<serde_json::Value>,
) -> (StatusCode, Option<T>, Option<String>) {
    let (status, body, location) = response(app, method, uri, token, body).await;
    let parsed = if status.is_success() && !body.is_empty() {
        Some(serde_json::from_slice(&body).unwrap())
    } else {
        None
    };
    (status, parsed, location)
}

async fn register(app: &axum::Router, username: &str) -> AuthResponse {
    let request = RegisterRequest {
        username: username.to_string(),
        password: "test-password".to_string(),
        display_name: Some(username.to_string()),
    };
    let (status, auth, _) = json_response::<AuthResponse>(
        app,
        Method::POST,
        "/auth/register",
        None,
        Some(serde_json::to_value(request).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    auth.unwrap()
}

#[tokio::test]
async fn web_state_and_one_time_oauth_grant() {
    let mut state = test_state().await;
    state.config = std::sync::Arc::new(Config {
        google: Some(crate::config::OauthCreds {
            client_id: "test-client".to_string(),
            client_secret: "test-client-secret".to_string(),
        }),
        ..(*state.config).clone()
    });
    let app = app(state.clone());

    let (status, _, location) = response(
        &app,
        Method::GET,
        "/auth/oauth/google/start?client=web",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
    let location = location.unwrap();
    let oauth_state = location
        .split("state=")
        .nth(1)
        .and_then(|tail| tail.split('&').next())
        .unwrap();
    assert!(state.oauth_states.get(oauth_state).unwrap().web);

    let auth = register(&app, "grant-user").await;
    let grant = oauth::issue_web_grant(&state, &auth.user.id.to_string());
    assert!(!grant.contains('.'));

    let body = serde_json::json!({ "grant": grant });
    let (status, exchanged, _) = json_response::<AuthResponse>(
        &app,
        Method::POST,
        "/auth/oauth/exchange",
        None,
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(exchanged.unwrap().user.id, auth.user.id);

    let (status, _, _) =
        response(&app, Method::POST, "/auth/oauth/exchange", None, Some(body)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn me_returns_current_profile_and_duplicate_nickname_is_conflict() {
    let state = test_state().await;
    let app = app(state.clone());
    let alice = register(&app, "alice_profile").await;
    let bob = register(&app, "bob_profile").await;
    assert_eq!(alice.user.provider, AuthProvider::Local);
    assert_eq!(alice.user.nickname, "alice_profile");

    let (status, me, _) =
        json_response::<UserProfile>(&app, Method::GET, "/auth/me", Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me.unwrap().nickname, "alice_profile");

    let (status, updated, _) = json_response::<UserProfile>(
        &app,
        Method::PATCH,
        "/profile",
        Some(&alice.token),
        Some(serde_json::json!({
            "display_name": "Alice Updated",
            "nickname": "@New_Nick"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated = updated.unwrap();
    assert_eq!(updated.display_name, "Alice Updated");
    assert_eq!(updated.nickname, "New_Nick");
    assert_eq!(updated.username, "alice_profile");

    let (status, me, _) =
        json_response::<UserProfile>(&app, Method::GET, "/auth/me", Some(&alice.token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me.unwrap().display_name, "Alice Updated");

    let (status, _, _) = response(
        &app,
        Method::PATCH,
        "/profile",
        Some(&bob.token),
        Some(serde_json::json!({ "nickname": "new_nick" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let unchanged = db::find_by_id(&state.db, &bob.user.id.to_string())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.username, "bob_profile");
}

#[tokio::test]
async fn protected_room_password_and_invited_join() {
    let state = test_state().await;
    let app = app(state.clone());
    let owner = register(&app, "room-owner").await;
    let guest = register(&app, "room-guest").await;
    let invited = register(&app, "room-invited").await;

    let (status, room, _) = json_response::<RoomInfo>(
        &app,
        Method::POST,
        "/rooms",
        Some(&owner.token),
        Some(serde_json::json!({
            "name": "Protected",
            "password": "correct-password"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let room = room.unwrap();
    assert!(room.password_protected);

    let (status, fetched, _) = json_response::<RoomInfo>(
        &app,
        Method::GET,
        &format!("/rooms/{}", room.id),
        Some(&guest.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(fetched.unwrap().password_protected);

    for body in [
        serde_json::json!({ "password": "wrong-password" }),
        serde_json::json!({}),
    ] {
        let (status, _, _) = response(
            &app,
            Method::POST,
            &format!("/rooms/{}/join", room.id),
            Some(&guest.token),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    let (status, _, _) = json_response::<RoomInfo>(
        &app,
        Method::POST,
        &format!("/rooms/{}/join", room.id),
        Some(&guest.token),
        Some(serde_json::json!({ "password": "correct-password" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = response(
        &app,
        Method::POST,
        &format!("/rooms/{}/invitations", room.id),
        Some(&owner.token),
        Some(serde_json::json!({ "nickname": invited.user.nickname })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, invitations, _) = json_response::<Vec<InvitationInfo>>(
        &app,
        Method::GET,
        "/invitations",
        Some(&invited.token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let invitations = invitations.unwrap();
    assert_eq!(invitations.len(), 1);
    assert_eq!(invitations[0].room.id, room.id);
    assert_eq!(invitations[0].status, "invited");

    let (status, _, _) = json_response::<RoomInfo>(
        &app,
        Method::POST,
        &format!("/rooms/{}/join", room.id),
        Some(&invited.token),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        db::membership(
            &state.db,
            &room.id.to_string(),
            &invited.user.id.to_string()
        )
        .await
        .unwrap()
        .as_deref(),
        Some("member")
    );
}

#[tokio::test]
async fn rooms_and_members_survive_new_room_store() {
    let state = test_state().await;
    let app = app(state.clone());
    let owner = register(&app, "persistent-owner").await;
    let invited = register(&app, "persistent-invited").await;
    let (_, room, _) = json_response::<RoomInfo>(
        &app,
        Method::POST,
        "/rooms",
        Some(&owner.token),
        Some(serde_json::json!({
            "name": "Persistent",
            "password": "secret"
        })),
    )
    .await;
    let room = room.unwrap();
    let (status, _, _) = response(
        &app,
        Method::POST,
        &format!("/rooms/{}/invitations", room.id),
        Some(&owner.token),
        Some(serde_json::json!({ "nickname": invited.user.nickname })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let restored = rooms::load(&state.db).await.unwrap();
    let restored_room = restored.get(&room.id).unwrap();
    assert_eq!(restored_room.name, "Persistent");
    assert!(restored_room.info().password_protected);
    assert_eq!(restored_room.owner, owner.user.id);
    assert_eq!(
        db::membership(&state.db, &room.id.to_string(), &owner.user.id.to_string())
            .await
            .unwrap()
            .as_deref(),
        Some("owner")
    );
    assert_eq!(
        db::membership(
            &state.db,
            &room.id.to_string(),
            &invited.user.id.to_string()
        )
        .await
        .unwrap()
        .as_deref(),
        Some("invited")
    );
}
