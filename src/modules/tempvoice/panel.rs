//! Owner panel for temporary voice channels: embed, buttons, modals and interaction handling.

use poise::serenity_prelude as serenity;
use poise::serenity_prelude::Cache;
use serenity::{
    ActionRow, ActionRowComponent, ButtonStyle, ChannelId, ComponentInteraction, CreateActionRow,
    CreateButton, CreateEmbed, CreateEmbedFooter, CreateInputText, CreateInteractionResponse,
    CreateInteractionResponseMessage, CreateModal, GuildId, Http, InputTextStyle, ModalInteraction,
    UserId,
};
use sqlx::SqlitePool;

use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::{self, no_mentions};
use crate::db::models::TempVoiceChannel;
use crate::db::settings;
use crate::db::tempvoice as store;
use crate::modules::tempvoice::service::{self, MAX_USER_LIMIT};

/// Prefix shared by every Temp Voice button and modal custom id.
pub const PREFIX: &str = "rexion:tv:";
/// Custom id of the text input inside the rename modal.
pub const RENAME_INPUT_ID: &str = "value";
/// Custom id of the text input inside the user-limit modal.
pub const LIMIT_INPUT_ID: &str = "value";

/// Actions carried by Temp Voice panel custom ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    Lock,
    Hide,
    Rename,
    Limit,
    Claim,
    Delete,
    RenameModal,
    LimitModal,
}

impl PanelAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            PanelAction::Lock => "lock",
            PanelAction::Hide => "hide",
            PanelAction::Rename => "rename",
            PanelAction::Limit => "limit",
            PanelAction::Claim => "claim",
            PanelAction::Delete => "delete",
            PanelAction::RenameModal => "rename_modal",
            PanelAction::LimitModal => "limit_modal",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "lock" => Some(PanelAction::Lock),
            "hide" => Some(PanelAction::Hide),
            "rename" => Some(PanelAction::Rename),
            "limit" => Some(PanelAction::Limit),
            "claim" => Some(PanelAction::Claim),
            "delete" => Some(PanelAction::Delete),
            "rename_modal" => Some(PanelAction::RenameModal),
            "limit_modal" => Some(PanelAction::LimitModal),
            _ => None,
        }
    }
}

/// Builds the custom id for a panel action on a specific channel.
pub fn custom_id(action: PanelAction, channel_id: ChannelId) -> String {
    format!("{PREFIX}{}:{}", action.as_str(), channel_id.get())
}

/// Parses a Temp Voice custom id. Returns `None` for anything else or malformed ids.
pub fn parse_custom_id(raw: &str) -> Option<(PanelAction, ChannelId)> {
    let rest = raw.strip_prefix(PREFIX)?;
    let (action_raw, id_raw) = rest.split_once(':')?;
    let action = PanelAction::parse(action_raw)?;
    let id = id_raw.parse::<u64>().ok()?;
    Some((action, ChannelId::new(id)))
}

/// Embed shown on the owner panel inside a temporary channel's text chat.
pub fn panel_embed(
    owner_id: UserId,
    locked: bool,
    hidden: bool,
    members: u32,
    user_limit: u32,
) -> CreateEmbed {
    let users = if user_limit == 0 {
        format!("{members} (no limit)")
    } else {
        format!("{members} / {user_limit}")
    };
    CreateEmbed::new()
        .title("Temporary voice controls")
        .color(responder::COLOR_BRAND)
        .description(format!(
            "**Owner:** <@{}>\nUse the buttons below to manage this channel.",
            owner_id.get()
        ))
        .field("Locked", if locked { "Yes" } else { "No" }, true)
        .field("Hidden", if hidden { "Yes" } else { "No" }, true)
        .field("Users", users, true)
        .footer(CreateEmbedFooter::new(
            "This channel is removed automatically once everyone leaves.",
        ))
}

