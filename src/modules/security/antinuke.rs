//! Anti-nuke protection: watches destructive audit-log actions, tracks per-executor rates and
//! strips dangerous roles from the executor once a configured threshold is crossed.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;
use serenity::http::Http;
use serenity::model::channel::GuildChannel;
use serenity::model::guild::audit_log::{Action, ChannelAction, MemberAction, RoleAction};
use serenity::model::guild::PartialGuild;
use serenity::model::id::{GuildId, RoleId, UserId};
use serenity::model::permissions::Permissions;
use serenity::model::user::User;
use sqlx::SqlitePool;

use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder;
use crate::db::models::SecuritySettings;
use crate::db::security as store;
use crate::db::settings as guild_settings;
use crate::modules::security::service::send_mod_log;

/// How long an executor stays on cooldown after being punished. Further destructive actions in
/// this window are ignored instead of re-triggering removal.
pub const PUNISH_COOLDOWN: Duration = Duration::from_secs(120);
/// Upper bound on tracked (guild, user) pairs held in memory.
pub const MAX_TRACKED_USERS: usize = 10_000;
/// How many times the audit log is polled while waiting for Discord to publish an entry.
const AUDIT_ATTEMPTS: u8 = 2;
/// Delay between audit log polls.
const AUDIT_RETRY_MS: u64 = 800;

/// Permissions that make a role worth stripping from a flagged executor.
pub fn dangerous_permissions() -> Permissions {
    Permissions::ADMINISTRATOR
        | Permissions::MANAGE_GUILD
        | Permissions::MANAGE_ROLES
        | Permissions::MANAGE_CHANNELS
        | Permissions::KICK_MEMBERS
        | Permissions::BAN_MEMBERS
        | Permissions::MANAGE_WEBHOOKS
        | Permissions::MANAGE_THREADS
        | Permissions::MANAGE_GUILD_EXPRESSIONS
}

/// Destructive actions tracked by anti-nuke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NukeAction {
    ChannelDelete,
    RoleDelete,
    Ban,
    Kick,
}

impl NukeAction {
    pub const fn key(self) -> &'static str {
        match self {
            NukeAction::ChannelDelete => "channel_delete",
            NukeAction::RoleDelete => "role_delete",
            NukeAction::Ban => "ban",
            NukeAction::Kick => "kick",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            NukeAction::ChannelDelete => "Channel delete",
            NukeAction::RoleDelete => "Role delete",
            NukeAction::Ban => "Ban",
            NukeAction::Kick => "Kick",
        }
    }

    pub const fn plural_label(self) -> &'static str {
        match self {
            NukeAction::ChannelDelete => "channel deletions",
            NukeAction::RoleDelete => "role deletions",
            NukeAction::Ban => "bans",
            NukeAction::Kick => "kicks",
        }
    }

    /// Configured threshold for this action, bounded to the schema's 1-50 range.
    pub fn limit(self, settings: &SecuritySettings) -> usize {
        let raw = match self {
            NukeAction::ChannelDelete => settings.channel_delete_limit,
            NukeAction::RoleDelete => settings.role_delete_limit,
            NukeAction::Ban => settings.ban_limit,
            NukeAction::Kick => settings.kick_limit,
        };
        raw.clamp(1, 50) as usize
    }
}

#[derive(Debug, Default)]
struct UserHistory {
    events: VecDeque<(Instant, NukeAction)>,
    punished_until: Option<Instant>,
}

impl UserHistory {
    fn is_active(&self, now: Instant, window: Duration) -> bool {
        if self.punished_until.is_some_and(|until| until > now) {
            return true;
        }
        self.events
            .iter()
            .any(|(at, _)| now.saturating_duration_since(*at) <= window)
    }
}

