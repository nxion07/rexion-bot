//! Slash commands for Temp Voice: `/tempvoice …` server setup and `/voice …` owner controls.

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, ChannelType, CreateChannel, GuildChannel};

use crate::core::permissions::guild_id_of;
use crate::core::responder;
use crate::db::models::TempVoiceChannel;
use crate::db::tempvoice as store;
use crate::modules::tempvoice::service::{self, MAX_USER_LIMIT};
use crate::{Context, Error};

const DEFAULT_HUB_NAME: &str = "Join to Create";
const HUB_CREATE_REASON: &str = "Temp voice: hub channel created";

/// Configure Temp Voice for this server
#[poise::command(
    slash_command,
    rename = "tempvoice",
    guild_only,
    subcommand_required,
    default_member_permissions = "MANAGE_GUILD",
    subcommands("tempvoice_setup", "tempvoice_disable", "tempvoice_status")
)]
pub async fn tempvoice_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Manage your temporary voice channel
#[poise::command(
    slash_command,
    rename = "voice",
    guild_only,
    subcommand_required,
    subcommands(
        "voice_lock",
        "voice_unlock",
        "voice_hide",
        "voice_show",
        "voice_rename",
        "voice_limit",
        "voice_delete",
        "voice_claim",
        "voice_info"
    )
)]
pub async fn voice_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Server setup: /tempvoice …
// ---------------------------------------------------------------------------------------------

/// Set up the join-to-create hub and channel defaults
#[poise::command(
    slash_command,
    guild_only,
    rename = "setup",
    required_permissions = "MANAGE_GUILD",
    required_bot_permissions = "MANAGE_CHANNELS | MANAGE_ROLES | MOVE_MEMBERS"
)]
pub async fn tempvoice_setup(
    ctx: Context<'_>,
    #[description = "Existing voice channel members join to create a channel (omit to create one)"]
    hub: Option<GuildChannel>,
    #[description = "Category new temporary channels are created in (defaults to the hub's)"]
    category: Option<GuildChannel>,
    #[description = "Channel name template; {user} becomes the member's display name"]
    #[max_length = 80]
    name_template: Option<String>,
    #[description = "Default user limit for new channels, 0 for no limit (0-99)"]
    #[min = 0]
    #[max = 99]
    user_limit: Option<u8>,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if let Some(channel) = hub.as_ref() {
        if channel.kind != ChannelType::Voice {
            return Err(Error::Usage("The hub must be a voice channel.".to_owned()));
        }
    }
    if let Some(channel) = category.as_ref() {
        if channel.kind != ChannelType::Category {
            return Err(Error::Usage(
                "The category option must be a channel category.".to_owned(),
            ));
        }
    }
    if let Some(limit) = user_limit {
        if limit > MAX_USER_LIMIT {
            return Err(Error::Usage(format!(
                "User limit must be between 0 and {MAX_USER_LIMIT}."
            )));
        }
    }

    let pool = &ctx.data().pool;
    let mut config = store::get_settings(pool, guild_id).await?;
    let template = match name_template.as_deref() {
        Some(raw) => service::validate_name_template(raw)?,
        None => config.name_template.clone(),
    };
    let limit = match user_limit {
        Some(limit) => i64::from(limit),
        None => config.user_limit.clamp(0, i64::from(MAX_USER_LIMIT)),
    };

    let requested_category: Option<ChannelId> = category.as_ref().map(|channel| channel.id);
    let hub_parent: Option<ChannelId> = match hub.as_ref() {
        Some(channel) => channel.parent_id,
        None => config
            .creator_channel()
            .and_then(|hub_id| {
                ctx.cache()
                    .guild(guild_id)
                    .and_then(|guild| guild.channels.get(&hub_id).map(|c| c.parent_id))
            })
            .flatten(),
    };

    ctx.defer_ephemeral().await?;

    let hub_id = match hub.as_ref() {
        Some(channel) => channel.id,
        None => {
            let existing = config.creator_channel().filter(|hub_id| {
                ctx.cache()
                    .guild(guild_id)
                    .and_then(|guild| {
                        guild
                            .channels
                            .get(hub_id)
                            .map(|channel| channel.kind == ChannelType::Voice)
                    })
                    .unwrap_or(false)
            });
            match existing {
                Some(existing) => existing,
                None => {
                    let mut builder = CreateChannel::new(DEFAULT_HUB_NAME).kind(ChannelType::Voice);
                    if let Some(category_id) = requested_category {
                        builder = builder.category(category_id);
                    }
                    let created = ctx
                        .http()
                        .create_channel(guild_id, &builder, Some(HUB_CREATE_REASON))
                        .await?;
                    created.id
                }
            }
        }
    };

    let resolved_category = requested_category.or(hub_parent);
    config.creator_channel_id = Some(hub_id.get().to_string());
    config.category_id = resolved_category.map(|id| id.get().to_string());
    config.name_template = template.clone();
    config.user_limit = limit;
    store::save_settings(pool, &config).await?;

    let category_label = resolved_category
        .map(|id| format!("<#{id}>"))
        .unwrap_or_else(|| "Hub's category".to_owned());
    let limit_label = if limit == 0 {
        "No limit".to_owned()
    } else {
        limit.to_string()
    };
    let embed = responder::embed(
        "Temp Voice configured",
        format!(
            "Members who join <#{hub_id}> get their own temporary voice channel and a control panel in its text chat. Channels are deleted automatically once they are empty."
        ),
        responder::COLOR_OK,
    )
    .field("Hub channel", format!("<#{hub_id}>"), true)
    .field("Category", category_label, true)
    .field("Name template", format!("`{template}`"), false)
    .field("Default user limit", limit_label, true)
    .field("Owner panel", "Lock, Hide, Rename, Set limit, Claim, Delete", false)
    .footer(serenity::CreateEmbedFooter::new(
        "Owner controls also work with /voice. The hub needs Manage Channels, Manage Roles and Move Members for me.",
    ));
    responder::reply_ephemeral(ctx, embed).await
}

