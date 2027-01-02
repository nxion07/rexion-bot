//! Integration tests for the embedded dashboard: auth gating, CSRF, guild access control and
//! every settings route against an in-memory database.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::Router;
use chrono::TimeDelta;
use http_body_util::BodyExt;
use poise::serenity_prelude::{GuildId, Http};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tower::ServiceExt;

use rexion_bot::core::config::DashboardConfig;
use rexion_bot::dashboard::auth::{hash_token, SESSION_COOKIE};
use rexion_bot::dashboard::{router, DashboardState};
use rexion_bot::db;
use rexion_bot::db::dashboard::NewDashboardSession;

const ADMIN_GUILD: &str = "100";
const SECOND_GUILD: &str = "200";
const MISSING_GUILD: &str = "400";
const SESSION_TOKEN: &str = "test-session-token-0123456789abcdef";
const CSRF_TOKEN: &str = "test-csrf-token";

struct Harness {
    app: Router,
    pool: SqlitePool,
}

impl Harness {
    async fn new() -> Self {
        let pool = db::init_memory().await.expect("memory database");
        db::dashboard::update_guild_profile(&pool, GuildId::new(100), "Alpha", Some("icon-a"))
            .await
            .expect("profile 100");
        db::dashboard::update_guild_profile(&pool, GuildId::new(200), "Beta", None)
            .await
            .expect("profile 200");
        db::dashboard::update_guild_profile(&pool, GuildId::new(300), "Gamma", None)
            .await
            .expect("profile 300");

        let token_hash = hash_token(SESSION_TOKEN);
        let admin_json = json!([ADMIN_GUILD, SECOND_GUILD, MISSING_GUILD]).to_string();
        db::dashboard::create_dashboard_session(
            &pool,
            &NewDashboardSession {
                token_hash: &token_hash,
                user_id: "42",
                username: "operator",
                global_name: Some("Operator"),
                avatar: Some("avatar-hash"),
                csrf_token: CSRF_TOKEN,
                admin_guilds_json: &admin_json,
                ttl: TimeDelta::days(1),
            },
        )
        .await
        .expect("session");

        let config = DashboardConfig {
            client_id: "1585679536819802194".to_owned(),
            client_secret: "test-secret".to_owned(),
            base_url: "http://127.0.0.1:8080".to_owned(),
            addr: "127.0.0.1:0".parse().expect("addr"),
        };
        let state = DashboardState::new(
            pool.clone(),
            Arc::new(Http::new("test-token")),
            &config,
            reqwest::Client::new(),
        );
        Self {
            app: router(state),
            pool,
        }
    }

    async fn anon(&self, method: Method, path: &str, body: Option<Value>) -> TestResponse {
        self.request(method, path, None, None, body).await
    }

    async fn get(&self, path: &str) -> TestResponse {
        self.request(Method::GET, path, Some(SESSION_TOKEN), None, None)
            .await
    }

    async fn post(&self, path: &str, body: Value) -> TestResponse {
        self.request(
            Method::POST,
            path,
            Some(SESSION_TOKEN),
            Some(CSRF_TOKEN),
            Some(body),
        )
        .await
    }

    async fn patch(&self, path: &str, body: Value) -> TestResponse {
        self.request(
            Method::PATCH,
            path,
            Some(SESSION_TOKEN),
            Some(CSRF_TOKEN),
            Some(body),
        )
        .await
    }

    async fn delete(&self, path: &str) -> TestResponse {
        self.request(
            Method::DELETE,
            path,
            Some(SESSION_TOKEN),
            Some(CSRF_TOKEN),
            None,
        )
        .await
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        session: Option<&str>,
        csrf: Option<&str>,
        body: Option<Value>,
    ) -> TestResponse {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(session) = session {
            builder = builder.header("cookie", format!("{SESSION_COOKIE}={session}"));
        }
        if let Some(csrf) = csrf {
            builder = builder.header("x-csrf-token", csrf);
        }
        let request = match body {
            Some(value) => builder
                .header("content-type", "application/json")
                .body(Body::from(value.to_string()))
                .expect("request"),
            None => builder.body(Body::empty()).expect("request"),
        };
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        TestResponse {
            status,
            headers,
            body: bytes.to_vec(),
        }
    }
}

struct TestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl TestResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }

    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).expect("utf8 body")
    }

    fn header(&self, name: &str) -> String {
        self.headers
            .get(name)
            .unwrap_or_else(|| panic!("missing header {name}"))
            .to_str()
            .expect("ascii header")
            .to_owned()
    }

    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .map(|value| value.to_str().expect("cookie").to_owned())
            .collect()
    }
}

