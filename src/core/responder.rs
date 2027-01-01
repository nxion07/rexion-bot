//! Embed builders and reply helpers. Every outbound message clamps mentions.

use poise::serenity_prelude as serenity;
use poise::CreateReply;
use serenity::{CreateAllowedMentions, CreateEmbed};

use crate::{Context, Error};

pub const COLOR_BRAND: u32 = 0x8B5CF6;
pub const COLOR_OK: u32 = 0x22C55E;
pub const COLOR_ERROR: u32 = 0xEF4444;
pub const COLOR_WARN: u32 = 0xF59E0B;
pub const COLOR_INFO: u32 = 0x38BDF8;

/// Allowed mentions used on every message the bot sends: no pings unless a call site opts in.
pub fn no_mentions() -> CreateAllowedMentions {
    CreateAllowedMentions::new()
        .all_users(false)
        .all_roles(false)
        .everyone(false)
        .replied_user(false)
}

pub fn embed(title: impl Into<String>, description: impl Into<String>, color: u32) -> CreateEmbed {
    CreateEmbed::new()
        .title(title)
        .description(description)
        .color(color)
}

pub fn ok_embed(title: impl Into<String>, description: impl Into<String>) -> CreateEmbed {
    embed(title, description, COLOR_OK)
}

pub fn error_embed(title: impl Into<String>, description: impl Into<String>) -> CreateEmbed {
    embed(title, description, COLOR_ERROR)
}

pub fn warn_embed(title: impl Into<String>, description: impl Into<String>) -> CreateEmbed {
    embed(title, description, COLOR_WARN)
}

pub fn info_embed(title: impl Into<String>, description: impl Into<String>) -> CreateEmbed {
    embed(title, description, COLOR_INFO)
}

/// Sends an ephemeral reply. Works whether or not the interaction was deferred first.
pub async fn reply_ephemeral(ctx: Context<'_>, embed: CreateEmbed) -> Result<(), Error> {
    ctx.send(
        CreateReply::default()
            .embed(embed)
            .ephemeral(true)
            .allowed_mentions(no_mentions()),
    )
    .await?;
    Ok(())
}

/// Sends a public reply. Works whether or not the interaction was deferred first.
pub async fn reply_public(ctx: Context<'_>, embed: CreateEmbed) -> Result<(), Error> {
    ctx.send(
        CreateReply::default()
            .embed(embed)
            .allowed_mentions(no_mentions()),
    )
    .await?;
    Ok(())
}
