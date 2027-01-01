//! Giveaway panel: embed builders, entry button custom ids and the entry button handler.

use chrono::Utc;
use poise::serenity_prelude as serenity;
use serenity::{
    ButtonStyle, ComponentInteraction, CreateActionRow, CreateButton, CreateEmbed,
    CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage, Http, RoleId,
    UserId,
};
use sqlx::SqlitePool;

use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::{self, no_mentions};
use crate::db::giveaways as store;
use crate::db::models::Giveaway;
use crate::db::settings;
use crate::modules::giveaways::service;

/// Prefix shared by every giveaway panel custom id.
pub const PREFIX: &str = "rexion:gw:";
const ACTION_ENTER: &str = "enter";

/// Custom id of the active giveaway entry button.
pub fn enter_custom_id(giveaway_id: i64) -> String {
    format!("{PREFIX}{ACTION_ENTER}:{giveaway_id}")
}

/// Parses a giveaway panel custom id into the giveaway id. Returns `None` for anything else.
pub fn parse_custom_id(raw: &str) -> Option<i64> {
    let rest = raw.strip_prefix(PREFIX)?;
    let (action, id_raw) = rest.split_once(':')?;
    if action != ACTION_ENTER {
        return None;
    }
    id_raw.parse::<i64>().ok().filter(|id| *id > 0)
}

fn host_mention(giveaway: &Giveaway) -> String {
    giveaway
        .host()
        .map(|id| format!("<@{id}>"))
        .unwrap_or_else(|| "Unknown".to_owned())
}

/// Human-readable list of entry requirements for the panel embed.
pub fn requirements_text(giveaway: &Giveaway) -> String {
    let mut lines = Vec::new();
    if let Some(role) = giveaway.required_role() {
        lines.push(format!("**Role:** <@&{}>", role.get()));
    }
    if giveaway.min_account_age_days > 0 {
        let unit = if giveaway.min_account_age_days == 1 {
            "day"
        } else {
            "days"
        };
        lines.push(format!(
            "**Account age:** at least {} {unit}",
            giveaway.min_account_age_days
        ));
    }
    if lines.is_empty() {
        "None — anyone in the server can enter.".to_owned()
    } else {
        lines.join("\n")
    }
}

/// Embed shown on the panel while a giveaway is active.
pub fn active_embed(giveaway: &Giveaway) -> CreateEmbed {
    let description = if giveaway.description.trim().is_empty() {
        "Click **Enter Giveaway** below for a chance to win.".to_owned()
    } else {
        format!(
            "{}\n\nClick **Enter Giveaway** below for a chance to win.",
            giveaway.description.trim()
        )
    };
    let mut embed = CreateEmbed::new()
        .title(format!("🎉 {}", giveaway.prize))
        .description(description)
        .color(responder::COLOR_BRAND)
        .field("Host", host_mention(giveaway), true)
        .field("Winners", giveaway.winners_count.to_string(), true);
    if let Some(ends_at) = giveaway.ends_at_ts() {
        embed = embed.field(
            "Ends",
            format!(
                "<t:{}:R>\n<t:{}:f>",
                ends_at.timestamp(),
                ends_at.timestamp()
            ),
            false,
        );
    }
    embed
        .field("Requirements", requirements_text(giveaway), false)
        .footer(CreateEmbedFooter::new(format!("Giveaway #{}", giveaway.id)))
}