/// Sliding-window rate tracker shared across gateway handlers.
#[derive(Debug, Default)]
pub struct Tracker {
    inner: Mutex<HashMap<(u64, u64), UserHistory>>,
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one action. Returns `Some(count)` when this action crossed `limit` and the
    /// executor was not already on cooldown, otherwise `None`.
    pub fn record(
        &self,
        guild_id: GuildId,
        user_id: UserId,
        action: NukeAction,
        limit: usize,
        window: Duration,
        now: Instant,
    ) -> Option<usize> {
        let limit = limit.max(1);
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = (guild_id.get(), user_id.get());

        if !map.contains_key(&key) && map.len() >= MAX_TRACKED_USERS {
            map.retain(|_, history| history.is_active(now, window));
            if map.len() >= MAX_TRACKED_USERS {
                return None;
            }
        }

        let history = map.entry(key).or_default();
        if let Some(until) = history.punished_until {
            if now < until {
                return None;
            }
            history.punished_until = None;
        }

        while let Some((at, _)) = history.events.front() {
            if now.saturating_duration_since(*at) > window {
                history.events.pop_front();
            } else {
                break;
            }
        }

        history.events.push_back((now, action));
        let count = history
            .events
            .iter()
            .filter(|(_, kind)| *kind == action)
            .count();
        if count >= limit {
            history.events.clear();
            history.punished_until = Some(now + PUNISH_COOLDOWN);
            Some(count)
        } else {
            None
        }
    }

    /// Removes all tracking state. Used by tests.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

/// Process-wide tracker used by the gateway handlers.
pub fn tracker() -> &'static Tracker {
    static TRACKER: OnceLock<Tracker> = OnceLock::new();
    TRACKER.get_or_init(Tracker::new)
}

/// Minimal role data needed to decide whether a role can be stripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleStripCandidate {
    pub id: RoleId,
    pub position: u16,
    pub permissions: Permissions,
    pub managed: bool,
}

/// Picks roles that carry dangerous permissions and can be removed by the bot.
///
/// The executor's highest role must be strictly below the bot's highest role, otherwise Discord
/// refuses the edit; `@everyone` and integration-managed roles are never removable.
pub fn select_roles_to_strip(
    candidates: &[RoleStripCandidate],
    everyone_role: RoleId,
    executor_top: u16,
    bot_top: u16,
) -> Vec<RoleId> {
    if executor_top >= bot_top {
        return Vec::new();
    }
    let dangerous = dangerous_permissions();
    let mut selected: Vec<RoleStripCandidate> = candidates
        .iter()
        .copied()
        .filter(|role| {
            role.id != everyone_role
                && !role.managed
                && role.position < bot_top
                && role.permissions.intersects(dangerous)
        })
        .collect();
    selected.sort_by(|a, b| {
        b.position
            .cmp(&a.position)
            .then(a.id.get().cmp(&b.id.get()))
    });
    selected.into_iter().map(|role| role.id).collect()
}

/// Highest role position of a member within the guild's role map.
pub fn top_role_position(
    roles: &HashMap<RoleId, serenity::model::guild::Role>,
    member_roles: &[RoleId],
) -> u16 {
    member_roles
        .iter()
        .filter_map(|role_id| roles.get(role_id))
        .map(|role| role.position)
        .max()
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
struct AuditActor {
    user_id: UserId,
    name: String,
}

async fn fetch_actor(
    http: &Http,
    guild_id: GuildId,
    action: Action,
    target_id: u64,
    attempts: u8,
    wait_ms: u64,
) -> Result<Option<AuditActor>, BotError> {
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        }
        let logs = http
            .get_audit_logs(guild_id, Some(action), None, None, Some(5))
            .await?;
        let found = logs.entries.iter().find(|entry| {
            entry.action.num() == action.num()
                && entry.target_id.map(|id| id.get()) == Some(target_id)
        });
        if let Some(entry) = found {
            let name = logs
                .users
                .get(&entry.user_id)
                .map(|user| user.name.clone())
                .unwrap_or_else(|| entry.user_id.to_string());
            return Ok(Some(AuditActor {
                user_id: entry.user_id,
                name,
            }));
        }
    }
    Ok(None)
}

