//! Slash commands for Security & Backups:
//! `/security status|antinuke|limits|whitelist-add|whitelist-remove|whitelist-list|lockdown|unlock`
//! and `/backup create|list|restore|delete|schedule`.

use poise::serenity_prelude as serenity;
use serenity::{CreateEmbed, User};

use crate::core::duration::parse_duration;
use crate::core::permissions::guild_id_of;
use crate::core::responder;
use crate::db::models::{SecurityIncident, ServerBackup};
use crate::db::security as store;
use crate::modules::security::backup::{self, GuildSnapshot};
use crate::modules::security::service::{
    self, BackupKind, MAX_BACKUPS_PER_GUILD, MAX_LOCKDOWN_SECS, MIN_LOCKDOWN_SECS,
};
use crate::{Context, Error};

const MAX_LISTED_BACKUPS: usize = 15;
const MAX_RENDERED_NAMES: usize = 12;
const MAX_INCIDENTS_SHOWN: usize = 3;

// ---------------------------------------------------------------------------------------------
// /security
// ---------------------------------------------------------------------------------------------

/// Anti-nuke, lockdown, whitelist and incident overview
#[poise::command(
    slash_command,
    guild_only,
    rename = "security",
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD",
    subcommands(
        "security_status",
        "security_antinuke",
        "security_limits",
        "security_whitelist_add",
        "security_whitelist_remove",
        "security_whitelist_list",
        "security_lockdown",
        "security_unlock"
    )
)]
pub async fn security_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Show anti-nuke, lockdown, whitelist and incident status
#[poise::command(
    slash_command,
    guild_only,
    rename = "status",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn security_status(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;

    let settings = store::get_settings(pool, guild_id).await?;
    let whitelist_count = store::count_whitelist(pool, guild_id).await?;
    let incidents = store::list_incidents(pool, guild_id, MAX_INCIDENTS_SHOWN as i64).await?;
    let incident_total = store::count_incidents(pool, guild_id).await?;
    let backup_count = store::count_backups(pool, guild_id).await?;

    let antinuke_text = if settings.antinuke_on() {
        "**Enabled**".to_owned()
    } else {
        "**Disabled** — turn on with `/security antinuke enabled:true`".to_owned()
    };
    let limits_text = format!(
        "Window: **{}s**\nChannel deletes: **{}**\nRole deletes: **{}**\nBans: **{}**\nKicks: **{}**",
        settings.window_secs,
        settings.channel_delete_limit,
        settings.role_delete_limit,
        settings.ban_limit,
        settings.kick_limit
    );
    let lockdown_text = if settings.lockdown_on() {
        match settings.lockdown_until_ts() {
            Some(until) => format!("**Active** — lifts <t:{}:R>", until.timestamp()),
            None => "**Active**".to_owned(),
        }
    } else {
        "Inactive".to_owned()
    };
    let backup_text = if settings.backup_interval_hours > 0 {
        format!(
            "Automatic backups every **{}h** · **{}** stored (newest {})",
            settings.backup_interval_hours, backup_count, MAX_BACKUPS_PER_GUILD
        )
    } else {
        format!(
            "Automatic backups off · **{backup_count}** stored (newest {MAX_BACKUPS_PER_GUILD})"
        )
    };

    let mut embed = responder::embed(
        "Security status",
        "Anti-nuke, lockdown and backup overview for this server.",
        responder::COLOR_BRAND,
    )
    .field("Anti-nuke", antinuke_text, false)
    .field("Limits", limits_text, true)
    .field("Lockdown", lockdown_text, true)
    .field(
        "Whitelist",
        format!("**{whitelist_count}** user(s) — `/security whitelist-list`"),
        true,
    )
    .field("Backups", backup_text, false);

    if incidents.is_empty() {
        embed = embed.field(
            "Recent incidents",
            "No anti-nuke incidents recorded.",
            false,
        );
    } else {
        let lines = incidents
            .iter()
            .map(incident_line)
            .collect::<Vec<_>>()
            .join("\n");
        embed = embed.field(
            format!("Recent incidents ({incident_total} total)"),
            lines,
            false,
        );
    }
    responder::reply_ephemeral(ctx, embed).await
}

