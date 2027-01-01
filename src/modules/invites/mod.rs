//! Invite tracker module: snapshots of live invites, join attribution and leaderboards.

pub mod commands;
pub mod service;

use crate::core::data::Data;
use crate::core::error::BotError;

/// Top-level commands owned by this module.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::invites_command()]
}
