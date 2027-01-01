//! Row structs mirroring the SQLite schema.

use sqlx::FromRow;

#[derive(Debug, Clone, FromRow)]
pub struct GuildRow {
    pub guild_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct GuildProfile {
    pub guild_id: String,
    pub name: String,
    pub icon: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DashboardSession {
    pub token_hash: String,
    pub user_id: String,
    pub username: String,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    pub csrf_token: String,
    pub admin_guilds_json: String,
    pub created_at: String,
    pub expires_at: String,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct ModuleSettingRow {
    pub guild_id: String,
    pub module: String,
    pub enabled: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct GuildSettingsRow {
    pub guild_id: String,
    pub mod_log_channel: Option<String>,
    pub message_log_channel: Option<String>,
    pub member_log_channel: Option<String>,
    pub join_log_channel: Option<String>,
    pub dm_on_action: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct CaseRecord {
    pub id: i64,
    pub guild_id: String,
    pub action: String,
    pub target_id: String,
    pub target_tag: String,
    pub moderator_id: String,
    pub moderator_tag: String,
    pub reason: String,
    pub duration_secs: Option<i64>,
    pub task_id: Option<i64>,
    pub revoked: i64,
    pub resolved_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct EscalationRule {
    pub guild_id: String,
    pub warn_count: i64,
    pub action: String,
    pub duration_secs: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct AutomodSettings {
    pub guild_id: String,
    pub block_invites: i64,
    pub block_links: i64,
    pub block_caps: i64,
    pub caps_percent: i64,
    pub block_duplicates: i64,
    pub duplicate_threshold: i64,
    pub mention_limit: i64,
    pub spam_enabled: i64,
    pub spam_threshold: i64,
    pub spam_window_secs: i64,
    pub action: String,
    pub timeout_secs: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct BlockedWord {
    pub guild_id: String,
    pub word: String,
    pub whole_word: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RaidSettings {
    pub guild_id: String,
    pub enabled: i64,
    pub join_threshold: i64,
    pub window_secs: i64,
    pub min_account_age_hours: i64,
    pub lock_minutes: i64,
    pub lockdown: i64,
    pub lockdown_until: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct VerificationSettings {
    pub guild_id: String,
    pub enabled: i64,
    pub role_id: Option<String>,
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct MessageSettings {
    pub guild_id: String,
    pub command_prefix: String,
    pub custom_commands_enabled: i64,
    pub auto_responses_enabled: i64,
    pub updated_at: String,
}

impl MessageSettings {
    pub fn custom_commands_on(&self) -> bool {
        self.custom_commands_enabled != 0
    }

    pub fn auto_responses_on(&self) -> bool {
        self.auto_responses_enabled != 0
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct GreetingSettings {
    pub guild_id: String,
    pub kind: String,
    pub channel_id: Option<String>,
    pub message: String,
    pub color: i64,
    pub enabled: i64,
    pub has_gif: i64,
    pub updated_at: String,
}

impl GreetingSettings {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    pub fn has_gif(&self) -> bool {
        self.has_gif != 0
    }

    pub fn color_u32(&self) -> u32 {
        u32::try_from(self.color).unwrap_or(crate::core::responder::COLOR_BRAND)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct AutoroleSettings {
    pub guild_id: String,
    pub member_role_id: Option<String>,
    pub bot_role_id: Option<String>,
    pub enabled: i64,
    pub updated_at: String,
}

impl AutoroleSettings {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct SavedMessage {
    pub id: i64,
    pub guild_id: String,
    pub name: String,
    pub title: String,
    pub body: String,
    pub color: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl SavedMessage {
    pub fn color_u32(&self) -> u32 {
        u32::try_from(self.color).unwrap_or(0x8B5CF6)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct AutoResponse {
    pub id: i64,
    pub guild_id: String,
    pub trigger: String,
    pub match_mode: String,
    pub response: String,
    pub delete_trigger: i64,
    pub enabled: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl AutoResponse {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    pub fn deletes_trigger(&self) -> bool {
        self.delete_trigger != 0
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct CustomCommand {
    pub id: i64,
    pub guild_id: String,
    pub name: String,
    pub response: String,
    pub embed_title: Option<String>,
    pub delete_trigger: i64,
    pub enabled: i64,
    pub uses: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl CustomCommand {
    pub fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    pub fn deletes_trigger(&self) -> bool {
        self.delete_trigger != 0
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct Announcement {
    pub id: i64,
    pub guild_id: String,
    pub channel_id: String,
    pub content: String,
    pub run_at: String,
    pub status: String,
    pub created_by: String,
    pub created_at: String,
    pub sent_at: Option<String>,
    pub task_id: Option<i64>,
}

impl Announcement {
    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct InviteSnapshot {
    pub guild_id: String,
    pub code: String,
    pub inviter_id: String,
    pub uses: i64,
    pub max_uses: i64,
    pub observed_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct InviteJoin {
    pub id: i64,
    pub guild_id: String,
    pub user_id: String,
    pub inviter_id: String,
    pub code: String,
    pub active: i64,
    pub joined_at: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct InviteStat {
    pub guild_id: String,
    pub user_id: String,
    pub joins: i64,
    pub leaves: i64,
    pub updated_at: String,
}

impl InviteStat {
    /// Joins that have not left again, never below zero.
    pub fn current(&self) -> i64 {
        (self.joins - self.leaves).max(0)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct TempVoiceSettings {
    pub guild_id: String,
    pub creator_channel_id: Option<String>,
    pub category_id: Option<String>,
    pub name_template: String,
    pub user_limit: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct TempVoiceChannel {
    pub channel_id: String,
    pub guild_id: String,
    pub owner_id: String,
    pub control_message_id: Option<String>,
    pub locked: i64,
    pub hidden: i64,
    pub user_limit: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Giveaway {
    pub id: i64,
    pub guild_id: String,
    pub channel_id: String,
    pub message_id: Option<String>,
    pub host_id: String,
    pub prize: String,
    pub description: String,
    pub winners_count: i64,
    pub required_role_id: Option<String>,
    pub min_account_age_days: i64,
    pub ends_at: String,
    pub status: String,
    pub task_id: Option<i64>,
    pub announced: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct GiveawayEntry {
    pub giveaway_id: i64,
    pub guild_id: String,
    pub user_id: String,
    pub entered_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct GiveawayWinner {
    pub id: i64,
    pub giveaway_id: i64,
    pub guild_id: String,
    pub user_id: String,
    pub won_at: String,
    pub rerolled: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct SecuritySettings {
    pub guild_id: String,
    pub antinuke_enabled: i64,
    pub window_secs: i64,
    pub channel_delete_limit: i64,
    pub role_delete_limit: i64,
    pub ban_limit: i64,
    pub kick_limit: i64,
    pub lockdown: i64,
    pub lockdown_until: Option<String>,
    pub lockdown_state_json: Option<String>,
    pub backup_interval_hours: i64,
    pub updated_at: String,
}

impl SecuritySettings {
    pub fn antinuke_on(&self) -> bool {
        self.antinuke_enabled != 0
    }

    pub fn lockdown_on(&self) -> bool {
        self.lockdown != 0
    }

    pub fn lockdown_until_ts(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.lockdown_until
            .as_deref()
            .and_then(|raw| crate::core::duration::parse_db(raw).ok())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct SecurityWhitelistEntry {
    pub guild_id: String,
    pub user_id: String,
    pub added_by: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct SecurityIncident {
    pub id: i64,
    pub guild_id: String,
    pub executor_id: String,
    pub executor_tag: String,
    pub action: String,
    pub triggers: i64,
    pub roles_removed: i64,
    pub detail: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ServerBackup {
    pub id: i64,
    pub guild_id: String,
    pub name: String,
    pub kind: String,
    pub snapshot_json: String,
    pub roles_count: i64,
    pub channels_count: i64,
    pub created_by: String,
    pub created_at: String,
}

impl ServerBackup {
    pub fn created_at_ts(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        crate::core::duration::parse_db(&self.created_at).ok()
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct ScheduledTask {
    pub id: i64,
    pub guild_id: Option<String>,
    pub kind: String,
    pub payload_json: String,
    pub run_at: String,
    pub status: String,
    pub attempts: i64,
    pub max_attempts: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