/// Embed shown on the panel once a giveaway has ended or been rerolled.
pub fn ended_embed(giveaway: &Giveaway, winners: &[UserId], rerolled: bool) -> CreateEmbed {
    let suffix = if rerolled { "Rerolled" } else { "Ended" };
    let winners_text = if winners.is_empty() {
        "No valid entries — no winners were drawn.".to_owned()
    } else {
        winners
            .iter()
            .map(|id| format!("<@{id}>"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut embed = CreateEmbed::new()
        .title(format!("🎉 {} — {suffix}", giveaway.prize))
        .color(responder::COLOR_OK)
        .field("Winners", winners_text, false)
        .field("Host", host_mention(giveaway), true)
        .field("Winners drawn", winners.len().to_string(), true);
    let description = giveaway.description.trim();
    if !description.is_empty() {
        embed = embed.description(description);
    }
    embed
}

/// Embed shown on the panel after a giveaway is cancelled.
pub fn cancelled_embed(giveaway: &Giveaway) -> CreateEmbed {
    let description = if giveaway.description.trim().is_empty() {
        "This giveaway was cancelled by a server manager.".to_owned()
    } else {
        format!(
            "{}\n\nThis giveaway was cancelled by a server manager.",
            giveaway.description.trim()
        )
    };
    CreateEmbed::new()
        .title(format!("🚫 {} — Cancelled", giveaway.prize))
        .description(description)
        .color(responder::COLOR_ERROR)
        .field("Host", host_mention(giveaway), true)
        .footer(CreateEmbedFooter::new(format!("Giveaway #{}", giveaway.id)))
}

/// Message content posted when a giveaway ends or is rerolled. Only winners may be mentioned.
pub fn winner_announcement(giveaway: &Giveaway, winners: &[UserId], rerolled: bool) -> String {
    if winners.is_empty() {
        return format!(
            "🎉 **{}** has ended, but there were no valid entries, so no winners were drawn.",
            giveaway.prize
        );
    }
    let mentions = winners
        .iter()
        .map(|id| format!("<@{id}>"))
        .collect::<Vec<_>>()
        .join(", ");
    if rerolled {
        format!(
            "🎉 **{}** — the winners have been rerolled: {mentions}",
            giveaway.prize
        )
    } else {
        format!("🎉 **{}** has ended! Winners: {mentions}", giveaway.prize)
    }
}

/// Entry button attached to an active giveaway panel.
pub fn active_components(giveaway_id: i64) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![CreateButton::new(
        enter_custom_id(giveaway_id),
    )
    .style(ButtonStyle::Primary)
    .label("Enter Giveaway")])]
}

/// Disabled button shown on an ended giveaway panel.
pub fn ended_components(giveaway_id: i64) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![CreateButton::new(
        enter_custom_id(giveaway_id),
    )
    .style(ButtonStyle::Secondary)
    .label("Giveaway ended")
    .disabled(true)])]
}

