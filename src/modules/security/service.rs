//! Security runtime: server-wide lockdown apply/lift with scheduled unlock, plus manual and
//! scheduled server backups.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serenity::builder::{CreateMessage, EditChannel};
use serenity::http::Http;
use serenity::model::channel::{ChannelType, PermissionOverwrite, PermissionOverwriteType};
use serenity::model::id::{ChannelId, GuildId, RoleId};
use serenity::model::permissions::Permissions;
use sqlx::SqlitePool;

use crate::core::duration::to_db;
use crate::core::error::BotError;
use crate::core::responder::{self, no_mentions};
use crate::core::scheduler::{self, TaskContext, TaskRegistry};
use crate::db::models::ServerBackup;
use crate::db::security as store;
use crate::db::settings;
use crate::modules::security::backup;

/// Scheduled task kind that lifts an expired server lockdown.
pub const LOCKDOWN_TASK: &str = "security.lockdown_end";
/// Scheduled task kind that creates periodic automatic backups.
pub const BACKUP_AUTO_TASK: &str = "security.backup_auto";

pub const MIN_LOCKDOWN_SECS: i64 = 60;
pub const MAX_LOCKDOWN_SECS: i64 = 86_400;
pub const MAX_BACKUPS_PER_GUILD: i64 = 25;
pub const MAX_BACKUP_INTERVAL_HOURS: i64 = 168;
pub const MAX_BACKUP_NAME_CHARS: usize = 80;

const LOCKDOWN_REASON: &str = "REXION security lockdown";
const UNLOCK_REASON: &str = "REXION security lockdown lift";

// ---------------------------------------------------------------------------------------------
// Lockdown overwrite helpers
// ---------------------------------------------------------------------------------------------

/// Pre-lockdown `@everyone` overwrite for one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverwriteState {
    pub present: bool,
    pub allow: u64,
    pub deny: u64,
}

/// Per-channel pre-lockdown state, keyed by channel id string.
pub type LockdownState = BTreeMap<String, OverwriteState>;

/// Outcome of lifting a lockdown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiftOutcome {
    pub was_active: bool,
    pub channels_restored: usize,
    pub channels_failed: usize,
}

/// Channel kinds that receive the `@everyone` send-deny overwrite during a lockdown.
pub fn is_lockdown_channel(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text
            | ChannelType::News
            | ChannelType::Voice
            | ChannelType::Stage
            | ChannelType::Forum
    )
}

/// Permissions denied to `@everyone` while a lockdown is active.
pub fn lockdown_denied() -> Permissions {
    Permissions::SEND_MESSAGES | Permissions::SEND_MESSAGES_IN_THREADS
}

fn is_everyone_overwrite(overwrite: &PermissionOverwrite, everyone: RoleId) -> bool {
    matches!(overwrite.kind, PermissionOverwriteType::Role(id) if id == everyone)
}

/// Adds the lockdown deny bits to the `@everyone` overwrite, returning the new overwrite list
/// and the prior state needed to restore it later.
pub fn apply_lockdown_overwrites(
    overwrites: &[PermissionOverwrite],
    everyone: RoleId,
) -> (Vec<PermissionOverwrite>, OverwriteState) {
    let existing = overwrites
        .iter()
        .find(|overwrite| is_everyone_overwrite(overwrite, everyone))
        .cloned();
    let prior = match &existing {
        Some(overwrite) => OverwriteState {
            present: true,
            allow: overwrite.allow.bits(),
            deny: overwrite.deny.bits(),
        },
        None => OverwriteState {
            present: false,
            allow: 0,
            deny: 0,
        },
    };
    let mut next: Vec<PermissionOverwrite> = overwrites
        .iter()
        .filter(|overwrite| !is_everyone_overwrite(overwrite, everyone))
        .cloned()
        .collect();
    let (allow, deny) = match existing {
        Some(overwrite) => (overwrite.allow, overwrite.deny | lockdown_denied()),
        None => (Permissions::from_bits_truncate(0), lockdown_denied()),
    };
    next.push(PermissionOverwrite {
        allow,
        deny,
        kind: PermissionOverwriteType::Role(everyone),
    });
    (next, prior)
}

