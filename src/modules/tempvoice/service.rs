//! Temp Voice runtime: join-to-create channels, automatic cleanup, shared channel mutations
//! and startup reconciliation.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration as StdDuration;

use chrono::{TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use poise::serenity_prelude::Cache;
use serenity::{
    ChannelId, ChannelType, CreateChannel, CreateMessage, EditChannel, EditMember, EditMessage,
    Guild, GuildId, Http, PermissionOverwrite, PermissionOverwriteType, Permissions, UserId,
    VoiceState,
};
use sqlx::SqlitePool;

use crate::core::duration::{now_db, parse_db};
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::no_mentions;
use crate::db::models::{TempVoiceChannel, TempVoiceSettings};
use crate::db::settings;
use crate::db::tempvoice as store;
use crate::modules::tempvoice::panel;

/// Longest channel name Discord accepts.
pub const MAX_CHANNEL_NAME_CHARS: usize = 100;
/// Longest name template accepted by `/tempvoice setup`.
pub const MAX_TEMPLATE_CHARS: usize = 80;
/// Highest user limit allowed by Discord voice channels (0 means no limit).
pub const MAX_USER_LIMIT: u8 = 99;
/// Ceiling on simultaneously tracked temporary channels per guild.
pub const MAX_TEMP_CHANNELS: i64 = 50;
/// Channels younger than this are never swept as empty, covering the gap between creation and
/// the owner's move event arriving from the gateway.
const EMPTY_GRACE_SECS: i64 = 10;

const REASON_CREATE: &str = "Temp voice: channel created";
const REASON_MOVE: &str = "Temp voice: moved into own channel";
const REASON_CLEANUP: &str = "Temp voice: channel emptied";
const REASON_DISABLE: &str = "Temp voice: disabled by server manager";

/// `(guild_id, user_id)` pairs currently creating or claiming a channel.
static IN_FLIGHT_USERS: LazyLock<Mutex<HashSet<(u64, u64)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
/// Channel ids currently being created/moved into; the cleanup sweep skips these.
static IN_FLIGHT_CHANNELS: LazyLock<Mutex<HashSet<u64>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
/// Guild ids with a delayed cleanup sweep already scheduled.
static PENDING_RETRIES: LazyLock<Mutex<HashSet<u64>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct UserGuard {
    guild: u64,
    user: u64,
}

impl UserGuard {
    fn acquire(guild: u64, user: u64) -> Option<Self> {
        let mut set = IN_FLIGHT_USERS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        set.insert((guild, user)).then_some(Self { guild, user })
    }
}

impl Drop for UserGuard {
    fn drop(&mut self) {
        let mut set = IN_FLIGHT_USERS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        set.remove(&(self.guild, self.user));
    }
}

struct ChannelGuard(u64);

impl ChannelGuard {
    fn acquire(channel: u64) -> Self {
        let mut set = IN_FLIGHT_CHANNELS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        set.insert(channel);
        Self(channel)
    }
}

impl Drop for ChannelGuard {
    fn drop(&mut self) {
        let mut set = IN_FLIGHT_CHANNELS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        set.remove(&self.0);
    }
}

fn in_flight_channel(channel: u64) -> bool {
    IN_FLIGHT_CHANNELS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .contains(&channel)
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_control(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_control()).collect()
}

/// Resolves the `{user}` placeholder and clamps the result to Discord's channel name limit.
pub fn render_channel_name(template: &str, display_name: &str) -> String {
    let clean_display = collapse_whitespace(&strip_control(display_name));
    let who = if clean_display.is_empty() {
        "member".to_owned()
    } else {
        truncate_chars(&clean_display, 60)
    };
    let rendered = template.replace("{user}", &who);
    let rendered = strip_control(&rendered);
    let rendered = collapse_whitespace(&rendered);
    let clamped = truncate_chars(&rendered, MAX_CHANNEL_NAME_CHARS);
    let clamped = clamped.trim();
    if clamped.is_empty() {
        "voice".to_owned()
    } else {
        clamped.to_owned()
    }
}

/// Validates and normalizes a channel name supplied by a member.
pub fn validate_channel_name(raw: &str) -> Result<String, BotError> {
    let cleaned = collapse_whitespace(&strip_control(raw));
    if cleaned.is_empty() {
        return Err(BotError::Usage(
            "The channel name cannot be empty.".to_owned(),
        ));
    }
    if cleaned.chars().count() > MAX_CHANNEL_NAME_CHARS {
        return Err(BotError::Usage(format!(
            "Channel names can be at most {MAX_CHANNEL_NAME_CHARS} characters."
        )));
    }
    Ok(cleaned)
}

/// Validates and normalizes a `/tempvoice setup` name template.
pub fn validate_name_template(raw: &str) -> Result<String, BotError> {
    let cleaned = collapse_whitespace(&strip_control(raw));
    if cleaned.is_empty() {
        return Err(BotError::Usage(
            "The name template cannot be empty.".to_owned(),
        ));
    }
    if cleaned.chars().count() > MAX_TEMPLATE_CHARS {
        return Err(BotError::Usage(format!(
            "The name template can be at most {MAX_TEMPLATE_CHARS} characters."
        )));
    }
    Ok(cleaned)
}

/// Permissions the channel owner receives on their temporary channel.
pub fn owner_allow() -> Permissions {
    Permissions::VIEW_CHANNEL
        | Permissions::CONNECT
        | Permissions::SPEAK
        | Permissions::MANAGE_CHANNELS
        | Permissions::MOVE_MEMBERS
        | Permissions::MUTE_MEMBERS
        | Permissions::DEAFEN_MEMBERS
}

/// Permissions the bot receives on every temporary channel so it can manage it and post the
/// owner panel in the channel's text chat.
pub fn bot_allow() -> Permissions {
    Permissions::VIEW_CHANNEL
        | Permissions::CONNECT
        | Permissions::SEND_MESSAGES
        | Permissions::EMBED_LINKS
        | Permissions::MANAGE_CHANNELS
        | Permissions::MANAGE_MESSAGES
        | Permissions::MOVE_MEMBERS
}

/// Permission overwrites applied when a temporary channel is created.
pub fn creation_overwrites(owner_id: UserId, bot_id: UserId) -> Vec<PermissionOverwrite> {
    vec![
        PermissionOverwrite {
            allow: owner_allow(),
            deny: Permissions::empty(),
            kind: PermissionOverwriteType::Member(owner_id),
        },
        PermissionOverwrite {
            allow: bot_allow(),
            deny: Permissions::empty(),
            kind: PermissionOverwriteType::Member(bot_id),
        },
    ]
}

/// Denied permissions for the `@everyone` overwrite given the channel's lock/hidden flags.
pub fn everyone_deny(locked: bool, hidden: bool) -> Permissions {
    let mut deny = Permissions::empty();
    if locked {
        deny |= Permissions::CONNECT;
    }
    if hidden {
        deny |= Permissions::VIEW_CHANNEL;
    }
    deny
}

/// Parses a `TempVoiceChannel` row from its stored channel id.
fn row_channel(row: &TempVoiceChannel) -> Option<ChannelId> {
    row.channel_id.parse::<u64>().ok().map(ChannelId::new)
}

// ---------------------------------------------------------------------------------------------
// Voice state pipeline
// ---------------------------------------------------------------------------------------------

/// Handles one `VOICE_STATE_UPDATE`: join-to-create for the configured hub, cleanup otherwise.
pub async fn handle_voice_state(
    http: &Arc<Http>,
    cache: &Arc<Cache>,
    pool: &SqlitePool,
    bot_id: UserId,
    voice_state: &VoiceState,
) -> Result<(), BotError> {
    let Some(guild_id) = voice_state.guild_id else {
        return Ok(());
    };
    if voice_state.user_id == bot_id {
        return Ok(());
    }
    let is_bot = match voice_state.member.as_ref() {
        Some(member) => member.user.bot,
        None => cache
            .user(voice_state.user_id)
            .map(|user| user.bot)
            .unwrap_or(false),
    };
    if is_bot {
        return Ok(());
    }
    if !settings::is_module_enabled(pool, guild_id, Module::TempVoice).await? {
        return Ok(());
    }

    let config = store::get_settings(pool, guild_id).await?;
    let Some(hub_id) = config.creator_channel() else {
        return Ok(());
    };

    if voice_state.channel_id == Some(hub_id) {
        handle_hub_join(http, cache, pool, bot_id, guild_id, &config, voice_state).await
    } else {
        cleanup_empty_channels(http, cache, pool, guild_id).await
    }
}

async fn handle_hub_join(
    http: &Arc<Http>,
    cache: &Arc<Cache>,
    pool: &SqlitePool,
    bot_id: UserId,
    guild_id: GuildId,
    config: &TempVoiceSettings,
    voice_state: &VoiceState,
) -> Result<(), BotError> {
    let user_id = voice_state.user_id;
    let Some(_user_guard) = UserGuard::acquire(guild_id.get(), user_id.get()) else {
        return Ok(());
    };

    let owned_row = store::get_owned(pool, guild_id, user_id).await?;

    // Resolve cache-derived inputs up front so no cache guard is held across an await.
    let (display_name, existing_live, category_id) = {
        let Some(guild) = cache.guild(guild_id) else {
            return Ok(());
        };
        let display_name = voice_state
            .member
            .as_ref()
            .map(|member| member.display_name().to_owned())
            .or_else(|| {
                guild
                    .members
                    .get(&user_id)
                    .map(|member| member.display_name().to_owned())
            });
        let Some(display_name) = display_name else {
            return Ok(());
        };

        let existing_live = owned_row.as_ref().and_then(|row| {
            let channel_id = row_channel(row)?;
            guild
                .channels
                .get(&channel_id)
                .map(|channel| channel.kind == ChannelType::Voice)
                .unwrap_or(false)
                .then_some(channel_id)
        });
        let hub_parent = config
            .creator_channel()
            .and_then(|hub| guild.channels.get(&hub))
            .and_then(|hub| hub.parent_id);
        let category_id = match config.category() {
            Some(configured)
                if guild
                    .channels
                    .get(&configured)
                    .map(|channel| channel.kind == ChannelType::Category)
                    .unwrap_or(false) =>
            {
                Some(configured)
            }
            _ => hub_parent,
        };
        (display_name, existing_live, category_id)
    };

    // Re-joining the hub while already owning a live channel moves the member back into it.
    if let (Some(row), Some(channel_id)) = (&owned_row, existing_live) {
        let _channel_guard = ChannelGuard::acquire(channel_id.get());
        move_member(http, guild_id, user_id, channel_id).await?;
        // Refresh the panel for its new occupant count; failures here never undo the move.
        if let Err(error) = refresh_panel(http, cache, pool, guild_id, row).await {
            tracing::warn!(
                %error,
                channel_id = channel_id.get(),
                "tempvoice: panel refresh failed"
            );
        }
        return Ok(());
    }
    if let Some(stale) = owned_row {
        store::delete_channel(pool, &stale.channel_id).await?;
    }

    if store::count_active(pool, guild_id).await? >= MAX_TEMP_CHANNELS {
        tracing::warn!(
            guild_id = guild_id.get(),
            user_id = user_id.get(),
            "tempvoice: active channel ceiling reached; join ignored"
        );
        return Ok(());
    }

    let name = render_channel_name(&config.name_template, &display_name);
    let user_limit = config.user_limit.clamp(0, i64::from(MAX_USER_LIMIT)) as u32;

    let mut builder = CreateChannel::new(&name)
        .kind(ChannelType::Voice)
        .user_limit(user_limit)
        .permissions(creation_overwrites(user_id, bot_id));
    if let Some(category_id) = category_id {
        builder = builder.category(category_id);
    }

    let channel = match http
        .create_channel(guild_id, &builder, Some(REASON_CREATE))
        .await
    {
        Ok(channel) => channel,
        Err(error) => {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                "tempvoice: failed to create a channel; check Manage Channels"
            );
            return Ok(());
        }
    };
    let created_id = channel.id;
    let _channel_guard = ChannelGuard::acquire(created_id.get());

    let now = now_db();
    let row = TempVoiceChannel {
        channel_id: created_id.get().to_string(),
        guild_id: guild_id.get().to_string(),
        owner_id: user_id.get().to_string(),
        control_message_id: None,
        locked: 0,
        hidden: 0,
        user_limit: i64::from(user_limit),
        created_at: now.clone(),
        updated_at: now,
    };
    if let Err(error) = store::insert_channel(pool, &row).await {
        tracing::warn!(%error, channel_id = created_id.get(), "tempvoice: failed to record channel");
        let _ = http.delete_channel(created_id, Some(REASON_CREATE)).await;
        return Err(error.into());
    }

    if let Err(error) = move_member(http, guild_id, user_id, created_id).await {
        tracing::warn!(
            %error,
            guild_id = guild_id.get(),
            user_id = user_id.get(),
            channel_id = created_id.get(),
            "tempvoice: failed to move the owner into the new channel"
        );
        store::delete_channel(pool, &row.channel_id).await?;
        let _ = http.delete_channel(created_id, Some(REASON_MOVE)).await;
        return Ok(());
    }

    let embed = panel::panel_embed(user_id, false, false, 1, user_limit);
    let message = CreateMessage::new()
        .embed(embed)
        .components(panel::panel_components(created_id, false, false))
        .allowed_mentions(no_mentions());
    match created_id.send_message(http, message).await {
        Ok(sent) => {
            store::update_control_message(pool, &row.channel_id, Some(sent.id)).await?;
        }
        Err(error) => {
            tracing::warn!(
                %error,
                channel_id = created_id.get(),
                "tempvoice: failed to post the owner panel"
            );
        }
    }
    Ok(())
}