/// Buttons attached to the owner panel. Labels and styles reflect the current lock/hide state.
pub fn panel_components(channel_id: ChannelId, locked: bool, hidden: bool) -> Vec<CreateActionRow> {
    let lock_button = {
        let button = CreateButton::new(custom_id(PanelAction::Lock, channel_id));
        if locked {
            button.style(ButtonStyle::Success).label("Unlock")
        } else {
            button.style(ButtonStyle::Secondary).label("Lock")
        }
    };
    let hide_button = {
        let button = CreateButton::new(custom_id(PanelAction::Hide, channel_id));
        if hidden {
            button.style(ButtonStyle::Success).label("Reveal")
        } else {
            button.style(ButtonStyle::Secondary).label("Hide")
        }
    };
    let rename_button = CreateButton::new(custom_id(PanelAction::Rename, channel_id))
        .style(ButtonStyle::Secondary)
        .label("Rename");
    let limit_button = CreateButton::new(custom_id(PanelAction::Limit, channel_id))
        .style(ButtonStyle::Secondary)
        .label("Set limit");
    let claim_button = CreateButton::new(custom_id(PanelAction::Claim, channel_id))
        .style(ButtonStyle::Primary)
        .label("Claim");
    let delete_button = CreateButton::new(custom_id(PanelAction::Delete, channel_id))
        .style(ButtonStyle::Danger)
        .label("Delete");

    vec![
        CreateActionRow::Buttons(vec![lock_button, hide_button, rename_button, limit_button]),
        CreateActionRow::Buttons(vec![claim_button, delete_button]),
    ]
}