async fn pending_tasks(pool: &SqlitePool, kind: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM scheduled_tasks WHERE kind = ? AND status = 'pending'")
        .bind(kind)
        .fetch_one(pool)
        .await
        .expect("count tasks")
}

// ---------------------------------------------------------------------------------------------
// Public pages and session gating
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn public_pages_and_health_are_served() {
    let h = Harness::new().await;

    let index = h.anon(Method::GET, "/", None).await;
    assert_eq!(index.status, StatusCode::OK);
    assert!(index.header("content-type").starts_with("text/html"));
    assert!(index
        .header("content-security-policy")
        .contains("default-src 'self'"));
    assert_eq!(index.header("x-frame-options"), "DENY");
    assert!(index.text().contains("REXION Dashboard"));

    let css = h.anon(Method::GET, "/app.css", None).await;
    assert_eq!(css.status, StatusCode::OK);
    assert!(css.header("content-type").starts_with("text/css"));
    assert!(css.text().contains("--accent"));

    let js = h.anon(Method::GET, "/app.js", None).await;
    assert_eq!(js.status, StatusCode::OK);
    assert!(js.header("content-type").starts_with("text/javascript"));
    assert!(js.text().contains("/api/me"));

    let health = h.anon(Method::GET, "/healthz", None).await;
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.json(), json!({ "status": "ok" }));
}