async fn strip_dangerous_roles(
    http: &Http,
    bot_id: UserId,
    guild_id: GuildId,
    guild: &PartialGuild,
    executor: UserId,
) -> (Vec<String>, String) {
    let member = match http.get_member(guild_id, executor).await {
        Ok(member) => member,
        Err(_) => {
            return (
                Vec::new(),
                "Executor is no longer in the server.".to_owned(),
            )
        }
    };
    let bot_member = match http.get_member(guild_id, bot_id).await {
        Ok(member) => member,
        Err(_) => {
            return (
                Vec::new(),
                "Could not resolve my own member record.".to_owned(),
            )
        }
    };

    let executor_top = top_role_position(&guild.roles, &member.roles);
    let bot_top = top_role_position(&guild.roles, &bot_member.roles);
    if executor_top >= bot_top {
        return (
            Vec::new(),
            "Executor outranks the bot; no roles were removed.".to_owned(),
        );
    }

    let candidates: Vec<RoleStripCandidate> = member
        .roles
        .iter()
        .filter_map(|role_id| guild.roles.get(role_id))
        .map(|role| RoleStripCandidate {
            id: role.id,
            position: role.position,
            permissions: role.permissions,
            managed: role.managed,
        })
        .collect();
    let everyone = RoleId::new(guild_id.get());
    let targets = select_roles_to_strip(&candidates, everyone, executor_top, bot_top);
    if targets.is_empty() {
        return (
            Vec::new(),
            "No removable roles with dangerous permissions.".to_owned(),
        );
    }

    let mut removed = Vec::new();
    for role_id in targets {
        match http
            .remove_member_role(
                guild_id,
                executor,
                role_id,
                Some("REXION anti-nuke: stripped dangerous role"),
            )
            .await
        {
            Ok(()) => {
                if let Some(role) = guild.roles.get(&role_id) {
                    removed.push(role.name.clone());
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    guild_id = guild_id.get(),
                    role_id = role_id.get(),
                    "security: failed to strip dangerous role"
                );
            }
        }
    }
    (removed, String::new())
}

async fn process_action(
    http: &Http,
    pool: &SqlitePool,
    bot_id: UserId,
    guild_id: GuildId,
    action: NukeAction,
    target_id: u64,
    audit_action: Action,
) -> Result<(), BotError> {
    if !guild_settings::is_module_enabled(pool, guild_id, Module::Security).await? {
        return Ok(());
    }
    let settings = store::get_settings(pool, guild_id).await?;
    if !settings.antinuke_on() {
        return Ok(());
    }

    let Some(actor) = fetch_actor(
        http,
        guild_id,
        audit_action,
        target_id,
        AUDIT_ATTEMPTS,
        AUDIT_RETRY_MS,
    )
    .await?
    else {
        return Ok(());
    };
    if actor.user_id == bot_id {
        return Ok(());
    }

    let guild = http.get_guild(guild_id).await?;
    if actor.user_id == guild.owner_id {
        return Ok(());
    }
    if store::is_whitelisted(pool, guild_id, actor.user_id).await? {
        return Ok(());
    }

    let limit = action.limit(&settings);
    let window = Duration::from_secs(settings.window_secs.clamp(10, 600) as u64);
    let Some(triggers) = tracker().record(
        guild_id,
        actor.user_id,
        action,
        limit,
        window,
        Instant::now(),
    ) else {
        return Ok(());
    };

    let (removed, fallback_detail) =
        strip_dangerous_roles(http, bot_id, guild_id, &guild, actor.user_id).await;
    let detail = if removed.is_empty() {
        fallback_detail
    } else {
        format!("Removed roles: {}", removed.join(", "))
    };

    store::insert_incident(
        pool,
        &store::NewIncident {
            guild_id,
            executor_id: actor.user_id,
            executor_tag: &actor.name,
            action: action.key(),
            triggers: triggers as i64,
            roles_removed: removed.len() as i64,
            detail: &detail,
        },
    )
    .await?;

    tracing::warn!(
        guild_id = guild_id.get(),
        executor_id = actor.user_id.get(),
        action = action.key(),
        triggers = triggers,
        roles_removed = removed.len(),
        "security: anti-nuke triggered"
    );

    let roles_text = if removed.is_empty() {
        "None".to_owned()
    } else {
        removed.join(", ")
    };
    let embed = responder::embed(
        "Security · Anti-nuke triggered",
        format!(
            "<@{}> was flagged and punished by anti-nuke.",
            actor.user_id.get()
        ),
        responder::COLOR_ERROR,
    )
    .field("Action", action.label().to_owned(), true)
    .field(
        "Triggers",
        format!(
            "{} {} within {}s",
            triggers,
            action.plural_label(),
            settings.window_secs
        ),
        true,
    )
    .field("Roles removed", roles_text, false)
    .field("Detail", detail, false);
    send_mod_log(http, pool, guild_id, embed).await;
    Ok(())
}