async fn load_row(
    pool: &SqlitePool,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> Result<Option<TempVoiceChannel>, BotError> {
    let row = store::get_channel(pool, &channel_id.get().to_string()).await?;
    Ok(row.filter(|row| row.guild_id == guild_id.get().to_string()))
}

fn is_owner(row: &TempVoiceChannel, actor: UserId) -> bool {
    row.owner() == Some(actor)
}

fn input_value(components: &[ActionRow], custom_id: &str) -> Option<String> {
    components.iter().find_map(|row| {
        row.components.iter().find_map(|component| match component {
            ActionRowComponent::InputText(input) if input.custom_id == custom_id => {
                input.value.clone()
            }
            _ => None,
        })
    })
}

fn current_channel_name(cache: &Cache, guild_id: GuildId, channel_id: ChannelId) -> String {
    cache
        .guild(guild_id)
        .and_then(|guild| {
            guild
                .channels
                .get(&channel_id)
                .map(|channel| channel.name.clone())
        })
        .unwrap_or_else(|| "Voice channel".to_owned())
}

/// Handles every Temp Voice button click. Always answers the interaction ephemerally.
pub async fn handle_component(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    component: &ComponentInteraction,
) -> Result<(), BotError> {
    let Some((action, channel_id)) = parse_custom_id(&component.data.custom_id) else {
        return Ok(());
    };
    let Some(guild_id) = component.guild_id else {
        return respond_component(
            http,
            component,
            "Temporary voice controls only work inside a server.",
        )
        .await;
    };
    if !settings::is_module_enabled(pool, guild_id, Module::TempVoice).await? {
        return respond_component(
            http,
            component,
            "The Temp Voice module is disabled on this server.",
        )
        .await;
    }
    let actor = component
        .member
        .as_ref()
        .map(|member| member.user.id)
        .unwrap_or(component.user.id);

    let Some(row) = load_row(pool, guild_id, channel_id).await? else {
        return respond_component(
            http,
            component,
            "This voice channel is not managed by Temp Voice anymore.",
        )
        .await;
    };

    match action {
        PanelAction::Lock => {
            if !is_owner(&row, actor) {
                return respond_component(http, component, OWNER_ONLY).await;
            }
            let target = !row.is_locked();
            let result = service::set_locked(http, cache, pool, guild_id, &row, target)
                .await
                .map(|_| {
                    if target {
                        "Channel locked. New members cannot connect."
                    } else {
                        "Channel unlocked. Everyone can connect again."
                    }
                });
            finish_component(http, component, result).await
        }
        PanelAction::Hide => {
            if !is_owner(&row, actor) {
                return respond_component(http, component, OWNER_ONLY).await;
            }
            let target = !row.is_hidden();
            let result = service::set_hidden(http, cache, pool, guild_id, &row, target)
                .await
                .map(|_| {
                    if target {
                        "Channel hidden from non-members."
                    } else {
                        "Channel is visible to everyone again."
                    }
                });
            finish_component(http, component, result).await
        }
        PanelAction::Rename => {
            if !is_owner(&row, actor) {
                return respond_component(http, component, OWNER_ONLY).await;
            }
            let current = current_channel_name(cache, guild_id, channel_id);
            let input =
                CreateInputText::new(InputTextStyle::Short, "Channel name", RENAME_INPUT_ID)
                    .value(current)
                    .min_length(1)
                    .max_length(100);
            let modal = CreateModal::new(
                custom_id(PanelAction::RenameModal, channel_id),
                "Rename channel",
            )
            .components(vec![CreateActionRow::InputText(input)]);
            component
                .create_response(http, CreateInteractionResponse::Modal(modal))
                .await?;
            Ok(())
        }
        PanelAction::Limit => {
            if !is_owner(&row, actor) {
                return respond_component(http, component, OWNER_ONLY).await;
            }
            let input =
                CreateInputText::new(InputTextStyle::Short, "User limit (0-99)", LIMIT_INPUT_ID)
                    .value(row.user_limit.to_string())
                    .placeholder("0 removes the limit")
                    .min_length(1)
                    .max_length(2);
            let modal = CreateModal::new(
                custom_id(PanelAction::LimitModal, channel_id),
                "Set user limit",
            )
            .components(vec![CreateActionRow::InputText(input)]);
            component
                .create_response(http, CreateInteractionResponse::Modal(modal))
                .await?;
            Ok(())
        }
        PanelAction::Claim => {
            let result = service::claim_channel(http, cache, pool, guild_id, &row, actor)
                .await
                .map(|_| "You now own this channel.");
            finish_component(http, component, result).await
        }
        PanelAction::Delete => {
            if !is_owner(&row, actor) {
                return respond_component(http, component, OWNER_ONLY).await;
            }
            respond_component(http, component, "Channel deleted.").await?;
            service::delete_temp_channel(http, pool, channel_id).await?;
            Ok(())
        }
        PanelAction::RenameModal | PanelAction::LimitModal => {
            respond_component(http, component, "Open the form from the panel buttons.").await
        }
    }
}

/// Handles submissions of the rename and user-limit modals.
pub async fn handle_modal(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    modal: &ModalInteraction,
) -> Result<(), BotError> {
    let Some((action, channel_id)) = parse_custom_id(&modal.data.custom_id) else {
        return Ok(());
    };
    if !matches!(action, PanelAction::RenameModal | PanelAction::LimitModal) {
        return Ok(());
    }
    let Some(guild_id) = modal.guild_id else {
        return respond_modal(
            http,
            modal,
            "Temporary voice controls only work inside a server.",
        )
        .await;
    };
    if !settings::is_module_enabled(pool, guild_id, Module::TempVoice).await? {
        return respond_modal(
            http,
            modal,
            "The Temp Voice module is disabled on this server.",
        )
        .await;
    }
    let actor = modal
        .member
        .as_ref()
        .map(|member| member.user.id)
        .unwrap_or(modal.user.id);

    let Some(row) = load_row(pool, guild_id, channel_id).await? else {
        return respond_modal(
            http,
            modal,
            "This voice channel is not managed by Temp Voice anymore.",
        )
        .await;
    };
    if !is_owner(&row, actor) {
        return respond_modal(http, modal, OWNER_ONLY).await;
    }

    match action {
        PanelAction::RenameModal => {
            let Some(value) = input_value(&modal.data.components, RENAME_INPUT_ID) else {
                return respond_modal(http, modal, "The channel name is missing.").await;
            };
            let result = service::rename_channel(http, cache, pool, guild_id, &row, &value)
                .await
                .map(|_| "Channel renamed.");
            finish_modal(http, modal, result).await
        }
        PanelAction::LimitModal => {
            let Some(value) = input_value(&modal.data.components, LIMIT_INPUT_ID) else {
                return respond_modal(http, modal, "The user limit is missing.").await;
            };
            let parsed = value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|limit| *limit <= u32::from(MAX_USER_LIMIT));
            let Some(limit) = parsed.and_then(|limit| u8::try_from(limit).ok()) else {
                return respond_modal(
                    http,
                    modal,
                    "Enter a whole number between 0 and 99. Use 0 for no limit.",
                )
                .await;
            };
            let message = if limit == 0 {
                "User limit removed."
            } else {
                "User limit updated."
            };
            let result = service::set_user_limit(http, cache, pool, guild_id, &row, limit)
                .await
                .map(|_| message);
            finish_modal(http, modal, result).await
        }
        _ => Ok(()),
    }
}