/// Remove Temp Voice configuration and delete its temporary channels
#[poise::command(
    slash_command,
    guild_only,
    rename = "disable",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn tempvoice_disable(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let removed = service::disable_guild(ctx.http(), &ctx.data().pool, guild_id).await?;
    let detail = if removed == 0 {
        "Temp Voice is off. No active temporary channels were found. The hub voice channel itself was left in place."
            .to_owned()
    } else {
        format!(
            "Temp Voice is off. Deleted {removed} temporary channel(s). The hub voice channel itself was left in place."
        )
    };
    responder::reply_ephemeral(ctx, responder::ok_embed("Temp Voice disabled", detail)).await
}

/// Show the Temp Voice configuration and active channel count
#[poise::command(
    slash_command,
    guild_only,
    rename = "status",
    required_permissions = "MANAGE_GUILD"
)]
pub async fn tempvoice_status(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let pool = &ctx.data().pool;
    let config = store::get_settings(pool, guild_id).await?;
    let Some(hub_id) = config.creator_channel() else {
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Temp Voice",
                "Not configured. Run `/tempvoice setup` to create or pick a hub channel.",
            ),
        )
        .await;
    };
    let active = store::list_active(pool, guild_id).await?;
    let category = config
        .category()
        .map(|id| format!("<#{id}>"))
        .unwrap_or_else(|| "Hub's category".to_owned());
    let limit = if config.user_limit <= 0 {
        "No limit".to_owned()
    } else {
        config.user_limit.to_string()
    };
    let mut embed = responder::embed(
        "Temp Voice",
        "Members who join the hub receive their own temporary channel and owner panel.",
        responder::COLOR_BRAND,
    )
    .field("Hub channel", format!("<#{hub_id}>"), true)
    .field("Category", category, true)
    .field(
        "Name template",
        format!("`{}`", config.name_template),
        false,
    )
    .field("Default user limit", limit, true)
    .field("Active channels", active.len().to_string(), true);
    if let Some(owned) = active
        .iter()
        .find(|row| row.owner() == Some(ctx.author().id))
    {
        if let Some(channel_id) = owned.channel() {
            embed = embed.field("Your channel", format!("<#{channel_id}>"), false);
        }
    }
    responder::reply_ephemeral(ctx, embed).await
}

