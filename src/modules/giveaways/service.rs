//! Giveaway runtime: starting panels, checking entry requirements, drawing winners, ending,
//! rerolling and cancelling giveaways, plus the scheduled end task.

use chrono::{DateTime, TimeDelta, Utc};
use poise::serenity_prelude as serenity;
use rand::seq::SliceRandom;
use rand::Rng;
use serde::Deserialize;
use serenity::{
    ChannelId, CreateActionRow, CreateAllowedMentions, CreateEmbed, CreateMessage, EditMessage,
    GuildId, Http, RoleId, UserId,
};
use sqlx::SqlitePool;

use crate::core::duration::to_db;
use crate::core::error::BotError;
use crate::core::responder::no_mentions;
use crate::core::scheduler::{self, TaskContext, TaskRegistry};
use crate::db::giveaways::{self as store, NewGiveaway};
use crate::db::models::{Giveaway, GiveawayEntry, GiveawayWinner};
use crate::modules::giveaways::panel;

/// Scheduler task kind that ends a giveaway at its `ends_at` time.
pub const GIVEAWAY_TASK: &str = "giveaway.end";
/// Maximum number of winners a single giveaway can draw.
pub const MAX_WINNERS: i64 = 20;
/// Shortest allowed giveaway duration in seconds.
pub const MIN_GIVEAWAY_SECS: i64 = 10;
/// Longest allowed giveaway duration in days.
pub const MAX_GIVEAWAY_DAYS: i64 = 60;
/// Longest allowed giveaway duration in seconds (`MAX_GIVEAWAY_DAYS` converted).
pub const MAX_GIVEAWAY_SECS: i64 = MAX_GIVEAWAY_DAYS * 86_400;
/// Maximum active giveaways per guild.
pub const MAX_ACTIVE_GIVEAWAYS: i64 = 25;
/// Maximum account-age requirement in days.
pub const MAX_ACCOUNT_AGE_DAYS: i64 = 365;
/// Prize text ceiling.
pub const MAX_PRIZE_CHARS: usize = 100;
/// Description text ceiling.
pub const MAX_DESCRIPTION_CHARS: usize = 1000;

// ---------------------------------------------------------------------------------------------
// Validation and pure helpers
// ---------------------------------------------------------------------------------------------

