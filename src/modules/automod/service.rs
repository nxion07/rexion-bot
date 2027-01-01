//! AutoMod runtime: message filtering, raid detection, lockdown tasks and logging.

use chrono::{DateTime, TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use poise::serenity_prelude::{Cache, PartialMember, RoleId};
use serde::Deserialize;
use serenity::{CreateEmbed, CreateMessage, GuildId, Http, Member, Message, Permissions, UserId};
use sqlx::SqlitePool;

use crate::core::duration::{format_duration, to_db};
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::{self, no_mentions};
use crate::core::scheduler::{self, TaskContext, TaskRegistry};
use crate::db::automod;
use crate::db::models::RaidSettings;
use crate::db::settings;
use crate::modules::automod::filter::{self, FilterHit, SpamPolicy, StaticFilterConfig};
use crate::modules::moderation::service::{self as moderation, Actor, ModEnv};

/// Scheduler task kind that lifts a raid lockdown when its timer expires.
pub const RAID_TASK: &str = "automod.raid_end";
/// Actor tag recorded on cases opened by AutoMod.
pub const AUTOMOD_TAG: &str = "AutoMod";
const RAID_KICK_REASON: &str = "Raid protection: account is too new";
const MAX_LOG_EXCERPT_CHARS: usize = 300;

// ---------------------------------------------------------------------------------------------
// Message pipeline
// ---------------------------------------------------------------------------------------------

/// Runs one guild message through every enabled AutoMod filter and applies the configured action.
pub async fn handle_message(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    bot_id: UserId,
    message: &Message,
) -> Result<(), BotError> {
    let Some(guild_id) = message.guild_id else {
        return Ok(());
    };
    if message.author.bot || message.webhook_id.is_some() {
        return Ok(());
    }
    if message.content.trim().is_empty() {
        return Ok(());
    }
    if !settings::is_module_enabled(pool, guild_id, Module::AutoMod).await? {
        return Ok(());
    }

    let automod_settings = automod::get_automod_settings(pool, guild_id).await?;

    // Staff bypass and exemption checks. Everything here is synchronous; no cache borrow is
    // held across an await.
    let (is_staff, member_roles) = member_role_context(
        cache,
        guild_id,
        message.author.id,
        message.member.as_deref(),
    );
    if is_staff {
        return Ok(());
    }

    let exempt_channels = automod::list_exempt_channels(pool, guild_id).await?;
    if exempt_channels.contains(&message.channel_id) {
        return Ok(());
    }
    if !member_roles.is_empty() {
        let exempt_roles = automod::list_exempt_roles(pool, guild_id).await?;
        if exempt_roles.iter().any(|role| member_roles.contains(role)) {
            return Ok(());
        }
    }

    let blocked_words = automod::list_blocked_words(pool, guild_id).await?;
    let config = StaticFilterConfig {
        block_invites: automod_settings.blocks_invites(),
        block_links: automod_settings.blocks_links(),
        block_caps: automod_settings.blocks_caps(),
        caps_percent: automod_settings.caps_percent.clamp(50, 100) as u8,
        mention_limit: automod_settings.mention_limit.clamp(0, 50) as u32,
        blocked_words: &blocked_words,
    };
    let hits: Vec<FilterHit> = filter::detect_static(&message.content, &config);
    let mut triggers: Vec<String> = hits.iter().map(FilterHit::summary).collect();

    let policy = SpamPolicy {
        flood_threshold: if automod_settings.spam_on() {
            usize::try_from(automod_settings.spam_threshold.max(0)).unwrap_or(0)
        } else {
            0
        },
        duplicate_threshold: if automod_settings.blocks_duplicates() {
            usize::try_from(automod_settings.duplicate_threshold.max(0)).unwrap_or(0)
        } else {
            0
        },
        window_secs: automod_settings.spam_window_secs.max(1) as u64,
    };
    if policy.enabled() {
        let verdict = filter::check_spam(guild_id, message.author.id, &message.content, policy);
        if let Some(summary) = verdict.summary() {
            triggers.push(summary);
        }
    }

    if triggers.is_empty() {
        return Ok(());
    }

    let actor = automod_actor(bot_id);
    let env = ModEnv {
        http,
        pool,
        guild_id,
        actor: &actor,
    };
    let author = &message.author;
    let reason = moderation::truncate_chars(
        &format!("AutoMod: {}", triggers.join("; ")),
        moderation::MAX_REASON_CHARS,
    );

    let deleted = match http
        .delete_message(message.channel_id, message.id, None)
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                message_id = message.id.get(),
                "automod: failed to delete message"
            );
            false
        }
    };

    let action_outcome = match automod_settings.action.as_str() {
        "timeout" => {
            let secs = automod_settings
                .timeout_secs
                .clamp(1, moderation::MAX_TIMEOUT_SECS);
            let duration = TimeDelta::seconds(secs);
            match moderation::timeout(env, author.id, &author.name, &reason, duration).await {
                Ok(_) => format!("Timed out for {}", format_duration(duration)),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        guild_id = guild_id.get(),
                        user_id = author.id.get(),
                        "automod: timeout action failed"
                    );
                    "Timeout failed".to_owned()
                }
            }
        }
        "warn" => {
            let escalation_actor = Actor::escalation(bot_id);
            match moderation::warn(env, &escalation_actor, author.id, &author.name, &reason).await {
                Ok(outcome) => match outcome.escalation {
                    Some(escalation) if escalation.case.is_some() => format!(
                        "Warned; escalation applied: {}",
                        moderation::escalation_rule_label(&escalation.rule)
                    ),
                    Some(escalation) => format!(
                        "Warned; escalation failed: {}",
                        escalation
                            .error
                            .unwrap_or_else(|| "unknown error".to_owned())
                    ),
                    None => format!("Warned ({} active)", outcome.remaining_warns),
                },
                Err(error) => {
                    tracing::warn!(
                        %error,
                        guild_id = guild_id.get(),
                        user_id = author.id.get(),
                        "automod: warn action failed"
                    );
                    "Warn failed".to_owned()
                }
            }
        }
        _ => "Message deleted".to_owned(),
    };

    let excerpt = moderation::truncate_chars(
        &message
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        MAX_LOG_EXCERPT_CHARS,
    );
    let embed = CreateEmbed::new()
        .title("AutoMod · Message removed")
        .color(responder::COLOR_WARN)
        .field(
            "Author",
            format!("<@{}> (`{}`)", author.id, author.name),
            true,
        )
        .field("Channel", format!("<#{}>", message.channel_id), true)
        .field("Deleted", if deleted { "Yes" } else { "No" }, true)
        .field("Triggers", triggers.join("\n"), false)
        .field("Action", action_outcome, true)
        .field("Message", format!("```{excerpt}```"), false)
        .field("Message ID", message.id.get().to_string(), true);
    send_mod_log(http, pool, guild_id, embed).await;
    Ok(())
}