/// Turn anti-nuke protection on or off
#[poise::command(
    slash_command,
    guild_only,
    rename = "antinuke",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn security_antinuke(
    ctx: Context<'_>,
    #[description = "Whether anti-nuke protection is enabled"] enabled: bool,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    store::set_antinuke(pool, guild_id, enabled).await?;
    let settings = store::get_settings(pool, guild_id).await?;

    let embed = if enabled {
        responder::ok_embed(
            "Anti-nuke enabled",
            format!(
                "Destructive actions are tracked per executor within **{}s**. At the threshold \
                 (channel deletes **{}**, role deletes **{}**, bans **{}**, kicks **{}**) I strip \
                 the executor's roles that carry moderation or management permissions and log the \
                 incident.",
                settings.window_secs,
                settings.channel_delete_limit,
                settings.role_delete_limit,
                settings.ban_limit,
                settings.kick_limit
            ),
        )
        .field(
            "Requirements",
            "I need **View Audit Log** and **Manage Roles**, and my highest role must sit above \
             the executor's highest role. The server owner and whitelisted users are never \
             punished.",
            false,
        )
    } else {
        responder::info_embed(
            "Anti-nuke disabled",
            "Destructive actions are no longer tracked or punished. Existing incidents and the \
             whitelist are kept.",
        )
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// Adjust anti-nuke thresholds and the tracking window
#[poise::command(
    slash_command,
    guild_only,
    rename = "limits",
    required_permissions = "MANAGE_GUILD"
)]
#[allow(clippy::too_many_arguments)]
pub async fn security_limits(
    ctx: Context<'_>,
    #[description = "Tracking window in seconds (10-600)"]
    #[min = 10]
    #[max = 600]
    window: Option<i64>,
    #[description = "Channel deletes allowed in the window before triggering (1-50)"]
    #[min = 1]
    #[max = 50]
    channel_delete: Option<i64>,
    #[description = "Role deletes allowed in the window before triggering (1-50)"]
    #[min = 1]
    #[max = 50]
    role_delete: Option<i64>,
    #[description = "Bans allowed in the window before triggering (1-50)"]
    #[min = 1]
    #[max = 50]
    ban: Option<i64>,
    #[description = "Kicks allowed in the window before triggering (1-50)"]
    #[min = 1]
    #[max = 50]
    kick: Option<i64>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if window.is_none()
        && channel_delete.is_none()
        && role_delete.is_none()
        && ban.is_none()
        && kick.is_none()
    {
        return Err(Error::Usage(
            "Pass at least one of `window`, `channel_delete`, `role_delete`, `ban` or `kick`."
                .to_owned(),
        ));
    }
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let current = store::get_settings(pool, guild_id).await?;
    let window_secs = window.unwrap_or(current.window_secs).clamp(10, 600);
    let channel_delete_limit = channel_delete
        .unwrap_or(current.channel_delete_limit)
        .clamp(1, 50);
    let role_delete_limit = role_delete
        .unwrap_or(current.role_delete_limit)
        .clamp(1, 50);
    let ban_limit = ban.unwrap_or(current.ban_limit).clamp(1, 50);
    let kick_limit = kick.unwrap_or(current.kick_limit).clamp(1, 50);
    store::set_limits(
        pool,
        guild_id,
        window_secs,
        channel_delete_limit,
        role_delete_limit,
        ban_limit,
        kick_limit,
    )
    .await?;

    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Anti-nuke limits updated",
            format!(
                "Window: **{window_secs}s**\nChannel deletes: **{channel_delete_limit}**\n\
                 Role deletes: **{role_delete_limit}**\nBans: **{ban_limit}**\nKicks: **{kick_limit}**"
            ),
        ),
    )
    .await
}

