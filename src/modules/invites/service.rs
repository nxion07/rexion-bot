//! Invite tracker runtime: snapshotting guild invites, attributing each join to the invite
//! whose use count grew, and closing the loop when members leave.

use poise::serenity_prelude as serenity;
use serenity::model::event::{InviteCreateEvent, InviteDeleteEvent};
use serenity::{CreateMessage, GuildId, Http, Member, RichInvite, UserId};
use sqlx::SqlitePool;

use crate::core::duration::now_db;
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder;
use crate::db::invites as store;
use crate::db::models::InviteSnapshot;
use crate::db::settings;

/// Builds one snapshot row from the pieces Discord gives us for an invite.
pub fn snapshot_entry(
    guild_id: GuildId,
    code: &str,
    inviter_id: String,
    uses: u64,
    max_uses: u8,
    observed_at: &str,
) -> InviteSnapshot {
    InviteSnapshot {
        guild_id: guild_id.get().to_string(),
        code: code.to_owned(),
        inviter_id,
        uses: i64::try_from(uses).unwrap_or(i64::MAX),
        max_uses: i64::from(max_uses),
        observed_at: observed_at.to_owned(),
    }
}

/// Converts the invite list returned by Discord into sorted snapshot rows.
pub fn snapshot_from_invites(
    guild_id: GuildId,
    invites: &[RichInvite],
    observed_at: &str,
) -> Vec<InviteSnapshot> {
    let mut snapshots: Vec<InviteSnapshot> = invites
        .iter()
        .map(|invite| {
            snapshot_entry(
                guild_id,
                &invite.code,
                invite
                    .inviter
                    .as_ref()
                    .map(|user| user.id.get().to_string())
                    .unwrap_or_default(),
                invite.uses,
                invite.max_uses,
                observed_at,
            )
        })
        .collect();
    snapshots.sort_by(|left, right| left.code.cmp(&right.code));
    snapshots
}

/// Picks the invite whose use count grew the most between two snapshots.
///
/// An invite that was not in `old` is treated as having started at zero uses. Ties are broken by
/// the lexicographically smallest invite code so the result is deterministic.
pub fn find_used_invite<'a>(
    old: &[InviteSnapshot],
    current: &'a [InviteSnapshot],
) -> Option<&'a InviteSnapshot> {
    let mut best: Option<(&'a InviteSnapshot, i64)> = None;
    for invite in current {
        let previous = old
            .iter()
            .find(|row| row.code == invite.code)
            .map(|row| row.uses)
            .unwrap_or(0);
        let delta = invite.uses.saturating_sub(previous);
        if delta <= 0 {
            continue;
        }
        best = match best {
            None => Some((invite, delta)),
            Some((best_invite, best_delta)) => {
                let better =
                    delta > best_delta || (delta == best_delta && invite.code < best_invite.code);
                if better {
                    Some((invite, delta))
                } else {
                    Some((best_invite, best_delta))
                }
            }
        };
    }
    best.map(|(invite, _)| invite)
}

/// Attributes a new member to the invite that was just used and refreshes the snapshot.
pub async fn handle_member_join(
    http: &Http,
    pool: &SqlitePool,
    member: &Member,
) -> Result<(), BotError> {
    let guild_id = member.guild_id;
    if member.user.bot {
        return Ok(());
    }
    if !settings::is_module_enabled(pool, guild_id, Module::Invites).await? {
        return Ok(());
    }

    let invites = http.get_guild_invites(guild_id).await?;
    let observed = now_db();
    let current = snapshot_from_invites(guild_id, &invites, &observed);
    let previous = store::list_invite_snapshots(pool, guild_id).await?;
    let used = find_used_invite(&previous, &current).cloned();
    store::replace_invite_snapshots(pool, guild_id, &current).await?;

    if let Some(invite) = used {
        let member_id = member.user.id.get().to_string();
        // Vanity invites have no inviter and nobody can invite themselves.
        if !invite.inviter_id.is_empty() && invite.inviter_id != member_id {
            store::record_invite_join(
                pool,
                guild_id,
                &member_id,
                &invite.inviter_id,
                &invite.code,
                &observed,
            )
            .await?;
            announce_join(http, pool, guild_id, member.user.id, &invite.inviter_id).await?;
        }
    }
    Ok(())
}

/// Formats the public join line posted after an attributed join.
pub fn format_join_message(member_id: UserId, inviter_id: UserId, invites: i64) -> String {
    let noun = if invites == 1 { "invite" } else { "invites" };
    format!(
        "<@{}> has been invited by <@{}> and has now {invites} {noun}.",
        member_id.get(),
        inviter_id.get()
    )
}

/// Posts the join line to the guild's join log channel when one is configured.
/// Announcement failures are logged and never undo the stored attribution.
async fn announce_join(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    member_id: UserId,
    inviter_id: &str,
) -> Result<(), BotError> {
    let guild_settings = settings::get_guild_settings(pool, guild_id).await?;
    let Some(channel_id) = guild_settings.join_log_channel else {
        return Ok(());
    };
    let Ok(inviter) = inviter_id.parse::<u64>().map(UserId::new) else {
        return Ok(());
    };
    let invites = store::get_invite_stat(pool, guild_id, inviter_id)
        .await?
        .map(|stat| stat.current())
        .unwrap_or(0);
    let message = CreateMessage::new()
        .content(format_join_message(member_id, inviter, invites))
        .allowed_mentions(responder::no_mentions());
    if let Err(error) = channel_id.send_message(http, message).await {
        tracing::warn!(
            %error,
            guild_id = guild_id.get(),
            channel_id = channel_id.get(),
            "invites: join announcement failed"
        );
    }
    Ok(())
}