/// Resolves whether the author can manage messages and which roles they hold.
fn member_role_context(
    cache: &Cache,
    guild_id: GuildId,
    author_id: UserId,
    partial: Option<&PartialMember>,
) -> (bool, Vec<RoleId>) {
    let cached = cache.guild(guild_id).map(|guild| {
        let member = guild.members.get(&author_id);
        let is_staff = member.as_ref().is_some_and(|member| {
            guild
                .member_permissions(member)
                .contains(Permissions::MANAGE_MESSAGES)
        });
        let roles = member
            .map(|member| member.roles.clone())
            .unwrap_or_default();
        (is_staff, roles)
    });
    let (is_staff, mut roles) = cached.unwrap_or((false, Vec::new()));
    if roles.is_empty() {
        if let Some(partial) = partial {
            roles = partial.roles.clone();
        }
    }
    (is_staff, roles)
}

fn automod_actor(bot_id: UserId) -> Actor {
    Actor {
        id: bot_id,
        tag: AUTOMOD_TAG.to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// Raid protection
// ---------------------------------------------------------------------------------------------

/// What should happen for one join event while raid protection is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaidDecision {
    pub activate_lockdown: bool,
    pub kick_new_account: bool,
}

/// Pure raid decision: whether this join trips the lockdown and whether the account is removed.
pub fn evaluate_raid(
    settings: &RaidSettings,
    joins_in_window: i64,
    account_age_hours: f64,
    now: DateTime<Utc>,
) -> RaidDecision {
    if !settings.is_enabled() {
        return RaidDecision {
            activate_lockdown: false,
            kick_new_account: false,
        };
    }

    let already_locked = settings.lockdown_active(now);
    let threshold_hit = settings.join_threshold > 0 && joins_in_window >= settings.join_threshold;
    let activate_lockdown = !already_locked && threshold_hit;
    let locked = already_locked || activate_lockdown;
    let min_age = settings.min_account_age_hours;
    let kick_new_account = locked && min_age > 0 && account_age_hours < min_age as f64;

    RaidDecision {
        activate_lockdown,
        kick_new_account,
    }
}

/// Handles a new guild member: counts joins, trips the lockdown at the threshold and removes
/// accounts younger than the configured minimum while locked down.
pub async fn handle_member_join(
    http: &Http,
    pool: &SqlitePool,
    bot_id: UserId,
    member: &Member,
) -> Result<(), BotError> {
    let guild_id = member.guild_id;
    if member.user.bot {
        return Ok(());
    }
    if !settings::is_module_enabled(pool, guild_id, Module::AutoMod).await? {
        return Ok(());
    }
    let raid = automod::get_raid_settings(pool, guild_id).await?;
    if !raid.is_enabled() {
        return Ok(());
    }

    let now = Utc::now();
    let joins =
        automod::record_join(pool, guild_id, member.user.id.get(), raid.window_secs).await?;
    let created_secs = member.user.id.created_at().unix_timestamp();
    let account_age_hours = (now.timestamp() - created_secs).max(0) as f64 / 3600.0;
    let decision = evaluate_raid(&raid, joins, account_age_hours, now);

    if decision.activate_lockdown {
        let trigger = format!("{joins} join(s) within {} seconds", raid.window_secs);
        if let Err(error) =
            activate_lockdown(http, pool, guild_id, raid.lock_minutes, &trigger).await
        {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                "automod: failed to activate raid lockdown"
            );
        }
    }

    if decision.kick_new_account {
        let actor = automod_actor(bot_id);
        let env = ModEnv {
            http,
            pool,
            guild_id,
            actor: &actor,
        };
        let reason = format!(
            "{RAID_KICK_REASON} ({account_age_hours:.1}h old, minimum {}h)",
            raid.min_account_age_hours
        );
        if let Err(error) = moderation::kick(env, member.user.id, &member.user.name, &reason).await
        {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                user_id = member.user.id.get(),
                "automod: failed to remove new account during lockdown"
            );
        }
    }

    Ok(())
}