/// Add a user to the anti-nuke whitelist
#[poise::command(
    slash_command,
    guild_only,
    rename = "whitelist-add",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn security_whitelist_add(
    ctx: Context<'_>,
    #[description = "User who should never be punished by anti-nuke"] user: User,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let added = store::add_whitelist(pool, guild_id, user.id, ctx.author().id).await?;
    let embed = if added {
        responder::ok_embed(
            "Whitelist updated",
            format!(
                "<@{}> is now whitelisted. Their destructive actions will not trigger anti-nuke.",
                user.id
            ),
        )
    } else {
        responder::info_embed(
            "Already whitelisted",
            format!("<@{}> is already on the anti-nuke whitelist.", user.id),
        )
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// Remove a user from the anti-nuke whitelist
#[poise::command(
    slash_command,
    guild_only,
    rename = "whitelist-remove",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn security_whitelist_remove(
    ctx: Context<'_>,
    #[description = "User to remove from the anti-nuke whitelist"] user: User,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let removed = store::remove_whitelist(pool, guild_id, user.id).await?;
    let embed = if removed {
        responder::ok_embed(
            "Whitelist updated",
            format!("<@{}> was removed from the anti-nuke whitelist.", user.id),
        )
    } else {
        responder::info_embed(
            "Not whitelisted",
            format!("<@{}> is not on the anti-nuke whitelist.", user.id),
        )
    };
    responder::reply_ephemeral(ctx, embed).await
}

/// List users on the anti-nuke whitelist
#[poise::command(
    slash_command,
    guild_only,
    rename = "whitelist-list",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn security_whitelist_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let entries = store::list_whitelist(pool, guild_id).await?;
    let description = if entries.is_empty() {
        "The whitelist is empty. Add someone with `/security whitelist-add`.".to_owned()
    } else {
        entries
            .iter()
            .take(30)
            .map(|entry| format!("<@{}> — added by <@{}>", entry.user_id, entry.added_by))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut embed = responder::embed(
        format!("Anti-nuke whitelist ({})", entries.len()),
        description,
        responder::COLOR_BRAND,
    );
    if entries.len() > 30 {
        embed = embed.footer(serenity::CreateEmbedFooter::new(format!(
            "Showing 30 of {} entries",
            entries.len()
        )));
    }
    responder::reply_ephemeral(ctx, embed).await
}

/// Lock down the server by blocking @everyone from sending messages
#[poise::command(
    slash_command,
    guild_only,
    rename = "lockdown",
    required_permissions = "MANAGE_GUILD",
    required_bot_permissions = "MANAGE_CHANNELS"
)]
pub async fn security_lockdown(
    ctx: Context<'_>,
    #[description = "How long the lockdown lasts, e.g. 15m, 2h (1m-24h)"]
    #[max_length = 32]
    duration: String,
    #[description = "Optional reason shown in the moderation log"]
    #[max_length = 200]
    reason: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let parsed = parse_duration(&duration).map_err(|error| {
        Error::Usage(format!(
            "Invalid duration: {error}. Try `15m`, `2h` or `1d`."
        ))
    })?;
    let secs = parsed.num_seconds();
    if !(MIN_LOCKDOWN_SECS..=MAX_LOCKDOWN_SECS).contains(&secs) {
        return Err(Error::Usage(
            "The lockdown duration must be between 1 minute and 24 hours.".to_owned(),
        ));
    }
    let reason = reason
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let by = format!("{} ({})", ctx.author().name, ctx.author().id);

    ctx.defer_ephemeral().await?;
    let until =
        service::activate_lockdown(ctx.http(), &ctx.data().pool, guild_id, parsed, &by, reason)
            .await?;
    let stamp = until.timestamp();
    let mut embed = responder::ok_embed(
        "Lockdown enabled",
        format!(
            "`@everyone` can no longer send messages in text-like channels.\n\
             **Lifts:** <t:{stamp}:R> (<t:{stamp}:f>)\n\
             Lift early with `/security unlock`. Prior channel permissions are restored on unlock."
        ),
    );
    if let Some(reason) = reason {
        embed = embed.field("Reason", reason.to_owned(), false);
    }
    responder::reply_ephemeral(ctx, embed).await
}

/// Lift the active server lockdown and restore prior permissions
#[poise::command(
    slash_command,
    guild_only,
    rename = "unlock",
    required_permissions = "MANAGE_GUILD",
    required_bot_permissions = "MANAGE_CHANNELS"
)]
pub async fn security_unlock(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let by = format!("{} ({})", ctx.author().name, ctx.author().id);
    ctx.defer_ephemeral().await?;
    let outcome = service::lift_lockdown(ctx.http(), &ctx.data().pool, guild_id, &by, None).await?;
    let embed = if !outcome.was_active {
        responder::info_embed("No active lockdown", "There is no lockdown to lift.")
    } else if outcome.channels_failed == 0 {
        responder::ok_embed(
            "Lockdown lifted",
            format!(
                "Restored prior permissions on **{}** channel(s).",
                outcome.channels_restored
            ),
        )
    } else {
        responder::warn_embed(
            "Lockdown lifted with warnings",
            format!(
                "Restored **{}** channel(s); **{}** channel(s) could not be updated. Check my \
                 **Manage Channels** permission on those channels.",
                outcome.channels_restored, outcome.channels_failed
            ),
        )
    };
    responder::reply_ephemeral(ctx, embed).await
}

// ---------------------------------------------------------------------------------------------
// /backup
// ---------------------------------------------------------------------------------------------

