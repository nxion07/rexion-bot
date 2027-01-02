//! Slash commands for Music: `/music play|pause|resume|skip|stop|queue|nowplaying|volume|loop|shuffle`.

use poise::serenity_prelude as serenity;
use rand::seq::SliceRandom;
use serenity::{ChannelId, CreateEmbed, CreateEmbedFooter, GuildId, Permissions, UserId};

use crate::core::error::BotError;
use crate::core::permissions::{self, guild_id_of};
use crate::core::responder;
use crate::modules::music::player::{LoopMode, MusicError, PlayOutcome, SkipOutcome, MAX_VOLUME};
use crate::modules::music::resolve::{self, TrackInfo};
use crate::{Context, Error};

const XION_FOOTER: &str = "XION Player · REXION";
const QUEUE_PREVIEW_LIMIT: usize = 10;

/// XION Player music playback in voice channels
#[poise::command(
    slash_command,
    rename = "music",
    guild_only,
    subcommand_required,
    subcommands(
        "music_play",
        "music_pause",
        "music_resume",
        "music_skip",
        "music_stop",
        "music_queue",
        "music_nowplaying",
        "music_volume",
        "music_loop",
        "music_shuffle"
    )
)]
pub async fn music_command(_ctx: Context<'_>) -> Result<(), Error> {
    Ok(())
}

/// Play a song or YouTube link, or add it to the queue
#[poise::command(slash_command, guild_only, rename = "play")]
pub async fn music_play(
    ctx: Context<'_>,
    #[description = "Song name or YouTube link"] query: String,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    let Some(author_channel) = member_voice_channel(ctx, guild_id, ctx.author().id) else {
        return responder::reply_ephemeral(
            ctx,
            responder::warn_embed(
                "Join a voice channel",
                "Join a voice channel first, then run `/music play` again.",
            ),
        )
        .await;
    };
    if let Err(error) = resolve::classify_input(&query) {
        return Err(Error::Usage(error.to_string()));
    }

    ctx.defer().await?;
    let music = ctx.data().music.clone();
    let player = music.player(guild_id);

    // Resolve before joining so a failed lookup never parks the bot in a voice channel.
    let track = match resolve::resolve_track(music.ytdlp, &query).await {
        Ok(track) => track,
        Err(error) => {
            tracing::debug!(%error, guild_id = guild_id.get(), "music: lookup failed");
            return responder::reply_public(
                ctx,
                responder::error_embed("Could not load that track", error.to_string()),
            )
            .await;
        }
    };

    // Re-check voice state now that the slow lookup is done.
    let live_channel = music.connected_channel(guild_id).await;
    {
        let mut guard = player.lock().await;
        if guard.voice_channel.is_some() && live_channel.is_none() {
            guard.current = None;
            guard.queue.clear();
            guard.loop_mode = LoopMode::Off;
            guard.voice_channel = None;
            guard.disconnect_watcher = false;
        }
        if let Some(bot_channel) = guard.voice_channel {
            if bot_channel != author_channel {
                drop(guard);
                let detail = format!(
                    "I'm already playing in <#{bot_channel}>. Join that channel or run `/music stop` first."
                );
                return responder::reply_public(
                    ctx,
                    responder::warn_embed("Voice channel busy", detail),
                )
                .await;
            }
        }
    }

    if live_channel.is_none() {
        if let Err(error) = music.join_voice(guild_id, author_channel).await {
            let detail = match error {
                MusicError::JoinFailed => {
                    format!("Make sure I can **Connect** and **Speak** in <#{author_channel}>.")
                }
                other => other.to_string(),
            };
            return responder::reply_public(
                ctx,
                responder::error_embed("Could not join that voice channel", detail),
            )
            .await;
        }
    }

    match music.enqueue_and_start(guild_id, track.clone()).await {
        Ok(PlayOutcome::Started) => responder::reply_public(ctx, now_playing_embed(&track)).await,
        Ok(PlayOutcome::Queued { position }) => {
            let detail = format!(
                "**[{}]({})** is queued at position **{position}**.",
                track.title, track.url
            );
            let embed = responder::ok_embed("Added to queue", detail)
                .footer(CreateEmbedFooter::new(XION_FOOTER));
            responder::reply_public(ctx, embed).await
        }
        Err(error) => {
            responder::reply_public(
                ctx,
                responder::error_embed("Playback failed", error.to_string()),
            )
            .await
        }
    }
}

