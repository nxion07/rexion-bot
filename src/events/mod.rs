//! Gateway event entry point and framework error reporting.

use poise::serenity_prelude as serenity;

use crate::core::data::Data;
use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder;
use crate::db::dashboard as dashboard_store;
use crate::db::settings;
use crate::modules::automod;
use crate::Context;
use crate::{
    modules::autorole, modules::giveaways, modules::greetings, modules::invites, modules::messages,
    modules::security, modules::tempvoice,
};

/// Receives every gateway event forwarded by poise.
///
/// Later phases fan events out to the feature modules (messages, members, voice states,
/// interactions) from here.
pub async fn event_handler(
    framework: poise::FrameworkContext<'_, Data, BotError>,
    event: &serenity::FullEvent,
) -> Result<(), BotError> {
    match event {
        serenity::FullEvent::Ready { data_about_bot } => {
            tracing::info!(
                user = %data_about_bot.user.name,
                id = data_about_bot.user.id.get(),
                guilds = data_about_bot.guilds.len(),
                "gateway session ready"
            );
        }
        serenity::FullEvent::GuildCreate { guild, is_new } => {
            settings::ensure_guild(&framework.user_data.pool, guild.id).await?;
            dashboard_store::update_guild_profile(
                &framework.user_data.pool,
                guild.id,
                &guild.name,
                guild.icon.as_ref().map(|icon| icon.to_string()).as_deref(),
            )
            .await?;
            tracing::info!(
                guild = %guild.name,
                id = guild.id.get(),
                is_new = is_new.unwrap_or(false),
                "guild available"
            );
            if let Err(error) =
                tempvoice::service::reconcile_guild(&framework.user_data.pool, guild).await
            {
                tracing::warn!(
                    %error,
                    guild_id = guild.id.get(),
                    "tempvoice: reconcile failed"
                );
            }
            // Refresh the invite snapshot in the background so joins can be attributed even
            // when invites were created while the bot was offline.
            let http = framework.serenity_context.http.clone();
            let pool = framework.user_data.pool.clone();
            let guild_id = guild.id;
            tokio::spawn(async move {
                if let Err(error) = invites::service::refresh_snapshot(&http, &pool, guild_id).await
                {
                    tracing::warn!(
                        %error,
                        guild_id = guild_id.get(),
                        "invites: snapshot refresh failed"
                    );
                }
            });
        }
        serenity::FullEvent::GuildUpdate { new_data, .. } => {
            dashboard_store::update_guild_profile(
                &framework.user_data.pool,
                new_data.id,
                &new_data.name,
                new_data
                    .icon
                    .as_ref()
                    .map(|icon| icon.to_string())
                    .as_deref(),
            )
            .await?;
        }
        serenity::FullEvent::Message { new_message } => {
            if let Err(error) = messages::service::handle_message(
                &framework.serenity_context.http,
                &framework.user_data.pool,
                new_message,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = new_message.guild_id.map(|id| id.get()),
                    message_id = new_message.id.get(),
                    "messages: pipeline failed"
                );
            }
            if let Err(error) = automod::service::handle_message(
                &framework.serenity_context.http,
                &framework.serenity_context.cache,
                &framework.user_data.pool,
                framework.bot_id(),
                new_message,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = new_message.guild_id.map(|id| id.get()),
                    message_id = new_message.id.get(),
                    "automod: message pipeline failed"
                );
            }
        }
        serenity::FullEvent::GuildMemberAddition { new_member } => {
            if let Err(error) = autorole::service::handle_member_join(
                &framework.serenity_context.http,
                &framework.serenity_context.cache,
                &framework.user_data.pool,
                new_member,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = new_member.guild_id.get(),
                    user_id = new_member.user.id.get(),
                    "autorole: join handler failed"
                );
            }
            if let Err(error) = greetings::service::handle_member_join(
                &framework.serenity_context.http,
                &framework.serenity_context.cache,
                &framework.user_data.pool,
                new_member,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = new_member.guild_id.get(),
                    user_id = new_member.user.id.get(),
                    "greetings: welcome message failed"
                );
            }
            if let Err(error) = automod::service::handle_member_join(
                &framework.serenity_context.http,
                &framework.user_data.pool,
                framework.bot_id(),
                new_member,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = new_member.guild_id.get(),
                    user_id = new_member.user.id.get(),
                    "automod: raid handler failed"
                );
            }
            if let Err(error) = invites::service::handle_member_join(
                &framework.serenity_context.http,
                &framework.user_data.pool,
                new_member,
                framework.user_data.config.invite_log_channel,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = new_member.guild_id.get(),
                    user_id = new_member.user.id.get(),
                    "invites: join attribution failed"
                );
            }
        }
        serenity::FullEvent::GuildMemberRemoval {
            guild_id,
            user,
            member_data_if_available,
        } => {
            if let Err(error) = invites::service::handle_member_remove(
                &framework.serenity_context.http,
                &framework.user_data.pool,
                *guild_id,
                user,
                member_data_if_available.as_ref(),
                framework.user_data.config.invite_log_channel,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = guild_id.get(),
                    user_id = user.id.get(),
                    "invites: leave accounting failed"
                );
            }
            if let Err(error) = greetings::service::handle_member_remove(
                &framework.serenity_context.http,
                &framework.serenity_context.cache,
                &framework.user_data.pool,
                *guild_id,
                user,
                member_data_if_available.as_ref(),
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = guild_id.get(),
                    user_id = user.id.get(),
                    "greetings: goodbye message failed"
                );
            }
            // Anti-nuke resolves kicks from the audit log in the background so the gateway loop
            // is never blocked by audit-log retries.
            let http = framework.serenity_context.http.clone();
            let pool = framework.user_data.pool.clone();
            let bot_id = framework.bot_id();
            let guild_id = *guild_id;
            let user = user.clone();
            tokio::spawn(async move {
                if let Err(error) =
                    security::antinuke::handle_member_remove(&http, &pool, bot_id, guild_id, &user)
                        .await
                {
                    tracing::warn!(
                        %error,
                        guild_id = guild_id.get(),
                        user_id = user.id.get(),
                        "security: anti-nuke member removal handler failed"
                    );
                }
            });
        }
        serenity::FullEvent::GuildRoleDelete {
            guild_id,
            removed_role_id,
            removed_role_data_if_available: _,
        } => {
            let http = framework.serenity_context.http.clone();
            let pool = framework.user_data.pool.clone();
            let bot_id = framework.bot_id();
            let guild_id = *guild_id;
            let role_id = *removed_role_id;
            tokio::spawn(async move {
                if let Err(error) =
                    security::antinuke::handle_role_delete(&http, &pool, bot_id, guild_id, role_id)
                        .await
                {
                    tracing::warn!(
                        %error,
                        guild_id = guild_id.get(),
                        role_id = role_id.get(),
                        "security: anti-nuke role delete handler failed"
                    );
                }
            });
        }
        serenity::FullEvent::GuildBanAddition {
            guild_id,
            banned_user,
        } => {
            let http = framework.serenity_context.http.clone();
            let pool = framework.user_data.pool.clone();
            let bot_id = framework.bot_id();
            let guild_id = *guild_id;
            let user = banned_user.clone();
            tokio::spawn(async move {
                if let Err(error) =
                    security::antinuke::handle_ban_add(&http, &pool, bot_id, guild_id, &user).await
                {
                    tracing::warn!(
                        %error,
                        guild_id = guild_id.get(),
                        user_id = user.id.get(),
                        "security: anti-nuke ban handler failed"
                    );
                }
            });
        }
        serenity::FullEvent::InviteCreate { data } => {
            if let Err(error) =
                invites::service::handle_invite_create(&framework.user_data.pool, data).await
            {
                tracing::warn!(
                    %error,
                    guild_id = data.guild_id.map(|id| id.get()),
                    code = %data.code,
                    "invites: invite create handler failed"
                );
            }
        }
        serenity::FullEvent::InviteDelete { data } => {
            if let Err(error) =
                invites::service::handle_invite_delete(&framework.user_data.pool, data).await
            {
                tracing::warn!(
                    %error,
                    guild_id = data.guild_id.map(|id| id.get()),
                    code = %data.code,
                    "invites: invite delete handler failed"
                );
            }
        }
        serenity::FullEvent::VoiceStateUpdate {
            new: voice_state, ..
        } => {
            if let Err(error) = tempvoice::service::handle_voice_state(
                &framework.serenity_context.http,
                &framework.serenity_context.cache,
                &framework.user_data.pool,
                framework.bot_id(),
                voice_state,
            )
            .await
            {
                tracing::warn!(
                    %error,
                    guild_id = voice_state.guild_id.map(|id| id.get()),
                    user_id = voice_state.user_id.get(),
                    "tempvoice: voice state handler failed"
                );
            }
        }
        serenity::FullEvent::ChannelDelete { channel, .. } => {
            if let Err(error) =
                tempvoice::service::handle_channel_delete(&framework.user_data.pool, channel).await
            {
                tracing::warn!(
                    %error,
                    guild_id = channel.guild_id.get(),
                    channel_id = channel.id.get(),
                    "tempvoice: channel delete handler failed"
                );
            }
            let http = framework.serenity_context.http.clone();
            let pool = framework.user_data.pool.clone();
            let bot_id = framework.bot_id();
            let channel = channel.clone();
            tokio::spawn(async move {
                if let Err(error) =
                    security::antinuke::handle_channel_delete(&http, &pool, bot_id, &channel).await
                {
                    tracing::warn!(
                        %error,
                        guild_id = channel.guild_id.get(),
                        channel_id = channel.id.get(),
                        "security: anti-nuke channel delete handler failed"
                    );
                }
            });
        }
        serenity::FullEvent::InteractionCreate { interaction } => match interaction {
            serenity::Interaction::Component(component)
                if component
                    .data
                    .custom_id
                    .starts_with(automod::verify::VERIFY_PREFIX) =>
            {
                if let Err(error) = automod::verify::handle_component(
                    &framework.serenity_context.http,
                    &framework.user_data.pool,
                    component,
                )
                .await
                {
                    tracing::warn!(%error, "verify: component handler failed");
                }
            }
            serenity::Interaction::Component(component)
                if component
                    .data
                    .custom_id
                    .starts_with(tempvoice::panel::PREFIX) =>
            {
                if let Err(error) = tempvoice::panel::handle_component(
                    &framework.serenity_context.http,
                    &framework.serenity_context.cache,
                    &framework.user_data.pool,
                    component,
                )
                .await
                {
                    tracing::warn!(%error, "tempvoice: panel button handler failed");
                }
            }
            serenity::Interaction::Component(component)
                if component
                    .data
                    .custom_id
                    .starts_with(giveaways::panel::PREFIX) =>
            {
                if let Err(error) = giveaways::panel::handle_component(
                    &framework.serenity_context.http,
                    &framework.user_data.pool,
                    component,
                )
                .await
                {
                    tracing::warn!(%error, "giveaways: entry button handler failed");
                }
            }
            serenity::Interaction::Modal(modal)
                if modal.data.custom_id.starts_with(tempvoice::panel::PREFIX) =>
            {
                if let Err(error) = tempvoice::panel::handle_modal(
                    &framework.serenity_context.http,
                    &framework.serenity_context.cache,
                    &framework.user_data.pool,
                    modal,
                )
                .await
                {
                    tracing::warn!(%error, "tempvoice: panel modal handler failed");
                }
            }
            _ => {}
        },
        _ => {}
    }
    Ok(())
}

