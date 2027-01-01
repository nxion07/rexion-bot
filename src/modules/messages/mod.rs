//! Custom messages module: saved embeds, auto-responses, prefix custom commands and
//! scheduled announcements.

pub mod commands;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::scheduler::TaskRegistry;

/// Top-level commands owned by this module.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![
        commands::embed_command(),
        commands::messages_command(),
        commands::autoresponse_command(),
        commands::customcmd_command(),
        commands::announce_command(),
    ]
}

/// Adds the announcement task handler to the scheduler registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    service::register_tasks(registry)
}
