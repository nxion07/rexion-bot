//! Button verification panel: posting the panel, removing it and handling the Verify button.

use poise::serenity_prelude as serenity;
use serenity::{
    ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow, CreateButton, CreateEmbed,
    CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, GuildId, Http,
    RoleId,
};
use sqlx::SqlitePool;

use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::{self, no_mentions};
use crate::db::automod;
use crate::db::models::VerificationSettings;
use crate::db::settings;

/// Prefix of the Verify button custom id: `rexion:verify:<guild_id>`.
pub const VERIFY_PREFIX: &str = "rexion:verify:";

pub fn verify_custom_id(guild_id: GuildId) -> String {
    format!("{VERIFY_PREFIX}{}", guild_id.get())
}

/// Extracts the guild id from a Verify button custom id. Returns `None` for anything else.
pub fn parse_verify_custom_id(custom_id: &str) -> Option<GuildId> {
    custom_id
        .strip_prefix(VERIFY_PREFIX)?
        .parse::<u64>()
        .ok()
        .map(GuildId::new)
}

/// Embed shown on the verification panel.
pub fn panel_embed(role_id: RoleId) -> CreateEmbed {
    CreateEmbed::new()
        .title("Verification")
        .color(responder::COLOR_BRAND)
        .description(format!(
            "Click the **Verify** button below to confirm you are human and unlock the server.\n\nYou will receive the <@&{}> role.",
            role_id.get()
        ))
}

/// Action row holding the single Verify button.
pub fn panel_components(custom_id: &str) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![CreateButton::new(custom_id)
        .style(ButtonStyle::Success)
        .label("Verify")])]
}

/// Posts a fresh verification panel, replaces the stored configuration and returns it.
pub async fn post_panel(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
    channel_id: ChannelId,
    role_id: RoleId,
) -> Result<VerificationSettings, BotError> {
    let custom_id = verify_custom_id(guild_id);
    let message = CreateMessage::new()
        .embed(panel_embed(role_id))
        .components(panel_components(&custom_id))
        .allowed_mentions(no_mentions());
    let sent = channel_id.send_message(http, message).await?;

    let saved = VerificationSettings {
        guild_id: guild_id.get().to_string(),
        enabled: 1,
        role_id: Some(role_id.get().to_string()),
        channel_id: Some(channel_id.get().to_string()),
        message_id: Some(sent.id.get().to_string()),
        updated_at: String::new(),
    };
    automod::save_verification(pool, &saved).await?;
    Ok(saved)
}

/// Deletes the stored panel message if it still exists and clears the configuration.
/// Returns whether a panel was configured before.
pub async fn disable_panel(
    http: &Http,
    pool: &SqlitePool,
    guild_id: GuildId,
) -> Result<bool, BotError> {
    let existing = automod::get_verification(pool, guild_id).await?;
    let was_configured =
        existing.is_enabled() || existing.message().is_some() || existing.channel().is_some();

    if let (Some(channel), Some(message)) = (existing.channel(), existing.message()) {
        if let Err(error) = http.delete_message(channel, message, None).await {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                "verify: failed to delete the old verification panel"
            );
        }
    }

    let cleared = VerificationSettings {
        guild_id: guild_id.get().to_string(),
        enabled: 0,
        role_id: None,
        channel_id: None,
        message_id: None,
        updated_at: String::new(),
    };
    automod::save_verification(pool, &cleared).await?;
    Ok(was_configured)
}

/// Handles a Verify button click. Always answers the interaction ephemerally.
pub async fn handle_component(
    http: &Http,
    pool: &SqlitePool,
    interaction: &ComponentInteraction,
) -> Result<(), BotError> {
    let Some(expected_guild) = parse_verify_custom_id(&interaction.data.custom_id) else {
        return Ok(());
    };
    let Some(guild_id) = interaction.guild_id else {
        return respond(
            http,
            interaction,
            "Verification only works inside a server.",
        )
        .await;
    };
    if guild_id != expected_guild {
        return Ok(());
    }

    if !settings::is_module_enabled(pool, guild_id, Module::AutoMod).await? {
        return respond(
            http,
            interaction,
            "The AutoMod & Anti-Spam module is disabled on this server.",
        )
        .await;
    }

    let config = automod::get_verification(pool, guild_id).await?;
    let Some(role_id) = config.role().filter(|_| config.is_enabled()) else {
        return respond(
            http,
            interaction,
            "Verification is not set up on this server right now.",
        )
        .await;
    };
    let Some(member) = interaction.member.as_ref() else {
        return respond(
            http,
            interaction,
            "Verification only works inside a server.",
        )
        .await;
    };

    if member.roles.contains(&role_id) {
        return respond(http, interaction, "You already have the verified role.").await;
    }

    match member.add_role(http, role_id).await {
        Ok(()) => {
            respond(
                http,
                interaction,
                "You are verified. Welcome to the server!",
            )
            .await
        }
        Err(error) => {
            tracing::warn!(
                %error,
                guild_id = guild_id.get(),
                user_id = member.user.id.get(),
                role_id = role_id.get(),
                "verify: failed to assign the verified role"
            );
            respond(
                http,
                interaction,
                "I could not give you the role. Please ask a server manager to check my role position and permissions.",
            )
            .await
        }
    }
}

async fn respond(
    http: &Http,
    interaction: &ComponentInteraction,
    text: &str,
) -> Result<(), BotError> {
    let response = CreateInteractionResponse::Message(
        CreateInteractionResponseMessage::new()
            .content(text)
            .ephemeral(true)
            .allowed_mentions(no_mentions()),
    );
    interaction.create_response(http, response).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_id_round_trip() {
        let guild = GuildId::new(1_392_067_624_019_427_418);
        let custom_id = verify_custom_id(guild);
        assert_eq!(custom_id, "rexion:verify:1392067624019427418");
        assert_eq!(parse_verify_custom_id(&custom_id), Some(guild));
    }

    #[test]
    fn foreign_custom_ids_are_ignored() {
        assert_eq!(parse_verify_custom_id("rexion:verify:"), None);
        assert_eq!(parse_verify_custom_id("rexion:verify:abc"), None);
        assert_eq!(parse_verify_custom_id("rexion:verify:123:extra"), None);
        assert_eq!(parse_verify_custom_id("other:verify:123"), None);
        assert_eq!(parse_verify_custom_id("giveaway:join:123"), None);
    }

    #[test]
    fn panel_components_carry_the_custom_id() {
        let components = panel_components("rexion:verify:42");
        assert_eq!(components.len(), 1);
        let debug = format!("{components:?}");
        assert!(debug.contains("rexion:verify:42"));
        assert!(debug.contains("Verify"));
    }

    #[test]
    fn panel_embed_mentions_the_role() {
        let embed = panel_embed(RoleId::new(55));
        let debug = format!("{embed:?}");
        assert!(debug.contains("Verify"));
        assert!(debug.contains("55"));
    }
}