/// Single error sink for command failures, check failures and framework errors.
pub async fn on_error(error: poise::FrameworkError<'_, Data, BotError>) {
    use poise::FrameworkError;

    match error {
        FrameworkError::Setup { error, .. } => {
            tracing::error!(%error, "framework setup failed");
        }
        FrameworkError::Command { error, ctx, .. } => match error {
            BotError::Denied(message) => {
                send_error(ctx, "Permission denied", message).await;
            }
            BotError::Usage(message) => {
                send_error(ctx, "Invalid request", message).await;
            }
            BotError::NotFound(message) => {
                send_error(ctx, "Not found", message).await;
            }
            BotError::GuildOnly => {
                send_error(
                    ctx,
                    "Server only",
                    "This command can only be used inside a server.".to_owned(),
                )
                .await;
            }
            other => {
                tracing::error!(
                    command = %ctx.command().qualified_name,
                    error = %other,
                    "command failed"
                );
                send_error(
                    ctx,
                    "Something went wrong",
                    "The error has been logged. Try again in a moment.".to_owned(),
                )
                .await;
            }
        },
        FrameworkError::CommandCheckFailed {
            error: None, ctx, ..
        } => {
            let module_name = Module::for_command(&ctx.command().qualified_name)
                .map(Module::title)
                .unwrap_or("This feature");
            send_error(
                ctx,
                "Module disabled",
                format!(
                    "**{module_name}** is disabled on this server. A server manager can enable it with `/config module`."
                ),
            )
            .await;
        }
        FrameworkError::CommandCheckFailed {
            error: Some(error),
            ctx,
            ..
        } => {
            tracing::error!(
                command = %ctx.command().qualified_name,
                %error,
                "command check failed"
            );
            send_error(
                ctx,
                "Something went wrong",
                "The error has been logged. Try again in a moment.".to_owned(),
            )
            .await;
        }
        FrameworkError::GuildOnly { ctx, .. } => {
            send_error(
                ctx,
                "Server only",
                "This command can only be used inside a server.".to_owned(),
            )
            .await;
        }
        FrameworkError::MissingBotPermissions {
            missing_permissions,
            ctx,
            ..
        } => {
            send_error(
                ctx,
                "Missing bot permissions",
                format!(
                    "I am missing these permissions: **{}**.",
                    missing_permissions.get_permission_names().join(", ")
                ),
            )
            .await;
        }
        FrameworkError::MissingUserPermissions {
            missing_permissions,
            ctx,
            ..
        } => {
            let names = missing_permissions
                .map(|permissions| permissions.get_permission_names().join(", "))
                .unwrap_or_else(|| "an unknown permission".to_owned());
            send_error(
                ctx,
                "Permission denied",
                format!("You need these permissions: **{names}**."),
            )
            .await;
        }
        other => {
            if let Err(report_error) = poise::builtins::on_error(other).await {
                tracing::error!(%report_error, "failed to report framework error");
            }
        }
    }
}

async fn send_error(ctx: Context<'_>, title: &str, message: String) {
    let embed = responder::error_embed(title, message);
    if let Err(error) = responder::reply_ephemeral(ctx, embed).await {
        tracing::warn!(%error, "failed to deliver error reply");
    }
}