/// Trims and bounds a giveaway prize. Empty prizes are rejected.
pub fn validate_prize(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("The prize cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_PRIZE_CHARS {
        return Err(format!(
            "The prize can be at most {MAX_PRIZE_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Trims and bounds an optional description. Empty input yields an empty string.
pub fn validate_description(raw: Option<&str>) -> Result<String, String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(format!(
            "The description can be at most {MAX_DESCRIPTION_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Why a member cannot enter a giveaway right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryRejection {
    NotActive,
    Ended,
    MissingRole,
    AccountTooNew,
}

impl EntryRejection {
    /// Short member-facing explanation.
    pub const fn message(self) -> &'static str {
        match self {
            EntryRejection::NotActive => "This giveaway is no longer active.",
            EntryRejection::Ended => "This giveaway has already ended.",
            EntryRejection::MissingRole => {
                "You do not have the required role to enter this giveaway."
            }
            EntryRejection::AccountTooNew => "Your account is too new to enter this giveaway.",
        }
    }
}

/// Checks every entry requirement for `user_id` holding `roles` at time `now`.
pub fn check_entry_requirements(
    giveaway: &Giveaway,
    user_id: UserId,
    roles: &[RoleId],
    now: DateTime<Utc>,
) -> Result<(), EntryRejection> {
    if giveaway.is_cancelled() || (!giveaway.is_active() && !giveaway.is_ended()) {
        return Err(EntryRejection::NotActive);
    }
    if giveaway.is_ended() {
        return Err(EntryRejection::Ended);
    }
    if let Some(ends_at) = giveaway.ends_at_ts() {
        if now >= ends_at {
            return Err(EntryRejection::Ended);
        }
    }
    if let Some(required) = giveaway.required_role() {
        if !roles.contains(&required) {
            return Err(EntryRejection::MissingRole);
        }
    }
    if giveaway.min_account_age_days > 0 {
        let created = *user_id.created_at();
        let minimum_created = now - TimeDelta::days(giveaway.min_account_age_days);
        if created > minimum_created {
            return Err(EntryRejection::AccountTooNew);
        }
    }
    Ok(())
}

/// Randomly draws up to `count` distinct winners from `entries`.
pub fn pick_winners<R: Rng + ?Sized>(
    entries: &[GiveawayEntry],
    count: usize,
    rng: &mut R,
) -> Vec<UserId> {
    let mut candidates: Vec<UserId> = entries.iter().filter_map(GiveawayEntry::user).collect();
    candidates.shuffle(rng);
    candidates.truncate(count);
    candidates
}

fn parse_winners(rows: &[GiveawayWinner]) -> Vec<UserId> {
    rows.iter().filter_map(GiveawayWinner::user).collect()
}

// ---------------------------------------------------------------------------------------------
// Panel updates and announcements
// ---------------------------------------------------------------------------------------------

async fn update_panel(
    http: &Http,
    giveaway: &Giveaway,
    embed: CreateEmbed,
    components: Vec<CreateActionRow>,
) {
    let (Some(channel_id), Some(message_id)) = (giveaway.channel(), giveaway.message()) else {
        return;
    };
    let edit = EditMessage::new()
        .embed(embed)
        .components(components)
        .allowed_mentions(no_mentions());
    if let Err(error) = channel_id.edit_message(http, message_id, edit).await {
        tracing::warn!(
            %error,
            giveaway_id = giveaway.id,
            channel_id = channel_id.get(),
            message_id = message_id.get(),
            "giveaways: could not update panel message"
        );
    }
}

async fn send_winner_announcement(
    http: &Http,
    giveaway: &Giveaway,
    winners: &[UserId],
    content: &str,
) -> Result<(), BotError> {
    let Some(channel_id) = giveaway.channel() else {
        return Err(BotError::Other(format!(
            "giveaway {} has an invalid channel id",
            giveaway.id
        )));
    };
    let allowed = CreateAllowedMentions::new()
        .all_users(false)
        .all_roles(false)
        .everyone(false)
        .users(winners.iter().copied());
    channel_id
        .send_message(
            http,
            CreateMessage::new()
                .content(content)
                .allowed_mentions(allowed),
        )
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Start, end, reroll, cancel
// ---------------------------------------------------------------------------------------------

/// Everything needed to start a giveaway. Validated inside [`start_giveaway`].
#[derive(Debug, Clone)]
pub struct StartOptions {
    pub guild_id: GuildId,
    pub channel_id: ChannelId,
    pub host_id: UserId,
    pub prize: String,
    pub description: Option<String>,
    pub duration_secs: i64,
    pub winners_count: i64,
    pub required_role_id: Option<RoleId>,
    pub min_account_age_days: i64,
}

/// The created giveaway row plus its computed end time.
#[derive(Debug, Clone)]
pub struct StartedGiveaway {
    pub giveaway: Giveaway,
    pub ends_at: DateTime<Utc>,
}

/// Validates and publishes a giveaway: stores the row, posts the panel, schedules the draw.
///
/// Any failure after the row is created removes the row (and a posted panel if one exists), so
/// the command never leaves a half-created giveaway behind.
pub async fn start_giveaway(
    http: &Http,
    pool: &SqlitePool,
    options: StartOptions,
) -> Result<StartedGiveaway, BotError> {
    let prize = validate_prize(&options.prize).map_err(BotError::Usage)?;
    let description =
        validate_description(options.description.as_deref()).map_err(BotError::Usage)?;
    if !(MIN_GIVEAWAY_SECS..=MAX_GIVEAWAY_SECS).contains(&options.duration_secs) {
        return Err(BotError::Usage(format!(
            "The duration must be between {MIN_GIVEAWAY_SECS} seconds and {MAX_GIVEAWAY_DAYS} days."
        )));
    }
    if !(1..=MAX_WINNERS).contains(&options.winners_count) {
        return Err(BotError::Usage(format!(
            "The number of winners must be between 1 and {MAX_WINNERS}."
        )));
    }
    if !(0..=MAX_ACCOUNT_AGE_DAYS).contains(&options.min_account_age_days) {
        return Err(BotError::Usage(format!(
            "The minimum account age must be between 0 and {MAX_ACCOUNT_AGE_DAYS} days."
        )));
    }
    if options
        .required_role_id
        .is_some_and(|role| role.get() == options.guild_id.get())
    {
        return Err(BotError::Usage(
            "The @everyone role cannot be required. Pick a specific role.".to_owned(),
        ));
    }
    if store::count_active(pool, options.guild_id).await? >= MAX_ACTIVE_GIVEAWAYS {
        return Err(BotError::Usage(format!(
            "This server already has {MAX_ACTIVE_GIVEAWAYS} active giveaways. End or cancel one first."
        )));
    }

    let ends_at = Utc::now() + TimeDelta::seconds(options.duration_secs);
    let ends_at_db = to_db(ends_at);
    let role_key = options.required_role_id.map(|role| role.get().to_string());
    let giveaway_id = store::create_giveaway(
        pool,
        &NewGiveaway {
            guild_id: options.guild_id,
            channel_id: options.channel_id,
            host_id: options.host_id,
            prize: &prize,
            description: &description,
            winners_count: options.winners_count,
            required_role_id: role_key.as_deref(),
            min_account_age_days: options.min_account_age_days,
            ends_at: &ends_at_db,
        },
    )
    .await?;

    let Some(mut row) = store::get_giveaway(pool, giveaway_id).await? else {
        return Err(BotError::Other(
            "The giveaway could not be loaded after creation.".to_owned(),
        ));
    };

    let panel_message = CreateMessage::new()
        .embed(panel::active_embed(&row))
        .components(panel::active_components(giveaway_id))
        .allowed_mentions(no_mentions());
    let sent = match options.channel_id.send_message(http, panel_message).await {
        Ok(message) => message,
        Err(error) => {
            let _ = store::delete_giveaway(pool, giveaway_id).await;
            return Err(error.into());
        }
    };

    if let Err(error) = store::set_message_id(pool, giveaway_id, sent.id).await {
        let _ = delete_panel_message(http, row.channel_id.clone(), sent.id).await;
        let _ = store::delete_giveaway(pool, giveaway_id).await;
        return Err(error.into());
    }

    let payload = serde_json::json!({ "giveaway_id": giveaway_id });
    let task_id = match scheduler::enqueue_task(
        pool,
        Some(options.guild_id),
        GIVEAWAY_TASK,
        &payload,
        ends_at,
    )
    .await
    {
        Ok(task_id) => task_id,
        Err(error) => {
            let _ = delete_panel_message(http, row.channel_id.clone(), sent.id).await;
            let _ = store::delete_giveaway(pool, giveaway_id).await;
            return Err(error.into());
        }
    };

    if let Err(error) = store::set_task_id(pool, giveaway_id, task_id).await {
        let _ = scheduler::cancel_task(pool, task_id).await;
        let _ = delete_panel_message(http, row.channel_id.clone(), sent.id).await;
        let _ = store::delete_giveaway(pool, giveaway_id).await;
        return Err(error.into());
    }

    row.message_id = Some(sent.id.get().to_string());
    row.task_id = Some(task_id);
    Ok(StartedGiveaway {
        giveaway: row,
        ends_at,
    })
}

async fn delete_panel_message(
    http: &Http,
    channel_id: String,
    message_id: serenity::MessageId,
) -> Result<(), serenity::Error> {
    let Some(channel_id) = channel_id.parse::<u64>().ok().map(ChannelId::new) else {
        return Ok(());
    };
    channel_id.delete_message(http, message_id).await
}

/// Result of ending or rerolling a giveaway.
#[derive(Debug, Clone)]
pub struct FinalizeResult {
    pub giveaway: Giveaway,
    pub winners: Vec<UserId>,
}

/// Ends an active giveaway (drawing winners) or finishes announcing an already-ended one.
///
/// Idempotent: once winners are stored and the announcement is posted (`announced = 1`) further
/// calls return the stored result without touching Discord. Returns `Ok(None)` when the giveaway
/// does not exist or was cancelled. A failed announcement is returned as an error so the scheduler
/// retries with backoff.
pub async fn finalize_giveaway(
    http: &Http,
    pool: &SqlitePool,
    id: i64,
) -> Result<Option<FinalizeResult>, BotError> {
    let Some(mut giveaway) = store::get_giveaway(pool, id).await? else {
        return Ok(None);
    };
    if giveaway.is_cancelled() {
        return Ok(None);
    }

    if giveaway.is_active() {
        let entries = store::list_entries(pool, id).await?;
        let count = usize::try_from(giveaway.winners_count)
            .unwrap_or(1)
            .clamp(1, usize::try_from(MAX_WINNERS).unwrap_or(20));
        let drawn = {
            let mut rng = rand::thread_rng();
            pick_winners(&entries, count, &mut rng)
        };
        if store::end_giveaway(pool, id, &drawn).await? {
            if let Some(refreshed) = store::get_giveaway(pool, id).await? {
                giveaway = refreshed;
            }
        } else {
            // Another worker ended or cancelled it between our read and the update.
            let Some(refreshed) = store::get_giveaway(pool, id).await? else {
                return Ok(None);
            };
            if refreshed.is_cancelled() {
                return Ok(None);
            }
            giveaway = refreshed;
        }
    }

    let winners = parse_winners(&store::list_winners(pool, id).await?);
    if giveaway.is_announced() {
        return Ok(Some(FinalizeResult { giveaway, winners }));
    }

    update_panel(
        http,
        &giveaway,
        panel::ended_embed(&giveaway, &winners, false),
        panel::ended_components(id),
    )
    .await;
    let content = panel::winner_announcement(&giveaway, &winners, false);
    send_winner_announcement(http, &giveaway, &winners, &content).await?;
    store::mark_announced(pool, id).await?;

    Ok(Some(FinalizeResult { giveaway, winners }))
}

/// Rerolls winners for an ended giveaway, excluding every member who already won it.
pub async fn reroll(
    http: &Http,
    pool: &SqlitePool,
    id: i64,
    count: Option<i64>,
) -> Result<FinalizeResult, BotError> {
    let Some(giveaway) = store::get_giveaway(pool, id).await? else {
        return Err(BotError::NotFound(
            "That giveaway no longer exists.".to_owned(),
        ));
    };
    if !giveaway.is_ended() {
        return Err(BotError::Usage(
            "Only ended giveaways can be rerolled.".to_owned(),
        ));
    }

    let current = store::list_winners(pool, id).await?;
    let requested = count
        .unwrap_or_else(|| i64::try_from(current.len()).unwrap_or(1))
        .clamp(1, MAX_WINNERS);
    let eligible = store::list_entries_excluding_winners(pool, id).await?;
    if eligible.is_empty() {
        return Err(BotError::Usage(
            "There are no eligible entries left to reroll.".to_owned(),
        ));
    }

    let draw = usize::try_from(requested).unwrap_or(1).min(eligible.len());
    let winners = {
        let mut rng = rand::thread_rng();
        pick_winners(&eligible, draw, &mut rng)
    };
    if !store::reroll_winners(pool, id, &winners).await? {
        return Err(BotError::Usage(
            "That giveaway can no longer be rerolled.".to_owned(),
        ));
    }

    update_panel(
        http,
        &giveaway,
        panel::ended_embed(&giveaway, &winners, true),
        panel::ended_components(id),
    )
    .await;
    let content = panel::winner_announcement(&giveaway, &winners, true);
    send_winner_announcement(http, &giveaway, &winners, &content).await?;

    Ok(FinalizeResult { giveaway, winners })
}

/// Cancels an active giveaway, stops its scheduled task and updates its panel.
pub async fn cancel(http: &Http, pool: &SqlitePool, id: i64) -> Result<Giveaway, BotError> {
    let Some(giveaway) = store::get_giveaway(pool, id).await? else {
        return Err(BotError::NotFound(
            "That giveaway no longer exists.".to_owned(),
        ));
    };
    if !giveaway.is_active() {
        return Err(BotError::Usage(
            "Only active giveaways can be cancelled.".to_owned(),
        ));
    }
    if !store::set_cancelled(pool, id).await? {
        return Err(BotError::Usage(
            "That giveaway is no longer active.".to_owned(),
        ));
    }
    if let Some(task_id) = giveaway.task_id {
        if let Err(error) = scheduler::cancel_task(pool, task_id).await {
            tracing::warn!(
                %error,
                giveaway_id = id,
                task_id,
                "giveaways: could not cancel scheduled task"
            );
        }
    }
    let updated = store::get_giveaway(pool, id).await?.unwrap_or(giveaway);
    update_panel(
        http,
        &updated,
        panel::cancelled_embed(&updated),
        panel::cancelled_components(id),
    )
    .await;
    Ok(updated)
}

// ---------------------------------------------------------------------------------------------
// Scheduled end task
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct GiveawayPayload {
    #[serde(default)]
    giveaway_id: i64,
}

/// Scheduler entry point: ends the giveaway named in the task payload.
pub async fn handle_giveaway_end(task: TaskContext) -> Result<(), BotError> {
    let payload: GiveawayPayload = match task.payload() {
        Ok(payload) => payload,
        Err(error) => {
            tracing::warn!(
                %error,
                task_id = task.task.id,
                "giveaways: invalid end payload"
            );
            return Ok(());
        }
    };
    if payload.giveaway_id <= 0 {
        return Ok(());
    }
    finalize_giveaway(&task.http, &task.pool, payload.giveaway_id).await?;
    Ok(())
}

/// Adds the giveaway end task handler to the scheduler registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    registry.with_handler(GIVEAWAY_TASK, |task| Box::pin(handle_giveaway_end(task)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::GiveawayEntry;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;

    fn sample_giveaway(status: &str, ends_at: DateTime<Utc>) -> Giveaway {
        Giveaway {
            id: 1,
            guild_id: "1".to_owned(),
            channel_id: "100".to_owned(),
            message_id: None,
            host_id: "900".to_owned(),
            prize: "Nitro".to_owned(),
            description: String::new(),
            winners_count: 1,
            required_role_id: Some("555".to_owned()),
            min_account_age_days: 7,
            ends_at: to_db(ends_at),
            status: status.to_owned(),
            task_id: None,
            announced: 0,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn user_created_days_ago(now: DateTime<Utc>, days: i64) -> UserId {
        let ms = (now - TimeDelta::days(days)).timestamp_millis();
        let delta = u64::try_from(ms - DISCORD_EPOCH_MS).expect("positive snowflake delta");
        UserId::new((delta << 22) | 1)
    }

    fn entry(user: u64) -> GiveawayEntry {
        GiveawayEntry {
            giveaway_id: 1,
            guild_id: "1".to_owned(),
            user_id: user.to_string(),
            entered_at: "2030-01-01T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn prize_and_description_are_validated() {
        assert_eq!(validate_prize("  Nitro  ").unwrap(), "Nitro");
        assert!(validate_prize("   ").is_err());
        assert!(validate_prize(&"x".repeat(MAX_PRIZE_CHARS)).is_ok());
        assert!(validate_prize(&"x".repeat(MAX_PRIZE_CHARS + 1)).is_err());
        assert_eq!(validate_description(None).unwrap(), "");
        assert_eq!(validate_description(Some("  hi  ")).unwrap(), "hi");
        assert!(validate_description(Some(&"x".repeat(MAX_DESCRIPTION_CHARS + 1))).is_err());
    }

    #[test]
    fn entry_requirements_reject_each_failure() {
        let now = Utc::now();
        let future = now + TimeDelta::days(1);
        let role = RoleId::new(555);
        let old_user = user_created_days_ago(now, 30);
        let new_user = user_created_days_ago(now, 1);

        let cancelled = sample_giveaway("cancelled", future);
        assert_eq!(
            check_entry_requirements(&cancelled, old_user, &[role], now),
            Err(EntryRejection::NotActive)
        );

        let ended = sample_giveaway("ended", future);
        assert_eq!(
            check_entry_requirements(&ended, old_user, &[role], now),
            Err(EntryRejection::Ended)
        );

        let stale = sample_giveaway("active", now - TimeDelta::seconds(1));
        assert_eq!(
            check_entry_requirements(&stale, old_user, &[role], now),
            Err(EntryRejection::Ended)
        );

        let active = sample_giveaway("active", future);
        assert_eq!(
            check_entry_requirements(&active, old_user, &[], now),
            Err(EntryRejection::MissingRole)
        );
        assert_eq!(
            check_entry_requirements(&active, new_user, &[role], now),
            Err(EntryRejection::AccountTooNew)
        );
        assert_eq!(
            check_entry_requirements(&active, old_user, &[role], now),
            Ok(())
        );

        let mut open = sample_giveaway("active", future);
        open.required_role_id = None;
        open.min_account_age_days = 0;
        assert_eq!(check_entry_requirements(&open, new_user, &[], now), Ok(()));
    }

    #[test]
    fn winners_are_distinct_and_capped_by_pool() {
        let entries: Vec<GiveawayEntry> = (10..15).map(entry).collect();
        let mut rng = StdRng::seed_from_u64(6767);

        let drawn = pick_winners(&entries, 3, &mut rng);
        assert_eq!(drawn.len(), 3);
        let mut sorted = drawn.clone();
        sorted.sort_by_key(|id| id.get());
        sorted.dedup();
        assert_eq!(sorted.len(), 3);
        for winner in &drawn {
            assert!(entries.iter().any(|row| row.user() == Some(*winner)));
        }

        let all = pick_winners(&entries, 10, &mut rng);
        assert_eq!(all.len(), 5);
        assert!(pick_winners(&[], 3, &mut rng).is_empty());
    }
}
