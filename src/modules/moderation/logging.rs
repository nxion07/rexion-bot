//! Moderation case embeds, the mod-log channel writer and direct-message notices.

use chrono::TimeDelta;
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, CreateEmbed, CreateEmbedFooter, CreateMessage, GuildId, Http};
use sqlx::SqlitePool;

use crate::core::duration::{format_duration, parse_db};
use crate::core::responder::{self, no_mentions};
use crate::db::models::CaseRecord;
use crate::db::settings;
use crate::modules::moderation::service::action_label;

fn action_title(action: &str) -> &str {
    match action {
        "tempban" => "Temporary ban",
        "untimeout" => "Timeout removed",
        "warn_clear" => "Warnings cleared",
        other => action_label(other),
    }
}

fn action_color(action: &str) -> u32 {
    match action {
        "ban" | "tempban" => responder::COLOR_ERROR,
        "kick" | "warn" | "timeout" => responder::COLOR_WARN,
        "unban" | "untimeout" | "warn_clear" => responder::COLOR_OK,
        _ => responder::COLOR_BRAND,
    }
}

/// Unix timestamp of when the case was opened.
pub fn created_unix(case: &CaseRecord) -> i64 {
    parse_db(&case.created_at)
        .map(|stamp| stamp.timestamp())
        .unwrap_or(0)
}

fn expires_unix(case: &CaseRecord) -> Option<i64> {
    let secs = case.duration_secs?;
    let created = parse_db(&case.created_at).ok()?;
    Some((created + TimeDelta::seconds(secs)).timestamp())
}

/// Public embed describing a moderation case.
pub fn case_embed(case: &CaseRecord) -> CreateEmbed {
    let mut embed = CreateEmbed::new()
        .title(format!(
            "Case #{} · {}",
            case.id,
            action_title(&case.action)
        ))
        .color(action_color(&case.action))
        .field(
            "Target",
            format!("<@{}> (`{}`)", case.target_id, case.target_tag),
            true,
        )
        .field(
            "Moderator",
            format!("<@{}> (`{}`)", case.moderator_id, case.moderator_tag),
            true,
        )
        .field("Reason", case.reason.clone(), false)
        .field("Created", format!("<t:{}:f>", created_unix(case)), true)
        .footer(CreateEmbedFooter::new(format!("Case #{}", case.id)));

    if let Some(secs) = case.duration_secs {
        embed = embed.field("Duration", format_duration(TimeDelta::seconds(secs)), true);
    }

    if let Some(resolved) = &case.resolved_at {
        let stamp = parse_db(resolved)
            .map(|value| value.timestamp())
            .unwrap_or(0);
        embed = embed.field("Resolved", format!("<t:{stamp}:f>"), true);
    } else if let Some(expires) = expires_unix(case) {
        embed = embed.field(
            "Expires",
            format!("<t:{expires}:f> (<t:{expires}:R>)"),
            true,
        );
    }

    embed
}

/// DM embed for actions that notify the target. Returns `None` for actions that do not.
pub fn dm_embed(case: &CaseRecord) -> Option<CreateEmbed> {
    let title = match case.action.as_str() {
        "ban" => "You were banned from the server",
        "tempban" => "You were temporarily banned from the server",
        "kick" => "You were kicked from the server",
        "timeout" => "You were timed out in the server",
        "warn" => "You received a warning in the server",
        _ => return None,
    };

    let mut embed = CreateEmbed::new()
        .title(title)
        .color(action_color(&case.action))
        .description(format!("**Reason:** {}", case.reason))
        .footer(CreateEmbedFooter::new(format!("Case #{}", case.id)));

    if let Some(secs) = case.duration_secs {
        embed = embed.field("Duration", format_duration(TimeDelta::seconds(secs)), true);
    }
    if let Some(expires) = expires_unix(case) {
        embed = embed.field(
            "Expires",
            format!("<t:{expires}:f> (<t:{expires}:R>)"),
            true,
        );
    }
    Some(embed)
}

