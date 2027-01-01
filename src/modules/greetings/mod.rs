//! Greetings module: welcome and goodbye messages with optional custom GIFs.

pub mod commands;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;

/// Top-level commands owned by this module.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::welcome_command(), commands::goodbye_command()]
}