// ---------------------------------------------------------------------------------------------
// Owner controls: /voice …
// ---------------------------------------------------------------------------------------------

/// Resolves the invoking member's tracked channel and ensures it still exists on Discord.
async fn owned_for(
    ctx: Context<'_>,
    guild_id: serenity::GuildId,
) -> Result<TempVoiceChannel, Error> {
    let pool = &ctx.data().pool;
    let row = service::owned_channel(pool, guild_id, ctx.author().id).await?;
    let live = match row.channel() {
        Some(channel_id) => ctx
            .cache()
            .guild(guild_id)
            .map(|guild| {
                guild
                    .channels
                    .get(&channel_id)
                    .map(|channel| channel.kind == ChannelType::Voice)
                    .unwrap_or(false)
            })
            .unwrap_or(false),
        None => false,
    };
    if !live {
        let _ = store::delete_channel(pool, &row.channel_id).await;
        return Err(Error::NotFound(
            "Your temporary voice channel no longer exists.".to_owned(),
        ));
    }
    Ok(row)
}

async fn finish(ctx: Context<'_>, title: &str, detail: String) -> Result<(), Error> {
    responder::reply_ephemeral(ctx, responder::ok_embed(title, detail)).await
}

/// Lock your temporary channel so new members cannot connect
#[poise::command(slash_command, guild_only, rename = "lock")]
pub async fn voice_lock(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let updated = service::set_locked(
        ctx.http(),
        ctx.cache(),
        &ctx.data().pool,
        guild_id,
        &row,
        true,
    )
    .await?;
    finish(
        ctx,
        "Channel locked",
        format!(
            "<#{}> is locked. New members cannot connect.",
            updated.channel_id
        ),
    )
    .await
}

/// Unlock your temporary channel so everyone can connect again
#[poise::command(slash_command, guild_only, rename = "unlock")]
pub async fn voice_unlock(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let updated = service::set_locked(
        ctx.http(),
        ctx.cache(),
        &ctx.data().pool,
        guild_id,
        &row,
        false,
    )
    .await?;
    finish(
        ctx,
        "Channel unlocked",
        format!(
            "<#{}> is unlocked. Everyone can connect again.",
            updated.channel_id
        ),
    )
    .await
}

/// Hide your temporary channel from members who are not connected
#[poise::command(slash_command, guild_only, rename = "hide")]
pub async fn voice_hide(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let updated = service::set_hidden(
        ctx.http(),
        ctx.cache(),
        &ctx.data().pool,
        guild_id,
        &row,
        true,
    )
    .await?;
    finish(
        ctx,
        "Channel hidden",
        format!("<#{}> is now hidden from non-members.", updated.channel_id),
    )
    .await
}

/// Show your hidden temporary channel again
#[poise::command(slash_command, guild_only, rename = "show")]
pub async fn voice_show(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let updated = service::set_hidden(
        ctx.http(),
        ctx.cache(),
        &ctx.data().pool,
        guild_id,
        &row,
        false,
    )
    .await?;
    finish(
        ctx,
        "Channel visible",
        format!("<#{}> is visible to everyone again.", updated.channel_id),
    )
    .await
}

/// Rename your temporary channel
#[poise::command(slash_command, guild_only, rename = "rename")]
pub async fn voice_rename(
    ctx: Context<'_>,
    #[description = "New channel name"]
    #[max_length = 100]
    name: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let cleaned = service::rename_channel(
        ctx.http(),
        ctx.cache(),
        &ctx.data().pool,
        guild_id,
        &row,
        &name,
    )
    .await?;
    finish(
        ctx,
        "Channel renamed",
        format!("<#{}> was renamed.", cleaned.channel_id),
    )
    .await
}