/// Handles a deleted channel event: resolves the executor from the audit log and applies
/// anti-nuke when enabled.
pub async fn handle_channel_delete(
    http: &Http,
    pool: &SqlitePool,
    bot_id: UserId,
    channel: &GuildChannel,
) -> Result<(), BotError> {
    process_action(
        http,
        pool,
        bot_id,
        channel.guild_id,
        NukeAction::ChannelDelete,
        channel.id.get(),
        Action::Channel(ChannelAction::Delete),
    )
    .await
}

/// Handles a deleted role event.
pub async fn handle_role_delete(
    http: &Http,
    pool: &SqlitePool,
    bot_id: UserId,
    guild_id: GuildId,
    role_id: RoleId,
) -> Result<(), BotError> {
    process_action(
        http,
        pool,
        bot_id,
        guild_id,
        NukeAction::RoleDelete,
        role_id.get(),
        Action::Role(RoleAction::Delete),
    )
    .await
}

/// Handles a ban event.
pub async fn handle_ban_add(
    http: &Http,
    pool: &SqlitePool,
    bot_id: UserId,
    guild_id: GuildId,
    user: &User,
) -> Result<(), BotError> {
    process_action(
        http,
        pool,
        bot_id,
        guild_id,
        NukeAction::Ban,
        user.id.get(),
        Action::Member(MemberAction::BanAdd),
    )
    .await
}

