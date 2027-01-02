use std::time::Instant;

use anyhow::Context as _;
use poise::serenity_prelude as serenity;
use tracing_subscriber::EnvFilter;

use rexion_bot::core::config::Config;
use rexion_bot::core::data::Data;
use rexion_bot::core::responder;
use rexion_bot::core::scheduler;
use rexion_bot::modules::music::player::MusicState;
use rexion_bot::modules::music::resolve;
use rexion_bot::{dashboard, db, events, modules};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    init_tracing();

    let config = Config::from_env().context("invalid configuration")?;
    tracing::info!(?config, "configuration loaded");

    let pool = db::init(&config.database_path)
        .await
        .context("failed to initialise the database")?;
    let registry = modules::task_registry();

    let options = poise::FrameworkOptions {
        commands: modules::commands(),
        // Every reply leaves without pings unless a call site opts in explicitly.
        allowed_mentions: Some(responder::no_mentions()),
        command_check: Some(|ctx| Box::pin(modules::command_check(ctx))),
        on_error: |error| Box::pin(events::on_error(error)),
        event_handler: |framework_ctx, event| Box::pin(events::event_handler(framework_ctx, event)),
        ..Default::default()
    };

    let songbird = songbird::Songbird::serenity();
    let ytdlp = resolve::resolve_ytdlp_path();
    tracing::info!(ytdlp = %ytdlp, "music: yt-dlp binary selected");
    let music = MusicState::new(songbird.clone(), reqwest::Client::new(), &ytdlp);

    let setup_pool = pool.clone();
    let setup_config = config.clone();
    let setup_registry = registry.clone();
    let setup_music = music.clone();

    let framework = poise::Framework::builder()
        .setup(move |ctx, ready, framework| {
            Box::pin(async move {
                let scheduler_handle = scheduler::spawn_scheduler(
                    setup_pool.clone(),
                    ctx.http.clone(),
                    setup_registry.clone(),
                );

                let dashboard_handle = match setup_config.dashboard.as_ref() {
                    Some(dashboard_config) => Some(
                        dashboard::spawn(
                            setup_pool.clone(),
                            ctx.http.clone(),
                            dashboard_config.clone(),
                        )
                        .await?,
                    ),
                    None => None,
                };

                for guild in &ready.guilds {
                    if let Err(error) = db::settings::ensure_guild(&setup_pool, guild.id).await {
                        tracing::warn!(
                            guild_id = guild.id.get(),
                            %error,
                            "failed to register guild from ready payload"
                        );
                    }
                }

                if let Some(dev_guild) = setup_config.dev_guild_id {
                    poise::builtins::register_in_guild(
                        ctx,
                        &framework.options().commands,
                        dev_guild,
                    )
                    .await?;
                    tracing::info!(
                        guild_id = dev_guild.get(),
                        "registered slash commands in dev guild"
                    );
                } else {
                    poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                    tracing::info!("registered slash commands globally");
                }

                tracing::info!(
                    bot = %ready.user.name,
                    id = ready.user.id.get(),
                    "rexion-bot connected"
                );

                Ok(Data {
                    pool: setup_pool.clone(),
                    config: setup_config.clone(),
                    started_at: Instant::now(),
                    tasks: setup_registry.clone(),
                    scheduler: scheduler_handle,
                    dashboard: dashboard_handle,
                    music: setup_music.clone(),
                })
            })
        })
        .options(options)
        .build();

    // Only the intents the feature set actually needs.
    let intents = serenity::GatewayIntents::GUILDS
        | serenity::GatewayIntents::GUILD_MEMBERS
        | serenity::GatewayIntents::GUILD_MODERATION
        | serenity::GatewayIntents::GUILD_MESSAGES
        | serenity::GatewayIntents::MESSAGE_CONTENT
        | serenity::GatewayIntents::GUILD_VOICE_STATES
        | serenity::GatewayIntents::GUILD_INVITES;

    // Registers Songbird as the voice gateway manager and inserts it into the client's type map.
    let builder = songbird::register_with(
        serenity::ClientBuilder::new(config.discord_token.clone(), intents),
        songbird,
    );
    let mut client = builder
        .framework(framework)
        .await
        .context("failed to create the Discord client")?;

    tracing::info!("starting gateway connection");
    client
        .start()
        .await
        .context("gateway client stopped with an error")?;
    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("rexion_bot=info,poise=info,serenity=warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();
}
