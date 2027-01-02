//! Per-guild playback state on top of Songbird, plus the track event listeners.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, GuildId};
use songbird::events::{Event, EventContext, EventHandler, TrackEvent};
use songbird::input::YoutubeDl;
use songbird::tracks::{Track, TrackHandle};
use songbird::{Call, CoreEvent, Songbird};
use tokio::sync::Mutex as AsyncMutex;

use crate::modules::music::resolve::TrackInfo;

/// Hard cap on waiting tracks per guild.
pub const MAX_QUEUE: usize = 100;
/// Volume percentage on a fresh player.
pub const DEFAULT_VOLUME: u8 = 100;
/// Loudest allowed volume percentage.
pub const MAX_VOLUME: i64 = 200;

/// Repeat mode for a guild's player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum LoopMode {
    #[name = "off"]
    Off,
    #[name = "track"]
    Track,
    #[name = "queue"]
    Queue,
}

impl LoopMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            LoopMode::Off => "off",
            LoopMode::Track => "track",
            LoopMode::Queue => "queue",
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            LoopMode::Off => "Off",
            LoopMode::Track => "Track",
            LoopMode::Queue => "Queue",
        }
    }
}

/// Errors from queue operations that the commands surface as replies.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MusicError {
    #[error("nothing is playing right now")]
    NotConnected,
    #[error("the queue is full (max {max} tracks)")]
    QueueFull { max: usize },
    #[error("could not join that voice channel")]
    JoinFailed,
}

/// Result of submitting a track to a guild.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayOutcome {
    Started,
    Queued { position: usize },
}

/// Result of `/music skip`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipOutcome {
    Idle,
    Skipped {
        skipped: Box<TrackInfo>,
        next: Option<Box<TrackInfo>>,
    },
}

/// Decides what plays after the current track ends.
///
/// Track loop replays only when the track finished normally. Queue loop pushes the ended
/// track to the back before popping the next one. A track that errored is always dropped.
pub fn plan_after_end(
    loop_mode: LoopMode,
    errored: bool,
    queue: &mut VecDeque<TrackInfo>,
    current: TrackInfo,
) -> Option<TrackInfo> {
    if !errored && loop_mode == LoopMode::Track {
        return Some(current);
    }
    if loop_mode == LoopMode::Queue && !errored && queue.len() < MAX_QUEUE {
        queue.push_back(current);
    }
    queue.pop_front()
}

/// The live handle for the track currently on air.
pub struct CurrentTrack {
    pub info: TrackInfo,
    pub id: u64,
    pub handle: TrackHandle,
    pub errored: Arc<AtomicBool>,
    pub paused: bool,
}

/// Mutable per-guild playback state.
pub struct GuildPlayer {
    pub queue: VecDeque<TrackInfo>,
    pub current: Option<CurrentTrack>,
    pub loop_mode: LoopMode,
    pub volume: u8,
    pub voice_channel: Option<ChannelId>,
    pub next_id: u64,
    pub disconnect_watcher: bool,
}

impl Default for GuildPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl GuildPlayer {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            current: None,
            loop_mode: LoopMode::Off,
            volume: DEFAULT_VOLUME,
            voice_channel: None,
            next_id: 1,
            disconnect_watcher: false,
        }
    }

    /// Appends a track to the queue, returning its 1-based queue position.
    pub fn enqueue(&mut self, track: TrackInfo) -> Result<usize, MusicError> {
        if self.queue.len() >= MAX_QUEUE {
            return Err(MusicError::QueueFull { max: MAX_QUEUE });
        }
        self.queue.push_back(track);
        Ok(self.queue.len())
    }

    /// Removes the current track and returns whatever should play next.
    pub fn on_track_end(&mut self, errored: bool) -> Option<TrackInfo> {
        let current = self.current.take()?;
        plan_after_end(self.loop_mode, errored, &mut self.queue, current.info)
    }
}

/// Shared music state stored in `Data`.
pub struct MusicState {
    pub voice: Arc<Songbird>,
    pub http: reqwest::Client,
    /// yt-dlp path, leaked once because it lives for the whole process.
    pub ytdlp: &'static str,
    players: Mutex<HashMap<GuildId, Arc<AsyncMutex<GuildPlayer>>>>,
}

