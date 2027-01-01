//! Discord OAuth2 login, cookie sessions and the authenticated API extractor.

use anyhow::Context as _;
use axum::extract::{FromRequestParts, Query, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use chrono::{TimeDelta, Utc};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::core::duration::parse_db;
use crate::dashboard::api::ApiError;
use crate::dashboard::DashboardState;
use crate::db::dashboard as store;
use crate::db::models::DashboardSession;

/// Session cookie name.
pub const SESSION_COOKIE: &str = "rexion_session";
/// Short-lived cookie binding the OAuth state to this browser.
pub const STATE_COOKIE: &str = "rexion_oauth_state";
/// Session lifetime in days.
pub const SESSION_TTL_DAYS: i64 = 7;
/// Login state lifetime in seconds.
pub const OAUTH_STATE_TTL_SECS: i64 = 600;

const DISCORD_API: &str = "https://discord.com/api/v10";
const DISCORD_AUTHORIZE_URL: &str = "https://discord.com/oauth2/authorize";
const DISCORD_TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
/// `MANAGE_GUILD` (0x20) and `ADMINISTRATOR` (0x8) permission bits.
const MANAGE_GUILD_BIT: u64 = 1 << 5;
const ADMINISTRATOR_BIT: u64 = 1 << 3;
/// `last_seen_at` is refreshed at most this often to avoid a database write per request.
const TOUCH_INTERVAL_SECS: i64 = 300;

// ---------------------------------------------------------------------------------------------
// Token and cookie helpers
// ---------------------------------------------------------------------------------------------

/// 32 random bytes from the OS CSPRNG, hex encoded (64 characters).
pub fn random_token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

/// SHA-256 hex digest used to store session and login-state tokens at rest.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Reads one cookie value from the request headers.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            if let Some((key, value)) = part.trim().split_once('=') {
                if key.trim() == name {
                    return Some(value.trim().to_owned());
                }
            }
        }
    }
    None
}

fn build_cookie(name: &str, value: &str, max_age_secs: i64, path: &str, secure: bool) -> String {
    let mut cookie =
        format!("{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn attach_cookie(response: &mut Response, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

fn redirect_with_cookie(location: &str, cookies: &[String]) -> Response {
    let mut response = Redirect::to(location).into_response();
    for cookie in cookies {
        attach_cookie(&mut response, cookie);
    }
    response
}

fn auth_failed() -> Response {
    Redirect::to("/?auth=error").into_response()
}

// ---------------------------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------------------------

/// `GET /auth/login` redirects to Discord's OAuth2 consent screen.
pub async fn login(State(state): State<DashboardState>) -> Response {
    let state_token = random_token();
    let state_hash = hash_token(&state_token);
    if let Err(error) = store::insert_oauth_state(
        &state.pool,
        &state_hash,
        TimeDelta::seconds(OAUTH_STATE_TTL_SECS),
    )
    .await
    {
        tracing::error!(%error, "dashboard: failed to store OAuth state");
        return (StatusCode::INTERNAL_SERVER_ERROR, "Dashboard unavailable").into_response();
    }

    let Ok(mut url) = url::Url::parse(DISCORD_AUTHORIZE_URL) else {
        return (StatusCode::INTERNAL_SERVER_ERROR, "Dashboard unavailable").into_response();
    };
    url.query_pairs_mut()
        .append_pair("client_id", &state.client_id)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", &state.redirect_uri())
        .append_pair("scope", "identify guilds")
        .append_pair("state", &state_token);

    let cookie = build_cookie(
        STATE_COOKIE,
        &state_token,
        OAUTH_STATE_TTL_SECS,
        "/auth",
        state.secure_cookies,
    );
    redirect_with_cookie(url.as_str(), &[cookie])
}

/// Query string sent back by Discord to `/auth/callback`.
#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct DiscordUser {
    id: String,
    username: String,
    #[serde(default)]
    global_name: Option<String>,
    #[serde(default)]
    avatar: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DiscordGuild {
    id: String,
    #[serde(default)]
    owner: bool,
    #[serde(default)]
    permissions: serde_json::Value,
}

/// `GET /auth/callback` completes the authorization code flow and starts a session.
pub async fn callback(
    State(state): State<DashboardState>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Response {
    match complete_login(&state, &query, &headers).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, "dashboard: OAuth callback failed");
            auth_failed()
        }
    }
}

