//! Custom message runtime: prefix custom commands, trigger auto-responses with a per-channel
//! cooldown, input validation helpers and the scheduled announcement task.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use serde::Deserialize;
use serenity::{ChannelId, ChannelType, CreateEmbed, CreateMessage, GuildId, Http, Message};
use sqlx::SqlitePool;

use crate::core::duration::{now_db, to_db};
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::{self, no_mentions};
use crate::core::scheduler::{self, TaskContext, TaskRegistry};
use crate::db::messages as store;
use crate::db::models::{AutoResponse, CustomCommand};
use crate::db::settings;

/// Scheduler task kind for delivering a scheduled announcement.
pub const ANNOUNCE_TASK: &str = "messages.announce";
/// Maximum saved embed messages per guild.
pub const MAX_SAVED_MESSAGES: usize = 50;
/// Maximum auto-responses per guild.
pub const MAX_AUTO_RESPONSES: usize = 100;
/// Maximum prefix custom commands per guild.
pub const MAX_CUSTOM_COMMANDS: usize = 100;
/// Maximum pending announcements per guild.
pub const MAX_PENDING_ANNOUNCEMENTS: usize = 25;
/// Prefix / command name length ceiling.
pub const MAX_NAME_CHARS: usize = 32;
/// Prefix length ceiling.
pub const MAX_PREFIX_CHARS: usize = 3;
/// Auto-response trigger length ceiling.
pub const MAX_TRIGGER_CHARS: usize = 100;
/// Response text ceiling for auto-responses and custom commands.
pub const MAX_RESPONSE_CHARS: usize = 1500;
/// Embed title ceiling (Discord limit).
pub const MAX_TITLE_CHARS: usize = 256;
/// Saved message body ceiling.
pub const MAX_BODY_CHARS: usize = 4000;
/// Announcement content ceiling (Discord message limit).
pub const MAX_ANNOUNCEMENT_CHARS: usize = 2000;
/// Shortest allowed scheduling delay in seconds.
pub const MIN_SCHEDULE_SECS: i64 = 5;
/// Longest allowed scheduling delay: one year.
pub const MAX_SCHEDULE_SECS: i64 = 365 * 24 * 60 * 60;
/// Per-channel, per-auto-response cooldown so a trigger cannot spam a channel.
pub const AUTO_RESPONSE_COOLDOWN_SECS: u64 = 10;
/// Hard ceiling on cooldown entries kept in memory.
const MAX_COOLDOWN_ENTRIES: usize = 50_000;

// ---------------------------------------------------------------------------------------------
// Validation and parsing helpers
// ---------------------------------------------------------------------------------------------

/// Parses `#RRGGBB` or a named palette color into a 24-bit RGB value.
pub fn parse_color(input: &str) -> Option<u32> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "brand" | "purple" => return Some(0x8B5CF6),
        "blurple" => return Some(0x5865F2),
        "green" | "ok" => return Some(responder::COLOR_OK),
        "red" | "error" => return Some(responder::COLOR_ERROR),
        "yellow" | "warn" => return Some(responder::COLOR_WARN),
        "blue" | "info" => return Some(responder::COLOR_INFO),
        "pink" => return Some(0xEC4899),
        "white" => return Some(0xFFFFFF),
        "black" => return Some(0x000000),
        _ => {}
    }
    let hex = lower.strip_prefix('#').unwrap_or(&lower);
    if hex.len() == 6 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

/// Normalizes a command / saved-message name: lowercase, 1-32 chars, letters, digits, `-` and `_`,
/// starting with a letter or digit.
pub fn validate_name(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().to_ascii_lowercase();
    let count = normalized.chars().count();
    if count == 0 {
        return Err("The name cannot be empty.".to_owned());
    }
    if count > MAX_NAME_CHARS {
        return Err(format!("Names can be at most {MAX_NAME_CHARS} characters."));
    }
    let mut chars = normalized.chars();
    let first_ok = chars.next().is_some_and(|ch| ch.is_ascii_alphanumeric());
    let rest_ok = chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if !first_ok || !rest_ok {
        return Err(
            "Names may only use letters, numbers, `-` and `_`, and must start with a letter or number."
                .to_owned(),
        );
    }
    Ok(normalized)
}