/// Pause the current track
#[poise::command(slash_command, guild_only, rename = "pause")]
pub async fn music_pause(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    let player = ctx.data().music.player(guild_id);
    let mut guard = player.lock().await;
    let Some(current) = guard.current.as_mut() else {
        drop(guard);
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    if current.paused {
        drop(guard);
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed("Already paused", "The current track is already paused."),
        )
        .await;
    }
    if let Err(error) = current.handle.pause() {
        tracing::debug!(%error, "music: pause command rejected");
        drop(guard);
        return responder::reply_ephemeral(
            ctx,
            responder::error_embed(
                "Could not pause",
                "The track may have just ended. Check `/music nowplaying`.",
            ),
        )
        .await;
    }
    current.paused = true;
    let title = current.info.title.clone();
    drop(guard);

    let embed = responder::ok_embed("Paused", format!("Paused **{title}**."))
        .footer(CreateEmbedFooter::new(XION_FOOTER));
    responder::reply_ephemeral(ctx, embed).await
}

/// Resume the paused track
#[poise::command(slash_command, guild_only, rename = "resume")]
pub async fn music_resume(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    let player = ctx.data().music.player(guild_id);
    let mut guard = player.lock().await;
    let Some(current) = guard.current.as_mut() else {
        drop(guard);
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    if !current.paused {
        drop(guard);
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed("Already playing", "The current track is already playing."),
        )
        .await;
    }
    if let Err(error) = current.handle.play() {
        tracing::debug!(%error, "music: resume command rejected");
        drop(guard);
        return responder::reply_ephemeral(
            ctx,
            responder::error_embed(
                "Could not resume",
                "The track may have just ended. Check `/music nowplaying`.",
            ),
        )
        .await;
    }
    current.paused = false;
    let title = current.info.title.clone();
    drop(guard);

    let embed = responder::ok_embed("Resumed", format!("Resumed **{title}**."))
        .footer(CreateEmbedFooter::new(XION_FOOTER));
    responder::reply_ephemeral(ctx, embed).await
}

/// Skip the current track
#[poise::command(slash_command, guild_only, rename = "skip")]
pub async fn music_skip(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "There is no track to skip.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    match ctx.data().music.skip(guild_id).await {
        SkipOutcome::Idle => nothing_playing(ctx, "There is no track to skip.").await,
        SkipOutcome::Skipped {
            skipped,
            next: Some(next),
        } => {
            let detail = format!(
                "Skipped **{}**.\nNow playing **[{}]({})**.",
                skipped.title, next.title, next.url
            );
            let embed =
                responder::ok_embed("Skipped", detail).footer(CreateEmbedFooter::new(XION_FOOTER));
            responder::reply_ephemeral(ctx, embed).await
        }
        SkipOutcome::Skipped {
            skipped,
            next: None,
        } => {
            let detail = format!(
                "Skipped **{}**. The queue is empty, so I left the voice channel.",
                skipped.title
            );
            let embed =
                responder::ok_embed("Skipped", detail).footer(CreateEmbedFooter::new(XION_FOOTER));
            responder::reply_ephemeral(ctx, embed).await
        }
    }
}

/// Stop playback, clear the queue and leave the voice channel
#[poise::command(slash_command, guild_only, rename = "stop")]
pub async fn music_stop(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    ctx.data().music.stop_guild(guild_id).await;
    let embed = responder::ok_embed(
        "Stopped",
        "Stopped playback, cleared the queue and left the voice channel.",
    )
    .footer(CreateEmbedFooter::new(XION_FOOTER));
    responder::reply_ephemeral(ctx, embed).await
}