#[tokio::test]
async fn api_requires_a_valid_session_cookie() {
    let h = Harness::new().await;

    let missing = h.anon(Method::GET, "/api/me", None).await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert!(missing.json()["error"].is_string());
    assert_eq!(missing.header("cache-control"), "no-store");

    let wrong = h
        .request(Method::GET, "/api/me", Some("not-a-real-token"), None, None)
        .await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);

    let overview = h.anon(Method::GET, "/api/guilds/100/overview", None).await;
    assert_eq!(overview.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn me_returns_only_manageable_guilds_the_bot_is_in() {
    let h = Harness::new().await;
    let response = h.get("/api/me").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();

    assert_eq!(body["user"]["id"], "42");
    assert_eq!(body["user"]["username"], "operator");
    assert_eq!(body["user"]["global_name"], "Operator");
    assert_eq!(body["user"]["avatar"], "avatar-hash");
    assert_eq!(body["csrf"], CSRF_TOKEN);

    let guilds = body["guilds"].as_array().expect("guilds array");
    let ids: Vec<&str> = guilds
        .iter()
        .map(|guild| guild["id"].as_str().expect("guild id"))
        .collect();
    // 300 is in the bot database but not manageable; 400 is manageable but the bot is not in it.
    assert_eq!(ids, vec![ADMIN_GUILD, SECOND_GUILD]);
    assert_eq!(guilds[0]["name"], "Alpha");
    assert_eq!(guilds[0]["icon"], "icon-a");
    assert_eq!(guilds[1]["name"], "Beta");
    assert!(guilds[1]["icon"].is_null());
}

#[tokio::test]
async fn mutations_require_matching_csrf_token() {
    let h = Harness::new().await;

    let no_token = h
        .request(
            Method::POST,
            "/api/guilds/100/modules/automod",
            Some(SESSION_TOKEN),
            None,
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(no_token.status, StatusCode::FORBIDDEN);
    assert!(no_token.json()["error"].is_string());

    let wrong_token = h
        .request(
            Method::POST,
            "/api/guilds/100/modules/automod",
            Some(SESSION_TOKEN),
            Some("wrong"),
            Some(json!({ "enabled": false })),
        )
        .await;
    assert_eq!(wrong_token.status, StatusCode::FORBIDDEN);

    let enabled = rexion_bot::db::settings::is_module_enabled(
        &h.pool,
        GuildId::new(100),
        rexion_bot::core::module::Module::AutoMod,
    )
    .await
    .expect("module state");
    assert!(enabled, "rejected request must not change state");

    let toggled = h
        .post(
            "/api/guilds/100/modules/automod",
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!(toggled.status, StatusCode::OK);
    assert_eq!(toggled.json(), json!({ "ok": true }));
    assert!(!rexion_bot::db::settings::is_module_enabled(
        &h.pool,
        GuildId::new(100),
        rexion_bot::core::module::Module::AutoMod
    )
    .await
    .expect("module state"));

    let overview = h.get("/api/guilds/100/overview").await.json();
    let automod = overview["modules"]
        .as_array()
        .expect("modules")
        .iter()
        .find(|module| module["id"] == "automod")
        .expect("automod module");
    assert_eq!(automod["enabled"], false);
    assert_eq!(automod["title"], "AutoMod & Anti-Spam");
}

#[tokio::test]
async fn guild_access_is_checked_per_request() {
    let h = Harness::new().await;

    let not_admin = h.get("/api/guilds/300/overview").await;
    assert_eq!(not_admin.status, StatusCode::FORBIDDEN);
    assert!(not_admin.json()["error"]
        .as_str()
        .unwrap()
        .contains("Manage Server"));

    let not_in_bot = h.get("/api/guilds/400/overview").await;
    assert_eq!(not_in_bot.status, StatusCode::NOT_FOUND);
    assert!(not_in_bot.json()["error"]
        .as_str()
        .unwrap()
        .contains("not in"));

    let bad_id = h.get("/api/guilds/not-a-number/overview").await;
    assert_eq!(bad_id.status, StatusCode::BAD_REQUEST);

    let forbidden_toggle = h
        .post(
            "/api/guilds/300/modules/automod",
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!(forbidden_toggle.status, StatusCode::FORBIDDEN);

    let bad_module = h
        .post(
            "/api/guilds/100/modules/unknown",
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!(bad_module.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad_module.json()["error"], "Unknown module.");

    // Resources is authenticated too; without a session it never reaches Discord.
    let resources = h.anon(Method::GET, "/api/guilds/100/resources", None).await;
    assert_eq!(resources.status, StatusCode::UNAUTHORIZED);

    let resources_forbidden = h.get("/api/guilds/300/resources").await;
    assert_eq!(resources_forbidden.status, StatusCode::FORBIDDEN);
}

// ---------------------------------------------------------------------------------------------
// Overview and settings
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn overview_exposes_defaults_and_settings_update() {
    let h = Harness::new().await;

    let response = h.get("/api/guilds/100/overview").await;
    assert_eq!(response.status, StatusCode::OK);
    let body = response.json();

    assert_eq!(body["guild"]["id"], "100");
    assert_eq!(body["guild"]["name"], "Alpha");
    assert_eq!(body["guild"]["icon"], "icon-a");
    assert_eq!(body["modules"].as_array().expect("modules").len(), 10);
    assert_eq!(body["settings"]["dm_on_action"], true);
    assert!(body["settings"]["mod_log_channel"].is_null());
    assert_eq!(body["automod"]["settings"]["block_invites"], false);
    assert_eq!(body["automod"]["settings"]["caps_percent"], 70);
    assert_eq!(body["automod"]["settings"]["duplicate_threshold"], 3);
    assert_eq!(body["automod"]["settings"]["mention_limit"], 0);
    assert_eq!(body["automod"]["settings"]["spam_threshold"], 5);
    assert_eq!(body["automod"]["settings"]["spam_window_secs"], 5);
    assert_eq!(body["automod"]["settings"]["action"], "delete");
    assert_eq!(body["automod"]["raid"]["lockdown_active"], false);
    assert_eq!(body["automod"]["verification"]["enabled"], false);
    assert_eq!(body["messages"]["settings"]["command_prefix"], "!");
    assert_eq!(
        body["messages"]["settings"]["custom_commands_enabled"],
        true
    );
    assert_eq!(
        body["messages"]["saved"].as_array().expect("saved").len(),
        0
    );
    assert_eq!(
        body["invites"]["leaderboard"]
            .as_array()
            .expect("board")
            .len(),
        0
    );
    assert_eq!(
        body["invites"]["recent"].as_array().expect("recent").len(),
        0
    );

    let patched = h
        .patch(
            "/api/guilds/100/settings",
            json!({
                "dm_on_action": false,
                "mod_log_channel": "555",
                "message_log_channel": "",
                "member_log_channel": null,
                "join_log_channel": " 666 ",
            }),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK);
    let after = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(after["settings"]["dm_on_action"], false);
    assert_eq!(after["settings"]["mod_log_channel"], "555");
    assert!(after["settings"]["message_log_channel"].is_null());
    assert!(after["settings"]["member_log_channel"].is_null());
    assert_eq!(after["settings"]["join_log_channel"], "666");

    let invalid = h
        .patch(
            "/api/guilds/100/settings",
            json!({
                "dm_on_action": true,
                "mod_log_channel": "not-a-channel",
            }),
        )
        .await;
    assert_eq!(invalid.status, StatusCode::BAD_REQUEST);
    // Unchanged by the rejected request.
    let still = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(still["settings"]["dm_on_action"], false);
    assert_eq!(still["settings"]["mod_log_channel"], "555");
}

// ---------------------------------------------------------------------------------------------
// AutoMod
// ---------------------------------------------------------------------------------------------

fn automod_body() -> Value {
    json!({
        "block_invites": true,
        "block_links": true,
        "block_caps": true,
        "caps_percent": 80,
        "block_duplicates": true,
        "duplicate_threshold": 4,
        "mention_limit": 6,
        "spam_enabled": true,
        "spam_threshold": 8,
        "spam_window_secs": 10,
        "action": "timeout",
        "timeout_secs": 600,
    })
}

#[tokio::test]
async fn automod_settings_are_validated_and_saved() {
    let h = Harness::new().await;

    let bad_caps = h
        .patch(
            "/api/guilds/100/automod",
            json!({
                "block_invites": true,
                "block_links": false,
                "block_caps": true,
                "caps_percent": 10,
                "block_duplicates": false,
                "duplicate_threshold": 3,
                "mention_limit": 0,
                "spam_enabled": false,
                "spam_threshold": 5,
                "spam_window_secs": 5,
                "action": "delete",
                "timeout_secs": 60,
            }),
        )
        .await;
    assert_eq!(bad_caps.status, StatusCode::BAD_REQUEST);
    assert!(bad_caps.json()["error"].as_str().unwrap().contains("Caps"));

    let mut bad_action = automod_body();
    bad_action["action"] = json!("nuke");
    let response = h.patch("/api/guilds/100/automod", bad_action).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(response.json()["error"]
        .as_str()
        .unwrap()
        .contains("Action"));

    let mut bad_timeout = automod_body();
    bad_timeout["timeout_secs"] = json!(0);
    assert_eq!(
        h.patch("/api/guilds/100/automod", bad_timeout).await.status,
        StatusCode::BAD_REQUEST
    );

    // Nothing was saved by the rejected requests.
    let unchanged = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(unchanged["automod"]["settings"]["block_invites"], false);
    assert_eq!(unchanged["automod"]["settings"]["caps_percent"], 70);

    let saved = h.patch("/api/guilds/100/automod", automod_body()).await;
    assert_eq!(saved.status, StatusCode::OK);
    let after = h.get("/api/guilds/100/overview").await.json();
    let s = &after["automod"]["settings"];
    assert_eq!(s["block_invites"], true);
    assert_eq!(s["block_links"], true);
    assert_eq!(s["block_caps"], true);
    assert_eq!(s["caps_percent"], 80);
    assert_eq!(s["block_duplicates"], true);
    assert_eq!(s["duplicate_threshold"], 4);
    assert_eq!(s["mention_limit"], 6);
    assert_eq!(s["spam_enabled"], true);
    assert_eq!(s["spam_threshold"], 8);
    assert_eq!(s["spam_window_secs"], 10);
    assert_eq!(s["action"], "timeout");
    assert_eq!(s["timeout_secs"], 600);
}

#[tokio::test]
async fn blocked_words_can_be_added_updated_removed_and_cleared() {
    let h = Harness::new().await;

    let empty = h
        .post("/api/guilds/100/automod/words", json!({ "word": "   " }))
        .await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);

    let added = h
        .post(
            "/api/guilds/100/automod/words",
            json!({ "word": "  Bad   Word  " }),
        )
        .await;
    assert_eq!(added.status, StatusCode::OK);

    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(
        overview["automod"]["words"],
        json!([{ "word": "bad word", "whole_word": false }])
    );

    // Adding the same normalized word updates whole_word instead of failing.
    let updated = h
        .post(
            "/api/guilds/100/automod/words",
            json!({ "word": "BAD WORD", "whole_word": true }),
        )
        .await;
    assert_eq!(updated.status, StatusCode::OK);
    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(
        overview["automod"]["words"],
        json!([{ "word": "bad word", "whole_word": true }])
    );

    let removed = h
        .post(
            "/api/guilds/100/automod/words/delete",
            json!({ "word": "Bad Word" }),
        )
        .await;
    assert_eq!(removed.status, StatusCode::OK);
    let again = h
        .post(
            "/api/guilds/100/automod/words/delete",
            json!({ "word": "bad word" }),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);

    for word in ["one", "two", "three"] {
        assert_eq!(
            h.post("/api/guilds/100/automod/words", json!({ "word": word }))
                .await
                .status,
            StatusCode::OK
        );
    }
    let cleared = h
        .post("/api/guilds/100/automod/words/clear", json!({}))
        .await;
    assert_eq!(cleared.status, StatusCode::OK);
    assert_eq!(cleared.json()["removed"], 3);
    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(overview["automod"]["words"], json!([]));
}

#[tokio::test]
async fn exemptions_raid_and_verification_actions() {
    let h = Harness::new().await;

    let bad_channel = h
        .post(
            "/api/guilds/100/automod/exempt-channels",
            json!({ "channel_id": "nope" }),
        )
        .await;
    assert_eq!(bad_channel.status, StatusCode::BAD_REQUEST);

    let added = h
        .post(
            "/api/guilds/100/automod/exempt-channels",
            json!({ "channel_id": "777" }),
        )
        .await;
    assert_eq!(added.status, StatusCode::OK);
    assert_eq!(added.json()["added"], true);
    let duplicate = h
        .post(
            "/api/guilds/100/automod/exempt-channels",
            json!({ "channel_id": "777" }),
        )
        .await;
    assert_eq!(duplicate.json()["added"], false);

    let role_added = h
        .post(
            "/api/guilds/100/automod/exempt-roles",
            json!({ "role_id": "888" }),
        )
        .await;
    assert_eq!(role_added.status, StatusCode::OK);
    let bad_role = h
        .post(
            "/api/guilds/100/automod/exempt-roles",
            json!({ "role_id": "x" }),
        )
        .await;
    assert_eq!(bad_role.status, StatusCode::BAD_REQUEST);

    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(overview["automod"]["exempt_channels"], json!(["777"]));
    assert_eq!(overview["automod"]["exempt_roles"], json!(["888"]));

    let removed = h
        .post(
            "/api/guilds/100/automod/exempt-channels/delete",
            json!({ "channel_id": "777" }),
        )
        .await;
    assert_eq!(removed.json()["removed"], true);
    let role_removed = h
        .post(
            "/api/guilds/100/automod/exempt-roles/delete",
            json!({ "role_id": "888" }),
        )
        .await;
    assert_eq!(role_removed.json()["removed"], true);
    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(overview["automod"]["exempt_channels"], json!([]));
    assert_eq!(overview["automod"]["exempt_roles"], json!([]));

    let bad_raid = h
        .patch(
            "/api/guilds/100/automod/raid",
            json!({
                "enabled": true,
                "join_threshold": 1,
                "window_secs": 30,
                "min_account_age_hours": 0,
                "lock_minutes": 10,
            }),
        )
        .await;
    assert_eq!(bad_raid.status, StatusCode::BAD_REQUEST);

    let raid = h
        .patch(
            "/api/guilds/100/automod/raid",
            json!({
                "enabled": true,
                "join_threshold": 8,
                "window_secs": 45,
                "min_account_age_hours": 24,
                "lock_minutes": 15,
            }),
        )
        .await;
    assert_eq!(raid.status, StatusCode::OK);
    let overview = h.get("/api/guilds/100/overview").await.json();
    let r = &overview["automod"]["raid"];
    assert_eq!(r["enabled"], true);
    assert_eq!(r["join_threshold"], 8);
    assert_eq!(r["window_secs"], 45);
    assert_eq!(r["min_account_age_hours"], 24);
    assert_eq!(r["lock_minutes"], 15);
    assert_eq!(r["lockdown_active"], false);

    // With no active lockdown and no verification panel these actions stay local.
    let unlock = h
        .post("/api/guilds/100/automod/raid/unlock", json!({}))
        .await;
    assert_eq!(unlock.status, StatusCode::OK);
    assert_eq!(unlock.json()["was_active"], false);

    let verify = h
        .post("/api/guilds/100/automod/verification/disable", json!({}))
        .await;
    assert_eq!(verify.status, StatusCode::OK);
    assert_eq!(verify.json()["was_configured"], false);
}

// ---------------------------------------------------------------------------------------------
// Custom messages
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn message_settings_saved_messages_auto_responses_and_commands() {
    let h = Harness::new().await;

    let bad_prefix = h
        .patch(
            "/api/guilds/100/messages/settings",
            json!({
                "command_prefix": "",
                "custom_commands_enabled": true,
                "auto_responses_enabled": true,
            }),
        )
        .await;
    assert_eq!(bad_prefix.status, StatusCode::BAD_REQUEST);

    let settings = h
        .patch(
            "/api/guilds/100/messages/settings",
            json!({
                "command_prefix": "?",
                "custom_commands_enabled": false,
                "auto_responses_enabled": true,
            }),
        )
        .await;
    assert_eq!(settings.status, StatusCode::OK);

    // Saved messages.
    let saved = h
        .post(
            "/api/guilds/100/messages/saved",
            json!({
                "name": "Rules",
                "title": " Server Rules ",
                "body": "Be nice to each other.",
                "color": "#ff0000",
            }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK);

    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(overview["messages"]["settings"]["command_prefix"], "?");
    assert_eq!(
        overview["messages"]["settings"]["custom_commands_enabled"],
        false
    );
    assert_eq!(
        overview["messages"]["settings"]["auto_responses_enabled"],
        true
    );
    let rows = overview["messages"]["saved"].as_array().expect("saved");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "rules");
    assert_eq!(rows[0]["title"], "Server Rules");
    assert_eq!(rows[0]["body"], "Be nice to each other.");
    assert_eq!(rows[0]["color"], "#ff0000");

    let bad_color = h
        .post(
            "/api/guilds/100/messages/saved",
            json!({
                "name": "broken",
                "title": "",
                "body": "Body",
                "color": "not-a-color",
            }),
        )
        .await;
    assert_eq!(bad_color.status, StatusCode::BAD_REQUEST);

    // Re-saving without a color falls back to the brand purple.
    let recolored = h
        .post(
            "/api/guilds/100/messages/saved",
            json!({ "name": "rules", "title": "", "body": "Updated body.", "color": "" }),
        )
        .await;
    assert_eq!(recolored.status, StatusCode::OK);
    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(overview["messages"]["saved"][0]["color"], "#8b5cf6");
    assert_eq!(overview["messages"]["saved"][0]["body"], "Updated body.");

    let deleted = h.delete("/api/guilds/100/messages/saved/rules").await;
    assert_eq!(deleted.status, StatusCode::OK);
    let deleted_again = h.delete("/api/guilds/100/messages/saved/rules").await;
    assert_eq!(deleted_again.status, StatusCode::NOT_FOUND);

    // Auto-responses.
    let bad_mode = h
        .post(
            "/api/guilds/100/messages/auto-responses",
            json!({
                "trigger": "hello",
                "match_mode": "regex",
                "response": "Hi",
                "delete_trigger": false,
            }),
        )
        .await;
    assert_eq!(bad_mode.status, StatusCode::BAD_REQUEST);

    let ar = h
        .post(
            "/api/guilds/100/messages/auto-responses",
            json!({
                "trigger": "  Hello   There ",
                "match_mode": "contains",
                "response": "General Kenobi!",
                "delete_trigger": true,
            }),
        )
        .await;
    assert_eq!(ar.status, StatusCode::OK);
    let overview = h.get("/api/guilds/100/overview").await.json();
    let ars = overview["messages"]["auto_responses"]
        .as_array()
        .expect("auto responses");
    assert_eq!(ars.len(), 1);
    assert_eq!(ars[0]["trigger"], "hello there");
    assert_eq!(ars[0]["match_mode"], "contains");
    assert_eq!(ars[0]["response"], "General Kenobi!");
    assert_eq!(ars[0]["delete_trigger"], true);
    assert_eq!(ars[0]["enabled"], true);

    let ar_deleted = h
        .post(
            "/api/guilds/100/messages/auto-responses/delete",
            json!({ "trigger": "Hello There" }),
        )
        .await;
    assert_eq!(ar_deleted.status, StatusCode::OK);
    let ar_deleted_again = h
        .post(
            "/api/guilds/100/messages/auto-responses/delete",
            json!({ "trigger": "hello there" }),
        )
        .await;
    assert_eq!(ar_deleted_again.status, StatusCode::NOT_FOUND);

    // Custom commands.
    let bad_name = h
        .post(
            "/api/guilds/100/messages/custom-commands",
            json!({
                "name": "bad name!",
                "response": "Nope",
                "embed_title": null,
                "delete_trigger": false,
            }),
        )
        .await;
    assert_eq!(bad_name.status, StatusCode::BAD_REQUEST);

    let cc = h
        .post(
            "/api/guilds/100/messages/custom-commands",
            json!({
                "name": "Ping",
                "response": "Pong!",
                "embed_title": "   ",
                "delete_trigger": false,
            }),
        )
        .await;
    assert_eq!(cc.status, StatusCode::OK);
    let cc_embed = h
        .post(
            "/api/guilds/100/messages/custom-commands",
            json!({
                "name": "ping",
                "response": "Pong!",
                "embed_title": "Latency",
                "delete_trigger": true,
            }),
        )
        .await;
    assert_eq!(cc_embed.status, StatusCode::OK);

    let overview = h.get("/api/guilds/100/overview").await.json();
    let ccs = overview["messages"]["custom_commands"]
        .as_array()
        .expect("custom commands");
    assert_eq!(ccs.len(), 1);
    assert_eq!(ccs[0]["name"], "ping");
    assert_eq!(ccs[0]["embed_title"], "Latency");
    assert_eq!(ccs[0]["delete_trigger"], true);
    assert_eq!(ccs[0]["uses"], 0);
    assert_eq!(ccs[0]["enabled"], true);

    let cc_deleted = h
        .delete("/api/guilds/100/messages/custom-commands/ping")
        .await;
    assert_eq!(cc_deleted.status, StatusCode::OK);
    let cc_deleted_again = h
        .delete("/api/guilds/100/messages/custom-commands/ping")
        .await;
    assert_eq!(cc_deleted_again.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn announcements_are_scheduled_and_cancelled() {
    let h = Harness::new().await;

    let bad_channel = h
        .post(
            "/api/guilds/100/messages/announcements",
            json!({ "channel_id": "abc", "content": "Hello", "delay": "10s" }),
        )
        .await;
    assert_eq!(bad_channel.status, StatusCode::BAD_REQUEST);

    let bad_delay = h
        .post(
            "/api/guilds/100/messages/announcements",
            json!({ "channel_id": "555", "content": "Hello", "delay": "soon" }),
        )
        .await;
    assert_eq!(bad_delay.status, StatusCode::BAD_REQUEST);

    let too_short = h
        .post(
            "/api/guilds/100/messages/announcements",
            json!({ "channel_id": "555", "content": "Hello", "delay": "1s" }),
        )
        .await;
    assert_eq!(too_short.status, StatusCode::BAD_REQUEST);
    assert!(too_short.json()["error"]
        .as_str()
        .unwrap()
        .contains("between"));

    let empty_content = h
        .post(
            "/api/guilds/100/messages/announcements",
            json!({ "channel_id": "555", "content": "   ", "delay": "10s" }),
        )
        .await;
    assert_eq!(empty_content.status, StatusCode::BAD_REQUEST);

    let created = h
        .post(
            "/api/guilds/100/messages/announcements",
            json!({ "channel_id": "555", "content": "Server event in one hour!", "delay": "10s" }),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK);
    let created_json = created.json();
    assert_eq!(created_json["ok"], true);
    let id = created_json["id"].as_i64().expect("announcement id");
    assert!(created_json["run_at"].as_str().unwrap().ends_with('Z'));

    let overview = h.get("/api/guilds/100/overview").await.json();
    let announcements = overview["messages"]["announcements"]
        .as_array()
        .expect("announcements");
    assert_eq!(announcements.len(), 1);
    assert_eq!(announcements[0]["id"], id);
    assert_eq!(announcements[0]["channel_id"], "555");
    assert_eq!(announcements[0]["content"], "Server event in one hour!");
    assert_eq!(pending_tasks(&h.pool, "messages.announce").await, 1);

    // Another guild cannot cancel this announcement.
    let cross_guild = h
        .post(
            &format!("/api/guilds/200/messages/announcements/{id}/cancel"),
            json!({}),
        )
        .await;
    assert_eq!(cross_guild.status, StatusCode::NOT_FOUND);

    let cancelled = h
        .post(
            &format!("/api/guilds/100/messages/announcements/{id}/cancel"),
            json!({}),
        )
        .await;
    assert_eq!(cancelled.status, StatusCode::OK);
    let overview = h.get("/api/guilds/100/overview").await.json();
    assert_eq!(overview["messages"]["announcements"], json!([]));
    assert_eq!(pending_tasks(&h.pool, "messages.announce").await, 0);

    let cancelled_again = h
        .post(
            &format!("/api/guilds/100/messages/announcements/{id}/cancel"),
            json!({}),
        )
        .await;
    assert_eq!(cancelled_again.status, StatusCode::NOT_FOUND);

    let unknown = h
        .post(
            "/api/guilds/100/messages/announcements/99999/cancel",
            json!({}),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------------------------
// OAuth login, callback and logout
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn login_redirects_to_discord_and_sets_state_cookie() {
    let h = Harness::new().await;
    let response = h.anon(Method::GET, "/auth/login", None).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER);
    assert_eq!(response.header("cache-control"), "no-store");

    let location = response.header("location");
    let url = url::Url::parse(&location).expect("authorize url");
    assert_eq!(
        format!("{}://{}", url.scheme(), url.host_str().unwrap()),
        "https://discord.com"
    );
    assert_eq!(url.path(), "/oauth2/authorize");
    let params: std::collections::HashMap<String, String> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("1585679536819802194")
    );
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("scope").map(String::as_str),
        Some("identify guilds")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some("http://127.0.0.1:8080/auth/callback")
    );
    let state_param = params.get("state").expect("state param").clone();
    assert_eq!(state_param.len(), 64);
    assert!(state_param.chars().all(|ch| ch.is_ascii_hexdigit()));

    let cookies = response.set_cookies();
    let state_cookie = cookies
        .iter()
        .find(|cookie| cookie.starts_with("rexion_oauth_state="))
        .expect("state cookie");
    assert!(state_cookie.contains(&format!("rexion_oauth_state={state_param}")));
    assert!(state_cookie.contains("Path=/auth"));
    assert!(state_cookie.contains("HttpOnly"));
    assert!(state_cookie.contains("SameSite=Lax"));
    assert!(state_cookie.contains("Max-Age=600"));
    assert!(!state_cookie.contains("Secure"));

    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM oauth_states")
        .fetch_one(&h.pool)
        .await
        .expect("count states");
    assert_eq!(stored, 1);
}

#[tokio::test]
async fn callback_rejects_bad_state_and_missing_cookie() {
    let h = Harness::new().await;

    // Seed a real login state, then call back with a mismatched state value.
    let login = h.anon(Method::GET, "/auth/login", None).await;
    let location = login.header("location");
    let url = url::Url::parse(&location).expect("authorize url");
    let real_state = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .map(|(_, value)| value.into_owned())
        .expect("state");

    let mismatch = h
        .anon(
            Method::GET,
            "/auth/callback?code=abc&state=wrong-state",
            None,
        )
        .await;
    assert_eq!(mismatch.status, StatusCode::SEE_OTHER);
    assert_eq!(mismatch.header("location"), "/?auth=error");

    // Correct state value but no binding cookie is also rejected.
    let no_cookie = h
        .anon(
            Method::GET,
            &format!("/auth/callback?code=abc&state={real_state}"),
            None,
        )
        .await;
    assert_eq!(no_cookie.status, StatusCode::SEE_OTHER);
    assert_eq!(no_cookie.header("location"), "/?auth=error");

    // Provider error parameter short-circuits to the error page.
    let denied = h
        .anon(Method::GET, "/auth/callback?error=access_denied", None)
        .await;
    assert_eq!(denied.status, StatusCode::SEE_OTHER);
    assert_eq!(denied.header("location"), "/?auth=error");

    // The still-unused state was not consumed by the failed attempts.
    let states: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM oauth_states")
        .fetch_one(&h.pool)
        .await
        .expect("count states");
    assert_eq!(states, 1);

    let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dashboard_sessions")
        .fetch_one(&h.pool)
        .await
        .expect("count sessions");
    assert_eq!(sessions, 1, "only the seeded test session exists");
}

#[tokio::test]
async fn logout_requires_csrf_and_clears_session() {
    let h = Harness::new().await;

    let no_csrf = h
        .request(
            Method::POST,
            "/auth/logout",
            Some(SESSION_TOKEN),
            None,
            Some(json!({})),
        )
        .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN);
    assert_eq!(h.get("/api/me").await.status, StatusCode::OK);

    let logout = h.post("/auth/logout", json!({})).await;
    assert_eq!(logout.status, StatusCode::OK);
    assert_eq!(logout.json(), json!({ "ok": true }));
    let cookies = logout.set_cookies();
    let cleared = cookies
        .iter()
        .find(|cookie| cookie.starts_with("rexion_session="))
        .expect("cleared session cookie");
    assert!(cleared.contains("Max-Age=0"));
    assert!(cleared.contains("HttpOnly"));

    let after = h.get("/api/me").await;
    assert_eq!(after.status, StatusCode::UNAUTHORIZED);
}