/// Set the user limit on your temporary channel (0 removes it)
#[poise::command(slash_command, guild_only, rename = "limit")]
pub async fn voice_limit(
    ctx: Context<'_>,
    #[description = "Maximum connected users, 0 for no limit (0-99)"]
    #[min = 0]
    #[max = 99]
    limit: u8,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let updated = service::set_user_limit(
        ctx.http(),
        ctx.cache(),
        &ctx.data().pool,
        guild_id,
        &row,
        limit,
    )
    .await?;
    let detail = if limit == 0 {
        format!("<#{}> no longer has a user limit.", updated.channel_id)
    } else {
        format!("<#{}> now allows up to {limit} users.", updated.channel_id)
    };
    finish(ctx, "User limit updated", detail).await
}

/// Delete your temporary channel immediately
#[poise::command(slash_command, guild_only, rename = "delete")]
pub async fn voice_delete(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    let Some(channel_id) = row.channel() else {
        return Err(Error::NotFound(
            "Your temporary voice channel no longer exists.".to_owned(),
        ));
    };
    ctx.defer_ephemeral().await?;
    service::delete_temp_channel(ctx.http(), &ctx.data().pool, channel_id).await?;
    finish(
        ctx,
        "Channel deleted",
        "Your temporary channel was removed.".to_owned(),
    )
    .await
}

/// Claim the temporary channel you are connected to after its owner left
#[poise::command(slash_command, guild_only, rename = "claim")]
pub async fn voice_claim(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let pool = &ctx.data().pool;
    let author = ctx.author().id;

    let connected = ctx.cache().guild(guild_id).and_then(|guild| {
        guild
            .voice_states
            .get(&author)
            .and_then(|state| state.channel_id)
    });
    let Some(channel_id) = connected else {
        return Err(Error::Usage(
            "Join the temporary voice channel you want to claim first.".to_owned(),
        ));
    };
    let row = store::get_channel(pool, &channel_id.get().to_string())
        .await?
        .filter(|row| row.guild_id == guild_id.get().to_string())
        .ok_or_else(|| {
            Error::NotFound("You are not connected to a temporary voice channel.".to_owned())
        })?;

    ctx.defer_ephemeral().await?;
    let updated =
        service::claim_channel(ctx.http(), ctx.cache(), pool, guild_id, &row, author).await?;
    finish(
        ctx,
        "Channel claimed",
        format!("You now own <#{}>.", updated.channel_id),
    )
    .await
}

/// Show details about your temporary channel
#[poise::command(slash_command, guild_only, rename = "info")]
pub async fn voice_info(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let row = owned_for(ctx, guild_id).await?;
    ctx.defer_ephemeral().await?;
    let Some(channel_id) = row.channel() else {
        return Err(Error::NotFound(
            "Your temporary voice channel no longer exists.".to_owned(),
        ));
    };
    let (name, members) = {
        let Some(guild) = ctx.cache().guild(guild_id) else {
            return Err(Error::Other(
                "The server is not cached yet; try again in a moment.".to_owned(),
            ));
        };
        let name = guild
            .channels
            .get(&channel_id)
            .map(|channel| channel.name.clone())
            .unwrap_or_else(|| "Voice channel".to_owned());
        let members = guild
            .voice_states
            .values()
            .filter(|state| state.channel_id == Some(channel_id))
            .count();
        (name, members)
    };
    let limit = if row.user_limit <= 0 {
        "No limit".to_owned()
    } else {
        row.user_limit.to_string()
    };
    let embed = responder::embed(
        "Temporary voice channel",
        format!("<#{channel_id}> · **{name}**"),
        responder::COLOR_BRAND,
    )
    .field("Locked", if row.is_locked() { "Yes" } else { "No" }, true)
    .field("Hidden", if row.is_hidden() { "Yes" } else { "No" }, true)
    .field("Connected", members.to_string(), true)
    .field("User limit", limit, true);
    responder::reply_ephemeral(ctx, embed).await
}
