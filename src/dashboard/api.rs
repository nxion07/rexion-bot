//! JSON API for the dashboard. Every guild route checks that the signed-in user can manage the
//! guild (Manage Server or Administrator on Discord) and that the bot is actually in it.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use poise::serenity_prelude as serenity;
use serde::Deserialize;
use serde_json::{json, Value};
use serenity::{ChannelId, ChannelType, GuildId, RoleId};

use crate::core::duration::{parse_duration, to_db};
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::dashboard::auth::AuthSession;
use crate::dashboard::DashboardState;
use crate::db::automod as automod_store;
use crate::db::dashboard as store;
use crate::db::invites as invite_store;
use crate::db::messages as message_store;
use crate::db::models::GuildProfile;
use crate::db::settings::{self as settings_store, GuildSettings};
use crate::modules::automod::commands::MAX_BLOCKED_WORDS;
use crate::modules::automod::{service as automod_service, verify};
use crate::modules::messages::service::{
    self as message_service, MAX_AUTO_RESPONSES, MAX_CUSTOM_COMMANDS, MAX_SAVED_MESSAGES,
};

/// Default embed accent color used when no color is supplied.
const DEFAULT_EMBED_COLOR: u32 = 0x8B5CF6;

type ApiResult<T> = Result<T, ApiError>;

/// Error returned by API handlers as `{ "error": "..." }` with an HTTP status code.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "You need to sign in with Discord first.",
        )
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong while handling the request.",
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "dashboard: database request failed");
        ApiError::internal()
    }
}

impl From<BotError> for ApiError {
    fn from(error: BotError) -> Self {
        match error {
            BotError::Usage(message) => ApiError::bad_request(message),
            BotError::NotFound(message) => ApiError::not_found(message),
            BotError::Denied(message) => ApiError::forbidden(message),
            other => {
                tracing::error!(%other, "dashboard: request failed");
                ApiError::internal()
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn ok_json() -> Json<Value> {
    Json(json!({ "ok": true }))
}

fn display_name(guild_id: &str, name: &str) -> String {
    if name.is_empty() {
        format!("Server {guild_id}")
    } else {
        name.to_owned()
    }
}

fn optional_channel(raw: Option<&str>) -> ApiResult<Option<ChannelId>> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => value
            .parse::<u64>()
            .map(|id| Some(ChannelId::new(id)))
            .map_err(|_| ApiError::bad_request("Invalid channel id.")),
    }
}

fn parse_channel_id(raw: &str) -> ApiResult<ChannelId> {
    raw.trim()
        .parse::<u64>()
        .map(ChannelId::new)
        .map_err(|_| ApiError::bad_request("Invalid channel id."))
}

fn parse_role_id(raw: &str) -> ApiResult<RoleId> {
    raw.trim()
        .parse::<u64>()
        .map(RoleId::new)
        .map_err(|_| ApiError::bad_request("Invalid role id."))
}

fn check_range(name: &str, value: i64, min: i64, max: i64) -> ApiResult<i64> {
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(ApiError::bad_request(format!(
            "{name} must be between {min} and {max}."
        )))
    }
}

/// Parses the guild id from the path, checks Manage Server for the signed-in user and confirms
/// the bot is a member of that guild.
async fn resolve_guild(
    state: &DashboardState,
    auth: &AuthSession,
    raw: &str,
) -> ApiResult<GuildId> {
    let id: u64 = raw
        .parse()
        .map_err(|_| ApiError::bad_request("Invalid server id."))?;
    if !auth.is_admin_of(&id.to_string()) {
        return Err(ApiError::forbidden(
            "You need the Manage Server permission on this server.",
        ));
    }
    let guild_id = GuildId::new(id);
    if store::get_guild_profile(&state.pool, guild_id)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found("The bot is not in this server."));
    }
    Ok(guild_id)
}

fn guild_json(profile: &GuildProfile) -> Value {
    json!({
        "id": profile.guild_id,
        "name": display_name(&profile.guild_id, &profile.name),
        "icon": profile.icon,
    })
}