/// Show what is playing and what is queued next
#[poise::command(slash_command, guild_only, rename = "queue")]
pub async fn music_queue(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;

    let player = ctx.data().music.player(guild_id);
    let guard = player.lock().await;
    let Some(current) = guard.current.as_ref() else {
        drop(guard);
        return responder::reply_ephemeral(
            ctx,
            responder::info_embed(
                "Queue is empty",
                "Use `/music play` to start playing something.",
            ),
        )
        .await;
    };

    let mut description = format!(
        "**Now playing**\n**[{}]({})** · {}{}",
        current.info.title,
        current.info.url,
        current.info.duration_label(),
        if current.paused { " · paused" } else { "" }
    );
    if guard.queue.is_empty() {
        description.push_str("\n\nNothing is queued up next.");
    } else {
        description.push_str("\n\n**Up next**\n");
        for (index, track) in guard.queue.iter().take(QUEUE_PREVIEW_LIMIT).enumerate() {
            description.push_str(&format!(
                "{}. [{}]({}) · {}\n",
                index + 1,
                track.title,
                track.url,
                track.duration_label()
            ));
        }
        if guard.queue.len() > QUEUE_PREVIEW_LIMIT {
            description.push_str(&format!(
                "…and {} more.",
                guard.queue.len() - QUEUE_PREVIEW_LIMIT
            ));
        }
    }

    let embed = responder::embed(
        "Music queue",
        description.trim_end(),
        responder::COLOR_BRAND,
    )
    .field("Loop", guard.loop_mode.title(), true)
    .field("Volume", format!("{}%", guard.volume), true)
    .field("Queued", guard.queue.len().to_string(), true)
    .footer(CreateEmbedFooter::new(XION_FOOTER));
    drop(guard);
    responder::reply_ephemeral(ctx, embed).await
}

/// Show the track that is currently playing
#[poise::command(slash_command, guild_only, rename = "nowplaying")]
pub async fn music_nowplaying(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer().await?;

    let player = ctx.data().music.player(guild_id);
    let guard = player.lock().await;
    let Some(current) = guard.current.as_ref() else {
        drop(guard);
        return responder::reply_public(
            ctx,
            responder::info_embed(
                "Nothing is playing",
                "Use `/music play` to start something.",
            ),
        )
        .await;
    };

    let status = if current.paused { "Paused" } else { "Playing" };
    let embed = now_playing_embed(&current.info)
        .field("Status", status, true)
        .field("Loop", guard.loop_mode.title(), true)
        .field("Volume", format!("{}%", guard.volume), true);
    drop(guard);
    responder::reply_public(ctx, embed).await
}

/// Set the playback volume for this server
#[poise::command(slash_command, guild_only, rename = "volume")]
pub async fn music_volume(
    ctx: Context<'_>,
    #[description = "Volume percentage (0-200)"] volume: i64,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    if !(0..=MAX_VOLUME).contains(&volume) {
        return Err(Error::Usage(format!(
            "Volume must be between 0 and {MAX_VOLUME}."
        )));
    }
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    let level = u8::try_from(volume)
        .map_err(|_| Error::Usage(format!("Volume must be between 0 and {MAX_VOLUME}.")))?;
    let player = ctx.data().music.player(guild_id);
    let mut guard = player.lock().await;
    guard.volume = level;
    if let Some(current) = guard.current.as_ref() {
        let _ = current.handle.set_volume(f32::from(level) / 100.0);
    }
    drop(guard);

    let embed = responder::ok_embed("Volume", format!("Volume set to **{level}%**."))
        .footer(CreateEmbedFooter::new(XION_FOOTER));
    responder::reply_ephemeral(ctx, embed).await
}