/// Validates a message prefix: 1-3 visible characters, no whitespace, not starting with `/`.
pub fn validate_prefix(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > MAX_PREFIX_CHARS {
        return Err(format!(
            "The prefix must be between 1 and {MAX_PREFIX_CHARS} characters."
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("The prefix cannot contain spaces.".to_owned());
    }
    if trimmed.starts_with('/') {
        return Err("The prefix cannot start with `/` because slash commands use it.".to_owned());
    }
    Ok(trimmed.to_owned())
}

/// Normalizes an auto-response trigger: trimmed, single-spaced, lowercase, 1-100 chars.
pub fn validate_trigger(raw: &str) -> Result<String, String> {
    let normalized = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let count = normalized.chars().count();
    if count == 0 {
        return Err("The trigger cannot be empty.".to_owned());
    }
    if count > MAX_TRIGGER_CHARS {
        return Err(format!(
            "Triggers can be at most {MAX_TRIGGER_CHARS} characters."
        ));
    }
    Ok(normalized)
}

/// Trims and bounds a response body. Empty responses are rejected.
pub fn validate_response(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("The response cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_RESPONSE_CHARS {
        return Err(format!(
            "Responses can be at most {MAX_RESPONSE_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Trims an embed title and enforces the Discord limit. An empty result means "no title".
pub fn validate_title(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        return Err(format!(
            "Titles can be at most {MAX_TITLE_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Trims a body / description and enforces the embed description limit.
pub fn validate_body(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("The body cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_BODY_CHARS {
        return Err(format!(
            "Descriptions can be at most {MAX_BODY_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Trims announcement content and enforces the Discord message limit.
pub fn validate_announcement(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("The announcement text cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_ANNOUNCEMENT_CHARS {
        return Err(format!(
            "Announcements can be at most {MAX_ANNOUNCEMENT_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Channel kinds the bot can deliver embeds, responses and announcements into.
pub fn is_sendable_channel(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text
            | ChannelType::News
            | ChannelType::Voice
            | ChannelType::Stage
            | ChannelType::PublicThread
            | ChannelType::PrivateThread
            | ChannelType::NewsThread
    )
}

/// Whether `content` matches an auto-response trigger under `mode` (`contains`, `exact`, `starts`).
pub fn auto_response_matches(trigger: &str, mode: &str, content: &str) -> bool {
    let lower = content.to_lowercase();
    let trimmed = lower.trim();
    match mode {
        "exact" => trimmed == trigger,
        "starts" => trimmed.starts_with(trigger),
        _ => lower.contains(trigger),
    }
}

/// Picks the enabled auto-response with the longest matching trigger (ties go to the oldest row).
pub fn match_auto_response<'a>(
    responses: &'a [AutoResponse],
    content: &str,
) -> Option<&'a AutoResponse> {
    responses
        .iter()
        .filter(|response| {
            response.is_enabled()
                && auto_response_matches(&response.trigger, &response.match_mode, content)
        })
        .max_by(|left, right| {
            left.trigger
                .chars()
                .count()
                .cmp(&right.trigger.chars().count())
                .then_with(|| right.id.cmp(&left.id))
        })
}

/// Extracts the normalized custom command name from a prefixed message, if the message is one.
///
/// `!rules` and `!rules please` both yield `Some("rules")`.
pub fn parse_custom_command_name(prefix: &str, content: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let rest = content.strip_prefix(prefix)?;
    let token = rest.split_whitespace().next()?;
    let name = token.to_ascii_lowercase();
    validate_name(&name).ok()
}

// ---------------------------------------------------------------------------------------------
// Auto-response cooldown
// ---------------------------------------------------------------------------------------------

/// Bounded cooldown map keyed by `(guild_id, channel_id, auto_response_id)`.
#[derive(Debug)]
pub struct CooldownMap {
    entries: HashMap<(u64, u64, i64), Instant>,
    window: Duration,
    max_entries: usize,
}

impl CooldownMap {
    pub fn new(window_secs: u64, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            window: Duration::from_secs(window_secs.max(1)),
            max_entries: max_entries.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns `true` and starts a new cooldown when the key is allowed at `now`.
    pub fn allow(&mut self, key: (u64, u64, i64), now: Instant) -> bool {
        if let Some(last) = self.entries.get(&key) {
            if now.saturating_duration_since(*last) < self.window {
                return false;
            }
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            let window = self.window;
            self.entries
                .retain(|_, at| now.saturating_duration_since(*at) < window);
            if self.entries.len() >= self.max_entries {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(key, _)| *key);
                if let Some(oldest) = oldest {
                    self.entries.remove(&oldest);
                }
            }
        }
        self.entries.insert(key, now);
        true
    }
}

static AUTO_RESPONSE_COOLDOWN: LazyLock<Mutex<CooldownMap>> = LazyLock::new(|| {
    Mutex::new(CooldownMap::new(
        AUTO_RESPONSE_COOLDOWN_SECS,
        MAX_COOLDOWN_ENTRIES,
    ))
});

// ---------------------------------------------------------------------------------------------
// Live message pipeline
// ---------------------------------------------------------------------------------------------

/// Handles one guild message for prefix custom commands and trigger auto-responses.
pub async fn handle_message(
    http: &Http,
    pool: &SqlitePool,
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
    if !settings::is_module_enabled(pool, guild_id, Module::Messages).await? {
        return Ok(());
    }
    let config = store::get_message_settings(pool, guild_id).await?;

    if config.custom_commands_on() && message.content.starts_with(&config.command_prefix) {
        if let Some(name) = parse_custom_command_name(&config.command_prefix, &message.content) {
            if let Some(command) = store::get_custom_command(pool, guild_id, &name).await? {
                if command.is_enabled() {
                    send_custom_command(http, message, &command).await?;
                    store::increment_custom_command_uses(pool, command.id).await?;
                    return Ok(());
                }
            }
        }
    }

    if config.auto_responses_on() {
        let responses = store::list_auto_responses(pool, guild_id).await?;
        if let Some(response) = match_auto_response(&responses, &message.content) {
            let allowed = {
                let mut map = AUTO_RESPONSE_COOLDOWN
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                map.allow(
                    (guild_id.get(), message.channel_id.get(), response.id),
                    Instant::now(),
                )
            };
            if allowed {
                if response.deletes_trigger() {
                    delete_trigger_message(http, message).await;
                }
                let reply = CreateMessage::new()
                    .content(&response.response)
                    .allowed_mentions(no_mentions());
                message.channel_id.send_message(http, reply).await?;
            }
        }
    }
    Ok(())
}

async fn send_custom_command(
    http: &Http,
    message: &Message,
    command: &CustomCommand,
) -> Result<(), BotError> {
    if command.deletes_trigger() {
        delete_trigger_message(http, message).await;
    }
    let embed_title = command
        .embed_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let outbound = match embed_title {
        Some(title) => CreateMessage::new()
            .embed(
                CreateEmbed::new()
                    .title(title)
                    .description(&command.response)
                    .color(responder::COLOR_BRAND),
            )
            .allowed_mentions(no_mentions()),
        None => CreateMessage::new()
            .content(&command.response)
            .allowed_mentions(no_mentions()),
    };
    message.channel_id.send_message(http, outbound).await?;
    Ok(())
}

async fn delete_trigger_message(http: &Http, message: &Message) {
    if let Err(error) = http
        .delete_message(
            message.channel_id,
            message.id,
            Some("Custom message trigger"),
        )
        .await
    {
        tracing::warn!(
            %error,
            guild_id = message.guild_id.map(|id| id.get()),
            message_id = message.id.get(),
            "messages: could not delete trigger message"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Scheduled announcements
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct AnnouncementPayload {
    #[serde(default)]
    announcement_id: i64,
}

/// Sends a due announcement. Non-pending rows are skipped, so retries after a failure or
/// cancellation are no-ops.
pub async fn handle_announcement(task: TaskContext) -> Result<(), BotError> {
    let payload: AnnouncementPayload = match task.payload() {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                %error,
                task_id = task.task.id,
                "messages: invalid announcement payload"
            );
            return Ok(());
        }
    };
    let Some(announcement) = store::get_announcement(&task.pool, payload.announcement_id).await?
    else {
        return Ok(());
    };
    if !announcement.is_pending() {
        return Ok(());
    }
    let Some(channel_id) = announcement
        .channel_id
        .parse::<u64>()
        .ok()
        .map(ChannelId::new)
    else {
        store::mark_announcement_failed(&task.pool, announcement.id).await?;
        tracing::warn!(
            announcement_id = announcement.id,
            "messages: announcement has an invalid channel id"
        );
        return Ok(());
    };

    let outbound = CreateMessage::new()
        .content(&announcement.content)
        .allowed_mentions(no_mentions());
    match channel_id.send_message(&*task.http, outbound).await {
        Ok(_) => {
            store::mark_announcement_sent(&task.pool, announcement.id, &now_db()).await?;
            Ok(())
        }
        Err(error) => {
            store::mark_announcement_failed(&task.pool, announcement.id).await?;
            tracing::warn!(
                %error,
                announcement_id = announcement.id,
                channel_id = channel_id.get(),
                "messages: failed to send announcement"
            );
            Err(error.into())
        }
    }
}

/// Validates and schedules an announcement to be posted `delay_secs` from now.
///
/// Shared by the `/announce schedule` command and the dashboard API. Returns the announcement
/// row id and its scheduled post time.
pub async fn schedule_announcement(
    pool: &SqlitePool,
    guild_id: GuildId,
    channel_id: ChannelId,
    content: &str,
    delay_secs: i64,
    created_by: &str,
) -> Result<(i64, DateTime<Utc>), BotError> {
    let content = validate_announcement(content).map_err(BotError::Usage)?;
    if !(MIN_SCHEDULE_SECS..=MAX_SCHEDULE_SECS).contains(&delay_secs) {
        return Err(BotError::Usage(format!(
            "The delay must be between {MIN_SCHEDULE_SECS} seconds and 1 year."
        )));
    }
    if store::count_pending_announcements(pool, guild_id).await? >= MAX_PENDING_ANNOUNCEMENTS as i64
    {
        return Err(BotError::Usage(format!(
            "This server already has {MAX_PENDING_ANNOUNCEMENTS} scheduled announcements. Cancel one first."
        )));
    }

    let run_at = Utc::now() + TimeDelta::seconds(delay_secs);
    let channel_key = channel_id.get().to_string();
    let announcement_id = store::create_announcement(
        pool,
        guild_id,
        &channel_key,
        &content,
        &to_db(run_at),
        created_by,
    )
    .await?;
    let payload = serde_json::json!({ "announcement_id": announcement_id });
    let task_id = match scheduler::enqueue_task(
        pool,
        Some(guild_id),
        ANNOUNCE_TASK,
        &payload,
        run_at,
    )
    .await
    {
        Ok(task_id) => task_id,
        Err(error) => {
            let _ = store::mark_announcement_failed(pool, announcement_id).await;
            return Err(error.into());
        }
    };
    store::set_announcement_task(pool, announcement_id, task_id).await?;
    Ok((announcement_id, run_at))
}

/// Cancels a pending announcement owned by `guild_id` and its scheduled task.
/// Returns `false` when the row is missing, belongs to another guild, or is no longer pending.
pub async fn cancel_scheduled_announcement(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<bool, BotError> {
    let Some(announcement) = store::get_announcement(pool, id).await? else {
        return Ok(false);
    };
    if announcement.guild_id != guild_id.get().to_string() || !announcement.is_pending() {
        return Ok(false);
    }
    if !store::cancel_announcement(pool, guild_id, id).await? {
        return Ok(false);
    }
    if let Some(task_id) = announcement.task_id {
        scheduler::cancel_task(pool, task_id).await?;
    }
    Ok(true)
}

/// Adds the announcement task handler to the scheduler registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    registry.with_handler(ANNOUNCE_TASK, |task| Box::pin(handle_announcement(task)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto_response(id: i64, trigger: &str, mode: &str, enabled: i64) -> AutoResponse {
        AutoResponse {
            id,
            guild_id: "1".to_owned(),
            trigger: trigger.to_owned(),
            match_mode: mode.to_owned(),
            response: format!("reply {id}"),
            delete_trigger: 0,
            enabled,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn colors_parse_from_names_and_hex() {
        assert_eq!(parse_color("brand"), Some(0x8B5CF6));
        assert_eq!(parse_color("BRAND"), Some(0x8B5CF6));
        assert_eq!(parse_color("green"), Some(responder::COLOR_OK));
        assert_eq!(parse_color("red"), Some(responder::COLOR_ERROR));
        assert_eq!(parse_color("yellow"), Some(responder::COLOR_WARN));
        assert_eq!(parse_color("blue"), Some(responder::COLOR_INFO));
        assert_eq!(parse_color("blurple"), Some(0x5865F2));
        assert_eq!(parse_color("pink"), Some(0xEC4899));
        assert_eq!(parse_color("white"), Some(0xFFFFFF));
        assert_eq!(parse_color("black"), Some(0x000000));
        assert_eq!(parse_color("#ff8800"), Some(0xFF8800));
        assert_eq!(parse_color("FF8800"), Some(0xFF8800));
        assert_eq!(parse_color("  #0a0B0c "), Some(0x0A0B0C));
        assert_eq!(parse_color("ff88"), None);
        assert_eq!(parse_color("#gggggg"), None);
        assert_eq!(parse_color(""), None);
        assert_eq!(parse_color("chartreuse"), None);
    }

    #[test]
    fn names_are_normalized_and_bounded() {
        assert_eq!(validate_name("  Rules ").unwrap(), "rules");
        assert_eq!(validate_name("faq-2").unwrap(), "faq-2");
        assert_eq!(validate_name("a_b").unwrap(), "a_b");
        assert!(validate_name("").is_err());
        assert!(validate_name("has space").is_err());
        assert!(validate_name("-leading").is_err());
        assert!(validate_name("emoji😀").is_err());
        assert!(validate_name(&"a".repeat(33)).is_err());
        assert!(validate_name(&"a".repeat(32)).is_ok());
    }

    #[test]
    fn prefixes_are_validated() {
        assert_eq!(validate_prefix(" ? ").unwrap(), "?");
        assert_eq!(validate_prefix("rx.").unwrap(), "rx.");
        assert!(validate_prefix("").is_err());
        assert!(validate_prefix("!!!!").is_err());
        assert!(validate_prefix("a b").is_err());
        assert!(validate_prefix("/").is_err());
        assert!(validate_prefix("/cmd").is_err());
    }

    #[test]
    fn triggers_and_text_limits() {
        assert_eq!(validate_trigger("  Hello   There ").unwrap(), "hello there");
        assert!(validate_trigger("   ").is_err());
        assert!(validate_trigger(&"x".repeat(101)).is_err());
        assert_eq!(validate_response("  hi  ").unwrap(), "hi");
        assert!(validate_response("").is_err());
        assert!(validate_response(&"x".repeat(1501)).is_err());
        assert!(validate_body(&"x".repeat(4001)).is_err());
        assert!(validate_title(&"x".repeat(257)).is_err());
        assert!(validate_announcement("  ").is_err());
        assert!(validate_announcement(&"x".repeat(2001)).is_err());
    }

    #[test]
    fn sendable_channel_kinds() {
        assert!(is_sendable_channel(ChannelType::Text));
        assert!(is_sendable_channel(ChannelType::News));
        assert!(is_sendable_channel(ChannelType::Voice));
        assert!(is_sendable_channel(ChannelType::Stage));
        assert!(is_sendable_channel(ChannelType::PublicThread));
        assert!(!is_sendable_channel(ChannelType::Category));
        assert!(!is_sendable_channel(ChannelType::Forum));
    }

    #[test]
    fn auto_response_modes() {
        assert!(auto_response_matches(
            "hello",
            "contains",
            "well HELLO there"
        ));
        assert!(!auto_response_matches("hello", "contains", "goodbye"));
        assert!(auto_response_matches("hello", "exact", "  Hello "));
        assert!(!auto_response_matches("hello", "exact", "hello there"));
        assert!(auto_response_matches(
            "where",
            "starts",
            "Where is the shop?"
        ));
        assert!(!auto_response_matches("where", "starts", "so where is it"));
        // Unknown modes fall back to contains.
        assert!(auto_response_matches("rule", "weird", "the rules"));
    }

    #[test]
    fn longest_enabled_trigger_wins() {
        let responses = vec![
            auto_response(1, "server", "contains", 1),
            auto_response(2, "server rules", "contains", 1),
            auto_response(3, "server rules please", "contains", 0),
            auto_response(4, "rules", "contains", 1),
        ];
        let picked = match_auto_response(&responses, "Can I see the SERVER RULES?").expect("match");
        assert_eq!(picked.id, 2);
        // Disabled rows never match.
        let only_disabled = vec![auto_response(5, "ping", "exact", 0)];
        assert!(match_auto_response(&only_disabled, "ping").is_none());
        // Ties prefer the oldest row.
        let tied = vec![
            auto_response(7, "hello", "contains", 1),
            auto_response(6, "hello", "contains", 1),
        ];
        assert_eq!(match_auto_response(&tied, "hello").unwrap().id, 6);
        assert!(match_auto_response(&[], "anything").is_none());
    }

    #[test]
    fn custom_command_names_parse_from_prefix() {
        assert_eq!(
            parse_custom_command_name("!", "!rules").as_deref(),
            Some("rules")
        );
        assert_eq!(
            parse_custom_command_name("!", "!Rules please").as_deref(),
            Some("rules")
        );
        assert_eq!(
            parse_custom_command_name("?", "?faq-2").as_deref(),
            Some("faq-2")
        );
        assert_eq!(parse_custom_command_name("!", "plain text"), None);
        assert_eq!(parse_custom_command_name("!", "!"), None);
        assert_eq!(parse_custom_command_name("!", "! "), None);
        assert_eq!(parse_custom_command_name("!", "!bad!name"), None);
        assert_eq!(parse_custom_command_name("", "!rules"), None);
        // The prefix is case sensitive.
        assert_eq!(parse_custom_command_name("!", "?rules"), None);
    }

    #[test]
    fn cooldown_allows_once_per_window() {
        let mut map = CooldownMap::new(10, 100);
        let start = Instant::now();
        assert!(map.allow((1, 2, 3), start));
        assert!(!map.allow((1, 2, 3), start + Duration::from_secs(9)));
        // A different channel or response id is independent.
        assert!(map.allow((1, 9, 3), start + Duration::from_secs(1)));
        assert!(map.allow((1, 2, 4), start + Duration::from_secs(1)));
        // Once the window passes the key is allowed again.
        assert!(map.allow((1, 2, 3), start + Duration::from_secs(10)));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn cooldown_map_stays_bounded() {
        let mut map = CooldownMap::new(10, 3);
        let start = Instant::now();
        for id in 0..10_i64 {
            let _ = map.allow((1, 2, id), start + Duration::from_millis(id as u64));
        }
        assert!(map.len() <= 3);
        assert!(!map.is_empty());
        // Old entries drop out once the window passes.
        assert!(map.allow((1, 2, 99), start + Duration::from_secs(60)));
        assert_eq!(map.len(), 1);
    }
}
