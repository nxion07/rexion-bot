//! Slash-command surface and module gating.

pub mod automod;
pub mod autorole;
pub mod config_cmd;
pub mod general;
pub mod giveaways;
pub mod greetings;
pub mod invites;
pub mod messages;
pub mod moderation;
pub mod music;
pub mod security;
pub mod tempvoice;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::scheduler::TaskRegistry;
use crate::db::settings;
use crate::Context;

/// All top-level slash commands, in the order shown by `/help`.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    let mut commands = vec![config_cmd::config(), general::help(), general::ping()];
    commands.extend(moderation::commands());
    commands.extend(automod::commands());
    commands.extend(messages::commands());
    commands.extend(tempvoice::commands());
    commands.extend(music::commands());
    commands.extend(giveaways::commands());
    commands.extend(invites::commands());
    commands.extend(greetings::commands());
    commands.extend(autorole::commands());
    commands.extend(security::commands());
    commands
}

/// Task handlers registered with the scheduler.
///
/// Later phases attach their timed work here (giveaway ends, announcements, backup schedules,
/// raid unlocks).
pub fn task_registry() -> TaskRegistry {
    let registry = TaskRegistry::new();
    let registry = moderation::register_tasks(registry);
    let registry = automod::register_tasks(registry);
    let registry = messages::register_tasks(registry);
    let registry = giveaways::register_tasks(registry);
    security::register_tasks(registry)
}

/// Runs before every command: blocks commands whose module is disabled for this guild.
pub async fn command_check(ctx: Context<'_>) -> Result<bool, BotError> {
    let qualified_name = ctx.command().qualified_name.as_ref();
    let Some(module) = Module::for_command(qualified_name) else {
        return Ok(true);
    };
    let Some(guild_id) = ctx.guild_id() else {
        // `guild_only` on the command rejects this case separately.
        return Ok(true);
    };
    let enabled = settings::is_module_enabled(&ctx.data().pool, guild_id, module).await?;
    Ok(enabled)
}