impl MusicState {
    pub fn new(voice: Arc<Songbird>, http: reqwest::Client, ytdlp: &str) -> Arc<Self> {
        let ytdlp: &'static str = Box::leak(ytdlp.to_owned().into_boxed_str());
        Arc::new(Self {
            voice,
            http,
            ytdlp,
            players: Mutex::new(HashMap::new()),
        })
    }

    /// Returns (creating if needed) the guild's player.
    pub fn player(&self, guild_id: GuildId) -> Arc<AsyncMutex<GuildPlayer>> {
        let mut map = self
            .players
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(guild_id)
            .or_insert_with(|| Arc::new(AsyncMutex::new(GuildPlayer::new())))
            .clone()
    }

    /// Channel the voice driver is actually connected to, if any.
    pub async fn connected_channel(&self, guild_id: GuildId) -> Option<ChannelId> {
        let call = self.voice.get(guild_id)?;
        let call = call.lock().await;
        call.current_channel()
            .map(|channel| ChannelId::new(channel.0.get()))
    }

    /// Joins a voice channel, installs the disconnect listener, and records the channel.
    pub async fn join_voice(
        self: &Arc<Self>,
        guild_id: GuildId,
        channel_id: ChannelId,
    ) -> Result<(), MusicError> {
        self.voice
            .join(guild_id, channel_id)
            .await
            .map_err(|error| {
                tracing::warn!(
                    %error,
                    guild_id = guild_id.get(),
                    channel_id = channel_id.get(),
                    "music: voice join failed"
                );
                MusicError::JoinFailed
            })?;

        let player = self.player(guild_id);
        let mut guard = player.lock().await;
        if let Some(call) = self.voice.get(guild_id) {
            if !guard.disconnect_watcher {
                let mut call_lock = call.lock().await;
                call_lock.add_global_event(
                    Event::Core(CoreEvent::DriverDisconnect),
                    DisconnectNotifier {
                        music: Arc::downgrade(self),
                    },
                );
                guard.disconnect_watcher = true;
            }
        }
        guard.voice_channel = Some(channel_id);
        Ok(())
    }

    /// Starts `track` now if idle, otherwise appends it to the queue.
    pub async fn enqueue_and_start(
        self: &Arc<Self>,
        guild_id: GuildId,
        track: TrackInfo,
    ) -> Result<PlayOutcome, MusicError> {
        let player = self.player(guild_id);
        let mut guard = player.lock().await;
        if guard.current.is_some() {
            let position = guard.enqueue(track)?;
            return Ok(PlayOutcome::Queued { position });
        }
        let call = self.voice.get(guild_id).ok_or(MusicError::NotConnected)?;
        let mut call_lock = call.lock().await;
        begin_track(self, &mut guard, guild_id, &mut call_lock, track);
        Ok(PlayOutcome::Started)
    }

    /// Skips the current track, ignoring loop mode, and advances the queue.
    pub async fn skip(self: &Arc<Self>, guild_id: GuildId) -> SkipOutcome {
        let player = self.player(guild_id);
        let mut guard = player.lock().await;
        let Some(current) = guard.current.take() else {
            return SkipOutcome::Idle;
        };
        let _ = current.handle.stop();
        let skipped = Box::new(current.info);
        let Some(next) = guard.queue.pop_front() else {
            guard.voice_channel = None;
            drop(guard);
            let _ = self.voice.remove(guild_id).await;
            return SkipOutcome::Skipped {
                skipped,
                next: None,
            };
        };

        let started = match self.voice.get(guild_id) {
            Some(call) => {
                let mut call_lock = call.lock().await;
                begin_track(self, &mut guard, guild_id, &mut call_lock, next.clone());
                true
            }
            None => false,
        };
        if !started {
            guard.queue.clear();
            guard.loop_mode = LoopMode::Off;
            guard.voice_channel = None;
            guard.disconnect_watcher = false;
            drop(guard);
            let _ = self.voice.remove(guild_id).await;
            return SkipOutcome::Skipped {
                skipped,
                next: None,
            };
        }
        SkipOutcome::Skipped {
            skipped,
            next: Some(Box::new(next)),
        }
    }

