//! AutoMod & anti-spam module: content filters, raid protection, verification and logging.

pub mod commands;
pub mod filter;
pub mod service;
pub mod verify;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::scheduler::TaskRegistry;

/// Top-level commands owned by this module.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::automod_command()]
}

/// Adds the AutoMod scheduled tasks (raid unlock) to the registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    service::register_tasks(registry)
}