async fn mod_log_channel(pool: &SqlitePool, guild_id: GuildId) -> Option<ChannelId> {
    match settings::get_guild_settings(pool, guild_id).await {
        Ok(guild_settings) => guild_settings.mod_log_channel,
        Err(error) => {
            tracing::warn!(%error, "modlog: could not load guild settings");
            None
        }
    }
}

async fn deliver(http: &Http, channel: ChannelId, embed: CreateEmbed) {
    let message = CreateMessage::new()
        .embed(embed)
        .allowed_mentions(no_mentions());
    if let Err(error) = channel.send_message(http, message).await {
        tracing::warn!(
            %error,
            channel_id = channel.get(),
            "modlog: failed to deliver log message"
        );
    }
}

/// Sends a case embed to the configured moderation log channel, if any.
pub async fn send_mod_log(http: &Http, pool: &SqlitePool, guild_id: GuildId, case: &CaseRecord) {
    let Some(channel) = mod_log_channel(pool, guild_id).await else {
        return;
    };
    deliver(http, channel, case_embed(case)).await;
}

/// Sends a notice when a scheduled tempban expires.
pub async fn send_expiry_log(http: &Http, pool: &SqlitePool, guild_id: GuildId, case: &CaseRecord) {
    let Some(channel) = mod_log_channel(pool, guild_id).await else {
        return;
    };
    let embed = CreateEmbed::new()
        .title(format!("Case #{} · Temporary ban expired", case.id))
        .color(responder::COLOR_OK)
        .description(format!(
            "The temporary ban on <@{}> (`{}`) has expired and was lifted.",
            case.target_id, case.target_tag
        ))
        .field("Original reason", case.reason.clone(), false)
        .footer(CreateEmbedFooter::new(format!("Case #{}", case.id)));
    deliver(http, channel, embed).await;
}

/// Logs an edited case reason to the moderation log channel.
pub async fn send_case_update_log(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    case: &CaseRecord,
    editor_id: u64,
    editor_tag: &str,
) {
    let Some(channel) = mod_log_channel(pool, guild_id).await else {
        return;
    };
    let embed = CreateEmbed::new()
        .title(format!("Case #{} · Reason updated", case.id))
        .color(responder::COLOR_BRAND)
        .field(
            "Case",
            format!(
                "#{} ({}) — target <@{}> (`{}`)",
                case.id,
                action_title(&case.action),
                case.target_id,
                case.target_tag
            ),
            false,
        )
        .field("New reason", case.reason.clone(), false)
        .field(
            "Edited by",
            format!("<@{editor_id}> (`{editor_tag}`)"),
            true,
        )
        .footer(CreateEmbedFooter::new(format!("Case #{}", case.id)));
    deliver(http, channel, embed).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(action: &str) -> CaseRecord {
        CaseRecord {
            id: 7,
            guild_id: "1".to_owned(),
            action: action.to_owned(),
            target_id: "20".to_owned(),
            target_tag: "target".to_owned(),
            moderator_id: "30".to_owned(),
            moderator_tag: "mod".to_owned(),
            reason: "reason text".to_owned(),
            duration_secs: Some(3600),
            task_id: None,
            revoked: 0,
            resolved_at: None,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn dm_embeds_only_for_member_notice_actions() {
        for action in ["ban", "tempban", "kick", "timeout", "warn"] {
            assert!(dm_embed(&sample(action)).is_some(), "{action}");
        }
        for action in ["unban", "untimeout", "warn_clear", "purge"] {
            assert!(dm_embed(&sample(action)).is_none(), "{action}");
        }
    }

    #[test]
    fn created_timestamp_parses() {
        let case = sample("ban");
        assert_eq!(created_unix(&case), 1_767_225_600);
        assert_eq!(expires_unix(&case), Some(1_767_229_200));
    }

    #[test]
    fn dm_embed_includes_duration_and_expiry() {
        let embed = dm_embed(&sample("tempban")).expect("dm");
        let debug = format!("{embed:?}");
        assert!(debug.contains("1h"));
        assert!(debug.contains("Expires"));
    }
}
