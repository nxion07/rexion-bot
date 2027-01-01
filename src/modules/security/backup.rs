//! Server backups: capture a guild's roles, channels and overwrites into a JSON snapshot and
//! restore it additively (create what is missing, update matching channels).

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serenity::builder::{CreateChannel, EditChannel, EditRole};
use serenity::http::Http;
use serenity::model::channel::{
    ChannelType, GuildChannel, PermissionOverwrite, PermissionOverwriteType,
};
use serenity::model::guild::{PartialGuild, Role};
use serenity::model::id::{ChannelId, GuildId, RoleId, UserId};
use serenity::model::permissions::Permissions;
use serenity::model::Colour;

use crate::core::duration::to_db;
use crate::core::error::BotError;

/// Snapshot format version written by this build.
pub const SNAPSHOT_VERSION: u32 = 1;
/// Audit log reason attached to restore requests.
pub const RESTORE_REASON: &str = "REXION backup restore";

pub const OVERWRITE_ROLE: &str = "role";
pub const OVERWRITE_MEMBER: &str = "member";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuildSnapshot {
    pub version: u32,
    pub guild_id: String,
    pub guild_name: String,
    pub captured_at: String,
    pub roles: Vec<RoleSnapshot>,
    pub channels: Vec<ChannelSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoleSnapshot {
    pub id: String,
    pub name: String,
    pub color: u32,
    pub hoist: bool,
    pub mentionable: bool,
    pub permissions: u64,
    pub position: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelSnapshot {
    pub id: String,
    pub name: String,
    pub kind: ChannelType,
    pub parent_id: Option<String>,
    pub parent_name: Option<String>,
    pub topic: Option<String>,
    pub nsfw: bool,
    pub slowmode: u16,
    pub bitrate: Option<u32>,
    pub user_limit: Option<u32>,
    pub position: u16,
    pub overwrites: Vec<OverwriteSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OverwriteSnapshot {
    /// [`OVERWRITE_ROLE`] or [`OVERWRITE_MEMBER`].
    pub kind: String,
    pub id: String,
    /// Role name for role overwrites, empty for member overwrites.
    pub name: String,
    pub allow: u64,
    pub deny: u64,
}

/// Outcome of a restore run (or preview when `dry_run` is set).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    pub dry_run: bool,
    pub roles_created: Vec<String>,
    pub channels_created: Vec<String>,
    pub channels_updated: Vec<String>,
    /// Unrestorable snapshot entries plus overwrites whose target role could not be resolved.
    pub skipped: usize,
    pub failures: Vec<String>,
}

/// Channels the restore can manage. Threads and non-guild channel types are skipped.
pub fn is_restorable_kind(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text
            | ChannelType::Voice
            | ChannelType::Category
            | ChannelType::News
            | ChannelType::Stage
            | ChannelType::Forum
    )
}

fn channel_sort_rank(kind: ChannelType) -> u8 {
    if kind == ChannelType::Category {
        0
    } else {
        1
    }
}

fn supports_topic(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text | ChannelType::News | ChannelType::Stage | ChannelType::Forum
    )
}

fn supports_slowmode(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::Text | ChannelType::News | ChannelType::Voice | ChannelType::Stage
    )
}

fn is_voice_like(kind: ChannelType) -> bool {
    matches!(kind, ChannelType::Voice | ChannelType::Stage)
}

pub fn normalize_name(name: &str) -> String {
    name.trim().to_lowercase()
}

fn is_everyone_role_name(name: &str) -> bool {
    matches!(normalize_name(name).as_str(), "@everyone" | "everyone")
}

fn role_snapshot(role: &Role) -> RoleSnapshot {
    RoleSnapshot {
        id: role.id.get().to_string(),
        name: role.name.clone(),
        color: role.colour.0,
        hoist: role.hoist,
        mentionable: role.mentionable,
        permissions: role.permissions.bits(),
        position: role.position,
    }
}

fn overwrite_snapshot(
    overwrite: &PermissionOverwrite,
    roles: &HashMap<RoleId, Role>,
    everyone: RoleId,
) -> Option<OverwriteSnapshot> {
    let (kind, id, name) = match overwrite.kind {
        PermissionOverwriteType::Role(role_id) => {
            let name = if role_id == everyone {
                "@everyone".to_owned()
            } else {
                roles
                    .get(&role_id)
                    .map(|role| role.name.clone())
                    .unwrap_or_else(|| role_id.to_string())
            };
            (OVERWRITE_ROLE, role_id.get().to_string(), name)
        }
        PermissionOverwriteType::Member(user_id) => {
            (OVERWRITE_MEMBER, user_id.get().to_string(), String::new())
        }
        _ => return None,
    };
    Some(OverwriteSnapshot {
        kind: kind.to_owned(),
        id,
        name,
        allow: overwrite.allow.bits(),
        deny: overwrite.deny.bits(),
    })
}