const OWNER_ONLY: &str = "Only the channel owner can use these controls.";
const FAILED: &str =
    "That action could not be completed. Check my channel permissions and try again.";

async fn finish_component(
    http: &Http,
    component: &ComponentInteraction,
    result: Result<&'static str, BotError>,
) -> Result<(), BotError> {
    match result {
        Ok(text) => respond_component(http, component, text).await,
        Err(BotError::Denied(message) | BotError::Usage(message) | BotError::NotFound(message)) => {
            respond_component(http, component, &message).await
        }
        Err(error) => {
            tracing::warn!(%error, "tempvoice: panel action failed");
            respond_component(http, component, FAILED).await
        }
    }
}

async fn finish_modal(
    http: &Http,
    modal: &ModalInteraction,
    result: Result<&'static str, BotError>,
) -> Result<(), BotError> {
    match result {
        Ok(text) => respond_modal(http, modal, text).await,
        Err(BotError::Denied(message) | BotError::Usage(message) | BotError::NotFound(message)) => {
            respond_modal(http, modal, &message).await
        }
        Err(error) => {
            tracing::warn!(%error, "tempvoice: modal action failed");
            respond_modal(http, modal, FAILED).await
        }
    }
}

async fn respond_component(
    http: &Http,
    component: &ComponentInteraction,
    text: &str,
) -> Result<(), BotError> {
    let response = CreateInteractionResponse::Message(
        CreateInteractionResponseMessage::new()
            .content(text)
            .ephemeral(true)
            .allowed_mentions(no_mentions()),
    );
    component.create_response(http, response).await?;
    Ok(())
}

async fn respond_modal(http: &Http, modal: &ModalInteraction, text: &str) -> Result<(), BotError> {
    let response = CreateInteractionResponse::Message(
        CreateInteractionResponseMessage::new()
            .content(text)
            .ephemeral(true)
            .allowed_mentions(no_mentions()),
    );
    modal.create_response(http, response).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_ids_round_trip() {
        let channel = ChannelId::new(55);
        for action in [
            PanelAction::Lock,
            PanelAction::Hide,
            PanelAction::Rename,
            PanelAction::Limit,
            PanelAction::Claim,
            PanelAction::Delete,
            PanelAction::RenameModal,
            PanelAction::LimitModal,
        ] {
            let raw = custom_id(action, channel);
            assert_eq!(parse_custom_id(&raw), Some((action, channel)), "{raw}");
        }
        assert_eq!(custom_id(PanelAction::Lock, channel), "rexion:tv:lock:55");
    }

    #[test]
    fn foreign_and_malformed_ids_are_ignored() {
        assert_eq!(parse_custom_id("rexion:tv:"), None);
        assert_eq!(parse_custom_id("rexion:tv:lock"), None);
        assert_eq!(parse_custom_id("rexion:tv:lock:abc"), None);
        assert_eq!(parse_custom_id("rexion:tv:lock:55:extra"), None);
        assert_eq!(parse_custom_id("rexion:tv:nope:55"), None);
        assert_eq!(parse_custom_id("rexion:verify:55"), None);
        assert_eq!(parse_custom_id("other:tv:lock:55"), None);
    }

    #[test]
    fn panel_embed_reflects_state() {
        let embed = panel_embed(UserId::new(9), true, false, 2, 5);
        let debug = format!("{embed:?}");
        assert!(debug.contains("Temporary voice controls"));
        assert!(debug.contains("9"));
        assert!(debug.contains("2 / 5"));
        assert!(debug.contains("Locked"));

        let unlocked = format!("{:?}", panel_embed(UserId::new(9), false, true, 1, 0));
        assert!(unlocked.contains("no limit"));
        assert!(unlocked.contains("Hidden"));
    }

    #[test]
    fn panel_components_switch_labels_with_state() {
        let channel = ChannelId::new(55);
        let open = format!("{:?}", panel_components(channel, false, false));
        assert!(open.contains("Lock"));
        assert!(open.contains("Hide"));
        assert!(open.contains("Rename"));
        assert!(open.contains("Set limit"));
        assert!(open.contains("Claim"));
        assert!(open.contains("Delete"));
        assert!(open.contains("rexion:tv:lock:55"));

        let closed = format!("{:?}", panel_components(channel, true, true));
        assert!(closed.contains("Unlock"));
        assert!(closed.contains("Reveal"));
    }
}