async fn complete_login(
    state: &DashboardState,
    query: &CallbackQuery,
    headers: &HeaderMap,
) -> anyhow::Result<Response> {
    if query.error.is_some() {
        anyhow::bail!("authorization was denied");
    }
    let code = query
        .code
        .as_deref()
        .filter(|value| !value.is_empty())
        .context("missing authorization code")?;
    let returned_state = query
        .state
        .as_deref()
        .filter(|value| !value.is_empty())
        .context("missing state parameter")?;
    let cookie_state = cookie_value(headers, STATE_COOKIE).context("missing state cookie")?;
    if cookie_state != returned_state {
        anyhow::bail!("state cookie mismatch");
    }
    let consumed = store::consume_oauth_state(&state.pool, &hash_token(returned_state)).await?;
    if !consumed {
        anyhow::bail!("login state is expired or was already used");
    }

    let redirect_uri = state.redirect_uri();
    let token: TokenResponse = state
        .client
        .post(DISCORD_TOKEN_URL)
        .form(&[
            ("client_id", state.client_id.as_str()),
            ("client_secret", state.client_secret.as_str()),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri.as_str()),
        ])
        .send()
        .await
        .context("token request failed")?
        .error_for_status()
        .context("token endpoint rejected the code")?
        .json()
        .await
        .context("invalid token response")?;

    let user: DiscordUser = state
        .client
        .get(format!("{DISCORD_API}/users/@me"))
        .bearer_auth(&token.access_token)
        .send()
        .await
        .context("user request failed")?
        .error_for_status()
        .context("user endpoint rejected the token")?
        .json()
        .await
        .context("invalid user response")?;

    let guilds: Vec<DiscordGuild> = state
        .client
        .get(format!("{DISCORD_API}/users/@me/guilds"))
        .query(&[("limit", "200")])
        .bearer_auth(&token.access_token)
        .send()
        .await
        .context("guild list request failed")?
        .error_for_status()
        .context("guild list endpoint rejected the token")?
        .json()
        .await
        .context("invalid guild list response")?;

    let admin_guilds: Vec<String> = guilds
        .into_iter()
        .filter(|guild| {
            guild.owner
                || permission_bits(&guild.permissions) & (MANAGE_GUILD_BIT | ADMINISTRATOR_BIT) != 0
        })
        .map(|guild| guild.id)
        .collect();
    let admin_json = serde_json::to_string(&admin_guilds)?;

    // Rotate: drop any session this browser already held.
    if let Some(existing) = cookie_value(headers, SESSION_COOKIE) {
        let _ = store::delete_dashboard_session(&state.pool, &hash_token(&existing)).await;
    }

    let session_token = random_token();
    let csrf_token = random_token();
    let session_hash = hash_token(&session_token);
    store::create_dashboard_session(
        &state.pool,
        &store::NewDashboardSession {
            token_hash: &session_hash,
            user_id: &user.id,
            username: &user.username,
            global_name: user.global_name.as_deref(),
            avatar: user.avatar.as_deref(),
            csrf_token: &csrf_token,
            admin_guilds_json: &admin_json,
            ttl: TimeDelta::days(SESSION_TTL_DAYS),
        },
    )
    .await?;

    tracing::info!(
        user_id = %user.id,
        manageable_guilds = admin_guilds.len(),
        "dashboard: user signed in"
    );

    let session_cookie = build_cookie(
        SESSION_COOKIE,
        &session_token,
        SESSION_TTL_DAYS * 24 * 60 * 60,
        "/",
        state.secure_cookies,
    );
    let clear_state_cookie = build_cookie(STATE_COOKIE, "", 0, "/auth", state.secure_cookies);
    Ok(redirect_with_cookie(
        "/",
        &[session_cookie, clear_state_cookie],
    ))
}

/// `POST /auth/logout` deletes the session and clears the cookie.
pub async fn logout(State(state): State<DashboardState>, auth: AuthSession) -> Response {
    if let Err(error) = store::delete_dashboard_session(&state.pool, &auth.token_hash).await {
        tracing::warn!(%error, "dashboard: failed to delete session on logout");
    }
    let clear = build_cookie(SESSION_COOKIE, "", 0, "/", state.secure_cookies);
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    attach_cookie(&mut response, &clear);
    response
}