fn channel_snapshot(
    channel: &GuildChannel,
    roles: &HashMap<RoleId, Role>,
    parent_name: Option<String>,
    everyone: RoleId,
) -> ChannelSnapshot {
    ChannelSnapshot {
        id: channel.id.get().to_string(),
        name: channel.name.clone(),
        kind: channel.kind,
        parent_id: channel.parent_id.map(|id| id.get().to_string()),
        parent_name,
        topic: channel.topic.clone(),
        nsfw: channel.nsfw,
        slowmode: channel.rate_limit_per_user.unwrap_or(0),
        bitrate: channel.bitrate,
        user_limit: channel.user_limit,
        position: channel.position,
        overwrites: channel
            .permission_overwrites
            .iter()
            .filter_map(|overwrite| overwrite_snapshot(overwrite, roles, everyone))
            .collect(),
    }
}

/// Captures the guild's roles and manageable channels into a snapshot.
pub fn capture_snapshot(
    guild: &PartialGuild,
    channels: &[GuildChannel],
    captured_at: DateTime<Utc>,
) -> GuildSnapshot {
    let everyone = RoleId::new(guild.id.get());
    let mut roles: Vec<RoleSnapshot> = guild.roles.values().map(role_snapshot).collect();
    roles.sort_by(|a, b| a.position.cmp(&b.position).then(a.name.cmp(&b.name)));

    let channel_names: HashMap<ChannelId, String> = channels
        .iter()
        .map(|channel| (channel.id, channel.name.clone()))
        .collect();
    let mut snap_channels: Vec<ChannelSnapshot> = channels
        .iter()
        .filter(|channel| is_restorable_kind(channel.kind))
        .map(|channel| {
            let parent_name = channel
                .parent_id
                .and_then(|parent| channel_names.get(&parent).cloned());
            channel_snapshot(channel, &guild.roles, parent_name, everyone)
        })
        .collect();
    snap_channels.sort_by(|a, b| {
        channel_sort_rank(a.kind)
            .cmp(&channel_sort_rank(b.kind))
            .then(a.position.cmp(&b.position))
            .then(a.name.cmp(&b.name))
    });

    GuildSnapshot {
        version: SNAPSHOT_VERSION,
        guild_id: guild.id.get().to_string(),
        guild_name: guild.name.clone(),
        captured_at: to_db(captured_at),
        roles,
        channels: snap_channels,
    }
}