/// Turns the lockdown on, cancels any earlier unlock task, schedules a fresh one and logs it.
pub async fn activate_lockdown(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    minutes: i64,
    trigger: &str,
) -> Result<DateTime<Utc>, BotError> {
    let minutes = minutes.clamp(1, 1440);
    let until = Utc::now() + TimeDelta::minutes(minutes);
    automod::set_lockdown(pool, guild_id, true, Some(until)).await?;
    scheduler::cancel_pending_for_guild(pool, guild_id, RAID_TASK).await?;
    let payload = serde_json::json!({ "until": to_db(until) });
    scheduler::enqueue_task(pool, Some(guild_id), RAID_TASK, &payload, until).await?;

    let embed = CreateEmbed::new()
        .title("Raid protection · Lockdown enabled")
        .color(responder::COLOR_ERROR)
        .description("New accounts below the minimum age are removed automatically while the lockdown is active.")
        .field("Trigger", trigger.to_owned(), false)
        .field(
            "Unlocks",
            format!("<t:{}:f> (<t:{}:R>)", until.timestamp(), until.timestamp()),
            false,
        );
    send_mod_log(http, pool, guild_id, embed).await;
    Ok(until)
}

/// Turns the lockdown off, cancels pending unlock tasks and logs when it was previously active.
/// Returns whether a lockdown was actually on.
pub async fn deactivate_lockdown(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    trigger: &str,
) -> Result<bool, BotError> {
    let raid = automod::get_raid_settings(pool, guild_id).await?;
    let was_active = raid.lockdown != 0 || raid.lockdown_until.is_some();
    automod::set_lockdown(pool, guild_id, false, None).await?;
    scheduler::cancel_pending_for_guild(pool, guild_id, RAID_TASK).await?;

    if was_active {
        let embed = CreateEmbed::new()
            .title("Raid protection · Lockdown lifted")
            .color(responder::COLOR_OK)
            .description(trigger.to_owned());
        send_mod_log(http, pool, guild_id, embed).await;
    }
    Ok(was_active)
}

/// Lifts a lockdown when the scheduled timer fires.
pub async fn handle_raid_end(task: TaskContext) -> Result<(), BotError> {
    let Some(guild_id) = task.guild_id() else {
        return Ok(());
    };
    let raid = automod::get_raid_settings(&task.pool, guild_id).await?;
    if raid.lockdown == 0 && raid.lockdown_until.is_none() {
        return Ok(());
    }

    // A newer lockdown replaces the scheduled row; ignore tasks whose deadline no longer matches.
    let payload: RaidEndPayload = task.payload().unwrap_or_default();
    if let Some(payload_until) = payload.until.as_deref() {
        if let Some(stored_until) = raid.lockdown_until.as_deref() {
            if stored_until != payload_until {
                return Ok(());
            }
        }
    }

    deactivate_lockdown(
        &task.http,
        &task.pool,
        guild_id,
        "The scheduled raid lockdown has ended.",
    )
    .await?;
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
struct RaidEndPayload {
    #[serde(default)]
    until: Option<String>,
}

/// Adds the raid unlock task handler to the scheduler registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    registry.with_handler(RAID_TASK, |task| Box::pin(handle_raid_end(task)))
}