/// Capture, list, restore and schedule server backups
#[poise::command(
    slash_command,
    guild_only,
    rename = "backup",
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD",
    subcommands(
        "backup_create",
        "backup_list",
        "backup_restore",
        "backup_delete",
        "backup_schedule"
    )
)]
pub async fn backup_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Save a snapshot of the server's roles, channels and permissions
#[poise::command(
    slash_command,
    guild_only,
    rename = "create",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn backup_create(
    ctx: Context<'_>,
    #[description = "Optional name for this backup"]
    #[max_length = 80]
    name: Option<String>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if let Some(raw) = name.as_deref() {
        service::validate_backup_name(raw).map_err(Error::Usage)?;
    }
    let by = format!("{} ({})", ctx.author().name, ctx.author().id);
    ctx.defer_ephemeral().await?;
    let stored = service::create_backup(
        ctx.http(),
        &ctx.data().pool,
        guild_id,
        BackupKind::Manual,
        &by,
        name.as_deref(),
    )
    .await?;
    let created = stored
        .created_at_ts()
        .map(|ts| ts.timestamp())
        .unwrap_or_default();

    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Backup created",
            format!(
                "**ID:** `#{}`\n**Name:** {}\n**Roles:** {}\n**Channels:** {}\n\
                 **Captured:** <t:{created}:f>\nRestore with `/backup restore id:{}`.",
                stored.id, stored.name, stored.roles_count, stored.channels_count, stored.id
            ),
        )
        .field(
            "Retention",
            format!("The newest {MAX_BACKUPS_PER_GUILD} backups per server are kept."),
            false,
        ),
    )
    .await
}

/// List stored server backups
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn backup_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let backups = store::list_backups(pool, guild_id, 100).await?;
    let total = backups.len();

    let description = if backups.is_empty() {
        "No backups stored yet. Create one with `/backup create`.".to_owned()
    } else {
        backups
            .iter()
            .take(MAX_LISTED_BACKUPS)
            .map(backup_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut embed = responder::embed("Server backups", description, responder::COLOR_BRAND);
    if total > MAX_LISTED_BACKUPS {
        embed = embed.footer(serenity::CreateEmbedFooter::new(format!(
            "Showing {MAX_LISTED_BACKUPS} of {total} backups"
        )));
    }
    responder::reply_ephemeral(ctx, embed).await
}

/// Restore roles and channels from a stored backup
#[poise::command(
    slash_command,
    guild_only,
    rename = "restore",
    required_permissions = "MANAGE_GUILD",
    required_bot_permissions = "MANAGE_ROLES | MANAGE_CHANNELS"
)]
pub async fn backup_restore(
    ctx: Context<'_>,
    #[description = "Backup ID shown by /backup list"] id: i64,
    #[description = "Preview what would change without modifying the server (default false)"]
    dry_run: Option<bool>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let stored = store::get_backup(pool, guild_id, id)
        .await?
        .ok_or_else(|| {
            Error::NotFound(format!("No backup with ID `#{id}` exists on this server."))
        })?;
    let snapshot: GuildSnapshot = serde_json::from_str(&stored.snapshot_json).map_err(|error| {
        Error::Other(format!(
            "Backup `#{id}` could not be read and cannot be restored: {error}"
        ))
    })?;
    let dry_run = dry_run.unwrap_or(false);

    ctx.defer_ephemeral().await?;
    let report = backup::restore_snapshot(ctx.http(), guild_id, &snapshot, dry_run).await?;
    let embed = render_restore_report(&stored, &report);
    responder::reply_ephemeral(ctx, embed).await
}

/// Delete a stored backup
#[poise::command(
    slash_command,
    guild_only,
    rename = "delete",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn backup_delete(
    ctx: Context<'_>,
    #[description = "Backup ID shown by /backup list"] id: i64,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let stored = store::get_backup(pool, guild_id, id)
        .await?
        .ok_or_else(|| {
            Error::NotFound(format!("No backup with ID `#{id}` exists on this server."))
        })?;
    store::delete_backup(pool, guild_id, id).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Backup deleted",
            format!("Deleted backup `#{}` **{}**.", stored.id, stored.name),
        ),
    )
    .await
}