/// Minimal view of a channel that already exists in the guild.
#[derive(Debug, Clone, Copy)]
pub struct ExistingChannel<'a> {
    pub id: ChannelId,
    pub name: &'a str,
    pub kind: ChannelType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedChannelUpdate {
    pub snapshot: ChannelSnapshot,
    pub existing_id: ChannelId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelPlan {
    pub create: Vec<ChannelSnapshot>,
    pub update: Vec<PlannedChannelUpdate>,
    pub skipped: usize,
}

/// Matches snapshot channels to existing channels by lowercased name and kind. Unmatched entries
/// are scheduled for creation; categories are ordered before other channels.
pub fn plan_channels(
    snapshot: &[ChannelSnapshot],
    existing: &[ExistingChannel<'_>],
) -> ChannelPlan {
    let mut used: HashSet<ChannelId> = HashSet::new();
    let mut ordered: Vec<&ChannelSnapshot> = snapshot.iter().collect();
    ordered.sort_by_key(|channel| channel_sort_rank(channel.kind));

    let mut plan = ChannelPlan::default();
    for snap in ordered {
        if !is_restorable_kind(snap.kind) {
            plan.skipped += 1;
            continue;
        }
        let wanted = normalize_name(&snap.name);
        let found = existing.iter().find(|channel| {
            channel.kind == snap.kind
                && normalize_name(channel.name) == wanted
                && !used.contains(&channel.id)
        });
        match found {
            Some(channel) => {
                used.insert(channel.id);
                plan.update.push(PlannedChannelUpdate {
                    snapshot: snap.clone(),
                    existing_id: channel.id,
                });
            }
            None => plan.create.push(snap.clone()),
        }
    }
    plan
}

/// Maps a snapshot overwrite onto the current guild's role/member ids. Returns `None` when the
/// role no longer exists (or a member overwrite has an invalid id).
pub fn map_overwrite(
    overwrite: &OverwriteSnapshot,
    everyone_role: RoleId,
    role_ids: &HashMap<String, RoleId>,
) -> Option<PermissionOverwrite> {
    let allow = Permissions::from_bits_truncate(overwrite.allow);
    let deny = Permissions::from_bits_truncate(overwrite.deny);
    match overwrite.kind.as_str() {
        OVERWRITE_MEMBER => {
            let id = overwrite.id.parse::<u64>().ok()?;
            if id == 0 {
                return None;
            }
            Some(PermissionOverwrite {
                allow,
                deny,
                kind: PermissionOverwriteType::Member(UserId::new(id)),
            })
        }
        OVERWRITE_ROLE => {
            let role_id = if is_everyone_role_name(&overwrite.name) {
                everyone_role
            } else {
                role_ids.get(&normalize_name(&overwrite.name)).copied()?
            };
            Some(PermissionOverwrite {
                allow,
                deny,
                kind: PermissionOverwriteType::Role(role_id),
            })
        }
        _ => None,
    }
}

/// Maps all snapshot overwrites, returning the mapped list and how many were skipped.
pub fn map_overwrites(
    overwrites: &[OverwriteSnapshot],
    everyone_role: RoleId,
    role_ids: &HashMap<String, RoleId>,
) -> (Vec<PermissionOverwrite>, usize) {
    let mut mapped = Vec::new();
    let mut skipped = 0usize;
    for overwrite in overwrites {
        match map_overwrite(overwrite, everyone_role, role_ids) {
            Some(result) => mapped.push(result),
            None => skipped += 1,
        }
    }
    (mapped, skipped)
}

fn overwrite_resolvable(overwrite: &OverwriteSnapshot, role_names: &HashSet<String>) -> bool {
    match overwrite.kind.as_str() {
        OVERWRITE_MEMBER => overwrite
            .id
            .parse::<u64>()
            .map(|id| id != 0)
            .unwrap_or(false),
        OVERWRITE_ROLE => {
            is_everyone_role_name(&overwrite.name)
                || role_names.contains(&normalize_name(&overwrite.name))
        }
        _ => false,
    }
}

/// Counts snapshot overwrites that cannot be mapped with the given (normalized) role names.
pub fn count_unresolved_overwrites(
    overwrites: &[OverwriteSnapshot],
    role_names: &HashSet<String>,
) -> usize {
    overwrites
        .iter()
        .filter(|overwrite| !overwrite_resolvable(overwrite, role_names))
        .count()
}

fn resolve_parent(
    snap: &ChannelSnapshot,
    channel_ids: &HashMap<String, ChannelId>,
    by_name_kind: &HashMap<(String, ChannelType), ChannelId>,
) -> Option<ChannelId> {
    if snap.kind == ChannelType::Category {
        return None;
    }
    if let Some(id) = snap
        .parent_id
        .as_deref()
        .and_then(|old_id| channel_ids.get(old_id))
    {
        return Some(*id);
    }
    let name = snap.parent_name.as_deref()?;
    by_name_kind
        .get(&(normalize_name(name), ChannelType::Category))
        .copied()
}

fn create_channel_builder(
    snap: &ChannelSnapshot,
    parent: Option<ChannelId>,
    overwrites: Vec<PermissionOverwrite>,
) -> CreateChannel<'static> {
    let mut builder = CreateChannel::new(snap.name.clone())
        .kind(snap.kind)
        .permissions(overwrites)
        .position(snap.position);
    if snap.kind != ChannelType::Category {
        builder = builder.nsfw(snap.nsfw);
        if let Some(parent) = parent {
            builder = builder.category(parent);
        }
        if supports_topic(snap.kind) {
            if let Some(topic) = &snap.topic {
                builder = builder.topic(topic.clone());
            }
        }
        if supports_slowmode(snap.kind) {
            builder = builder.rate_limit_per_user(snap.slowmode);
        }
        if is_voice_like(snap.kind) {
            if let Some(bitrate) = snap.bitrate {
                builder = builder.bitrate(bitrate);
            }
            if let Some(user_limit) = snap.user_limit {
                builder = builder.user_limit(user_limit);
            }
        }
    }
    builder
}

fn edit_channel_builder(
    snap: &ChannelSnapshot,
    parent: Option<ChannelId>,
    overwrites: Vec<PermissionOverwrite>,
) -> EditChannel<'static> {
    let mut builder = EditChannel::new().permissions(overwrites);
    if snap.kind != ChannelType::Category {
        builder = builder.category(parent).nsfw(snap.nsfw);
        if supports_topic(snap.kind) {
            if let Some(topic) = &snap.topic {
                builder = builder.topic(topic.clone());
            }
        }
        if supports_slowmode(snap.kind) {
            builder = builder.rate_limit_per_user(snap.slowmode);
        }
        if is_voice_like(snap.kind) {
            if let Some(bitrate) = snap.bitrate {
                builder = builder.bitrate(bitrate);
            }
            if let Some(user_limit) = snap.user_limit {
                builder = builder.user_limit(user_limit);
            }
        }
    }
    builder
}

