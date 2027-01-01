//! Giveaways module: scheduled giveaways with entry requirements, entries, winners and rerolls.

pub mod commands;
pub mod panel;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::scheduler::TaskRegistry;

/// Top-level commands owned by this module: `/giveaway`.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::giveaway_command()]
}

/// Adds the scheduled giveaway end task to the registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    service::register_tasks(registry)
}