fn bool_i64(value: bool) -> i64 {
    if value {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------------------------
// Session and guild overview
// ---------------------------------------------------------------------------------------------

/// `GET /api/me` returns the signed-in user, CSRF token and manageable guilds known to the bot.
pub async fn me(State(state): State<DashboardState>, auth: AuthSession) -> ApiResult<Json<Value>> {
    let profiles = store::list_guild_profiles(&state.pool).await?;
    let guilds: Vec<Value> = profiles
        .iter()
        .filter(|profile| auth.is_admin_of(&profile.guild_id))
        .map(guild_json)
        .collect();
    Ok(Json(json!({
        "user": {
            "id": &auth.session.user_id,
            "username": &auth.session.username,
            "global_name": &auth.session.global_name,
            "avatar": &auth.session.avatar,
        },
        "csrf": &auth.session.csrf_token,
        "guilds": guilds,
    })))
}

/// `GET /api/guilds/{guild_id}/overview` returns every setting the dashboard displays.
pub async fn overview(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let pool = &state.pool;
    let profile = store::get_guild_profile(pool, guild_id)
        .await?
        .ok_or_else(|| ApiError::not_found("The bot is not in this server."))?;

    let module_states = settings_store::module_states(pool, guild_id).await?;
    let modules: Vec<Value> = module_states
        .iter()
        .map(|(module, enabled)| {
            json!({
                "id": module.as_str(),
                "title": module.title(),
                "description": module.description(),
                "enabled": enabled,
            })
        })
        .collect();

    let guild_settings = settings_store::get_guild_settings(pool, guild_id).await?;
    let automod = automod_store::get_automod_settings(pool, guild_id).await?;
    let words = automod_store::list_blocked_words(pool, guild_id).await?;
    let exempt_channels = automod_store::list_exempt_channels(pool, guild_id).await?;
    let exempt_roles = automod_store::list_exempt_roles(pool, guild_id).await?;
    let raid = automod_store::get_raid_settings(pool, guild_id).await?;
    let verification = automod_store::get_verification(pool, guild_id).await?;

    let message_settings = message_store::get_message_settings(pool, guild_id).await?;
    let saved = message_store::list_saved_messages(pool, guild_id).await?;
    let auto_responses = message_store::list_auto_responses(pool, guild_id).await?;
    let custom_commands = message_store::list_custom_commands(pool, guild_id).await?;
    let announcements = message_store::list_pending_announcements(pool, guild_id).await?;

    let leaderboard = invite_store::invite_leaderboard(pool, guild_id, 25).await?;
    let recent = invite_store::recent_invite_joins(pool, guild_id, 25).await?;

    let channel_key = |id: Option<ChannelId>| id.map(|channel| channel.get().to_string());

    Ok(Json(json!({
        "guild": guild_json(&profile),
        "modules": modules,
        "settings": {
            "dm_on_action": guild_settings.dm_on_action,
            "mod_log_channel": channel_key(guild_settings.mod_log_channel),
            "message_log_channel": channel_key(guild_settings.message_log_channel),
            "member_log_channel": channel_key(guild_settings.member_log_channel),
            "join_log_channel": channel_key(guild_settings.join_log_channel),
        },
        "automod": {
            "settings": {
                "block_invites": automod.block_invites != 0,
                "block_links": automod.block_links != 0,
                "block_caps": automod.block_caps != 0,
                "caps_percent": automod.caps_percent,
                "block_duplicates": automod.block_duplicates != 0,
                "duplicate_threshold": automod.duplicate_threshold,
                "mention_limit": automod.mention_limit,
                "spam_enabled": automod.spam_enabled != 0,
                "spam_threshold": automod.spam_threshold,
                "spam_window_secs": automod.spam_window_secs,
                "action": &automod.action,
                "timeout_secs": automod.timeout_secs,
            },
            "words": words.iter().map(|word| json!({
                "word": &word.word,
                "whole_word": word.whole_word != 0,
            })).collect::<Vec<_>>(),
            "exempt_channels": exempt_channels.iter().map(|id| id.get().to_string()).collect::<Vec<_>>(),
            "exempt_roles": exempt_roles.iter().map(|id| id.get().to_string()).collect::<Vec<_>>(),
            "raid": {
                "enabled": raid.enabled != 0,
                "join_threshold": raid.join_threshold,
                "window_secs": raid.window_secs,
                "min_account_age_hours": raid.min_account_age_hours,
                "lock_minutes": raid.lock_minutes,
                "lockdown_active": raid.lockdown != 0 || raid.lockdown_until.is_some(),
                "lockdown_until": &raid.lockdown_until,
            },
            "verification": {
                "enabled": verification.enabled != 0,
                "role_id": &verification.role_id,
                "channel_id": &verification.channel_id,
                "message_id": &verification.message_id,
            },
        },
        "messages": {
            "settings": {
                "command_prefix": &message_settings.command_prefix,
                "custom_commands_enabled": message_settings.custom_commands_on(),
                "auto_responses_enabled": message_settings.auto_responses_on(),
            },
            "saved": saved.iter().map(|row| json!({
                "id": row.id,
                "name": &row.name,
                "title": &row.title,
                "body": &row.body,
                "color": format!("#{:06x}", row.color_u32()),
            })).collect::<Vec<_>>(),
            "auto_responses": auto_responses.iter().map(|row| json!({
                "id": row.id,
                "trigger": &row.trigger,
                "match_mode": &row.match_mode,
                "response": &row.response,
                "delete_trigger": row.deletes_trigger(),
                "enabled": row.is_enabled(),
            })).collect::<Vec<_>>(),
            "custom_commands": custom_commands.iter().map(|row| json!({
                "id": row.id,
                "name": &row.name,
                "response": &row.response,
                "embed_title": &row.embed_title,
                "delete_trigger": row.deletes_trigger(),
                "enabled": row.is_enabled(),
                "uses": row.uses,
            })).collect::<Vec<_>>(),
            "announcements": announcements.iter().map(|row| json!({
                "id": row.id,
                "channel_id": &row.channel_id,
                "content": &row.content,
                "run_at": &row.run_at,
                "created_at": &row.created_at,
            })).collect::<Vec<_>>(),
        },
        "invites": {
            "leaderboard": leaderboard.iter().map(|row| json!({
                "user_id": &row.user_id,
                "joins": row.joins,
                "leaves": row.leaves,
                "current": row.current(),
            })).collect::<Vec<_>>(),
            "recent": recent.iter().map(|row| json!({
                "user_id": &row.user_id,
                "inviter_id": &row.inviter_id,
                "code": &row.code,
                "joined_at": &row.joined_at,
                "active": row.active != 0,
            })).collect::<Vec<_>>(),
        },
    })))
}

/// `GET /api/guilds/{guild_id}/resources` lists channels and roles the bot can see, for the
/// dashboard pickers. Falls back to `available: false` when Discord cannot be reached.
pub async fn resources(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;

    let (channels_result, roles_result) = tokio::join!(
        state.http.get_channels(guild_id),
        state.http.get_guild_roles(guild_id)
    );

    let mut available = true;

    let mut channel_items: Vec<Value> = Vec::new();
    match channels_result {
        Ok(list) => {
            let mut filtered: Vec<_> = list
                .into_iter()
                .filter(|channel| {
                    matches!(
                        channel.kind,
                        ChannelType::Text
                            | ChannelType::News
                            | ChannelType::Voice
                            | ChannelType::Stage
                            | ChannelType::Forum
                    )
                })
                .collect();
            filtered.sort_by(|a, b| {
                a.position
                    .cmp(&b.position)
                    .then_with(|| a.name.cmp(&b.name))
            });
            channel_items = filtered
                .iter()
                .map(|channel| {
                    json!({
                        "id": channel.id.get().to_string(),
                        "name": &channel.name,
                        "kind": channel.kind.name(),
                        "position": channel.position,
                    })
                })
                .collect();
        }
        Err(error) => {
            available = false;
            tracing::warn!(%error, guild_id = guild_id.get(), "dashboard: failed to list channels");
        }
    }

    let mut role_items: Vec<Value> = Vec::new();
    match roles_result {
        Ok(mut list) => {
            list.sort_by(|a, b| {
                b.position
                    .cmp(&a.position)
                    .then_with(|| a.name.cmp(&b.name))
            });
            role_items = list
                .iter()
                .map(|role| {
                    json!({
                        "id": role.id.get().to_string(),
                        "name": &role.name,
                        "position": role.position,
                        "color": format!("#{:06x}", role.colour.0 & 0x00FF_FFFF),
                        "managed": role.managed,
                    })
                })
                .collect();
        }
        Err(error) => {
            available = false;
            tracing::warn!(%error, guild_id = guild_id.get(), "dashboard: failed to list roles");
        }
    }

    Ok(Json(json!({
        "channels": channel_items,
        "roles": role_items,
        "available": available,
    })))
}

// ---------------------------------------------------------------------------------------------
// Modules and general settings
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ModuleBody {
    enabled: bool,
}

/// `POST /api/guilds/{guild_id}/modules/{module}` toggles a feature module.
pub async fn set_module(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path((guild_raw, module_raw)): Path<(String, String)>,
    Json(body): Json<ModuleBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let module =
        Module::parse(&module_raw).ok_or_else(|| ApiError::bad_request("Unknown module."))?;
    settings_store::set_module_enabled(&state.pool, guild_id, module, body.enabled).await?;
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct SettingsBody {
    dm_on_action: bool,
    #[serde(default)]
    mod_log_channel: Option<String>,
    #[serde(default)]
    message_log_channel: Option<String>,
    #[serde(default)]
    member_log_channel: Option<String>,
    #[serde(default)]
    join_log_channel: Option<String>,
}

/// `PATCH /api/guilds/{guild_id}/settings` saves log channels and the DM preference.
pub async fn update_settings(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<SettingsBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let settings = GuildSettings {
        mod_log_channel: optional_channel(body.mod_log_channel.as_deref())?,
        message_log_channel: optional_channel(body.message_log_channel.as_deref())?,
        member_log_channel: optional_channel(body.member_log_channel.as_deref())?,
        join_log_channel: optional_channel(body.join_log_channel.as_deref())?,
        dm_on_action: body.dm_on_action,
    };
    settings_store::save_guild_settings(&state.pool, guild_id, &settings).await?;
    Ok(ok_json())
}

// ---------------------------------------------------------------------------------------------
// AutoMod
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct AutomodBody {
    block_invites: bool,
    block_links: bool,
    block_caps: bool,
    caps_percent: i64,
    block_duplicates: bool,
    duplicate_threshold: i64,
    mention_limit: i64,
    spam_enabled: bool,
    spam_threshold: i64,
    spam_window_secs: i64,
    action: String,
    timeout_secs: i64,
}

/// `PATCH /api/guilds/{guild_id}/automod` saves the filter switches and thresholds.
pub async fn update_automod(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<AutomodBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let caps_percent = check_range("Caps percentage", body.caps_percent, 50, 100)?;
    let duplicate_threshold = check_range("Duplicate threshold", body.duplicate_threshold, 2, 10)?;
    let mention_limit = check_range("Mention limit", body.mention_limit, 0, 50)?;
    let spam_threshold = check_range("Spam threshold", body.spam_threshold, 2, 30)?;
    let spam_window_secs = check_range("Spam window", body.spam_window_secs, 2, 60)?;
    let timeout_secs = check_range("Timeout length", body.timeout_secs, 1, 2_419_200)?;
    let action = body.action.trim().to_ascii_lowercase();
    if !matches!(action.as_str(), "delete" | "timeout" | "warn") {
        return Err(ApiError::bad_request(
            "Action must be delete, timeout or warn.",
        ));
    }

    let mut row = automod_store::get_automod_settings(&state.pool, guild_id).await?;
    row.block_invites = bool_i64(body.block_invites);
    row.block_links = bool_i64(body.block_links);
    row.block_caps = bool_i64(body.block_caps);
    row.caps_percent = caps_percent;
    row.block_duplicates = bool_i64(body.block_duplicates);
    row.duplicate_threshold = duplicate_threshold;
    row.mention_limit = mention_limit;
    row.spam_enabled = bool_i64(body.spam_enabled);
    row.spam_threshold = spam_threshold;
    row.spam_window_secs = spam_window_secs;
    row.action = action;
    row.timeout_secs = timeout_secs;
    automod_store::save_automod_settings(&state.pool, &row).await?;
    Ok(ok_json())
}

fn normalize_word(raw: &str) -> ApiResult<String> {
    let normalized = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if normalized.is_empty() {
        return Err(ApiError::bad_request("The word cannot be empty."));
    }
    if normalized.chars().count() > 100 {
        return Err(ApiError::bad_request(
            "Blocked words and phrases can be at most 100 characters.",
        ));
    }
    Ok(normalized)
}

#[derive(Debug, Deserialize)]
pub struct WordBody {
    word: String,
    #[serde(default)]
    whole_word: Option<bool>,
}

/// `POST /api/guilds/{guild_id}/automod/words` adds or updates a blocked word or phrase.
pub async fn add_word(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<WordBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let word = normalize_word(&body.word)?;
    let existing = automod_store::get_blocked_word(&state.pool, guild_id, &word).await?;
    if existing.is_none() {
        let count = automod_store::list_blocked_words(&state.pool, guild_id)
            .await?
            .len();
        if count >= MAX_BLOCKED_WORDS {
            return Err(ApiError::bad_request(format!(
                "This server already has {MAX_BLOCKED_WORDS} blocked words. Remove one first."
            )));
        }
    }
    let whole_word = body
        .whole_word
        .unwrap_or_else(|| existing.is_some_and(|row| row.whole_word != 0));
    automod_store::add_blocked_word(&state.pool, guild_id, &word, whole_word).await?;
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct DeleteWordBody {
    word: String,
}

/// `POST /api/guilds/{guild_id}/automod/words/delete` removes one blocked word.
pub async fn delete_word(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<DeleteWordBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let word = normalize_word(&body.word)?;
    if !automod_store::remove_blocked_word(&state.pool, guild_id, &word).await? {
        return Err(ApiError::not_found("That word is not on the list."));
    }
    Ok(ok_json())
}

/// `POST /api/guilds/{guild_id}/automod/words/clear` removes every blocked word.
pub async fn clear_words(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let removed = automod_store::clear_blocked_words(&state.pool, guild_id).await?;
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

#[derive(Debug, Deserialize)]
pub struct ExemptChannelBody {
    channel_id: String,
}

/// `POST /api/guilds/{guild_id}/automod/exempt-channels` exempts a channel from filters.
pub async fn add_exempt_channel(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<ExemptChannelBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let channel_id = parse_channel_id(&body.channel_id)?;
    let added = automod_store::add_exempt_channel(&state.pool, guild_id, channel_id).await?;
    Ok(Json(json!({ "ok": true, "added": added })))
}

/// `POST /api/guilds/{guild_id}/automod/exempt-channels/delete` removes a channel exemption.
pub async fn delete_exempt_channel(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<ExemptChannelBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let channel_id = parse_channel_id(&body.channel_id)?;
    let removed = automod_store::remove_exempt_channel(&state.pool, guild_id, channel_id).await?;
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

#[derive(Debug, Deserialize)]
pub struct ExemptRoleBody {
    role_id: String,
}

/// `POST /api/guilds/{guild_id}/automod/exempt-roles` exempts a role from filters.
pub async fn add_exempt_role(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<ExemptRoleBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let role_id = parse_role_id(&body.role_id)?;
    let added = automod_store::add_exempt_role(&state.pool, guild_id, role_id).await?;
    Ok(Json(json!({ "ok": true, "added": added })))
}

/// `POST /api/guilds/{guild_id}/automod/exempt-roles/delete` removes a role exemption.
pub async fn delete_exempt_role(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<ExemptRoleBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let role_id = parse_role_id(&body.role_id)?;
    let removed = automod_store::remove_exempt_role(&state.pool, guild_id, role_id).await?;
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

#[derive(Debug, Deserialize)]
pub struct RaidBody {
    enabled: bool,
    join_threshold: i64,
    window_secs: i64,
    min_account_age_hours: i64,
    lock_minutes: i64,
}

/// `PATCH /api/guilds/{guild_id}/automod/raid` saves raid-protection settings.
pub async fn update_raid(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<RaidBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let join_threshold = check_range("Join threshold", body.join_threshold, 3, 200)?;
    let window_secs = check_range("Window", body.window_secs, 10, 600)?;
    let min_account_age_hours =
        check_range("Minimum account age", body.min_account_age_hours, 0, 8760)?;
    let lock_minutes = check_range("Lockdown duration", body.lock_minutes, 1, 1440)?;

    let mut row = automod_store::get_raid_settings(&state.pool, guild_id).await?;
    row.enabled = bool_i64(body.enabled);
    row.join_threshold = join_threshold;
    row.window_secs = window_secs;
    row.min_account_age_hours = min_account_age_hours;
    row.lock_minutes = lock_minutes;
    automod_store::save_raid_settings(&state.pool, &row).await?;
    Ok(ok_json())
}

/// `POST /api/guilds/{guild_id}/automod/raid/unlock` lifts an active raid lockdown.
pub async fn lift_lockdown(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let was_active =
        automod_service::deactivate_lockdown(&state.http, &state.pool, guild_id, "Dashboard")
            .await?;
    Ok(Json(json!({ "ok": true, "was_active": was_active })))
}

/// `POST /api/guilds/{guild_id}/automod/verification/disable` removes the verification panel.
pub async fn disable_verification(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let was_configured = verify::disable_panel(&state.http, &state.pool, guild_id).await?;
    Ok(Json(
        json!({ "ok": true, "was_configured": was_configured }),
    ))
}

// ---------------------------------------------------------------------------------------------
// Custom messages
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct MessageSettingsBody {
    command_prefix: String,
    custom_commands_enabled: bool,
    auto_responses_enabled: bool,
}

/// `PATCH /api/guilds/{guild_id}/messages/settings` saves the prefix and feature switches.
pub async fn update_message_settings(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<MessageSettingsBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let prefix =
        message_service::validate_prefix(&body.command_prefix).map_err(ApiError::bad_request)?;
    let mut row = message_store::get_message_settings(&state.pool, guild_id).await?;
    row.command_prefix = prefix;
    row.custom_commands_enabled = bool_i64(body.custom_commands_enabled);
    row.auto_responses_enabled = bool_i64(body.auto_responses_enabled);
    message_store::save_message_settings(&state.pool, &row).await?;
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct SavedMessageBody {
    name: String,
    #[serde(default)]
    title: String,
    body: String,
    #[serde(default)]
    color: Option<String>,
}

/// `POST /api/guilds/{guild_id}/messages/saved` creates or updates a saved embed message.
pub async fn save_saved_message(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<SavedMessageBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let name = message_service::validate_name(&body.name).map_err(ApiError::bad_request)?;
    let title = message_service::validate_title(&body.title).map_err(ApiError::bad_request)?;
    let content = message_service::validate_body(&body.body).map_err(ApiError::bad_request)?;
    let color = match body
        .color
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    {
        Some(raw) => message_service::parse_color(raw).ok_or_else(|| {
            ApiError::bad_request("Invalid color. Use #RRGGBB or a name such as purple.")
        })?,
        None => DEFAULT_EMBED_COLOR,
    };

    let existing = message_store::get_saved_message(&state.pool, guild_id, &name).await?;
    if existing.is_none()
        && message_store::count_saved_messages(&state.pool, guild_id).await?
            >= MAX_SAVED_MESSAGES as i64
    {
        return Err(ApiError::bad_request(format!(
            "This server already has {MAX_SAVED_MESSAGES} saved messages. Delete one first."
        )));
    }
    message_store::upsert_saved_message(&state.pool, guild_id, &name, &title, &content, color)
        .await?;
    Ok(ok_json())
}

/// `DELETE /api/guilds/{guild_id}/messages/saved/{name}` removes a saved message.
pub async fn delete_saved_message(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path((guild_raw, name_raw)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let name = message_service::validate_name(&name_raw).map_err(ApiError::bad_request)?;
    if !message_store::delete_saved_message(&state.pool, guild_id, &name).await? {
        return Err(ApiError::not_found("No saved message with that name."));
    }
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct AutoResponseBody {
    trigger: String,
    match_mode: String,
    response: String,
    #[serde(default)]
    delete_trigger: bool,
}

/// `POST /api/guilds/{guild_id}/messages/auto-responses` creates or updates an auto-response.
pub async fn save_auto_response(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<AutoResponseBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let trigger =
        message_service::validate_trigger(&body.trigger).map_err(ApiError::bad_request)?;
    let response =
        message_service::validate_response(&body.response).map_err(ApiError::bad_request)?;
    let mode = body.match_mode.trim().to_ascii_lowercase();
    if !matches!(mode.as_str(), "contains" | "exact" | "starts") {
        return Err(ApiError::bad_request(
            "Match mode must be contains, exact or starts.",
        ));
    }
    let existing = message_store::list_auto_responses(&state.pool, guild_id).await?;
    if !existing.iter().any(|row| row.trigger == trigger) && existing.len() >= MAX_AUTO_RESPONSES {
        return Err(ApiError::bad_request(format!(
            "This server already has {MAX_AUTO_RESPONSES} auto-responses. Remove one first."
        )));
    }
    message_store::upsert_auto_response(
        &state.pool,
        guild_id,
        &trigger,
        &mode,
        &response,
        body.delete_trigger,
    )
    .await?;
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct DeleteAutoResponseBody {
    trigger: String,
}

/// `POST /api/guilds/{guild_id}/messages/auto-responses/delete` removes one auto-response.
pub async fn delete_auto_response(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<DeleteAutoResponseBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let trigger =
        message_service::validate_trigger(&body.trigger).map_err(ApiError::bad_request)?;
    if !message_store::remove_auto_response(&state.pool, guild_id, &trigger).await? {
        return Err(ApiError::not_found("No auto-response with that trigger."));
    }
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct CustomCommandBody {
    name: String,
    response: String,
    #[serde(default)]
    embed_title: Option<String>,
    #[serde(default)]
    delete_trigger: bool,
}

/// `POST /api/guilds/{guild_id}/messages/custom-commands` creates or updates a custom command.
pub async fn save_custom_command(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<CustomCommandBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let name = message_service::validate_name(&body.name).map_err(ApiError::bad_request)?;
    let response =
        message_service::validate_response(&body.response).map_err(ApiError::bad_request)?;
    let embed_title = match body.embed_title.as_deref() {
        Some(raw) => {
            let title = message_service::validate_title(raw).map_err(ApiError::bad_request)?;
            if title.is_empty() {
                None
            } else {
                Some(title)
            }
        }
        None => None,
    };
    let existing = message_store::get_custom_command(&state.pool, guild_id, &name).await?;
    if existing.is_none()
        && message_store::count_custom_commands(&state.pool, guild_id).await?
            >= MAX_CUSTOM_COMMANDS as i64
    {
        return Err(ApiError::bad_request(format!(
            "This server already has {MAX_CUSTOM_COMMANDS} custom commands. Remove one first."
        )));
    }
    message_store::upsert_custom_command(
        &state.pool,
        guild_id,
        &name,
        &response,
        embed_title.as_deref(),
        body.delete_trigger,
    )
    .await?;
    Ok(ok_json())
}

/// `DELETE /api/guilds/{guild_id}/messages/custom-commands/{name}` removes a custom command.
pub async fn delete_custom_command(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path((guild_raw, name_raw)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let name = message_service::validate_name(&name_raw).map_err(ApiError::bad_request)?;
    if !message_store::remove_custom_command(&state.pool, guild_id, &name).await? {
        return Err(ApiError::not_found("No custom command with that name."));
    }
    Ok(ok_json())
}

#[derive(Debug, Deserialize)]
pub struct AnnouncementBody {
    channel_id: String,
    content: String,
    delay: String,
}

/// `POST /api/guilds/{guild_id}/messages/announcements` schedules an announcement.
pub async fn create_announcement(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path(guild_raw): Path<String>,
    Json(body): Json<AnnouncementBody>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    let channel_id = parse_channel_id(&body.channel_id)?;
    let duration = parse_duration(&body.delay).map_err(|error| {
        ApiError::bad_request(format!("Invalid delay: {error}. Try 30m, 2h or 1d."))
    })?;
    let created_by = format!("dashboard:{}", auth.session.user_id);
    let (id, run_at) = message_service::schedule_announcement(
        &state.pool,
        guild_id,
        channel_id,
        &body.content,
        duration.num_seconds(),
        &created_by,
    )
    .await?;
    Ok(Json(
        json!({ "ok": true, "id": id, "run_at": to_db(run_at) }),
    ))
}

/// `POST /api/guilds/{guild_id}/messages/announcements/{id}/cancel` cancels a pending one.
pub async fn cancel_announcement(
    State(state): State<DashboardState>,
    auth: AuthSession,
    Path((guild_raw, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    let guild_id = resolve_guild(&state, &auth, &guild_raw).await?;
    if !message_service::cancel_scheduled_announcement(&state.pool, guild_id, id).await? {
        return Err(ApiError::not_found("No pending announcement with that id."));
    }
    Ok(ok_json())
}