fn permission_bits(value: &serde_json::Value) -> u64 {
    match value {
        serde_json::Value::String(raw) => raw.parse::<u64>().unwrap_or(0),
        serde_json::Value::Number(number) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------------
// Session extractor
// ---------------------------------------------------------------------------------------------

/// Authenticated dashboard session read from the session cookie. Mutating requests must also
/// carry a matching `X-CSRF-Token` header.
pub struct AuthSession {
    pub token_hash: String,
    pub session: DashboardSession,
    pub admin_guilds: Vec<String>,
}

impl AuthSession {
    pub fn is_admin_of(&self, guild_id: &str) -> bool {
        self.admin_guilds.iter().any(|id| id == guild_id)
    }
}

impl FromRequestParts<DashboardState> for AuthSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DashboardState,
    ) -> Result<Self, Self::Rejection> {
        let token =
            cookie_value(&parts.headers, SESSION_COOKIE).ok_or_else(ApiError::unauthorized)?;
        let token_hash = hash_token(&token);
        let session = store::get_dashboard_session(&state.pool, &token_hash)
            .await?
            .ok_or_else(ApiError::unauthorized)?;

        if !matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS) {
            let provided = parts
                .headers
                .get("x-csrf-token")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            if provided.is_empty() || provided != session.csrf_token {
                return Err(ApiError::forbidden(
                    "Your session token is missing or out of date. Reload the dashboard and try again.",
                ));
            }
        }

        if should_touch(&session.last_seen_at) {
            if let Err(error) = store::touch_dashboard_session(&state.pool, &token_hash).await {
                tracing::warn!(%error, "dashboard: failed to update session activity");
            }
        }

        let admin_guilds: Vec<String> =
            serde_json::from_str(&session.admin_guilds_json).unwrap_or_default();
        Ok(Self {
            token_hash,
            session,
            admin_guilds,
        })
    }
}

fn should_touch(last_seen_at: &str) -> bool {
    match parse_db(last_seen_at) {
        Ok(last) => Utc::now() - last >= TimeDelta::seconds(TOUCH_INTERVAL_SECS),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_long_random_and_hashed_deterministically() {
        let first = random_token();
        let second = random_token();
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));

        let hash = hash_token("rexion");
        assert_eq!(hash.len(), 64);
        assert_eq!(hash, hash_token("rexion"));
        assert_ne!(hash, hash_token("Rexion"));
        // Known SHA-256 test vector.
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn cookies_parse_from_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("theme=dark; rexion_session=abc123; other=1"),
        );
        assert_eq!(
            cookie_value(&headers, "rexion_session").as_deref(),
            Some("abc123")
        );
        assert_eq!(cookie_value(&headers, "theme").as_deref(), Some("dark"));
        assert_eq!(cookie_value(&headers, "missing"), None);
        assert_eq!(cookie_value(&HeaderMap::new(), "rexion_session"), None);

        let cookie = build_cookie("rexion_session", "abc123", 60, "/", true);
        assert!(cookie.contains("rexion_session=abc123"));
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Lax"));
        assert!(cookie.contains("Secure"));
        assert!(cookie.contains("Path=/"));
        assert!(!build_cookie("a", "b", 0, "/auth", false).contains("Secure"));
    }

    #[test]
    fn permission_bitfields_accept_strings_and_numbers() {
        let manage = serde_json::json!("32");
        let combined = serde_json::json!("8");
        let number = serde_json::json!(32);
        assert_ne!(
            permission_bits(&manage) & (MANAGE_GUILD_BIT | ADMINISTRATOR_BIT),
            0
        );
        assert_ne!(
            permission_bits(&combined) & (MANAGE_GUILD_BIT | ADMINISTRATOR_BIT),
            0
        );
        assert_ne!(permission_bits(&number) & MANAGE_GUILD_BIT, 0);
        // Only Send Messages (0x800) does not grant dashboard access.
        assert_eq!(
            permission_bits(&serde_json::json!("2048")) & (MANAGE_GUILD_BIT | ADMINISTRATOR_BIT),
            0
        );
        assert_eq!(permission_bits(&serde_json::json!(null)), 0);
        assert_eq!(permission_bits(&serde_json::json!("garbage")), 0);
    }

    #[test]
    fn touch_interval_handling() {
        assert!(should_touch("not-a-date"));
        assert!(should_touch("2000-01-01T00:00:00Z"));
        let now = crate::core::duration::now_db();
        assert!(!should_touch(&now));
    }
}
