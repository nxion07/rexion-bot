//! `/help` and `/ping` — always available, never gated by a module.

use std::time::Instant;

use chrono::TimeDelta;

use crate::core::duration::format_duration;
use crate::core::module::Module;
use crate::core::permissions::guild_id_of;
use crate::core::responder;
use crate::db::settings;
use crate::{Context, Error};

/// List every command and whether its module is enabled on this server
#[poise::command(slash_command, guild_only)]
pub async fn help(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;

    let guild_id = guild_id_of(ctx)?;
    let states = settings::module_states(&ctx.data().pool, guild_id).await?;
    let is_enabled = |module: Module| {
        states
            .iter()
            .any(|(candidate, enabled)| *candidate == module && *enabled)
    };

    let mut embed = responder::embed(
        "REXION Bot — Commands",
        "All commands are slash commands. Modules can be switched per server with `/config module`.",
        responder::COLOR_BRAND,
    );

    for command in &ctx.framework().options().commands {
        let Some(description) = command.description.as_deref() else {
            continue;
        };
        let status = match Module::for_command(&command.name) {
            Some(module) if is_enabled(module) => format!("enabled · {} module", module.as_str()),
            Some(module) => format!("disabled · {} module", module.as_str()),
            None => "always on".to_owned(),
        };
        let mut value = description.to_owned();
        if !command.subcommands.is_empty() {
            let subcommands = command
                .subcommands
                .iter()
                .map(|sub| format!("`{}`", sub.name))
                .collect::<Vec<_>>()
                .join(", ");
            value.push_str(&format!("\nSubcommands: {subcommands}"));
        }
        embed = embed.field(format!("/{}  ({status})", command.name), value, false);
    }

    responder::reply_ephemeral(ctx, embed).await
}

/// Show the REST round-trip time and how long the bot has been running
#[poise::command(slash_command, guild_only)]
pub async fn ping(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer_ephemeral().await?;

    let started = Instant::now();
    let me = ctx.serenity_context().http.get_current_user().await?;
    let rest_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let uptime = TimeDelta::from_std(ctx.data().started_at.elapsed()).unwrap_or_default();

    let embed = responder::ok_embed("Pong", format!("Signed in as **{}**.", me.name))
        .field("REST round-trip", format!("{rest_ms:.1} ms"), true)
        .field("Uptime", format_duration(uptime), true);

    responder::reply_ephemeral(ctx, embed).await
}
