//! Music module: XION Player music playback in voice channels through Songbird.

pub mod commands;
pub mod player;
pub mod resolve;

use crate::core::data::Data;
use crate::core::error::BotError;

/// Top-level command owned by this module: `/music`.
pub fn commands() -> Vec<poise::Command<Data, BotError>> {
    vec![commands::music_command()]
}