/// Handles a member removal event. Only kicks are counted here; bans are counted from the ban
/// event so a single ban never counts twice.
pub async fn handle_member_remove(
    http: &Http,
    pool: &SqlitePool,
    bot_id: UserId,
    guild_id: GuildId,
    user: &User,
) -> Result<(), BotError> {
    process_action(
        http,
        pool,
        bot_id,
        guild_id,
        NukeAction::Kick,
        user.id.get(),
        Action::Member(MemberAction::Kick),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_triggers_once_and_cools_down() {
        let tracker = Tracker::new();
        let guild = GuildId::new(1);
        let user = UserId::new(2);
        let start = Instant::now();
        let window = Duration::from_secs(60);

        let mut triggered = None;
        for index in 0..3u64 {
            let result = tracker.record(
                guild,
                user,
                NukeAction::ChannelDelete,
                3,
                window,
                start + Duration::from_secs(index),
            );
            if index < 2 {
                assert_eq!(result, None);
            } else {
                triggered = result;
            }
        }
        assert_eq!(triggered, Some(3));

        // While on cooldown, more events do not re-trigger.
        for index in 4..8u64 {
            assert_eq!(
                tracker.record(
                    guild,
                    user,
                    NukeAction::ChannelDelete,
                    3,
                    window,
                    start + Duration::from_secs(index),
                ),
                None
            );
        }

        // After cooldown and window expire the next burst triggers again.
        let later = start + PUNISH_COOLDOWN + Duration::from_secs(70);
        assert_eq!(
            tracker.record(guild, user, NukeAction::ChannelDelete, 2, window, later),
            None
        );
        assert_eq!(
            tracker.record(
                guild,
                user,
                NukeAction::ChannelDelete,
                2,
                window,
                later + Duration::from_secs(1),
            ),
            Some(2)
        );
    }

    #[test]
    fn tracker_separates_actions_guilds_and_users() {
        let tracker = Tracker::new();
        let start = Instant::now();
        let window = Duration::from_secs(60);

        assert_eq!(
            tracker.record(
                GuildId::new(1),
                UserId::new(2),
                NukeAction::Ban,
                2,
                window,
                start,
            ),
            None
        );
        // Same user, same guild, different action does not contribute to the ban count.
        assert_eq!(
            tracker.record(
                GuildId::new(1),
                UserId::new(2),
                NukeAction::ChannelDelete,
                2,
                window,
                start,
            ),
            None
        );
        assert_eq!(
            tracker.record(
                GuildId::new(1),
                UserId::new(2),
                NukeAction::Ban,
                2,
                window,
                start + Duration::from_secs(1),
            ),
            Some(2)
        );

        // Other guilds and users have independent buckets.
        assert_eq!(
            tracker.record(
                GuildId::new(2),
                UserId::new(2),
                NukeAction::Ban,
                2,
                window,
                start,
            ),
            None
        );
        assert_eq!(
            tracker.record(
                GuildId::new(1),
                UserId::new(3),
                NukeAction::Ban,
                2,
                window,
                start + Duration::from_secs(1),
            ),
            None
        );

        // Events older than the window are dropped.
        let later = start + Duration::from_secs(120);
        assert_eq!(
            tracker.record(
                GuildId::new(1),
                UserId::new(3),
                NukeAction::Ban,
                2,
                window,
                later
            ),
            None
        );
    }

    #[test]
    fn strip_selection_requires_hierarchy_and_dangerous_permissions() {
        let everyone = RoleId::new(10);
        let dangerous = RoleStripCandidate {
            id: RoleId::new(100),
            position: 5,
            permissions: Permissions::ADMINISTRATOR,
            managed: false,
        };
        let harmless = RoleStripCandidate {
            id: RoleId::new(101),
            position: 4,
            permissions: Permissions::SEND_MESSAGES | Permissions::VIEW_CHANNEL,
            managed: false,
        };
        let managed = RoleStripCandidate {
            id: RoleId::new(102),
            position: 3,
            permissions: Permissions::BAN_MEMBERS,
            managed: true,
        };
        let moderator = RoleStripCandidate {
            id: RoleId::new(103),
            position: 2,
            permissions: Permissions::KICK_MEMBERS | Permissions::MANAGE_ROLES,
            managed: false,
        };
        let everyone_candidate = RoleStripCandidate {
            id: everyone,
            position: 0,
            permissions: Permissions::MANAGE_GUILD,
            managed: false,
        };
        let candidates = [dangerous, harmless, managed, moderator, everyone_candidate];

        // Executor top 5, bot top 8: only the non-managed dangerous roles are chosen, highest first.
        assert_eq!(
            select_roles_to_strip(&candidates, everyone, 5, 8),
            vec![RoleId::new(100), RoleId::new(103)]
        );
        // Bot not above the executor: nothing is removed.
        assert!(select_roles_to_strip(&candidates, everyone, 8, 8).is_empty());
        assert!(select_roles_to_strip(&candidates, everyone, 9, 8).is_empty());
    }

    #[test]
    fn action_limits_come_from_settings() {
        let settings = SecuritySettings {
            guild_id: "1".to_owned(),
            antinuke_enabled: 1,
            window_secs: 45,
            channel_delete_limit: 2,
            role_delete_limit: 3,
            ban_limit: 4,
            kick_limit: 6,
            lockdown: 0,
            lockdown_until: None,
            lockdown_state_json: None,
            backup_interval_hours: 0,
            updated_at: String::new(),
        };
        assert_eq!(NukeAction::ChannelDelete.limit(&settings), 2);
        assert_eq!(NukeAction::RoleDelete.limit(&settings), 3);
        assert_eq!(NukeAction::Ban.limit(&settings), 4);
        assert_eq!(NukeAction::Kick.limit(&settings), 6);
        assert_eq!(NukeAction::Ban.key(), "ban");
        assert_eq!(NukeAction::Kick.label(), "Kick");
    }
}