/// Change how the queue repeats
#[poise::command(slash_command, guild_only, rename = "loop")]
pub async fn music_loop(
    ctx: Context<'_>,
    #[description = "Repeat mode"] mode: LoopMode,
) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "There is no active playback right now.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    let player = ctx.data().music.player(guild_id);
    {
        let mut guard = player.lock().await;
        guard.loop_mode = mode;
    }

    let detail = match mode {
        LoopMode::Off => "Looping is **off**. The queue plays through once.".to_owned(),
        LoopMode::Track => {
            "Looping is set to **track**. The current song repeats until skipped.".to_owned()
        }
        LoopMode::Queue => {
            "Looping is set to **queue**. Finished songs go to the back of the queue.".to_owned()
        }
    };
    let embed =
        responder::ok_embed("Loop mode", detail).footer(CreateEmbedFooter::new(XION_FOOTER));
    responder::reply_ephemeral(ctx, embed).await
}

/// Shuffle the queued tracks
#[poise::command(slash_command, guild_only, rename = "shuffle")]
pub async fn music_shuffle(ctx: Context<'_>) -> Result<(), Error> {
    let guild_id = guild_id_of(ctx)?;
    ctx.defer_ephemeral().await?;
    let Some(bot_channel) = active_voice_channel(ctx, guild_id).await else {
        return nothing_playing(ctx, "The queue is empty.").await;
    };
    require_voice_control(ctx, guild_id, bot_channel).await?;

    let player = ctx.data().music.player(guild_id);
    let count = {
        let mut guard = player.lock().await;
        if guard.queue.len() < 2 {
            drop(guard);
            return responder::reply_ephemeral(
                ctx,
                responder::info_embed(
                    "Not enough tracks",
                    "Add at least two tracks to the queue before shuffling.",
                ),
            )
            .await;
        }
        let count = guard.queue.len();
        let mut rng = rand::thread_rng();
        guard.queue.make_contiguous().shuffle(&mut rng);
        count
    };

    let embed = responder::ok_embed("Shuffled", format!("Shuffled **{count}** queued tracks."))
        .footer(CreateEmbedFooter::new(XION_FOOTER));
    responder::reply_ephemeral(ctx, embed).await
}

fn now_playing_embed(track: &TrackInfo) -> CreateEmbed {
    let mut description = format!("**[{}]({})**", track.title, track.url);
    if let Some(author) = track.author.as_deref() {
        description.push_str(&format!("\n{author}"));
    }
    let mut embed = responder::embed("Now playing", description, responder::COLOR_BRAND)
        .field("Duration", track.duration_label(), true)
        .footer(CreateEmbedFooter::new(XION_FOOTER));
    if let Some(thumbnail) = track.thumbnail.as_deref() {
        embed = embed.thumbnail(thumbnail);
    }
    embed
}

fn member_voice_channel(ctx: Context<'_>, guild_id: GuildId, user_id: UserId) -> Option<ChannelId> {
    ctx.cache().guild(guild_id).and_then(|guild| {
        guild
            .voice_states
            .get(&user_id)
            .and_then(|state| state.channel_id)
    })
}

async fn active_voice_channel(ctx: Context<'_>, guild_id: GuildId) -> Option<ChannelId> {
    let player = ctx.data().music.player(guild_id);
    let guard = player.lock().await;
    guard.voice_channel
}

async fn nothing_playing(ctx: Context<'_>, detail: &str) -> Result<(), Error> {
    responder::reply_ephemeral(
        ctx,
        responder::info_embed("Nothing is playing", detail)
            .footer(CreateEmbedFooter::new(XION_FOOTER)),
    )
    .await
}

/// Playback controls require being in the bot's voice channel or holding Manage Server.
async fn require_voice_control(
    ctx: Context<'_>,
    guild_id: GuildId,
    bot_channel: ChannelId,
) -> Result<(), Error> {
    if member_voice_channel(ctx, guild_id, ctx.author().id) == Some(bot_channel) {
        return Ok(());
    }
    let has_manage = match permissions::invoker_member(ctx).await {
        Ok(member) => ctx
            .cache()
            .guild(guild_id)
            .map(|guild| {
                guild
                    .member_permissions(&member)
                    .contains(Permissions::MANAGE_GUILD)
            })
            .unwrap_or(false),
        Err(_) => false,
    };
    if has_manage {
        Ok(())
    } else {
        Err(BotError::Denied(format!(
            "Join <#{bot_channel}> or have **Manage Server** to control playback."
        )))
    }
}