/// Closes the member's active invited join and records the leave against the inviter.
pub async fn handle_member_remove(
    pool: &SqlitePool,
    guild_id: GuildId,
    user_id: UserId,
) -> Result<(), BotError> {
    if !settings::is_module_enabled(pool, guild_id, Module::Invites).await? {
        return Ok(());
    }
    store::record_invite_leave(pool, guild_id, &user_id.get().to_string()).await?;
    Ok(())
}

/// Records a freshly created invite in the snapshot so its first use is attributed correctly.
pub async fn handle_invite_create(
    pool: &SqlitePool,
    event: &InviteCreateEvent,
) -> Result<(), BotError> {
    let Some(guild_id) = event.guild_id else {
        return Ok(());
    };
    if !settings::is_module_enabled(pool, guild_id, Module::Invites).await? {
        return Ok(());
    }
    let snapshot = snapshot_entry(
        guild_id,
        &event.code,
        event
            .inviter
            .as_ref()
            .map(|user| user.id.get().to_string())
            .unwrap_or_default(),
        event.uses,
        event.max_uses,
        &now_db(),
    );
    store::upsert_invite_snapshot(pool, &snapshot).await?;
    Ok(())
}

/// Drops a deleted invite from the snapshot.
pub async fn handle_invite_delete(
    pool: &SqlitePool,
    event: &InviteDeleteEvent,
) -> Result<(), BotError> {
    let Some(guild_id) = event.guild_id else {
        return Ok(());
    };
    store::remove_invite_snapshot(pool, guild_id, &event.code).await?;
    Ok(())
}

/// Replaces the stored snapshot with the guild's current invite list.
pub async fn refresh_snapshot(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<(), BotError> {
    if !settings::is_module_enabled(pool, guild_id, Module::Invites).await? {
        return Ok(());
    }
    let invites = http.get_guild_invites(guild_id).await?;
    let current = snapshot_from_invites(guild_id, &invites, &now_db());
    store::replace_invite_snapshots(pool, guild_id, &current).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(code: &str, uses: i64) -> InviteSnapshot {
        InviteSnapshot {
            guild_id: "1".to_owned(),
            code: code.to_owned(),
            inviter_id: "42".to_owned(),
            uses,
            max_uses: 0,
            observed_at: String::new(),
        }
    }

    #[test]
    fn snapshot_entry_copies_fields() {
        let entry = snapshot_entry(GuildId::new(7), "abc", "99".to_owned(), 4, 10, "t0");
        assert_eq!(entry.guild_id, "7");
        assert_eq!(entry.code, "abc");
        assert_eq!(entry.inviter_id, "99");
        assert_eq!(entry.uses, 4);
        assert_eq!(entry.max_uses, 10);
        assert_eq!(entry.observed_at, "t0");
    }

    #[test]
    fn used_invite_is_the_one_whose_uses_grew() {
        let old = vec![snap("aaa", 3), snap("bbb", 1), snap("ccc", 0)];
        // Nothing changed.
        assert!(find_used_invite(&old, &old.clone()).is_none());
        // One invite grew by one use.
        let current = vec![snap("aaa", 3), snap("bbb", 2), snap("ccc", 0)];
        assert_eq!(
            find_used_invite(&old, &current).map(|row| row.code.as_str()),
            Some("bbb")
        );
        // Several grew: the largest delta wins even if another code is smaller.
        let current = vec![snap("aaa", 4), snap("bbb", 3), snap("ccc", 0)];
        assert_eq!(
            find_used_invite(&old, &current).map(|row| row.code.as_str()),
            Some("bbb")
        );
        // A decrease is never treated as a use.
        let current = vec![snap("aaa", 2), snap("bbb", 1), snap("ccc", 0)];
        assert!(find_used_invite(&old, &current).is_none());
    }

    #[test]
    fn used_invite_ties_break_on_code_and_handles_new_codes() {
        let old = vec![snap("zzz", 5), snap("mmm", 5)];
        let current = vec![snap("zzz", 6), snap("mmm", 6)];
        assert_eq!(
            find_used_invite(&old, &current).map(|row| row.code.as_str()),
            Some("mmm")
        );

        // A brand-new invite that already has one use is treated as delta 1.
        let old = vec![snap("aaa", 0)];
        let current = vec![snap("aaa", 0), snap("new", 1)];
        assert_eq!(
            find_used_invite(&old, &current).map(|row| row.code.as_str()),
            Some("new")
        );

        // An empty current list (all invites gone) yields nothing.
        assert!(find_used_invite(&old, &[]).is_none());
        // An empty old list attributes to whichever current invite has uses.
        let fresh = vec![snap("aaa", 2), snap("bbb", 1)];
        assert_eq!(
            find_used_invite(&[], &fresh).map(|row| row.code.as_str()),
            Some("aaa")
        );
    }

    #[test]
    fn join_message_matches_expected_line() {
        assert_eq!(
            format_join_message(UserId::new(100), UserId::new(200), 17),
            "<@100> has been invited by <@200> and has now 17 invites."
        );
        assert_eq!(
            format_join_message(UserId::new(100), UserId::new(200), 1),
            "<@100> has been invited by <@200> and has now 1 invite."
        );
    }
}