fn short_error(error: &serenity::Error) -> String {
    let text = error.to_string();
    if text.chars().count() <= 160 {
        text
    } else {
        let mut short: String = text.chars().take(157).collect();
        short.push_str("...");
        short
    }
}

/// Restores `snapshot` into `guild_id`. Existing roles and channels are matched by name and left
/// in place (channels get their non-position properties and overwrites reapplied); missing roles
/// and channels are created. With `dry_run` nothing is modified and the report lists the plan.
pub async fn restore_snapshot(
    http: &Http,
    guild_id: GuildId,
    snapshot: &GuildSnapshot,
    dry_run: bool,
) -> Result<RestoreReport, BotError> {
    let guild = http.get_guild(guild_id).await?;
    let existing_channels = http.get_channels(guild_id).await?;
    let everyone_role = RoleId::new(guild_id.get());
    let mut report = RestoreReport {
        dry_run,
        ..RestoreReport::default()
    };

    let mut role_ids: HashMap<String, RoleId> = guild
        .roles
        .values()
        .map(|role| (normalize_name(&role.name), role.id))
        .collect();
    role_ids.insert("@everyone".to_owned(), everyone_role);
    let snapshot_roles: Vec<&RoleSnapshot> = snapshot
        .roles
        .iter()
        .filter(|role| role.id != snapshot.guild_id && !is_everyone_role_name(&role.name))
        .collect();

    if dry_run {
        let mut known_roles: HashSet<String> = role_ids.keys().cloned().collect();
        for role in &snapshot_roles {
            if known_roles.insert(normalize_name(&role.name)) {
                report.roles_created.push(role.name.clone());
            }
        }
        let existing_refs: Vec<ExistingChannel<'_>> = existing_channels
            .iter()
            .map(|channel| ExistingChannel {
                id: channel.id,
                name: channel.name.as_str(),
                kind: channel.kind,
            })
            .collect();
        let plan = plan_channels(&snapshot.channels, &existing_refs);
        report.skipped += plan.skipped;
        for snap in &plan.create {
            report.channels_created.push(snap.name.clone());
            report.skipped += count_unresolved_overwrites(&snap.overwrites, &known_roles);
        }
        for item in &plan.update {
            report.channels_updated.push(item.snapshot.name.clone());
            report.skipped += count_unresolved_overwrites(&item.snapshot.overwrites, &known_roles);
        }
        return Ok(report);
    }

    let mut ordered_roles = snapshot_roles.clone();
    ordered_roles.sort_by_key(|role| role.position);
    for role in ordered_roles {
        let key = normalize_name(&role.name);
        if role_ids.contains_key(&key) {
            continue;
        }
        let builder = EditRole::new()
            .name(role.name.clone())
            .colour(Colour::new(role.color))
            .hoist(role.hoist)
            .mentionable(role.mentionable)
            .permissions(Permissions::from_bits_truncate(role.permissions));
        match http
            .create_role(guild_id, &builder, Some(RESTORE_REASON))
            .await
        {
            Ok(created) => {
                role_ids.insert(key, created.id);
                report.roles_created.push(created.name);
            }
            Err(error) => {
                report
                    .failures
                    .push(format!("role `{}`: {}", role.name, short_error(&error)))
            }
        }
    }

    let existing_refs: Vec<ExistingChannel<'_>> = existing_channels
        .iter()
        .map(|channel| ExistingChannel {
            id: channel.id,
            name: channel.name.as_str(),
            kind: channel.kind,
        })
        .collect();
    let plan = plan_channels(&snapshot.channels, &existing_refs);
    report.skipped += plan.skipped;

    let mut channel_ids: HashMap<String, ChannelId> = HashMap::new();
    let mut by_name_kind: HashMap<(String, ChannelType), ChannelId> = existing_channels
        .iter()
        .map(|channel| ((normalize_name(&channel.name), channel.kind), channel.id))
        .collect();
    for item in &plan.update {
        channel_ids.insert(item.snapshot.id.clone(), item.existing_id);
        by_name_kind.insert(
            (normalize_name(&item.snapshot.name), item.snapshot.kind),
            item.existing_id,
        );
    }

    // Create missing channels first (categories are ordered ahead of their children) so all
    // current channel ids are known when parent references and updates are resolved.
    for snap in &plan.create {
        let parent = resolve_parent(snap, &channel_ids, &by_name_kind);
        let (overwrites, skipped) = map_overwrites(&snap.overwrites, everyone_role, &role_ids);
        report.skipped += skipped;
        let builder = create_channel_builder(snap, parent, overwrites);
        match http
            .create_channel(guild_id, &builder, Some(RESTORE_REASON))
            .await
        {
            Ok(created) => {
                channel_ids.insert(snap.id.clone(), created.id);
                by_name_kind.insert((normalize_name(&snap.name), snap.kind), created.id);
                report.channels_created.push(snap.name.clone());
            }
            Err(error) => {
                report
                    .failures
                    .push(format!("channel `{}`: {}", snap.name, short_error(&error)))
            }
        }
    }

    for item in &plan.update {
        let snap = &item.snapshot;
        let parent = resolve_parent(snap, &channel_ids, &by_name_kind);
        let (overwrites, skipped) = map_overwrites(&snap.overwrites, everyone_role, &role_ids);
        report.skipped += skipped;
        let builder = edit_channel_builder(snap, parent, overwrites);
        match http
            .edit_channel(item.existing_id, &builder, Some(RESTORE_REASON))
            .await
        {
            Ok(_) => report.channels_updated.push(snap.name.clone()),
            Err(error) => {
                report
                    .failures
                    .push(format!("channel `{}`: {}", snap.name, short_error(&error)))
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn channel(
        id: &str,
        name: &str,
        kind: ChannelType,
        parent: Option<(&str, &str)>,
    ) -> ChannelSnapshot {
        ChannelSnapshot {
            id: id.to_owned(),
            name: name.to_owned(),
            kind,
            parent_id: parent.map(|(id, _)| id.to_owned()),
            parent_name: parent.map(|(_, name)| name.to_owned()),
            topic: None,
            nsfw: false,
            slowmode: 0,
            bitrate: None,
            user_limit: None,
            position: 0,
            overwrites: Vec::new(),
        }
    }

    #[test]
    fn snapshot_round_trips_through_json() {
        let snapshot = GuildSnapshot {
            version: SNAPSHOT_VERSION,
            guild_id: "1".to_owned(),
            guild_name: "REXION".to_owned(),
            captured_at: "2030-01-01T00:00:00Z".to_owned(),
            roles: vec![RoleSnapshot {
                id: "10".to_owned(),
                name: "Admin".to_owned(),
                color: 0x8B5CF6,
                hoist: true,
                mentionable: false,
                permissions: 8,
                position: 3,
            }],
            channels: vec![
                channel("20", "general", ChannelType::Text, Some(("30", "Info"))),
                ChannelSnapshot {
                    bitrate: Some(64_000),
                    user_limit: Some(10),
                    overwrites: vec![OverwriteSnapshot {
                        kind: OVERWRITE_ROLE.to_owned(),
                        id: "10".to_owned(),
                        name: "Admin".to_owned(),
                        allow: Permissions::VIEW_CHANNEL.bits(),
                        deny: Permissions::SEND_MESSAGES.bits(),
                    }],
                    ..channel("21", "Lounge", ChannelType::Voice, Some(("30", "Info")))
                },
            ],
        };
        let json = serde_json::to_string(&snapshot).expect("serialize");
        let parsed: GuildSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, snapshot);
    }

    #[test]
    fn only_manageable_kinds_are_restored() {
        assert!(is_restorable_kind(ChannelType::Text));
        assert!(is_restorable_kind(ChannelType::Voice));
        assert!(is_restorable_kind(ChannelType::Category));
        assert!(is_restorable_kind(ChannelType::News));
        assert!(is_restorable_kind(ChannelType::Stage));
        assert!(is_restorable_kind(ChannelType::Forum));
        assert!(!is_restorable_kind(ChannelType::PublicThread));
        assert!(!is_restorable_kind(ChannelType::PrivateThread));
        assert!(!is_restorable_kind(ChannelType::Private));
    }

    #[test]
    fn plan_matches_by_name_and_kind_and_orders_categories_first() {
        let snapshot = vec![
            channel("1", "general", ChannelType::Text, None),
            channel("2", "rules", ChannelType::Text, Some(("9", "Info"))),
            channel("3", "Info", ChannelType::Category, None),
            channel("4", "Lounge", ChannelType::Voice, None),
            channel("5", "General", ChannelType::Voice, None),
            channel("6", "dup", ChannelType::Text, None),
            channel("7", "dup", ChannelType::Text, None),
            ChannelSnapshot {
                id: "8".to_owned(),
                ..channel("8", "thread", ChannelType::PublicThread, None)
            },
        ];
        let existing = [
            ExistingChannel {
                id: ChannelId::new(50),
                name: "General",
                kind: ChannelType::Text,
            },
            ExistingChannel {
                id: ChannelId::new(51),
                name: "DUP",
                kind: ChannelType::Text,
            },
        ];

        let plan = plan_channels(&snapshot, &existing);
        assert_eq!(plan.skipped, 1);
        assert_eq!(plan.update.len(), 2);
        assert!(plan
            .update
            .iter()
            .any(|item| item.snapshot.id == "1" && item.existing_id == ChannelId::new(50)));
        assert!(plan
            .update
            .iter()
            .any(|item| item.snapshot.id == "6" && item.existing_id == ChannelId::new(51)));
        // Category "Info" is created before its child "rules".
        let create_ids: Vec<&str> = plan.create.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(create_ids, vec!["3", "2", "4", "5", "7"]);
    }

    #[test]
    fn overwrite_mapping_resolves_roles_everyone_and_members() {
        let everyone = RoleId::new(99);
        let mut role_ids = HashMap::new();
        role_ids.insert(normalize_name("Admin"), RoleId::new(7));

        let overwrites = vec![
            OverwriteSnapshot {
                kind: OVERWRITE_ROLE.to_owned(),
                id: "1".to_owned(),
                name: "admin".to_owned(),
                allow: Permissions::VIEW_CHANNEL.bits(),
                deny: 0,
            },
            OverwriteSnapshot {
                kind: OVERWRITE_ROLE.to_owned(),
                id: "99".to_owned(),
                name: "@everyone".to_owned(),
                allow: 0,
                deny: Permissions::SEND_MESSAGES.bits(),
            },
            OverwriteSnapshot {
                kind: OVERWRITE_ROLE.to_owned(),
                id: "2".to_owned(),
                name: "Ghost".to_owned(),
                allow: 0,
                deny: 0,
            },
            OverwriteSnapshot {
                kind: OVERWRITE_MEMBER.to_owned(),
                id: "42".to_owned(),
                name: String::new(),
                allow: Permissions::SEND_MESSAGES.bits(),
                deny: 0,
            },
            OverwriteSnapshot {
                kind: OVERWRITE_MEMBER.to_owned(),
                id: "0".to_owned(),
                name: String::new(),
                allow: 0,
                deny: 0,
            },
            OverwriteSnapshot {
                kind: "unknown".to_owned(),
                id: "3".to_owned(),
                name: String::new(),
                allow: 0,
                deny: 0,
            },
        ];

        let (mapped, skipped) = map_overwrites(&overwrites, everyone, &role_ids);
        assert_eq!(skipped, 3);
        assert_eq!(mapped.len(), 3);
        assert_eq!(
            mapped[0],
            PermissionOverwrite {
                allow: Permissions::VIEW_CHANNEL,
                deny: Permissions::from_bits_truncate(0),
                kind: PermissionOverwriteType::Role(RoleId::new(7)),
            }
        );
        assert_eq!(
            mapped[1],
            PermissionOverwrite {
                allow: Permissions::from_bits_truncate(0),
                deny: Permissions::SEND_MESSAGES,
                kind: PermissionOverwriteType::Role(everyone),
            }
        );
        assert_eq!(
            mapped[2],
            PermissionOverwrite {
                allow: Permissions::SEND_MESSAGES,
                deny: Permissions::from_bits_truncate(0),
                kind: PermissionOverwriteType::Member(UserId::new(42)),
            }
        );

        let known: HashSet<String> = HashSet::from(["admin".to_owned()]);
        assert_eq!(count_unresolved_overwrites(&overwrites, &known), 3);
    }
}