/// Restores the `@everyone` overwrite captured by [`apply_lockdown_overwrites`].
pub fn restore_lockdown_overwrites(
    overwrites: &[PermissionOverwrite],
    everyone: RoleId,
    prior: &OverwriteState,
) -> Vec<PermissionOverwrite> {
    let mut next: Vec<PermissionOverwrite> = overwrites
        .iter()
        .filter(|overwrite| !is_everyone_overwrite(overwrite, everyone))
        .cloned()
        .collect();
    if prior.present {
        next.push(PermissionOverwrite {
            allow: Permissions::from_bits_truncate(prior.allow),
            deny: Permissions::from_bits_truncate(prior.deny),
            kind: PermissionOverwriteType::Role(everyone),
        });
    }
    next
}

/// Sends an embed to the guild's moderation log channel when one is configured.
pub async fn send_mod_log(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    embed: serenity::CreateEmbed,
) {
    let channel = match settings::get_guild_settings(pool, guild_id).await {
        Ok(guild_settings) => guild_settings.mod_log_channel,
        Err(error) => {
            tracing::warn!(%error, "security: could not load guild settings");
            return;
        }
    };
    let Some(channel) = channel else {
        return;
    };
    let message = CreateMessage::new()
        .embed(embed)
        .allowed_mentions(no_mentions());
    if let Err(error) = channel.send_message(http, message).await {
        tracing::warn!(
            %error,
            channel_id = channel.get(),
            "security: failed to deliver log message"
        );
    }
}

/// Applies a server-wide lockdown: `@everyone` loses send permissions in every text-like
/// channel, the pre-lockdown overwrite state is stored, and an unlock task is scheduled.
pub async fn activate_lockdown(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    duration: TimeDelta,
    by: &str,
    reason: Option<&str>,
) -> Result<DateTime<Utc>, BotError> {
    let secs = duration
        .num_seconds()
        .clamp(MIN_LOCKDOWN_SECS, MAX_LOCKDOWN_SECS);

    let current = store::get_settings(pool, guild_id).await?;
    if current.lockdown_on() {
        // Restore the previous snapshot first so the new lockdown captures true originals.
        restore_lockdown_channels(http, pool, guild_id).await?;
    }

    let channels = http.get_channels(guild_id).await?;
    let everyone = RoleId::new(guild_id.get());
    let mut state = LockdownState::new();
    let mut edits: Vec<(ChannelId, Vec<PermissionOverwrite>)> = Vec::new();
    for channel in channels
        .iter()
        .filter(|channel| is_lockdown_channel(channel.kind))
    {
        let (next, prior) = apply_lockdown_overwrites(&channel.permission_overwrites, everyone);
        state.insert(channel.id.get().to_string(), prior);
        edits.push((channel.id, next));
    }

    let until = Utc::now() + TimeDelta::seconds(secs);
    let state_json = serde_json::to_string(&state)?;
    store::set_lockdown(pool, guild_id, until, &state_json).await?;

    scheduler::cancel_pending_for_guild(pool, guild_id, LOCKDOWN_TASK).await?;
    scheduler::enqueue_task(
        pool,
        Some(guild_id),
        LOCKDOWN_TASK,
        &serde_json::json!({ "until": to_db(until) }),
        until,
    )
    .await?;

    let mut modified = 0usize;
    for (channel_id, next) in &edits {
        let builder = EditChannel::new().permissions(next.clone());
        match http
            .edit_channel(*channel_id, &builder, Some(LOCKDOWN_REASON))
            .await
        {
            Ok(_) => modified += 1,
            Err(error) => tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                channel_id = channel_id.get(),
                "security: failed to apply lockdown overwrite"
            ),
        }
    }

    let embed = responder::embed(
        "Security · Lockdown enabled",
        format!("**{modified}** channel(s) now block `@everyone` from sending messages."),
        responder::COLOR_ERROR,
    )
    .field(
        "Expires",
        format!("<t:{}:R> (<t:{}:f>)", until.timestamp(), until.timestamp()),
        false,
    )
    .field("Started by", by.to_owned(), true);
    let embed = match reason {
        Some(reason) => embed.field("Reason", reason.to_owned(), false),
        None => embed,
    };
    send_mod_log(http, pool, guild_id, embed).await;
    Ok(until)
}

