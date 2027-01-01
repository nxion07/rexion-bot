//! Moderation actions: applying them to Discord, recording cases, notifying members and
//! running the scheduled tempban expiry.

use chrono::{TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serenity::{ChannelId, CreateMessage, EditMember, GuildId, Http, MessageId, User, UserId};
use sqlx::SqlitePool;

use crate::core::duration::{format_duration, to_db};
use crate::core::error::BotError;
use crate::core::responder::no_mentions;
use crate::core::scheduler::{self, TaskContext, TaskRegistry};
use crate::db::cases::{self, NewCase};
use crate::db::models::{CaseRecord, EscalationRule};
use crate::db::settings;
use crate::modules::moderation::logging;

/// Scheduler task kind for lifting temporary bans.
pub const TEMPBAN_TASK: &str = "mod.tempban_expire";
/// Discord refuses timeouts longer than 28 days.
pub const MAX_TIMEOUT_SECS: i64 = 28 * 24 * 60 * 60;
/// Sanity ceiling for temporary bans.
pub const MAX_TEMPBAN_SECS: i64 = 5 * 365 * 24 * 60 * 60;
/// Longest reason stored on a case (Discord audit log reasons cap at 512 characters).
pub const MAX_REASON_CHARS: usize = 500;
/// Discord only accepts up to 7 days of message deletion with a ban.
pub const MAX_DELETE_DAYS: u8 = 7;

/// Every kind of case the moderation module (and later AutoMod) can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum CaseAction {
    #[name = "ban"]
    Ban,
    #[name = "tempban"]
    Tempban,
    #[name = "unban"]
    Unban,
    #[name = "kick"]
    Kick,
    #[name = "timeout"]
    Timeout,
    #[name = "untimeout"]
    Untimeout,
    #[name = "warn"]
    Warn,
    #[name = "warn_clear"]
    WarnClear,
    #[name = "purge"]
    Purge,
}

impl CaseAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            CaseAction::Ban => "ban",
            CaseAction::Tempban => "tempban",
            CaseAction::Unban => "unban",
            CaseAction::Kick => "kick",
            CaseAction::Timeout => "timeout",
            CaseAction::Untimeout => "untimeout",
            CaseAction::Warn => "warn",
            CaseAction::WarnClear => "warn_clear",
            CaseAction::Purge => "purge",
        }
    }
}

/// Actions that an escalation rule can trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum EscalationAction {
    #[name = "timeout"]
    Timeout,
    #[name = "kick"]
    Kick,
    #[name = "ban"]
    Ban,
}

impl EscalationAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            EscalationAction::Timeout => "timeout",
            EscalationAction::Kick => "kick",
            EscalationAction::Ban => "ban",
        }
    }
}

/// Who performed an action, as recorded on the case.
#[derive(Debug, Clone)]
pub struct Actor {
    pub id: UserId,
    pub tag: String,
}

impl Actor {
    pub fn from_user(user: &User) -> Self {
        Self {
            id: user.id,
            tag: user.name.clone(),
        }
    }

    /// The bot acting on its own (escalation rules).
    pub fn escalation(bot_id: UserId) -> Self {
        Self {
            id: bot_id,
            tag: "Escalation".to_owned(),
        }
    }
}

/// Bundled action context: HTTP client, database, guild and the acting moderator.
#[derive(Clone, Copy)]
pub struct ModEnv<'a> {
    pub http: &'a Http,
    pub pool: &'a SqlitePool,
    pub guild_id: GuildId,
    pub actor: &'a Actor,
}