async fn move_member(
    http: &Http,
    guild_id: GuildId,
    user_id: UserId,
    channel_id: ChannelId,
) -> Result<(), BotError> {
    let builder = EditMember::new().voice_channel(channel_id);
    http.edit_member(guild_id, user_id, &builder, Some(REASON_MOVE))
        .await?;
    Ok(())
}

/// Schedules a single delayed cleanup sweep per guild. Empty channels younger than the grace
/// period (or still being created) are re-checked after `EMPTY_GRACE_SECS` so an owner who
/// leaves right after creation cannot strand an empty channel without a later voice event.
fn schedule_cleanup_retry(http: Arc<Http>, cache: Arc<Cache>, pool: SqlitePool, guild_id: GuildId) {
    let inserted = {
        let mut pending = PENDING_RETRIES
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        pending.insert(guild_id.get())
    };
    if !inserted {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(StdDuration::from_secs(EMPTY_GRACE_SECS as u64)).await;
        {
            let mut pending = PENDING_RETRIES
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            pending.remove(&guild_id.get());
        }
        if let Err(error) = cleanup_empty_channels(&http, &cache, &pool, guild_id).await {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                "tempvoice: delayed cleanup sweep failed"
            );
        }
    });
}

/// Deletes tracked channels in this guild that no longer exist or have no connected members.
async fn cleanup_empty_channels(
    http: &Arc<Http>,
    cache: &Arc<Cache>,
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<(), BotError> {
    let rows = store::list_active(pool, guild_id).await?;
    if rows.is_empty() {
        return Ok(());
    }

    // Decide what to do with every row while holding the cache guard, then act after dropping it.
    let mut to_forget: Vec<String> = Vec::new();
    let mut to_delete: Vec<(String, ChannelId)> = Vec::new();
    let mut needs_retry = false;
    {
        let Some(guild) = cache.guild(guild_id) else {
            return Ok(());
        };
        let cutoff = Utc::now() - TimeDelta::seconds(EMPTY_GRACE_SECS);
        for row in &rows {
            let Some(channel_id) = row_channel(row) else {
                to_forget.push(row.channel_id.clone());
                continue;
            };
            if in_flight_channel(channel_id.get()) {
                needs_retry = true;
                continue;
            }
            if !guild.channels.contains_key(&channel_id) {
                to_forget.push(row.channel_id.clone());
                continue;
            }
            let occupied = guild
                .voice_states
                .values()
                .any(|state| state.channel_id == Some(channel_id));
            if occupied {
                continue;
            }
            let fresh = parse_db(&row.created_at)
                .map(|stamp| stamp > cutoff)
                .unwrap_or(false);
            if fresh {
                needs_retry = true;
                continue;
            }
            to_delete.push((row.channel_id.clone(), channel_id));
        }
    }

    for channel_id in to_forget {
        store::delete_channel(pool, &channel_id).await?;
    }
    for (row_id, channel_id) in to_delete {
        if let Err(error) = http.delete_channel(channel_id, Some(REASON_CLEANUP)).await {
            tracing::warn!(
                %error,
                channel_id = channel_id.get(),
                "tempvoice: failed to delete an empty channel"
            );
        }
        store::delete_channel(pool, &row_id).await?;
    }
    if needs_retry {
        schedule_cleanup_retry(Arc::clone(http), Arc::clone(cache), pool.clone(), guild_id);
    }
    Ok(())
}

/// Handles a `CHANNEL_DELETE`: drops the tracking row for a temporary channel, and clears the
/// hub/category configuration when the configured hub itself is deleted.
pub async fn handle_channel_delete(
    pool: &SqlitePool,
    channel: &serenity::GuildChannel,
) -> Result<bool, BotError> {
    let removed = store::delete_channel(pool, &channel.id.get().to_string()).await?;

    let mut config = store::get_settings(pool, channel.guild_id).await?;
    let hub_deleted = config.creator_channel() == Some(channel.id);
    let category_deleted = config.category() == Some(channel.id);
    if hub_deleted || category_deleted {
        if hub_deleted {
            config.creator_channel_id = None;
            config.category_id = None;
        } else {
            config.category_id = None;
        }
        store::save_settings(pool, &config).await?;
        tracing::info!(
            guild_id = channel.guild_id.get(),
            channel_id = channel.id.get(),
            "tempvoice: configured hub or category was deleted; configuration updated"
        );
    }
    Ok(removed)
}

// ---------------------------------------------------------------------------------------------
// Startup reconciliation
// ---------------------------------------------------------------------------------------------

/// Reconciles stored Temp Voice state with a guild snapshot received on `GUILD_CREATE`.
///
/// * Tracked channels that vanished while the bot was offline are forgotten.
/// * A configured hub channel that no longer exists clears the hub/category configuration.
pub async fn reconcile_guild(pool: &SqlitePool, guild: &Guild) -> Result<(), BotError> {
    let mut config = store::get_settings(pool, guild.id).await?;
    if let Some(hub_id) = config.creator_channel() {
        let hub_live = guild
            .channels
            .get(&hub_id)
            .map(|channel| channel.kind == ChannelType::Voice)
            .unwrap_or(false);
        if !hub_live {
            config.creator_channel_id = None;
            config.category_id = None;
            store::save_settings(pool, &config).await?;
            tracing::info!(
                guild_id = guild.id.get(),
                hub_id = hub_id.get(),
                "tempvoice: configured hub no longer exists; cleared"
            );
        }
    }
    if let Some(category_id) = config.category() {
        let category_live = guild
            .channels
            .get(&category_id)
            .map(|channel| channel.kind == ChannelType::Category)
            .unwrap_or(false);
        if !category_live {
            config.category_id = None;
            store::save_settings(pool, &config).await?;
        }
    }

    let rows = store::list_active(pool, guild.id).await?;
    for row in rows {
        let live = row_channel(&row)
            .map(|channel_id| {
                guild
                    .channels
                    .get(&channel_id)
                    .map(|channel| channel.kind == ChannelType::Voice)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !live {
            store::delete_channel(pool, &row.channel_id).await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Configuration mutations
// ---------------------------------------------------------------------------------------------

/// Deletes every tracked temporary channel for the guild and clears the hub/category setup.
/// Returns how many tracked channels were removed.
pub async fn disable_guild(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<u64, BotError> {
    let rows = store::list_active(pool, guild_id).await?;
    let removed = rows.len() as u64;
    for row in &rows {
        if let Some(channel_id) = row_channel(row) {
            if let Err(error) = http.delete_channel(channel_id, Some(REASON_DISABLE)).await {
                tracing::warn!(
                    %error,
                    channel_id = channel_id.get(),
                    "tempvoice: failed to delete a channel while disabling"
                );
            }
        }
        store::delete_channel(pool, &row.channel_id).await?;
    }
    let mut config = store::get_settings(pool, guild_id).await?;
    config.creator_channel_id = None;
    config.category_id = None;
    store::save_settings(pool, &config).await?;
    Ok(removed)
}

// ---------------------------------------------------------------------------------------------
// Shared channel mutations (slash commands + owner panel)
// ---------------------------------------------------------------------------------------------

/// Returns the temporary channel owned by `owner_id`, or `NotFound`.
pub async fn owned_channel(
    pool: &SqlitePool,
    guild_id: GuildId,
    owner_id: UserId,
) -> Result<TempVoiceChannel, BotError> {
    store::get_owned(pool, guild_id, owner_id)
        .await?
        .ok_or_else(|| {
            BotError::NotFound("You do not own a temporary voice channel right now.".to_owned())
        })
}

/// Applies the `@everyone` overwrite for the lock/hidden flags. Removes the overwrite entirely
/// when both flags are off so the channel falls back to its category permissions.
pub async fn apply_everyone_overwrite(
    http: &Http,
    guild_id: GuildId,
    channel_id: ChannelId,
    locked: bool,
    hidden: bool,
) -> Result<(), BotError> {
    let target = PermissionOverwriteType::Role(guild_id.everyone_role());
    let deny = everyone_deny(locked, hidden);
    if deny.is_empty() {
        if let Err(error) = channel_id.delete_permission(http, target).await {
            // Deleting an overwrite that does not exist is fine.
            tracing::debug!(
                %error,
                channel_id = channel_id.get(),
                "tempvoice: @everyone overwrite was already absent"
            );
        }
        return Ok(());
    }
    let overwrite = PermissionOverwrite {
        allow: Permissions::empty(),
        deny,
        kind: target,
    };
    channel_id.create_permission(http, overwrite).await?;
    Ok(())
}

/// Locks or unlocks the channel by denying/restoring `Connect` for `@everyone`.
pub async fn set_locked(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    row: &TempVoiceChannel,
    locked: bool,
) -> Result<TempVoiceChannel, BotError> {
    let Some(channel_id) = row.channel() else {
        return Err(BotError::NotFound(
            "That temporary channel no longer exists.".to_owned(),
        ));
    };
    apply_everyone_overwrite(http, guild_id, channel_id, locked, row.is_hidden()).await?;
    store::update_state(
        pool,
        &row.channel_id,
        locked,
        row.is_hidden(),
        row.user_limit,
    )
    .await?;
    let mut updated = row.clone();
    updated.locked = i64::from(locked);
    refresh_panel(http, cache, pool, guild_id, &updated).await?;
    Ok(updated)
}

/// Hides or reveals the channel by denying/restoring `View Channel` for `@everyone`.
pub async fn set_hidden(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    row: &TempVoiceChannel,
    hidden: bool,
) -> Result<TempVoiceChannel, BotError> {
    let Some(channel_id) = row.channel() else {
        return Err(BotError::NotFound(
            "That temporary channel no longer exists.".to_owned(),
        ));
    };
    apply_everyone_overwrite(http, guild_id, channel_id, row.is_locked(), hidden).await?;
    store::update_state(
        pool,
        &row.channel_id,
        row.is_locked(),
        hidden,
        row.user_limit,
    )
    .await?;
    let mut updated = row.clone();
    updated.hidden = i64::from(hidden);
    refresh_panel(http, cache, pool, guild_id, &updated).await?;
    Ok(updated)
}

/// Renames the temporary channel.
pub async fn rename_channel(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    row: &TempVoiceChannel,
    raw_name: &str,
) -> Result<TempVoiceChannel, BotError> {
    let name = validate_channel_name(raw_name)?;
    let Some(channel_id) = row.channel() else {
        return Err(BotError::NotFound(
            "That temporary channel no longer exists.".to_owned(),
        ));
    };
    let builder = EditChannel::new().name(&name);
    http.edit_channel(channel_id, &builder, Some("Temp voice: renamed by owner"))
        .await?;
    refresh_panel(http, cache, pool, guild_id, row).await?;
    Ok(row.clone())
}

/// Updates the channel's user limit (0 removes the limit).
pub async fn set_user_limit(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    row: &TempVoiceChannel,
    limit: u8,
) -> Result<TempVoiceChannel, BotError> {
    if limit > MAX_USER_LIMIT {
        return Err(BotError::Usage(format!(
            "User limit must be between 0 and {MAX_USER_LIMIT}."
        )));
    }
    let Some(channel_id) = row.channel() else {
        return Err(BotError::NotFound(
            "That temporary channel no longer exists.".to_owned(),
        ));
    };
    let builder = EditChannel::new().user_limit(u32::from(limit));
    http.edit_channel(
        channel_id,
        &builder,
        Some("Temp voice: user limit changed by owner"),
    )
    .await?;
    store::update_state(
        pool,
        &row.channel_id,
        row.is_locked(),
        row.is_hidden(),
        i64::from(limit),
    )
    .await?;
    let mut updated = row.clone();
    updated.user_limit = i64::from(limit);
    refresh_panel(http, cache, pool, guild_id, &updated).await?;
    Ok(updated)
}

/// Transfers ownership to a member currently connected to the channel, allowed only while the
/// current owner is no longer connected.
pub async fn claim_channel(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    row: &TempVoiceChannel,
    claimant: UserId,
) -> Result<TempVoiceChannel, BotError> {
    let Some(channel_id) = row.channel() else {
        return Err(BotError::NotFound(
            "That temporary channel no longer exists.".to_owned(),
        ));
    };
    let Some(old_owner) = row.owner() else {
        return Err(BotError::Other(
            "The temporary channel has no recorded owner.".to_owned(),
        ));
    };
    if old_owner == claimant {
        return Err(BotError::Usage("You already own this channel.".to_owned()));
    }

    let (owner_present, claimant_present) = {
        let Some(guild) = cache.guild(guild_id) else {
            return Err(BotError::Other(
                "The server is not cached yet; try again in a moment.".to_owned(),
            ));
        };
        let connected = |user: UserId| {
            guild
                .voice_states
                .get(&user)
                .and_then(|state| state.channel_id)
                == Some(channel_id)
        };
        (connected(old_owner), connected(claimant))
    };
    if owner_present {
        return Err(BotError::Usage(
            "The channel owner is still connected. Claiming becomes available after they leave."
                .to_owned(),
        ));
    }
    if !claimant_present {
        return Err(BotError::Denied(
            "Join the temporary voice channel before claiming it.".to_owned(),
        ));
    }

    let new_overwrite = PermissionOverwrite {
        allow: owner_allow(),
        deny: Permissions::empty(),
        kind: PermissionOverwriteType::Member(claimant),
    };
    channel_id.create_permission(http, new_overwrite).await?;
    if let Err(error) = channel_id
        .delete_permission(http, PermissionOverwriteType::Member(old_owner))
        .await
    {
        tracing::debug!(
            %error,
            channel_id = channel_id.get(),
            "tempvoice: previous owner overwrite was already absent"
        );
    }
    store::update_owner(pool, &row.channel_id, claimant).await?;
    let mut updated = row.clone();
    updated.owner_id = claimant.get().to_string();
    refresh_panel(http, cache, pool, guild_id, &updated).await?;
    Ok(updated)
}

/// Deletes a temporary channel on Discord (ignoring already-deleted channels) and removes its row.
pub async fn delete_temp_channel(
    http: &Http,
    pool: &SqlitePool,
    channel_id: ChannelId,
) -> Result<bool, BotError> {
    if let Err(error) = http.delete_channel(channel_id, Some(REASON_CLEANUP)).await {
        tracing::warn!(
            %error,
            channel_id = channel_id.get(),
            "tempvoice: channel delete request failed"
        );
    }
    Ok(store::delete_channel(pool, &channel_id.get().to_string()).await?)
}

/// Re-renders the owner panel in the channel's text chat (editing the stored message when
/// possible, otherwise posting a fresh panel and remembering its id).
pub async fn refresh_panel(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    row: &TempVoiceChannel,
) -> Result<(), BotError> {
    let (Some(channel_id), Some(owner_id)) = (row.channel(), row.owner()) else {
        return Ok(());
    };
    let (exists, members) = {
        let Some(guild) = cache.guild(guild_id) else {
            return Ok(());
        };
        let exists = guild.channels.contains_key(&channel_id);
        let members = guild
            .voice_states
            .values()
            .filter(|state| state.channel_id == Some(channel_id))
            .count() as u32;
        (exists, members)
    };
    if !exists {
        return Ok(());
    }

    let embed = panel::panel_embed(
        owner_id,
        row.is_locked(),
        row.is_hidden(),
        members,
        row.user_limit.clamp(0, i64::from(MAX_USER_LIMIT)) as u32,
    );
    let components = panel::panel_components(channel_id, row.is_locked(), row.is_hidden());

    if let Some(message_id) = row.control_message() {
        let edited = channel_id
            .edit_message(
                http,
                message_id,
                EditMessage::new()
                    .embed(embed.clone())
                    .components(components.clone())
                    .allowed_mentions(no_mentions()),
            )
            .await;
        if edited.is_ok() {
            return Ok(());
        }
    }

    let message = CreateMessage::new()
        .embed(embed)
        .components(components)
        .allowed_mentions(no_mentions());
    let sent = channel_id.send_message(http, message).await?;
    store::update_control_message(pool, &row.channel_id, Some(sent.id)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_channel_names_from_template() {
        assert_eq!(
            render_channel_name("{user}'s channel", "Nova"),
            "Nova's channel"
        );
        assert_eq!(
            render_channel_name("{user} room", "  Big   Nick  "),
            "Big Nick room"
        );
        assert_eq!(render_channel_name("Static room", "Nova"), "Static room");
        assert_eq!(
            render_channel_name("{user} / {user}", "Nova"),
            "Nova / Nova"
        );
        // Control characters are removed and empty display names fall back.
        assert_eq!(
            render_channel_name("{user} room", "\u{0007}"),
            "member room"
        );
        assert_eq!(render_channel_name("   ", "Nova"), "voice");
    }

    #[test]
    fn channel_names_are_clamped_to_discord_limit() {
        let long = "x".repeat(150);
        let rendered = render_channel_name(&format!("{{user}} {long}"), "Nova");
        assert_eq!(rendered.chars().count(), MAX_CHANNEL_NAME_CHARS);
        let truncated_display = render_channel_name("{user}", &"y".repeat(200));
        assert_eq!(truncated_display.chars().count(), 60);
    }

    #[test]
    fn validates_channel_names_and_templates() {
        assert_eq!(
            validate_channel_name("  Squad   Night  ").unwrap(),
            "Squad Night"
        );
        assert!(validate_channel_name("   ").is_err());
        assert!(validate_channel_name(&"a".repeat(101)).is_err());
        assert!(validate_channel_name(&"a".repeat(100)).is_ok());

        assert_eq!(
            validate_name_template(" {user}'s  den ").unwrap(),
            "{user}'s den"
        );
        assert!(validate_name_template("").is_err());
        assert!(validate_name_template(&"b".repeat(81)).is_err());
        assert!(validate_name_template(&"b".repeat(80)).is_ok());
    }

    #[test]
    fn everyone_deny_reflects_lock_and_hide() {
        assert!(everyone_deny(false, false).is_empty());
        assert_eq!(everyone_deny(true, false), Permissions::CONNECT);
        assert_eq!(everyone_deny(false, true), Permissions::VIEW_CHANNEL);
        assert_eq!(
            everyone_deny(true, true),
            Permissions::CONNECT | Permissions::VIEW_CHANNEL
        );
    }

    #[test]
    fn creation_overwrites_cover_owner_and_bot() {
        let owner = UserId::new(10);
        let bot = UserId::new(20);
        let overwrites = creation_overwrites(owner, bot);
        assert_eq!(overwrites.len(), 2);
        assert_eq!(overwrites[0].kind, PermissionOverwriteType::Member(owner));
        assert!(overwrites[0].allow.contains(Permissions::MANAGE_CHANNELS));
        assert!(overwrites[0].allow.contains(Permissions::CONNECT));
        assert_eq!(overwrites[1].kind, PermissionOverwriteType::Member(bot));
        assert!(overwrites[1].allow.contains(Permissions::SEND_MESSAGES));
        assert!(overwrites[1].allow.contains(Permissions::EMBED_LINKS));
        assert!(overwrites[1].allow.contains(Permissions::MOVE_MEMBERS));
    }
}
