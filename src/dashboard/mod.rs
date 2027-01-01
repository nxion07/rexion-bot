//! Embedded web dashboard: Discord OAuth2 login, a per-guild settings API and an embedded
//! single-page frontend. The listener only starts when OAuth credentials are configured.

pub mod api;
pub mod auth;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::Request;
use axum::http::{header, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use poise::serenity_prelude as serenity;
use serenity::Http;
use sqlx::SqlitePool;
use tokio::task::JoinHandle;

use crate::core::config::DashboardConfig;
use crate::core::error::BotError;

const INDEX_HTML: &str = include_str!("static/index.html");
const APP_CSS: &str = include_str!("static/app.css");
const APP_JS: &str = include_str!("static/app.js");

const HTML_CSP: &str = "default-src 'self'; img-src 'self' https://cdn.discordapp.com data:; \
     style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self'; \
     frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// Shared state for every dashboard handler.
#[derive(Clone)]
pub struct DashboardState {
    pub pool: SqlitePool,
    pub http: Arc<Http>,
    pub client: reqwest::Client,
    pub client_id: String,
    pub client_secret: String,
    pub base_url: String,
    pub secure_cookies: bool,
}

impl DashboardState {
    pub fn new(
        pool: SqlitePool,
        http: Arc<Http>,
        config: &DashboardConfig,
        client: reqwest::Client,
    ) -> Self {
        Self {
            pool,
            http,
            client,
            client_id: config.client_id.clone(),
            client_secret: config.client_secret.clone(),
            base_url: config.base_url.clone(),
            secure_cookies: config.secure_cookies(),
        }
    }

    /// Redirect URI registered in the Discord Developer Portal (`{base_url}/auth/callback`).
    pub fn redirect_uri(&self) -> String {
        format!("{}/auth/callback", self.base_url)
    }
}

/// Builds the complete dashboard router (pages, auth routes and JSON API).
pub fn router(state: DashboardState) -> Router {
    let pages: Router<DashboardState> = Router::new()
        .route("/", get(index_html))
        .route("/app.css", get(app_css))
        .route("/app.js", get(app_js))
        .route("/healthz", get(healthz));

    let auth_routes: Router<DashboardState> = Router::new()
        .route("/auth/login", get(auth::login))
        .route("/auth/callback", get(auth::callback))
        .route("/auth/logout", post(auth::logout))
        .layer(middleware::from_fn(no_store));

    let api_routes: Router<DashboardState> = Router::new()
        .route("/api/me", get(api::me))
        .route("/api/guilds/{guild_id}/overview", get(api::overview))
        .route("/api/guilds/{guild_id}/resources", get(api::resources))
        .route(
            "/api/guilds/{guild_id}/modules/{module}",
            post(api::set_module),
        )
        .route(
            "/api/guilds/{guild_id}/settings",
            patch(api::update_settings),
        )
        .route("/api/guilds/{guild_id}/automod", patch(api::update_automod))
        .route("/api/guilds/{guild_id}/automod/words", post(api::add_word))
        .route(
            "/api/guilds/{guild_id}/automod/words/delete",
            post(api::delete_word),
        )
        .route(
            "/api/guilds/{guild_id}/automod/words/clear",
            post(api::clear_words),
        )
        .route(
            "/api/guilds/{guild_id}/automod/exempt-channels",
            post(api::add_exempt_channel),
        )
        .route(
            "/api/guilds/{guild_id}/automod/exempt-channels/delete",
            post(api::delete_exempt_channel),
        )
        .route(
            "/api/guilds/{guild_id}/automod/exempt-roles",
            post(api::add_exempt_role),
        )
        .route(
            "/api/guilds/{guild_id}/automod/exempt-roles/delete",
            post(api::delete_exempt_role),
        )
        .route(
            "/api/guilds/{guild_id}/automod/raid",
            patch(api::update_raid),
        )
        .route(
            "/api/guilds/{guild_id}/automod/raid/unlock",
            post(api::lift_lockdown),
        )
        .route(
            "/api/guilds/{guild_id}/automod/verification/disable",
            post(api::disable_verification),
        )
        .route(
            "/api/guilds/{guild_id}/messages/settings",
            patch(api::update_message_settings),
        )
        .route(
            "/api/guilds/{guild_id}/messages/saved",
            post(api::save_saved_message),
        )
        .route(
            "/api/guilds/{guild_id}/messages/saved/{name}",
            axum::routing::delete(api::delete_saved_message),
        )
        .route(
            "/api/guilds/{guild_id}/messages/auto-responses",
            post(api::save_auto_response),
        )
        .route(
            "/api/guilds/{guild_id}/messages/auto-responses/delete",
            post(api::delete_auto_response),
        )
        .route(
            "/api/guilds/{guild_id}/messages/custom-commands",
            post(api::save_custom_command),
        )
        .route(
            "/api/guilds/{guild_id}/messages/custom-commands/{name}",
            axum::routing::delete(api::delete_custom_command),
        )
        .route(
            "/api/guilds/{guild_id}/messages/announcements",
            post(api::create_announcement),
        )
        .route(
            "/api/guilds/{guild_id}/messages/announcements/{id}/cancel",
            post(api::cancel_announcement),
        )
        .layer(middleware::from_fn(no_store));

    pages.merge(auth_routes).merge(api_routes).with_state(state)
}

/// Binds the dashboard listener and serves it on a background task.
pub async fn spawn(
    pool: SqlitePool,
    http: Arc<Http>,
    config: DashboardConfig,
) -> Result<JoinHandle<()>, BotError> {
    let listener = tokio::net::TcpListener::bind(config.addr).await?;
    let local_addr = listener.local_addr()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| {
            BotError::Other(format!("failed to build dashboard HTTP client: {error}"))
        })?;
    let state = DashboardState::new(pool, http, &config, client);
    let app = router(state);
    tracing::info!(
        address = %local_addr,
        base_url = %config.base_url,
        "dashboard listening"
    );
    Ok(tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::error!(%error, "dashboard server stopped");
        }
    }))
}

/// API and auth responses are never cached by the browser or intermediaries.
async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn index_html() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::CONTENT_SECURITY_POLICY, HTML_CSP),
        ],
        INDEX_HTML,
    )
}

async fn app_css() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        APP_CSS,
    )
}

async fn app_js() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        APP_JS,
    )
}

async fn healthz() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}
