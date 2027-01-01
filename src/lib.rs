//! REXION all-in-one Discord bot library.
//!
//! The binary in `src/main.rs` wires the modules together; everything else lives here so it
//! can be unit tested without a running gateway connection.

pub mod core;
pub mod dashboard;
pub mod db;
pub mod events;
pub mod modules;

use crate::core::data::Data;
use crate::core::error::BotError;

/// Framework error type used by every command and event handler.
pub type Error = BotError;

/// Framework context type used by every command.
pub type Context<'a> = poise::Context<'a, Data, Error>;