    /// Stops playback, clears the queue, resets loop mode and leaves voice.
    pub async fn stop_guild(self: &Arc<Self>, guild_id: GuildId) {
        let player = self.player(guild_id);
        let current = {
            let mut guard = player.lock().await;
            guard.queue.clear();
            guard.loop_mode = LoopMode::Off;
            guard.voice_channel = None;
            guard.disconnect_watcher = false;
            guard.current.take()
        };
        if let Some(current) = current {
            let _ = current.handle.stop();
        }
        let _ = self.voice.remove(guild_id).await;
    }

    /// Handles Songbird's `End` event for the track identified by `track_id`.
    async fn on_track_finished(self: &Arc<Self>, guild_id: GuildId, track_id: u64, errored: bool) {
        let player = self.player(guild_id);
        let mut guard = player.lock().await;
        // Stale events (old skipped tracks, stop) must never advance the queue.
        if guard.current.as_ref().map(|current| current.id) != Some(track_id) {
            return;
        }
        let Some(next) = guard.on_track_end(errored) else {
            guard.voice_channel = None;
            drop(guard);
            let _ = self.voice.remove(guild_id).await;
            return;
        };

        let started = match self.voice.get(guild_id) {
            Some(call) => {
                let mut call_lock = call.lock().await;
                begin_track(self, &mut guard, guild_id, &mut call_lock, next);
                true
            }
            None => false,
        };
        if !started {
            tracing::warn!(
                guild_id = guild_id.get(),
                "music: could not start the next track; clearing the player"
            );
            guard.queue.clear();
            guard.loop_mode = LoopMode::Off;
            guard.voice_channel = None;
            drop(guard);
            let _ = self.voice.remove(guild_id).await;
        }
    }

    /// Clears local playback state when the voice connection drops outside our control.
    async fn handle_disconnect(self: &Arc<Self>, guild_id: GuildId) {
        if self.connected_channel(guild_id).await.is_some() {
            return;
        }
        let player = self.player(guild_id);
        let mut guard = player.lock().await;
        if guard.current.is_none() && guard.voice_channel.is_none() && guard.queue.is_empty() {
            return;
        }
        tracing::info!(
            guild_id = guild_id.get(),
            "music: voice connection ended; clearing playback state"
        );
        guard.current = None;
        guard.queue.clear();
        guard.loop_mode = LoopMode::Off;
        guard.voice_channel = None;
        guard.disconnect_watcher = false;
    }
}

/// Hands `track` to Songbird as the only playing track and wires its lifecycle events.
///
/// Callers must hold the guild player lock; this keeps track ids monotonic.
fn begin_track(
    music: &Arc<MusicState>,
    player: &mut GuildPlayer,
    guild_id: GuildId,
    call: &mut Call,
    track: TrackInfo,
) {
    let source = YoutubeDl::new_ytdl_like(music.ytdlp, music.http.clone(), track.url.clone())
        .user_args(vec!["--no-warnings".to_owned(), "--no-playlist".to_owned()]);
    let handle = call.play_only(Track::from(source));

    let id = player.next_id;
    player.next_id = player.next_id.wrapping_add(1);
    let errored = Arc::new(AtomicBool::new(false));
    let _ = handle.add_event(
        Event::Track(TrackEvent::Error),
        TrackErrorNotifier {
            errored: errored.clone(),
        },
    );
    let _ = handle.add_event(
        Event::Track(TrackEvent::End),
        TrackEndNotifier {
            music: Arc::downgrade(music),
            guild_id,
            track_id: id,
            errored: errored.clone(),
        },
    );
    let _ = handle.set_volume(f32::from(player.volume) / 100.0);

    player.current = Some(CurrentTrack {
        info: track,
        id,
        handle,
        errored,
        paused: false,
    });
}

struct TrackEndNotifier {
    music: Weak<MusicState>,
    guild_id: GuildId,
    track_id: u64,
    errored: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl EventHandler for TrackEndNotifier {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        let errored = self.errored.load(Ordering::SeqCst);
        if let Some(music) = self.music.upgrade() {
            music
                .on_track_finished(self.guild_id, self.track_id, errored)
                .await;
        }
        Some(Event::Cancel)
    }
}

struct TrackErrorNotifier {
    errored: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl EventHandler for TrackErrorNotifier {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        // Songbird fires End immediately after Error; the flag makes End advance instead of loop.
        self.errored.store(true, Ordering::SeqCst);
        Some(Event::Cancel)
    }
}

