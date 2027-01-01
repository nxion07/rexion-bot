//! Temp Voice module: join-to-create voice channels with per-channel owner controls.

pub mod commands;
pub mod panel;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;

/// Top-level commands owned by this module: `/tempvoice` and `/voice`.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::tempvoice_command(), commands::voice_command()]
}
