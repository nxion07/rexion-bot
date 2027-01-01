//! Moderation module: cases, bans/kicks/timeouts/warnings, purge, escalation and logging.

pub mod commands;
pub mod logging;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::scheduler::TaskRegistry;

/// Top-level commands owned by this module.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::mod_command(), commands::case_command()]
}

/// Adds the moderation scheduled tasks (tempban expiry) to the registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    service::register_tasks(registry)
}
