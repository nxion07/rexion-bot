//! Auto-role module: assigns configured roles to new human members and bots.

pub mod commands;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;

/// Top-level commands owned by this module.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::autorole_command()]
}
