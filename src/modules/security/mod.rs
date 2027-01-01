//! Security & Backups module: anti-nuke protection, whitelist, lockdown, incident history and
//! manual/scheduled server backups with additive restore.

pub mod antinuke;
pub mod backup;
pub mod commands;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::scheduler::TaskRegistry;

/// Top-level commands owned by this module: `/security` and `/backup`.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::security_command(), commands::backup_command()]
}

/// Adds the security scheduled tasks (lockdown expiry and automatic backups) to the registry.
pub fn register_tasks(registry: TaskRegistry) -> TaskRegistry {
    service::register_tasks(registry)
}