/// Fetches the current channels, restores every stored `@everyone` overwrite, clears the stored
/// state and cancels any pending unlock task. Returns `(restored, failed)`.
async fn restore_lockdown_channels(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<(usize, usize), BotError> {
    let security = store::get_settings(pool, guild_id).await?;
    let state: LockdownState = match security.lockdown_state_json.as_deref() {
        Some(raw) => serde_json::from_str(raw).unwrap_or_else(|error| {
            tracing::warn!(%error, guild_id = guild_id.get(), "security: invalid lockdown state");
            LockdownState::new()
        }),
        None => LockdownState::new(),
    };
    let channels = http.get_channels(guild_id).await?;
    let everyone = RoleId::new(guild_id.get());
    let mut restored = 0usize;
    let mut failed = 0usize;

    for (channel_id_raw, prior) in &state {
        let Ok(channel_id_value) = channel_id_raw.parse::<u64>() else {
            continue;
        };
        if channel_id_value == 0 {
            continue;
        }
        let channel_id = ChannelId::new(channel_id_value);
        let Some(channel) = channels.iter().find(|channel| channel.id == channel_id) else {
            continue;
        };
        let next = restore_lockdown_overwrites(&channel.permission_overwrites, everyone, prior);
        let builder = EditChannel::new().permissions(next);
        match http
            .edit_channel(channel_id, &builder, Some(UNLOCK_REASON))
            .await
        {
            Ok(_) => restored += 1,
            Err(error) => {
                failed += 1;
                tracing::warn!(
                    %error,
                    guild_id = guild_id.get(),
                    channel_id = channel_id.get(),
                    "security: failed to restore channel overwrite"
                );
            }
        }
    }

    scheduler::cancel_pending_for_guild(pool, guild_id, LOCKDOWN_TASK).await?;
    store::clear_lockdown(pool, guild_id).await?;
    Ok((restored, failed))
}

/// Lifts an active lockdown and logs it. Does nothing when no lockdown is active.
pub async fn lift_lockdown(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    by: &str,
    note: Option<&str>,
) -> Result<LiftOutcome, BotError> {
    let security = store::get_settings(pool, guild_id).await?;
    if !security.lockdown_on() {
        return Ok(LiftOutcome::default());
    }
    let (restored, failed) = restore_lockdown_channels(http, pool, guild_id).await?;
    let mut description = format!("Restored **{restored}** channel(s).");
    if failed > 0 {
        description.push_str(&format!(" **{failed}** channel(s) could not be updated."));
    }
    let embed = responder::embed(
        "Security · Lockdown lifted",
        description,
        responder::COLOR_OK,
    )
    .field("Lifted by", by.to_owned(), true);
    let embed = match note {
        Some(note) => embed.field("Note", note.to_owned(), false),
        None => embed,
    };
    send_mod_log(http, pool, guild_id, embed).await;
    Ok(LiftOutcome {
        was_active: true,
        channels_restored: restored,
        channels_failed: failed,
    })
}

async fn handle_lockdown_end(task: TaskContext) -> Result<(), BotError> {
    let Some(guild_id) = task.guild_id() else {
        return Ok(());
    };
    let security = store::get_settings(&task.pool, guild_id).await?;
    if !security.lockdown_on() {
        return Ok(());
    }
    let outcome = lift_lockdown(
        &task.http,
        &task.pool,
        guild_id,
        "REXION scheduler",
        Some("Lockdown duration elapsed"),
    )
    .await?;
    tracing::info!(
        guild_id = guild_id.get(),
        restored = outcome.channels_restored,
        failed = outcome.channels_failed,
        "security: scheduled lockdown lift finished"
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Backups
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupKind {
    Manual,
    Auto,
}

impl BackupKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            BackupKind::Manual => "manual",
            BackupKind::Auto => "auto",
        }
    }
}