struct DisconnectNotifier {
    music: Weak<MusicState>,
}

#[async_trait::async_trait]
impl EventHandler for DisconnectNotifier {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::DriverDisconnect(data) = ctx {
            if let Some(music) = self.music.upgrade() {
                let guild_id = GuildId::new(data.guild_id.0.get());
                music.handle_disconnect(guild_id).await;
            }
        }
        Some(Event::Cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> TrackInfo {
        TrackInfo {
            id: id.to_owned(),
            title: format!("Track {id}"),
            url: format!("https://www.youtube.com/watch?v={id}"),
            duration: Some(180),
            author: Some("Artist".to_owned()),
            thumbnail: None,
            live: false,
        }
    }

    fn queue_of(ids: &[&str]) -> VecDeque<TrackInfo> {
        ids.iter().map(|id| track(id)).collect()
    }

    #[test]
    fn enqueue_respects_the_queue_cap() {
        let mut player = GuildPlayer::new();
        for index in 0..MAX_QUEUE {
            assert_eq!(player.enqueue(track(&format!("t{index}"))), Ok(index + 1));
        }
        assert_eq!(
            player.enqueue(track("overflow")),
            Err(MusicError::QueueFull { max: MAX_QUEUE })
        );
        assert_eq!(player.queue.len(), MAX_QUEUE);
    }

    #[test]
    fn loop_off_advances_and_idles_when_empty() {
        let mut queue = queue_of(&["b", "c"]);
        let next = plan_after_end(LoopMode::Off, false, &mut queue, track("a"));
        assert_eq!(next.map(|t| t.id), Some("b".to_owned()));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.front().unwrap().id, "c");

        let mut empty = VecDeque::new();
        assert_eq!(
            plan_after_end(LoopMode::Off, false, &mut empty, track("a")),
            None
        );
    }

    #[test]
    fn loop_track_replays_only_finished_tracks() {
        let mut queue = queue_of(&["b"]);
        let next = plan_after_end(LoopMode::Track, false, &mut queue, track("a"));
        assert_eq!(next.map(|t| t.id), Some("a".to_owned()));
        assert_eq!(queue.len(), 1);

        let next = plan_after_end(LoopMode::Track, true, &mut queue, track("a"));
        assert_eq!(next.map(|t| t.id), Some("b".to_owned()));
        assert!(queue.is_empty());
    }

    #[test]
    fn loop_queue_rotates_the_finished_track_to_the_back() {
        let mut queue = queue_of(&["b", "c"]);
        let next = plan_after_end(LoopMode::Queue, false, &mut queue, track("a"));
        assert_eq!(next.map(|t| t.id), Some("b".to_owned()));
        let ids: Vec<_> = queue.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["c", "a"]);

        // A lone track is handed straight back without leaving a duplicate queued.
        let mut lone = VecDeque::new();
        let next = plan_after_end(LoopMode::Queue, false, &mut lone, track("solo"));
        assert_eq!(next.map(|t| t.id), Some("solo".to_owned()));
        assert!(lone.is_empty());
    }

    #[test]
    fn loop_queue_drops_errored_tracks() {
        let mut queue = queue_of(&["b", "c"]);
        let next = plan_after_end(LoopMode::Queue, true, &mut queue, track("a"));
        assert_eq!(next.map(|t| t.id), Some("b".to_owned()));
        let ids: Vec<_> = queue.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["c"]);
    }

    #[test]
    fn loop_queue_does_not_grow_past_the_cap() {
        let mut queue = queue_of(&["b", "c"]);
        while queue.len() < MAX_QUEUE {
            queue.push_back(track("filler"));
        }
        let next = plan_after_end(LoopMode::Queue, false, &mut queue, track("a"));
        assert_eq!(next.map(|t| t.id), Some("b".to_owned()));
        assert_eq!(queue.len(), MAX_QUEUE - 1);
        assert!(queue.iter().all(|t| t.id != "a"));
    }

    #[test]
    fn loop_mode_names_round_trip() {
        assert_eq!(LoopMode::Off.as_str(), "off");
        assert_eq!(LoopMode::Track.title(), "Track");
        assert_eq!(LoopMode::Queue.title(), "Queue");
    }
}