/// Disabled button shown on a cancelled giveaway panel.
pub fn cancelled_components(giveaway_id: i64) -> Vec<CreateActionRow> {
    vec![CreateActionRow::Buttons(vec![CreateButton::new(
        enter_custom_id(giveaway_id),
    )
    .style(ButtonStyle::Secondary)
    .label("Giveaway cancelled")
    .disabled(true)])]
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

/// Handles the entry button on giveaway panels. Always answers the interaction ephemerally.
pub async fn handle_component(
    http: &Http,
    pool: &SqlitePool,
    component: &ComponentInteraction,
) -> Result<(), BotError> {
    let Some(giveaway_id) = parse_custom_id(&component.data.custom_id) else {
        return Ok(());
    };
    let Some(guild_id) = component.guild_id else {
        return respond_component(http, component, "Giveaways only work inside a server.").await;
    };
    if !settings::is_module_enabled(pool, guild_id, Module::Giveaways).await? {
        return respond_component(
            http,
            component,
            "The Giveaways module is disabled on this server.",
        )
        .await;
    }
    let Some(giveaway) = store::get_in_guild(pool, guild_id, giveaway_id).await? else {
        return respond_component(http, component, "This giveaway no longer exists.").await;
    };

    let user_id = component.user.id;
    let roles: Vec<RoleId> = match component.member.as_ref() {
        Some(member) => member.roles.clone(),
        None => match http.get_member(guild_id, user_id).await {
            Ok(member) => member.roles,
            Err(error) => {
                tracing::warn!(
                    %error,
                    giveaway_id,
                    user_id = user_id.get(),
                    "giveaways: could not resolve member roles"
                );
                return respond_component(
                    http,
                    component,
                    "I could not check your roles. Try again in a moment.",
                )
                .await;
            }
        },
    };

    if let Err(rejection) =
        service::check_entry_requirements(&giveaway, user_id, &roles, Utc::now())
    {
        return respond_component(http, component, rejection.message()).await;
    }

    if !store::add_entry(pool, giveaway_id, guild_id, user_id).await? {
        return respond_component(
            http,
            component,
            "You have already entered this giveaway. Good luck!",
        )
        .await;
    }
    let count = store::count_entries(pool, giveaway_id).await?;
    let text = format!(
        "You're in! You are entry **#{count}** for **{}**.",
        giveaway.prize
    );
    respond_component(http, component, &text).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::duration::to_db;
    use chrono::TimeDelta;
    use serde_json::Value;

    fn sample_giveaway() -> Giveaway {
        Giveaway {
            id: 42,
            guild_id: "1".to_owned(),
            channel_id: "100".to_owned(),
            message_id: Some("200".to_owned()),
            host_id: "900".to_owned(),
            prize: "Nitro".to_owned(),
            description: "One month".to_owned(),
            winners_count: 2,
            required_role_id: Some("555".to_owned()),
            min_account_age_days: 7,
            ends_at: to_db(Utc::now() + TimeDelta::days(2)),
            status: "active".to_owned(),
            task_id: Some(9),
            announced: 0,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn embed_json(embed: CreateEmbed) -> Value {
        serde_json::to_value(embed).expect("embed json")
    }

    #[test]
    fn custom_ids_round_trip_and_reject_junk() {
        assert_eq!(enter_custom_id(42), "rexion:gw:enter:42");
        assert_eq!(parse_custom_id("rexion:gw:enter:42"), Some(42));
        assert_eq!(parse_custom_id("rexion:gw:enter:0"), None);
        assert_eq!(parse_custom_id("rexion:gw:enter:-3"), None);
        assert_eq!(parse_custom_id("rexion:gw:enter:abc"), None);
        assert_eq!(parse_custom_id("rexion:gw:leave:42"), None);
        assert_eq!(parse_custom_id("rexion:tv:lock:42"), None);
        assert_eq!(parse_custom_id("rexion:gw:enter:"), None);
        assert_eq!(parse_custom_id("rexion:gw:enter"), None);
    }

    #[test]
    fn active_embed_shows_requirements_and_end_time() {
        let giveaway = sample_giveaway();
        let json = embed_json(active_embed(&giveaway));
        assert_eq!(json["title"], "🎉 Nitro");
        let fields = json["fields"].as_array().expect("fields");
        let names: Vec<&str> = fields
            .iter()
            .map(|field| field["name"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(names, vec!["Host", "Winners", "Ends", "Requirements"]);
        assert_eq!(fields[0]["value"], "<@900>");
        assert_eq!(fields[1]["value"], "2");
        assert_eq!(
            fields[3]["value"],
            "**Role:** <@&555>\n**Account age:** at least 7 days"
        );
    }

    #[test]
    fn requirement_text_handles_open_and_single_day() {
        let mut giveaway = sample_giveaway();
        giveaway.required_role_id = None;
        giveaway.min_account_age_days = 0;
        assert!(requirements_text(&giveaway).starts_with("None"));
        giveaway.min_account_age_days = 1;
        assert_eq!(
            requirements_text(&giveaway),
            "**Account age:** at least 1 day"
        );
    }

    #[test]
    fn ended_and_cancelled_embeds_reflect_state() {
        let giveaway = sample_giveaway();
        let ended = embed_json(ended_embed(
            &giveaway,
            &[UserId::new(10), UserId::new(11)],
            false,
        ));
        assert_eq!(ended["title"], "🎉 Nitro — Ended");
        assert_eq!(ended["fields"][0]["value"], "<@10>\n<@11>");
        assert_eq!(ended["fields"][1]["value"], "<@900>");

        let empty = embed_json(ended_embed(&giveaway, &[], true));
        assert_eq!(empty["title"], "🎉 Nitro — Rerolled");
        assert!(empty["fields"][0]["value"]
            .as_str()
            .unwrap_or_default()
            .contains("No valid entries"));

        let cancelled = embed_json(cancelled_embed(&giveaway));
        assert_eq!(cancelled["title"], "🚫 Nitro — Cancelled");
        assert!(cancelled["description"]
            .as_str()
            .unwrap_or_default()
            .contains("cancelled"));
    }

    #[test]
    fn announcements_mention_only_the_drawn_winners() {
        let giveaway = sample_giveaway();
        let text = winner_announcement(&giveaway, &[UserId::new(10), UserId::new(11)], false);
        assert!(text.contains("<@10>, <@11>"));
        let rerolled = winner_announcement(&giveaway, &[UserId::new(12)], true);
        assert!(rerolled.contains("rerolled"));
        assert!(rerolled.contains("<@12>"));
        let none = winner_announcement(&giveaway, &[], false);
        assert!(none.contains("no winners were drawn"));
    }

    #[test]
    fn components_switch_between_active_and_disabled() {
        let active = serde_json::to_value(active_components(42)).expect("components json");
        let button = &active[0]["components"][0];
        assert_eq!(button["custom_id"], "rexion:gw:enter:42");
        assert_eq!(button["label"], "Enter Giveaway");
        assert_eq!(button["style"], 1);
        assert_eq!(button["disabled"], false);

        for (components, label) in [
            (ended_components(42), "Giveaway ended"),
            (cancelled_components(42), "Giveaway cancelled"),
        ] {
            let json = serde_json::to_value(components).expect("components json");
            let button = &json[0]["components"][0];
            assert_eq!(button["custom_id"], "rexion:gw:enter:42");
            assert_eq!(button["label"], label);
            assert_eq!(button["disabled"], true);
        }
    }
}