impl<'a> ModEnv<'a> {
    pub fn with_actor(&self, actor: &'a Actor) -> ModEnv<'a> {
        ModEnv { actor, ..*self }
    }

    pub async fn notify(&self, case: &CaseRecord) {
        notify(self.http, self.pool, self.guild_id, case).await;
    }
}

/// Result of recording an automatic escalation after a warning.
#[derive(Debug, Clone)]
pub struct EscalationOutcome {
    pub rule: EscalationRule,
    pub case: Option<CaseRecord>,
    pub error: Option<String>,
}

/// Everything `/mod warn` needs to report back.
#[derive(Debug, Clone)]
pub struct WarnOutcome {
    pub case: CaseRecord,
    /// Active warnings including the new one, before any escalation reset.
    pub warn_count: i64,
    /// Active warnings after the call (0 when an escalation fired and cleared them).
    pub remaining_warns: i64,
    pub escalation: Option<EscalationOutcome>,
    pub next_rule: Option<EscalationRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PurgeResult {
    pub matched: usize,
    pub deleted: usize,
    pub failed: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct TempbanPayload {
    case_id: i64,
    user_id: u64,
}

pub fn action_label(action: &str) -> &str {
    match action {
        "ban" => "Ban",
        "tempban" => "Tempban",
        "unban" => "Unban",
        "kick" => "Kick",
        "timeout" => "Timeout",
        "untimeout" => "Untimeout",
        "warn" => "Warn",
        "warn_clear" => "Clear warnings",
        "purge" => "Purge",
        other => other,
    }
}

pub fn escalation_rule_label(rule: &EscalationRule) -> String {
    match rule.action.as_str() {
        "timeout" => match rule.duration_secs {
            Some(secs) => format!("Timeout for {}", format_duration(TimeDelta::seconds(secs))),
            None => "Timeout".to_owned(),
        },
        other => action_label(other).to_owned(),
    }
}

pub fn truncate_chars(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_owned();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Normalizes an optional reason, applying `fallback` when empty.
pub fn clean_reason(raw: Option<&str>, fallback: &str) -> String {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        truncate_chars(trimmed, MAX_REASON_CHARS)
    }
}

/// Validates a required reason.
pub fn require_reason(raw: &str) -> Result<String, BotError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Err(BotError::Usage("A reason is required.".to_owned()))
    } else {
        Ok(truncate_chars(trimmed, MAX_REASON_CHARS))
    }
}

/// Highest escalation rule whose threshold has been reached.
pub fn pick_rule(rules: &[EscalationRule], active_warns: i64) -> Option<&EscalationRule> {
    rules
        .iter()
        .filter(|rule| rule.warn_count <= active_warns)
        .max_by_key(|rule| rule.warn_count)
}

/// Lowest escalation rule still ahead of the member.
pub fn next_rule(rules: &[EscalationRule], active_warns: i64) -> Option<&EscalationRule> {
    rules
        .iter()
        .filter(|rule| rule.warn_count > active_warns)
        .min_by_key(|rule| rule.warn_count)
}

fn validate_delete_days(delete_days: u8) -> Result<u8, BotError> {
    if delete_days > MAX_DELETE_DAYS {
        Err(BotError::Usage(format!(
            "delete_days must be between 0 and {MAX_DELETE_DAYS}."
        )))
    } else {
        Ok(delete_days)
    }
}

fn validate_timeout(duration: TimeDelta) -> Result<i64, BotError> {
    let secs = duration.num_seconds();
    if secs <= 0 {
        return Err(BotError::Usage(
            "Timeout duration must be greater than zero.".to_owned(),
        ));
    }
    if secs > MAX_TIMEOUT_SECS {
        return Err(BotError::Usage(
            "Discord timeouts can last at most 28 days.".to_owned(),
        ));
    }
    Ok(secs)
}

/// Bans a user and records the case.
/// Turns a Discord 403 from a member action into an actionable permission message instead of
/// the generic command failure notice.
fn map_member_action_error(error: serenity::Error, action: &str, permission: &str) -> BotError {
    let forbidden = matches!(
        &error,
        serenity::Error::Http(http) if http.status_code().map(|code| code.as_u16()) == Some(403)
    );
    if forbidden {
        BotError::Denied(format!(
            "I couldn't {action} that member. My role needs **{permission}** and must sit above every role they have."
        ))
    } else {
        BotError::Serenity(error)
    }
}

pub async fn ban(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
    delete_days: u8,
) -> Result<CaseRecord, BotError> {
    let delete_days = validate_delete_days(delete_days)?;
    let audit = truncate_chars(reason, MAX_REASON_CHARS);
    if let Err(error) = env
        .http
        .ban_user(env.guild_id, target_id, delete_days, Some(&audit))
        .await
    {
        return Err(map_member_action_error(error, "ban", "Ban Members"));
    }

    let case = cases::create_case(
        env.pool,
        &NewCase {
            guild_id: env.guild_id,
            action: CaseAction::Ban.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;
    Ok(case)
}

/// Bans a user and schedules an automatic unban after `duration`.
pub async fn tempban(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
    duration: TimeDelta,
    delete_days: u8,
) -> Result<CaseRecord, BotError> {
    let http = env.http;
    let pool = env.pool;
    let guild_id = env.guild_id;
    let delete_days = validate_delete_days(delete_days)?;
    let secs = duration.num_seconds();
    if secs <= 0 {
        return Err(BotError::Usage(
            "Tempban duration must be greater than zero.".to_owned(),
        ));
    }
    if secs > MAX_TEMPBAN_SECS {
        return Err(BotError::Usage(
            "Temporary bans can last at most 5 years.".to_owned(),
        ));
    }

    let audit = truncate_chars(reason, MAX_REASON_CHARS);
    if let Err(error) = http
        .ban_user(guild_id, target_id, delete_days, Some(&audit))
        .await
    {
        return Err(map_member_action_error(error, "tempban", "Ban Members"));
    }

    let mut case = cases::create_case(
        pool,
        &NewCase {
            guild_id,
            action: CaseAction::Tempban.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: Some(secs),
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;

    let payload = serde_json::to_value(TempbanPayload {
        case_id: case.id,
        user_id: target_id.get(),
    })?;
    let task_id = scheduler::enqueue_task(
        pool,
        Some(guild_id),
        TEMPBAN_TASK,
        &payload,
        Utc::now() + duration,
    )
    .await?;
    cases::set_case_task(pool, case.id, task_id).await?;
    case.task_id = Some(task_id);
    Ok(case)
}

/// Lifts a ban, resolves any open tempban cases and records an unban case.
pub async fn unban(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
) -> Result<CaseRecord, BotError> {
    let http = env.http;
    let pool = env.pool;
    let guild_id = env.guild_id;
    let existing = http.get_ban(guild_id, target_id).await?;
    if existing.is_none() {
        return Err(BotError::Usage(
            "That user is not banned from this server.".to_owned(),
        ));
    }

    let audit = truncate_chars(reason, MAX_REASON_CHARS);
    http.remove_ban(guild_id, target_id, Some(&audit)).await?;

    let open_tempbans = cases::resolve_open_tempbans(pool, guild_id, target_id.get()).await?;
    for open in open_tempbans {
        if let Some(task_id) = open.task_id {
            if let Err(error) = scheduler::cancel_task(pool, task_id).await {
                tracing::warn!(%error, case_id = open.id, "failed to cancel tempban task");
            }
        }
    }

    let case = cases::create_case(
        pool,
        &NewCase {
            guild_id,
            action: CaseAction::Unban.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;
    Ok(case)
}

/// Kicks a member and records the case.
pub async fn kick(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
) -> Result<CaseRecord, BotError> {
    let audit = truncate_chars(reason, MAX_REASON_CHARS);
    if let Err(error) = env
        .http
        .kick_member(env.guild_id, target_id, Some(&audit))
        .await
    {
        return Err(map_member_action_error(error, "kick", "Kick Members"));
    }

    let case = cases::create_case(
        env.pool,
        &NewCase {
            guild_id: env.guild_id,
            action: CaseAction::Kick.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;
    Ok(case)
}

/// Times a member out for `duration` (max 28 days) and records the case.
pub async fn timeout(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
    duration: TimeDelta,
) -> Result<CaseRecord, BotError> {
    let http = env.http;
    let pool = env.pool;
    let guild_id = env.guild_id;
    let secs = validate_timeout(duration)?;
    let until = Utc::now() + duration;
    let audit = truncate_chars(reason, MAX_REASON_CHARS);

    let edit = EditMember::new().disable_communication_until(to_db(until));
    http.edit_member(guild_id, target_id, &edit, Some(&audit))
        .await?;

    let case = cases::create_case(
        pool,
        &NewCase {
            guild_id,
            action: CaseAction::Timeout.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: Some(secs),
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;
    Ok(case)
}

/// Removes an active timeout and records the case.
pub async fn untimeout(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
) -> Result<CaseRecord, BotError> {
    let audit = truncate_chars(reason, MAX_REASON_CHARS);
    let edit = EditMember::new().enable_communication();
    env.http
        .edit_member(env.guild_id, target_id, &edit, Some(&audit))
        .await?;

    let case = cases::create_case(
        env.pool,
        &NewCase {
            guild_id: env.guild_id,
            action: CaseAction::Untimeout.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;
    Ok(case)
}

/// Adds a warning, then applies the matching escalation rule (if any).
///
/// When an escalation action succeeds, the member's active warnings are revoked so the next
/// cycle starts fresh.
pub async fn warn(
    env: ModEnv<'_>,
    escalation_actor: &Actor,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
) -> Result<WarnOutcome, BotError> {
    let pool = env.pool;
    let guild_id = env.guild_id;
    let audit = truncate_chars(reason, MAX_REASON_CHARS);
    let case = cases::create_case(
        pool,
        &NewCase {
            guild_id,
            action: CaseAction::Warn.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &audit,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;

    let warn_count = cases::count_active_warns(pool, guild_id, target_id.get()).await?;
    let rules = cases::list_escalation_rules(pool, guild_id).await?;
    let mut remaining = warn_count;
    let mut escalation = None;

    if let Some(rule) = pick_rule(&rules, warn_count).cloned() {
        let rule_reason = truncate_chars(
            &format!(
                "Automatic escalation at {} warning(s) (last warning: {audit})",
                rule.warn_count
            ),
            MAX_REASON_CHARS,
        );
        let rule_env = env.with_actor(escalation_actor);
        match apply_rule(rule_env, target_id, target_tag, &rule, &rule_reason).await {
            Ok(escalation_case) => {
                match cases::revoke_warns(pool, guild_id, target_id.get()).await {
                    Ok(_) => remaining = 0,
                    Err(error) => {
                        tracing::warn!(%error, "failed to reset warnings after escalation");
                    }
                }
                escalation = Some(EscalationOutcome {
                    rule,
                    case: Some(escalation_case),
                    error: None,
                });
            }
            Err(error) => {
                escalation = Some(EscalationOutcome {
                    rule,
                    case: None,
                    error: Some(error.to_string()),
                });
            }
        }
    }

    let next = next_rule(&rules, remaining).cloned();
    Ok(WarnOutcome {
        case,
        warn_count,
        remaining_warns: remaining,
        escalation,
        next_rule: next,
    })
}

async fn apply_rule(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    rule: &EscalationRule,
    reason: &str,
) -> Result<CaseRecord, BotError> {
    match rule.action.as_str() {
        "timeout" => {
            let secs = rule.duration_secs.ok_or_else(|| {
                BotError::Other("timeout escalation rule has no duration".to_owned())
            })?;
            timeout(env, target_id, target_tag, reason, TimeDelta::seconds(secs)).await
        }
        "kick" => kick(env, target_id, target_tag, reason).await,
        "ban" => ban(env, target_id, target_tag, reason, 0).await,
        other => Err(BotError::Other(format!(
            "unknown escalation action `{other}`"
        ))),
    }
}

/// Clears all active warnings for a member. Returns `None` when there was nothing to clear.
pub async fn clear_warns(
    env: ModEnv<'_>,
    target_id: UserId,
    target_tag: &str,
    reason: &str,
) -> Result<Option<CaseRecord>, BotError> {
    let pool = env.pool;
    let guild_id = env.guild_id;
    let active = cases::count_active_warns(pool, guild_id, target_id.get()).await?;
    if active == 0 {
        return Ok(None);
    }
    cases::revoke_warns(pool, guild_id, target_id.get()).await?;

    let case_reason = truncate_chars(
        &format!(
            "Cleared {active} warning(s). {}",
            truncate_chars(reason, 300)
        ),
        MAX_REASON_CHARS,
    );
    let case = cases::create_case(
        pool,
        &NewCase {
            guild_id,
            action: CaseAction::WarnClear.as_str(),
            target_id: target_id.get(),
            target_tag,
            moderator_id: env.actor.id.get(),
            moderator_tag: &env.actor.tag,
            reason: &case_reason,
            duration_secs: None,
            task_id: None,
        },
    )
    .await?;
    env.notify(&case).await;
    Ok(Some(case))
}

/// Sends the moderation log embed and (for the configured actions) a DM notice.
pub async fn notify(http: &Http, pool: &SqlitePool, guild_id: GuildId, case: &CaseRecord) {
    logging::send_mod_log(http, pool, guild_id, case).await;

    let Some(embed) = logging::dm_embed(case) else {
        return;
    };
    let dm_enabled = match settings::get_guild_settings(pool, guild_id).await {
        Ok(settings) => settings.dm_on_action,
        Err(error) => {
            tracing::warn!(%error, "could not load guild settings for DM notice");
            false
        }
    };
    if !dm_enabled {
        return;
    }
    let Ok(raw_target) = case.target_id.parse::<u64>() else {
        return;
    };
    let target = UserId::new(raw_target);
    match target.create_dm_channel(http).await {
        Ok(channel) => {
            let message = CreateMessage::new()
                .embed(embed)
                .allowed_mentions(no_mentions());
            if let Err(error) = channel.id.send_message(http, message).await {
                tracing::debug!(%error, target = raw_target, "moderation DM was not delivered");
            }
        }
        Err(error) => {
            tracing::debug!(%error, target = raw_target, "could not open a DM channel");
        }
    }
}

/// Whether a message passes the purge filters. Pinned messages are always kept.
pub fn matches_purge_filter(
    author_id: UserId,
    content: &str,
    pinned: bool,
    user_filter: Option<UserId>,
    contains: Option<&str>,
) -> bool {
    if pinned {
        return false;
    }
    if let Some(user) = user_filter {
        if author_id != user {
            return false;
        }
    }
    if let Some(needle) = contains {
        let needle = needle.trim().to_lowercase();
        if !needle.is_empty() && !content.to_lowercase().contains(&needle) {
            return false;
        }
    }
    true
}

/// Discord bulk delete only accepts messages younger than 14 days.
pub fn within_bulk_delete_window(timestamp_secs: i64, now_secs: i64) -> bool {
    const BULK_DELETE_WINDOW_SECS: i64 = 14 * 24 * 60 * 60;
    now_secs.saturating_sub(timestamp_secs) < BULK_DELETE_WINDOW_SECS
}

/// Scans the most recent `count` messages in a channel and deletes those matching the filters.
pub async fn purge_messages(
    http: &Http,
    channel_id: ChannelId,
    count: u8,
    user_filter: Option<UserId>,
    contains: Option<&str>,
    audit_reason: &str,
) -> Result<PurgeResult, BotError> {
    let scan = count.clamp(1, 100);
    let messages = http.get_messages(channel_id, None, Some(scan)).await?;
    let now_secs = Utc::now().timestamp();

    let mut bulk_ids: Vec<MessageId> = Vec::new();
    let mut old_ids: Vec<MessageId> = Vec::new();
    for message in messages {
        if !matches_purge_filter(
            message.author.id,
            &message.content,
            message.pinned,
            user_filter,
            contains,
        ) {
            continue;
        }
        if within_bulk_delete_window(message.timestamp.unix_timestamp(), now_secs) {
            bulk_ids.push(message.id);
        } else {
            old_ids.push(message.id);
        }
    }

    let matched = bulk_ids.len() + old_ids.len();
    let mut deleted = 0usize;
    let mut failed = 0usize;

    for chunk in bulk_ids.chunks(100) {
        let ids: Vec<String> = chunk.iter().map(|id| id.get().to_string()).collect();
        let body = serde_json::json!({ "messages": ids });
        match http
            .delete_messages(channel_id, &body, Some(audit_reason))
            .await
        {
            Ok(()) => deleted += chunk.len(),
            Err(error) => {
                tracing::warn!(%error, batch = chunk.len(), "bulk message delete failed");
                failed += chunk.len();
            }
        }
    }

    for id in old_ids {
        match http
            .delete_message(channel_id, id, Some(audit_reason))
            .await
        {
            Ok(()) => deleted += 1,
            Err(error) => {
                tracing::debug!(%error, message_id = id.get(), "single message delete failed");
                failed += 1;
            }
        }
    }

    Ok(PurgeResult {
        matched,
        deleted,
        failed,
    })
}

/// Registers the moderation scheduler task handlers on `registry`.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    registry.with_handler(TEMPBAN_TASK, |task| Box::pin(handle_tempban_expire(task)))
}

async fn handle_tempban_expire(task: TaskContext) -> Result<(), BotError> {
    let payload: TempbanPayload = task.payload()?;
    let guild_id = task
        .guild_id()
        .ok_or_else(|| BotError::Other("tempban task is missing its guild id".to_owned()))?;
    let target = UserId::new(payload.user_id);
    let http = task.http.as_ref();

    match http
        .remove_ban(guild_id, target, Some("Temporary ban expired"))
        .await
    {
        Ok(()) => {}
        Err(error) => {
            // Unknown Ban (already unbanned) counts as success; anything else is retried.
            match http.get_ban(guild_id, target).await {
                Ok(None) => {}
                _ => return Err(BotError::Serenity(error)),
            }
        }
    }

    let resolved = cases::mark_case_resolved(&task.pool, guild_id, payload.case_id).await?;
    if resolved {
        if let Some(case) = cases::get_case(&task.pool, guild_id, payload.case_id).await? {
            logging::send_expiry_log(http, &task.pool, guild_id, &case).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(warn_count: i64, action: &str, duration_secs: Option<i64>) -> EscalationRule {
        EscalationRule {
            guild_id: "1".to_owned(),
            warn_count,
            action: action.to_owned(),
            duration_secs,
            created_at: String::new(),
        }
    }

    #[test]
    fn picks_highest_reached_rule() {
        let rules = vec![
            rule(2, "timeout", Some(600)),
            rule(4, "kick", None),
            rule(7, "ban", None),
        ];
        assert!(pick_rule(&rules, 1).is_none());
        assert_eq!(pick_rule(&rules, 2).unwrap().warn_count, 2);
        assert_eq!(pick_rule(&rules, 3).unwrap().warn_count, 2);
        assert_eq!(pick_rule(&rules, 4).unwrap().warn_count, 4);
        assert_eq!(pick_rule(&rules, 9).unwrap().warn_count, 7);
    }

    #[test]
    fn next_rule_is_lowest_ahead() {
        let rules = vec![
            rule(2, "timeout", Some(600)),
            rule(4, "kick", None),
            rule(7, "ban", None),
        ];
        assert_eq!(next_rule(&rules, 0).unwrap().warn_count, 2);
        assert_eq!(next_rule(&rules, 2).unwrap().warn_count, 4);
        assert_eq!(next_rule(&rules, 4).unwrap().warn_count, 7);
        assert!(next_rule(&rules, 7).is_none());
    }

    #[test]
    fn reason_helpers_trim_and_bound() {
        assert_eq!(
            clean_reason(None, "No reason provided"),
            "No reason provided"
        );
        assert_eq!(clean_reason(Some("   "), "fallback"), "fallback");
        assert_eq!(clean_reason(Some("  spam  "), "fallback"), "spam");
        assert!(require_reason("   ").is_err());
        assert_eq!(require_reason(" raid ").unwrap(), "raid");

        let long = "a".repeat(800);
        let truncated = truncate_chars(&long, MAX_REASON_CHARS);
        assert_eq!(truncated.chars().count(), MAX_REASON_CHARS);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn timeout_bounds_are_enforced() {
        assert_eq!(
            validate_timeout(TimeDelta::seconds(MAX_TIMEOUT_SECS)).unwrap(),
            MAX_TIMEOUT_SECS
        );
        assert!(validate_timeout(TimeDelta::seconds(MAX_TIMEOUT_SECS + 1)).is_err());
        assert!(validate_timeout(TimeDelta::seconds(0)).is_err());
    }

    #[test]
    fn purge_filter_respects_flags() {
        let author = UserId::new(5);
        let other = UserId::new(6);
        assert!(matches_purge_filter(author, "hello", false, None, None));
        assert!(!matches_purge_filter(author, "hello", true, None, None));
        assert!(!matches_purge_filter(
            other,
            "hello",
            false,
            Some(author),
            None
        ));
        assert!(matches_purge_filter(
            author,
            "Hello World",
            false,
            Some(author),
            Some("world")
        ));
        assert!(!matches_purge_filter(
            author,
            "Hello World",
            false,
            Some(author),
            Some("nope")
        ));
        assert!(matches_purge_filter(
            author,
            "anything",
            false,
            None,
            Some("   ")
        ));
    }

    #[test]
    fn bulk_delete_window_is_14_days() {
        let now = 1_000_000_000;
        assert!(within_bulk_delete_window(now - 60, now));
        assert!(within_bulk_delete_window(
            now - (14 * 24 * 60 * 60) + 1,
            now
        ));
        assert!(!within_bulk_delete_window(now - (14 * 24 * 60 * 60), now));
    }
}