/// Schedule automatic backups or turn them off
#[poise::command(
    slash_command,
    guild_only,
    rename = "schedule",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn backup_schedule(
    ctx: Context<'_>,
    #[description = "Hours between automatic backups (1-168), or 0 to disable"]
    #[min = 0]
    #[max = 168]
    hours: i64,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let next = service::schedule_auto_backup(&ctx.data().pool, guild_id, hours).await?;
    let embed = match next {
        Some(next) => {
            let stamp = next.timestamp();
            responder::ok_embed(
                "Automatic backups scheduled",
                format!(
                    "I will save a backup every **{hours}h** (newest {MAX_BACKUPS_PER_GUILD} kept).\n\
                     **Next run:** <t:{stamp}:R> (<t:{stamp}:f>)"
                ),
            )
        }
        None => responder::ok_embed(
            "Automatic backups disabled",
            "Scheduled backups are turned off. Existing backups are kept.",
        ),
    };
    responder::reply_ephemeral(ctx, embed).await
}

// ---------------------------------------------------------------------------------------------
// Rendering helpers
// ---------------------------------------------------------------------------------------------

fn incident_line(incident: &SecurityIncident) -> String {
    let when = crate::core::duration::parse_db(&incident.created_at)
        .map(|ts| format!("<t:{}:R>", ts.timestamp()))
        .unwrap_or_else(|_| "unknown".to_owned());
    let roles = if incident.roles_removed > 0 {
        format!(" · roles removed: {}", incident.roles_removed)
    } else {
        String::new()
    };
    format!(
        "{when} · **{}** ×{} · {} (`{}`){roles}",
        incident.action, incident.triggers, incident.executor_tag, incident.executor_id
    )
}

fn backup_line(backup: &ServerBackup) -> String {
    let when = backup
        .created_at_ts()
        .map(|ts| format!("<t:{}:R>", ts.timestamp()))
        .unwrap_or_else(|| "unknown".to_owned());
    format!(
        "`#{}` **{}** · {} · {} role(s), {} channel(s) · {when}",
        backup.id, backup.name, backup.kind, backup.roles_count, backup.channels_count
    )
}

fn truncate_names(names: &[String], max_items: usize, max_chars: usize) -> String {
    if names.is_empty() {
        return "None".to_owned();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut used = 0usize;
    for (index, name) in names.iter().enumerate() {
        if index >= max_items {
            lines.push(format!("…and {} more", names.len() - index));
            break;
        }
        let line = format!("• {name}");
        if used + line.chars().count() + 1 > max_chars {
            lines.push(format!("…and {} more", names.len() - index));
            break;
        }
        used += line.chars().count() + 1;
        lines.push(line);
    }
    lines.join("\n")
}

fn render_restore_report(stored: &ServerBackup, report: &backup::RestoreReport) -> CreateEmbed {
    let title = if report.dry_run {
        "Backup restore preview"
    } else {
        "Backup restored"
    };
    let color = if !report.failures.is_empty() {
        responder::COLOR_WARN
    } else if report.dry_run {
        responder::COLOR_INFO
    } else {
        responder::COLOR_OK
    };
    let description = if report.dry_run {
        format!(
            "Preview for backup `#{}` **{}**. Nothing was changed; run without `dry_run` to \
             apply.",
            stored.id, stored.name
        )
    } else {
        format!(
            "Applied backup `#{}` **{}**. Missing roles and channels were created; matching \
             channels were updated in place.",
            stored.id, stored.name
        )
    };

    let mut embed = responder::embed(title, description, color)
        .field(
            format!("Roles created ({})", report.roles_created.len()),
            truncate_names(&report.roles_created, MAX_RENDERED_NAMES, 900),
            false,
        )
        .field(
            format!("Channels created ({})", report.channels_created.len()),
            truncate_names(&report.channels_created, MAX_RENDERED_NAMES, 900),
            false,
        )
        .field(
            format!("Channels updated ({})", report.channels_updated.len()),
            truncate_names(&report.channels_updated, MAX_RENDERED_NAMES, 900),
            false,
        );
    if report.skipped > 0 {
        embed = embed.field(
            "Skipped",
            format!(
                "**{}** item(s) skipped (threads or overwrites for roles that no longer exist).",
                report.skipped
            ),
            false,
        );
    }
    if !report.failures.is_empty() {
        let mut failures = report.failures.clone();
        failures.truncate(5);
        let mut text = failures.join("\n");
        if report.failures.len() > 5 {
            text.push_str(&format!("\n…and {} more", report.failures.len() - 5));
        }
        if text.chars().count() > 1000 {
            text = text.chars().take(997).collect::<String>() + "...";
        }
        embed = embed.field(format!("Failures ({})", report.failures.len()), text, false);
    }
    embed
}
