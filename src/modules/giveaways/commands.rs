//! Slash commands for Giveaways: `/giveaway start|end|cancel|reroll|list`.

use poise::serenity_prelude as serenity;
use serenity::{GuildChannel, GuildId, Role, UserId};
use sqlx::SqlitePool;

use crate::core::duration::parse_duration;
use crate::core::permissions::guild_id_of;
use crate::core::responder;
use crate::db::giveaways as store;
use crate::db::models::Giveaway;
use crate::modules::giveaways::service::{
    self, StartOptions, MAX_GIVEAWAY_DAYS, MAX_GIVEAWAY_SECS, MIN_GIVEAWAY_SECS,
};
use crate::modules::messages::service::is_sendable_channel;
use crate::{Context, Error};

/// Start, end, cancel and reroll giveaways
#[poise::command(
    slash_command,
    guild_only,
    rename = "giveaway",
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD",
    subcommands(
        "giveaway_start",
        "giveaway_end",
        "giveaway_cancel",
        "giveaway_reroll",
        "giveaway_list"
    )
)]
pub async fn giveaway_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Start a new giveaway
#[poise::command(
    slash_command,
    guild_only,
    rename = "start",
    required_permissions = "MANAGE_GUILD",
    required_bot_permissions = "SEND_MESSAGES | EMBED_LINKS"
)]
#[allow(clippy::too_many_arguments)]
pub async fn giveaway_start(
    ctx: Context<'_>,
    #[description = "Prize members can win"]
    #[max_length = 100]
    prize: String,
    #[description = "How long the giveaway runs, e.g. 30m, 2h, 1d"]
    #[max_length = 32]
    duration: String,
    #[description = "Channel to post the giveaway in (defaults to this channel)"] channel: Option<
        GuildChannel,
    >,
    #[description = "Number of winners (1-20, default 1)"]
    #[min = 1]
    #[max = 20]
    winners: Option<i64>,
    #[description = "Extra text shown under the prize"]
    #[max_length = 1000]
    description: Option<String>,
    #[description = "Role members must have to enter"] required_role: Option<Role>,
    #[description = "Minimum Discord account age in days to enter (0-365)"]
    #[min = 0]
    #[max = 365]
    min_account_age_days: Option<i64>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let parsed = parse_duration(&duration).map_err(|error| {
        Error::Usage(format!(
            "Invalid duration: {error}. Try `10m`, `2h` or `1d`."
        ))
    })?;
    let duration_secs = parsed.num_seconds();
    if !(MIN_GIVEAWAY_SECS..=MAX_GIVEAWAY_SECS).contains(&duration_secs) {
        return Err(Error::Usage(format!(
            "The duration must be between {MIN_GIVEAWAY_SECS} seconds and {MAX_GIVEAWAY_DAYS} days."
        )));
    }

    let (channel_id, channel_kind) = match channel.as_ref() {
        Some(channel) => (channel.id, channel.kind),
        None => {
            let current = ctx.guild_channel().await.ok_or_else(|| {
                Error::Usage(
                    "I could not resolve this channel. Pick one with the channel option."
                        .to_owned(),
                )
            })?;
            (current.id, current.kind)
        }
    };
    if !is_sendable_channel(channel_kind) {
        return Err(Error::Usage(
            "Giveaways can only be posted in text, announcement, voice, stage or thread channels."
                .to_owned(),
        ));
    }
    if let Some(role) = required_role.as_ref() {
        if role.id.get() == guild_id.get() {
            return Err(Error::Usage(
                "The @everyone role cannot be required. Pick a specific role.".to_owned(),
            ));
        }
    }

    let options = StartOptions {
        guild_id,
        channel_id,
        host_id: ctx.author().id,
        prize,
        description,
        duration_secs,
        winners_count: winners.unwrap_or(1),
        required_role_id: required_role.as_ref().map(|role| role.id),
        min_account_age_days: min_account_age_days.unwrap_or(0),
    };

    ctx.defer_ephemeral().await?;
    let started = service::start_giveaway(ctx.http(), &ctx.data().pool, options).await?;
    let ends_unix = started.ends_at.timestamp();
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Giveaway started",
            format!(
                "**ID:** `#{}`\n**Prize:** {}\n**Channel:** <#{}>\n**Winners:** {}\n**Ends:** <t:{}:R> (<t:{}:f>)",
                started.giveaway.id,
                started.giveaway.prize,
                channel_id,
                started.giveaway.winners_count,
                ends_unix,
                ends_unix
            ),
        ),
    )
    .await
}

