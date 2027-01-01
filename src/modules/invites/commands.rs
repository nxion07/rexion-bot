//! Slash commands for the invite tracker: `/invites stats`, `/invites leaderboard`,
//! `/invites recent`.

use poise::serenity_prelude as serenity;
use serenity::{CreateEmbedFooter, User};

use crate::core::duration::parse_db;
use crate::core::permissions::guild_id_of;
use crate::core::responder;
use crate::db::invites as store;
use crate::db::models::InviteStat;
use crate::{Context, Error};

const MAX_ROWS: u8 = 25;
const DEFAULT_RECENT: u8 = 10;

/// Invite tracking: member stats, leaderboard and recent joins
#[poise::command(
    slash_command,
    rename = "invites",
    guild_only,
    subcommand_required,
    subcommands("invites_stats", "invites_leaderboard", "invites_recent")
)]
pub async fn invites_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Show how many members a user has invited
#[poise::command(slash_command, guild_only, rename = "stats")]
pub async fn invites_stats(
    ctx: Context<'_>,
    #[description = "Member to look up (defaults to you)"] user: Option<User>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let target = user
        .as_ref()
        .map(|member| member.id)
        .unwrap_or_else(|| ctx.author().id);
    ctx.defer_ephemeral().await?;

    let stat =
        store::get_invite_stat(&ctx.data().pool, guild_id, &target.get().to_string()).await?;
    let (joins, leaves) = stat
        .as_ref()
        .map(|row| (row.joins, row.leaves))
        .unwrap_or((0, 0));
    let current = (joins - leaves).max(0);
    let title = match user.as_ref() {
        Some(member) => format!("Invite stats · {}", member.name),
        None => "Invite stats · You".to_owned(),
    };
    let embed = responder::embed(
        title,
        format!(
            "<@{}> has invited **{joins}** member(s) to this server.",
            target.get()
        ),
        responder::COLOR_BRAND,
    )
    .field("Total joins", joins.to_string(), true)
    .field("Still here", current.to_string(), true)
    .field("Left", leaves.to_string(), true)
    .footer(CreateEmbedFooter::new(
        "Joins are attributed by comparing invite uses when a member joins.",
    ));
    responder::reply_ephemeral(ctx, embed).await
}

fn leaderboard_lines(rows: &[InviteStat]) -> String {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            format!(
                "**#{}** <@{}> — **{}** join(s) · {} still here · {} left",
                index + 1,
                row.user_id,
                row.joins,
                row.current(),
                row.leaves
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Show the top inviters on the server
#[poise::command(slash_command, guild_only, rename = "leaderboard")]
pub async fn invites_leaderboard(
    ctx: Context<'_>,
    #[description = "How many inviters to show (1-25, default 10)"]
    #[min = 1]
    #[max = 25]
    limit: Option<u8>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let limit = limit.unwrap_or(DEFAULT_RECENT).min(MAX_ROWS);
    ctx.defer().await?;

    let rows = store::invite_leaderboard(&ctx.data().pool, guild_id, i64::from(limit)).await?;
    let embed = if rows.is_empty() {
        responder::info_embed(
            "Invite leaderboard",
            "No invites have been tracked yet. Invite members with a server invite and they will show up here.",
        )
    } else {
        responder::embed(
            "Invite leaderboard",
            leaderboard_lines(&rows),
            responder::COLOR_BRAND,
        )
        .footer(CreateEmbedFooter::new(
            "Ranked by total joins, then fewest leaves.",
        ))
    };
    responder::reply_public(ctx, embed).await
}

fn recent_lines(rows: &[crate::db::models::InviteJoin]) -> String {
    rows.iter()
        .map(|row| {
            let when = parse_db(&row.joined_at)
                .map(|stamp| format!("<t:{}:R>", stamp.timestamp()))
                .unwrap_or_else(|_| row.joined_at.clone());
            let inviter = if row.inviter_id.is_empty() {
                "unknown".to_owned()
            } else {
                format!("<@{}>", row.inviter_id)
            };
            let state = if row.active != 0 {
                String::new()
            } else {
                " · left".to_owned()
            };
            format!(
                "{when} · <@{}> joined via `{}` (invited by {inviter}){state}",
                row.user_id, row.code
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Show the most recent attributed joins
#[poise::command(slash_command, guild_only, rename = "recent")]
pub async fn invites_recent(
    ctx: Context<'_>,
    #[description = "How many joins to show (1-25, default 10)"]
    #[min = 1]
    #[max = 25]
    count: Option<u8>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let count = count.unwrap_or(DEFAULT_RECENT).min(MAX_ROWS);
    ctx.defer_ephemeral().await?;

    let rows = store::recent_invite_joins(&ctx.data().pool, guild_id, i64::from(count)).await?;
    let embed = if rows.is_empty() {
        responder::info_embed("Recent invites", "No attributed joins recorded yet.")
    } else {
        responder::embed(
            "Recent invites",
            recent_lines(&rows),
            responder::COLOR_BRAND,
        )
    };
    responder::reply_ephemeral(ctx, embed).await
}
