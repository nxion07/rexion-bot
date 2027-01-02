use std::sync::Arc;
use std::time::Instant;

use sqlx::SqlitePool;
use tokio::task::JoinHandle;

use crate::core::config::Config;
use crate::core::scheduler::TaskRegistry;
use crate::modules::music::player::MusicState;

/// Shared state available to every command and event handler through poise.
pub struct Data {
    pub pool: SqlitePool,
    pub config: Config,
    pub started_at: Instant,
    pub tasks: TaskRegistry,
    /// Handle to the persistent scheduler loop (aborted when the process exits).
    pub scheduler: JoinHandle<()>,
    /// Handle to the embedded dashboard server when OAuth credentials are configured.
    pub dashboard: Option<JoinHandle<()>>,
    /// Songbird voice manager, yt-dlp path and per-guild music players.
    pub music: Arc<MusicState>,
}