/// End a giveaway now and draw its winners
#[poise::command(
    slash_command,
    guild_only,
    rename = "end",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn giveaway_end(
    ctx: Context<'_>,
    #[description = "Giveaway ID shown by /giveaway list"] id: i64,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let giveaway = require_giveaway(pool, guild_id, id).await?;
    if giveaway.is_cancelled() {
        return Err(Error::Usage(format!("Giveaway `#{id}` was cancelled.")));
    }
    let was_active = giveaway.is_active();
    ctx.defer_ephemeral().await?;
    let Some(result) = service::finalize_giveaway(ctx.http(), pool, id).await? else {
        return Err(Error::NotFound(format!(
            "Giveaway `#{id}` no longer exists."
        )));
    };
    let title = if was_active {
        "Giveaway ended"
    } else {
        "Giveaway already ended"
    };
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            title,
            format!(
                "**{}** — Winners: {}",
                result.giveaway.prize,
                winners_text(&result.winners)
            ),
        ),
    )
    .await
}

/// Cancel an active giveaway without drawing winners
#[poise::command(
    slash_command,
    guild_only,
    rename = "cancel",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn giveaway_cancel(
    ctx: Context<'_>,
    #[description = "Giveaway ID shown by /giveaway list"] id: i64,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let _ = require_giveaway(pool, guild_id, id).await?;
    ctx.defer_ephemeral().await?;
    let giveaway = service::cancel(ctx.http(), pool, id).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Giveaway cancelled",
            format!(
                "**{}** (`#{id}`) was cancelled. No winners were drawn.",
                giveaway.prize
            ),
        ),
    )
    .await
}

/// Draw new winners for an ended giveaway
#[poise::command(
    slash_command,
    guild_only,
    rename = "reroll",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn giveaway_reroll(
    ctx: Context<'_>,
    #[description = "Giveaway ID shown by /giveaway list"] id: i64,
    #[description = "How many winners to draw (defaults to the current winner count)"]
    #[min = 1]
    #[max = 20]
    count: Option<i64>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let _ = require_giveaway(pool, guild_id, id).await?;
    ctx.defer_ephemeral().await?;
    let result = service::reroll(ctx.http(), pool, id, count).await?;
    responder::reply_ephemeral(
        ctx,
        responder::ok_embed(
            "Giveaway rerolled",
            format!(
                "**{}** — New winners: {}",
                result.giveaway.prize,
                winners_text(&result.winners)
            ),
        ),
    )
    .await
}

/// List active and recent giveaways
#[poise::command(
    slash_command,
    guild_only,
    rename = "list",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn giveaway_list(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let active = store::list_active(pool, guild_id).await?;
    let recent = store::list_recent(pool, guild_id, 10).await?;

    let active_text = if active.is_empty() {
        "No active giveaways. Start one with `/giveaway start`.".to_owned()
    } else {
        active
            .iter()
            .map(active_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut embed = responder::embed(
        "Giveaways",
        "Active and recent giveaways on this server.",
        responder::COLOR_BRAND,
    )
    .field(format!("Active ({})", active.len()), active_text, false);

    let finished: Vec<&Giveaway> = recent
        .iter()
        .filter(|row| !row.is_active())
        .take(5)
        .collect();
    if !finished.is_empty() {
        let text = finished
            .iter()
            .map(|row| recent_line(row))
            .collect::<Vec<_>>()
            .join("\n");
        embed = embed.field("Recently finished", text, false);
    }
    responder::reply_ephemeral(ctx, embed).await
}

async fn require_giveaway(
    pool: &SqlitePool,
    guild_id: GuildId,
    id: i64,
) -> Result<Giveaway, Error> {
    store::get_in_guild(pool, guild_id, id)
        .await?
        .ok_or_else(|| {
            Error::NotFound(format!(
                "No giveaway with ID `#{id}` exists on this server."
            ))
        })
}

fn winners_text(winners: &[UserId]) -> String {
    if winners.is_empty() {
        "No valid entries".to_owned()
    } else {
        winners
            .iter()
            .map(|id| format!("<@{id}>"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn active_line(giveaway: &Giveaway) -> String {
    let ends = giveaway
        .ends_at_ts()
        .map(|ends| format!("<t:{}:R>", ends.timestamp()))
        .unwrap_or_else(|| "unknown".to_owned());
    format!(
        "`#{}` · **{}** · <#{}> · {ends} · {} winner(s)",
        giveaway.id, giveaway.prize, giveaway.channel_id, giveaway.winners_count
    )
}

fn recent_line(giveaway: &Giveaway) -> String {
    let status = if giveaway.is_cancelled() {
        "cancelled"
    } else if giveaway.is_ended() {
        "ended"
    } else {
        "active"
    };
    format!("`#{}` · **{}** · {status}", giveaway.id, giveaway.prize)
}