// ---------------------------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------------------------

async fn send_mod_log(http: &Http, pool: &SqlitePool, guild_id: GuildId, embed: CreateEmbed) {
    let channel = match settings::get_guild_settings(pool, guild_id).await {
        Ok(guild_settings) => guild_settings.mod_log_channel,
        Err(error) => {
            tracing::warn!(%error, "automod: could not load guild settings");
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
            "automod: failed to deliver log message"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raid_settings() -> RaidSettings {
        RaidSettings {
            guild_id: "1".to_owned(),
            enabled: 1,
            join_threshold: 3,
            window_secs: 60,
            min_account_age_hours: 24,
            lock_minutes: 30,
            lockdown: 0,
            lockdown_until: None,
            updated_at: String::new(),
        }
    }

    #[test]
    fn disabled_raid_never_triggers() {
        let mut settings = raid_settings();
        settings.enabled = 0;
        let decision = evaluate_raid(&settings, 100, 0.0, Utc::now());
        assert_eq!(
            decision,
            RaidDecision {
                activate_lockdown: false,
                kick_new_account: false
            }
        );
    }

    #[test]
    fn threshold_trips_lockdown_but_spares_old_accounts() {
        let settings = raid_settings();
        let now = Utc::now();
        let below = evaluate_raid(&settings, 2, 0.5, now);
        assert!(!below.activate_lockdown);
        assert!(!below.kick_new_account);

        let trip = evaluate_raid(&settings, 3, 100.0, now);
        assert!(trip.activate_lockdown);
        assert!(!trip.kick_new_account);

        let trip_young = evaluate_raid(&settings, 3, 0.5, now);
        assert!(trip_young.activate_lockdown);
        assert!(trip_young.kick_new_account);
    }

    #[test]
    fn active_lockdown_kicks_only_young_accounts() {
        let mut settings = raid_settings();
        settings.lockdown = 1;
        settings.lockdown_until = Some(to_db(Utc::now() + TimeDelta::minutes(10)));
        let now = Utc::now();

        let young = evaluate_raid(&settings, 1, 23.9, now);
        assert!(!young.activate_lockdown);
        assert!(young.kick_new_account);

        let exact = evaluate_raid(&settings, 1, 24.0, now);
        assert!(!exact.kick_new_account);

        let old = evaluate_raid(&settings, 50, 48.0, now);
        assert!(!old.activate_lockdown);
        assert!(!old.kick_new_account);
    }

    #[test]
    fn expired_lockdown_does_not_kick_and_recounts() {
        let mut settings = raid_settings();
        settings.lockdown = 1;
        settings.lockdown_until = Some(to_db(Utc::now() - TimeDelta::minutes(5)));
        let now = Utc::now();

        // Expired state with a low join count: nothing happens, no kick.
        let calm = evaluate_raid(&settings, 1, 0.1, now);
        assert_eq!(
            calm,
            RaidDecision {
                activate_lockdown: false,
                kick_new_account: false
            }
        );

        // Expired state with a fresh burst: trips a new lockdown.
        let burst = evaluate_raid(&settings, 3, 0.1, now);
        assert!(burst.activate_lockdown);
        assert!(burst.kick_new_account);
    }

    #[test]
    fn zero_min_age_disables_new_account_kicks() {
        let mut settings = raid_settings();
        settings.min_account_age_hours = 0;
        settings.lockdown = 1;
        settings.lockdown_until = Some(to_db(Utc::now() + TimeDelta::minutes(10)));
        let decision = evaluate_raid(&settings, 5, 0.0, Utc::now());
        assert!(!decision.kick_new_account);
        assert!(!decision.activate_lockdown);
    }

    #[test]
    fn lockdown_state_helpers_in_db_round_trip() {
        // `lockdown_active` and the `until` payload comparison are exercised together here.
        let mut settings = raid_settings();
        assert!(!settings.lockdown_active(Utc::now()));
        let until = Utc::now() + TimeDelta::minutes(30);
        settings.lockdown = 1;
        settings.lockdown_until = Some(to_db(until));
        assert!(settings.lockdown_active(Utc::now()));
        assert_eq!(
            settings.lockdown_until_dt().map(|dt| dt.timestamp()),
            Some(until.timestamp())
        );
    }
}