/// Trims and bounds a backup name.
pub fn validate_backup_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("The backup name cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_BACKUP_NAME_CHARS {
        return Err(format!(
            "The backup name can be at most {MAX_BACKUP_NAME_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Default backup name used when no explicit name is supplied.
pub fn default_backup_name(kind: BackupKind, now: DateTime<Utc>) -> String {
    let stamp = now.format("%Y-%m-%d %H:%M UTC");
    match kind {
        BackupKind::Manual => format!("Manual backup {stamp}"),
        BackupKind::Auto => format!("Auto backup {stamp}"),
    }
}

/// Captures the guild's roles and channels and stores a new backup row. Keeps at most
/// [`MAX_BACKUPS_PER_GUILD`] backups per guild.
pub async fn create_backup(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    kind: BackupKind,
    created_by: &str,
    name: Option<&str>,
) -> Result<ServerBackup, BotError> {
    let now = Utc::now();
    let name = match name {
        Some(raw) => validate_backup_name(raw).map_err(BotError::Usage)?,
        None => default_backup_name(kind, now),
    };
    let guild = http.get_guild(guild_id).await?;
    let channels = http.get_channels(guild_id).await?;
    let snapshot = backup::capture_snapshot(&guild, &channels, now);
    let snapshot_json = serde_json::to_string(&snapshot)?;
    let roles_count = i64::try_from(snapshot.roles.len()).unwrap_or(i64::MAX);
    let channels_count = i64::try_from(snapshot.channels.len()).unwrap_or(i64::MAX);

    let id = store::insert_backup(
        pool,
        &store::NewBackup {
            guild_id,
            name: &name,
            kind: kind.as_str(),
            snapshot_json: &snapshot_json,
            roles_count,
            channels_count,
            created_by,
        },
    )
    .await?;
    store::prune_backups(pool, guild_id, MAX_BACKUPS_PER_GUILD).await?;
    store::get_backup(pool, guild_id, id)
        .await?
        .ok_or_else(|| BotError::NotFound("the backup was not found after saving".to_owned()))
}

/// Sets how often automatic backups run (`0` disables them), cancels any pending run and queues
/// the next one. Returns the next run time, if enabled.
pub async fn schedule_auto_backup(
    pool: &SqlitePool,
    guild_id: GuildId,
    hours: i64,
) -> Result<Option<DateTime<Utc>>, BotError> {
    let hours = hours.clamp(0, MAX_BACKUP_INTERVAL_HOURS);
    store::set_backup_interval(pool, guild_id, hours).await?;
    scheduler::cancel_pending_for_guild(pool, guild_id, BACKUP_AUTO_TASK).await?;
    if hours == 0 {
        return Ok(None);
    }
    let next = Utc::now() + TimeDelta::hours(hours);
    scheduler::enqueue_task(
        pool,
        Some(guild_id),
        BACKUP_AUTO_TASK,
        &serde_json::json!({}),
        next,
    )
    .await?;
    Ok(Some(next))
}

async fn handle_backup_auto(task: TaskContext) -> Result<(), BotError> {
    let Some(guild_id) = task.guild_id() else {
        return Ok(());
    };
    let security = store::get_settings(&task.pool, guild_id).await?;
    let hours = security
        .backup_interval_hours
        .clamp(0, MAX_BACKUP_INTERVAL_HOURS);
    if hours == 0 {
        return Ok(());
    }

    // Queue the next run before doing the work so one failed backup never stops the schedule.
    scheduler::cancel_pending_for_guild(&task.pool, guild_id, BACKUP_AUTO_TASK).await?;
    let next = Utc::now() + TimeDelta::hours(hours);
    scheduler::enqueue_task(
        &task.pool,
        Some(guild_id),
        BACKUP_AUTO_TASK,
        &serde_json::json!({}),
        next,
    )
    .await?;

    let stored = create_backup(
        &task.http,
        &task.pool,
        guild_id,
        BackupKind::Auto,
        "REXION scheduler",
        None,
    )
    .await?;
    tracing::info!(
        guild_id = guild_id.get(),
        backup_id = stored.id,
        roles = stored.roles_count,
        channels = stored.channels_count,
        "security: automatic backup stored"
    );
    Ok(())
}

/// Registers the security scheduled tasks (lockdown expiry and automatic backups).
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    registry
        .with_handler(LOCKDOWN_TASK, |task| Box::pin(handle_lockdown_end(task)))
        .with_handler(BACKUP_AUTO_TASK, |task| Box::pin(handle_backup_auto(task)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overwrite(
        kind: PermissionOverwriteType,
        allow: Permissions,
        deny: Permissions,
    ) -> PermissionOverwrite {
        PermissionOverwrite { allow, deny, kind }
    }

    #[test]
    fn lockdown_overwrite_round_trip_restores_prior_everyone_permissions() {
        let everyone = RoleId::new(10);
        let member = serenity::model::id::UserId::new(42);
        let original_everyone = overwrite(
            PermissionOverwriteType::Role(everyone),
            Permissions::VIEW_CHANNEL,
            Permissions::ATTACH_FILES,
        );
        let existing = vec![
            original_everyone.clone(),
            overwrite(
                PermissionOverwriteType::Member(member),
                Permissions::SEND_MESSAGES,
                Permissions::from_bits_truncate(0),
            ),
        ];

        let (locked, prior) = apply_lockdown_overwrites(&existing, everyone);
        assert!(prior.present);
        assert_eq!(prior.allow, Permissions::VIEW_CHANNEL.bits());
        assert_eq!(prior.deny, Permissions::ATTACH_FILES.bits());
        assert_eq!(locked.len(), 2);
        let locked_everyone = locked
            .iter()
            .find(|item| is_everyone_overwrite(item, everyone))
            .expect("everyone overwrite");
        assert!(locked_everyone.deny.contains(Permissions::SEND_MESSAGES));
        assert!(locked_everyone
            .deny
            .contains(Permissions::SEND_MESSAGES_IN_THREADS));
        assert!(locked_everyone.deny.contains(Permissions::ATTACH_FILES));
        assert_eq!(locked_everyone.allow, Permissions::VIEW_CHANNEL);

        let restored = restore_lockdown_overwrites(&locked, everyone, &prior);
        assert_eq!(restored.len(), 2);
        let restored_everyone = restored
            .iter()
            .find(|item| is_everyone_overwrite(item, everyone))
            .expect("everyone overwrite");
        assert_eq!(restored_everyone, &original_everyone);
        assert!(restored
            .iter()
            .any(|item| item.kind == PermissionOverwriteType::Member(member)));
    }

    #[test]
    fn lockdown_overwrite_is_added_when_everyone_had_none() {
        let everyone = RoleId::new(20);
        let member = serenity::model::id::UserId::new(7);
        let existing = vec![overwrite(
            PermissionOverwriteType::Member(member),
            Permissions::SEND_MESSAGES,
            Permissions::from_bits_truncate(0),
        )];

        let (locked, prior) = apply_lockdown_overwrites(&existing, everyone);
        assert!(!prior.present);
        assert_eq!(locked.len(), 2);
        let locked_everyone = locked
            .iter()
            .find(|item| is_everyone_overwrite(item, everyone))
            .expect("everyone overwrite");
        assert!(locked_everyone.deny.contains(Permissions::SEND_MESSAGES));
        assert_eq!(locked_everyone.allow, Permissions::from_bits_truncate(0));

        let restored = restore_lockdown_overwrites(&locked, everyone, &prior);
        assert_eq!(restored, existing);
    }

    #[test]
    fn lockdown_targets_text_like_channels_only() {
        assert!(is_lockdown_channel(ChannelType::Text));
        assert!(is_lockdown_channel(ChannelType::News));
        assert!(is_lockdown_channel(ChannelType::Voice));
        assert!(is_lockdown_channel(ChannelType::Stage));
        assert!(is_lockdown_channel(ChannelType::Forum));
        assert!(!is_lockdown_channel(ChannelType::Category));
        assert!(!is_lockdown_channel(ChannelType::PublicThread));
        assert!(!is_lockdown_channel(ChannelType::PrivateThread));
        assert!(!is_lockdown_channel(ChannelType::Private));
    }

    #[test]
    fn lockdown_state_serializes_by_channel_id() {
        let mut state = LockdownState::new();
        state.insert(
            "123".to_owned(),
            OverwriteState {
                present: true,
                allow: 1,
                deny: 2,
            },
        );
        let json = serde_json::to_string(&state).expect("serialize");
        assert!(json.contains("\"123\""));
        let parsed: LockdownState = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, state);
    }

    #[test]
    fn backup_names_are_validated_and_defaulted() {
        assert_eq!(validate_backup_name("  main  ").unwrap(), "main");
        assert!(validate_backup_name("   ").is_err());
        assert!(validate_backup_name(&"x".repeat(MAX_BACKUP_NAME_CHARS)).is_ok());
        assert!(validate_backup_name(&"x".repeat(MAX_BACKUP_NAME_CHARS + 1)).is_err());

        let now = DateTime::parse_from_rfc3339("2030-05-01T12:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            default_backup_name(BackupKind::Manual, now),
            "Manual backup 2030-05-01 12:30 UTC"
        );
        assert_eq!(
            default_backup_name(BackupKind::Auto, now),
            "Auto backup 2030-05-01 12:30 UTC"
        );
        assert!(
            default_backup_name(BackupKind::Auto, now).chars().count() <= MAX_BACKUP_NAME_CHARS
        );
    }

    #[test]
    fn task_kinds_are_registered() {
        let registry = register_tasks(TaskRegistry::new());
        let mut kinds = registry.kinds();
        kinds.sort_unstable();
        assert_eq!(kinds, vec![BACKUP_AUTO_TASK, LOCKDOWN_TASK]);
    }
}
