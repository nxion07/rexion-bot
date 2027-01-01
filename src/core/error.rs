use crate::core::config::ConfigError;

/// Error type shared by commands, services and the scheduler.
#[derive(Debug, thiserror::Error)]
pub enum BotError {
    #[error(transparent)]
    Serenity(#[from] poise::serenity_prelude::Error),
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The invoking member lacks a permission or fails a hierarchy check.
    #[error("{0}")]
    Denied(String),
    /// The request was understood but the input is not acceptable.
    #[error("{0}")]
    Usage(String),
    /// A requested record does not exist.
    #[error("{0}")]
    NotFound(String),
    /// Command was used outside a guild.
    #[error("this command can only be used inside a server")]
    GuildOnly,
    /// Anything that does not fit the variants above.
    #[error("{0}")]
    Other(String),
}
