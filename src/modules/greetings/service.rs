//! Welcome and goodbye messages: template rendering, GIF validation and join/leave delivery.

use poise::serenity_prelude as serenity;
use serenity::{
    Cache, ChannelId, CreateAttachment, CreateEmbed, CreateMessage, GuildId, Http, Member, User,
    UserId,
};
use sqlx::SqlitePool;

use crate::core::error::BotError;
use crate::core::module::Module;
use crate::core::responder::no_mentions;
use crate::db::greetings as store;
use crate::db::models::GreetingSettings;
use crate::db::settings;

/// Discord embed description ceiling.
pub const MAX_DESCRIPTION_CHARS: usize = 4000;
/// Template length ceiling enforced by the config command and service.
pub const MAX_TEMPLATE_CHARS: usize = 1500;
/// Largest accepted custom GIF (Discord's default upload limit leaves headroom).
pub const MAX_GIF_BYTES: usize = 8 * 1024 * 1024;
/// Default welcome template.
pub const DEFAULT_WELCOME: &str = "Welcome {user} to **{server}**!";
/// Default goodbye template.
pub const DEFAULT_GOODBYE: &str = "**{name}** left the server. Goodbye!";

/// Which member lifecycle event a greeting belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GreetingKind {
    Welcome,
    Goodbye,
}

impl GreetingKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            GreetingKind::Welcome => "welcome",
            GreetingKind::Goodbye => "goodbye",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            GreetingKind::Welcome => "Welcome",
            GreetingKind::Goodbye => "Goodbye",
        }
    }

    pub const fn default_template(self) -> &'static str {
        match self {
            GreetingKind::Welcome => DEFAULT_WELCOME,
            GreetingKind::Goodbye => DEFAULT_GOODBYE,
        }
    }

    pub const fn gif_filename(self) -> &'static str {
        match self {
            GreetingKind::Welcome => "welcome.gif",
            GreetingKind::Goodbye => "goodbye.gif",
        }
    }
}

/// Values substituted into a greeting template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GreetingValues {
    pub user_id: UserId,
    pub display_name: String,
    pub username: String,
    pub server_name: String,
    pub member_count: u64,
}

/// Trims and bounds a greeting template. Empty templates are rejected.
pub fn validate_template(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("The message cannot be empty.".to_owned());
    }
    if trimmed.chars().count() > MAX_TEMPLATE_CHARS {
        return Err(format!(
            "Messages can be at most {MAX_TEMPLATE_CHARS} characters."
        ));
    }
    Ok(trimmed.to_owned())
}

/// Accepts only real GIF files within the upload ceiling.
pub fn validate_gif(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("The GIF file is empty.".to_owned());
    }
    if bytes.len() > MAX_GIF_BYTES {
        return Err(format!(
            "GIF files can be at most {} MB.",
            MAX_GIF_BYTES / (1024 * 1024)
        ));
    }
    let magic = bytes.get(..6).unwrap_or(bytes);
    if magic != b"GIF87a" && magic != b"GIF89a" {
        return Err("That file is not a GIF. Upload a .gif file.".to_owned());
    }
    Ok(())
}

/// Expands `{user}`, `{name}`, `{username}`, `{server}` and `{count}` in one pass.
///
/// Values are never re-scanned, so a display name containing `{server}` stays literal.
pub fn render_template(template: &str, values: &GreetingValues) -> String {
    let user_mention = format!("<@{}>", values.user_id.get());
    let count = values.member_count.to_string();
    let replacements: [(&str, &str); 5] = [
        ("{username}", &values.username),
        ("{server}", &values.server_name),
        ("{count}", &count),
        ("{user}", &user_mention),
        ("{name}", &values.display_name),
    ];
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(index) = rest.find('{') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        if let Some((token, value)) = replacements
            .iter()
            .find(|(token, _)| tail.starts_with(token))
        {
            out.push_str(value);
            rest = &tail[token.len()..];
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Clamps text to a character ceiling, appending an ellipsis when cut.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Renders the greeting embed, wiring `attachment://...` only when a GIF is stored.
pub fn build_embed(
    kind: GreetingKind,
    template: &str,
    color: u32,
    values: &GreetingValues,
    has_gif: bool,
) -> CreateEmbed {
    let rendered = truncate_chars(&render_template(template, values), MAX_DESCRIPTION_CHARS);
    let mut embed = CreateEmbed::new().description(rendered).color(color);
    if has_gif {
        embed = embed.image(format!("attachment://{}", kind.gif_filename()));
    }
    embed
}

/// Builds the uploadable attachment for a stored greeting GIF.
pub fn build_attachment(kind: GreetingKind, gif: &[u8]) -> CreateAttachment {
    CreateAttachment::bytes(gif.to_vec(), kind.gif_filename())
}

/// Template to use for a row: the configured text, or the kind's default when blank.
pub fn effective_template(kind: GreetingKind, settings: &GreetingSettings) -> &str {
    if settings.message.trim().is_empty() {
        kind.default_template()
    } else {
        &settings.message
    }
}

fn display_name_for(user: &User, member: Option<&Member>) -> String {
    member
        .and_then(|member| member.nick.clone())
        .or_else(|| user.global_name.clone())
        .unwrap_or_else(|| user.name.clone())
}

async fn send_event_greeting(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    kind: GreetingKind,
    guild_id: GuildId,
    user: &User,
    member: Option<&Member>,
) -> Result<(), BotError> {
    let Some(settings_row) = store::get_greeting(pool, guild_id, kind.as_str()).await? else {
        return Ok(());
    };
    if !settings_row.is_enabled() {
        return Ok(());
    }
    let Some(channel_id) = settings_row
        .channel_id
        .as_deref()
        .and_then(|raw| raw.parse::<u64>().ok())
        .map(ChannelId::new)
    else {
        return Ok(());
    };
    let (server_name, member_count) = {
        let Some(guild) = cache.guild(guild_id) else {
            tracing::warn!(
                guild_id = guild_id.get(),
                kind = kind.as_str(),
                "greetings: guild is not cached"
            );
            return Ok(());
        };
        (guild.name.clone(), guild.member_count)
    };
    let values = GreetingValues {
        user_id: user.id,
        display_name: display_name_for(user, member),
        username: user.name.clone(),
        server_name,
        member_count,
    };
    let template = effective_template(kind, &settings_row);
    let embed = build_embed(
        kind,
        template,
        settings_row.color_u32(),
        &values,
        settings_row.has_gif(),
    );
    let mut message = CreateMessage::new()
        .embed(embed)
        .allowed_mentions(no_mentions());
    if settings_row.has_gif() {
        if let Some(gif) = store::get_greeting_gif(pool, guild_id, kind.as_str()).await? {
            message = message.add_file(build_attachment(kind, &gif));
        }
    }
    if let Err(error) = channel_id.send_message(http, message).await {
        tracing::warn!(
            %error,
            guild_id = guild_id.get(),
            channel_id = channel_id.get(),
            kind = kind.as_str(),
            "greetings: message failed"
        );
    }
    Ok(())
}

/// Posts the welcome message for a human join when the greetings module is enabled.
pub async fn handle_member_join(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    member: &Member,
) -> Result<(), BotError> {
    if member.user.bot {
        return Ok(());
    }
    if !settings::is_module_enabled(pool, member.guild_id, Module::Greetings).await? {
        return Ok(());
    }
    send_event_greeting(
        http,
        cache,
        pool,
        GreetingKind::Welcome,
        member.guild_id,
        &member.user,
        Some(member),
    )
    .await
}

/// Posts the goodbye message for a human leave when the greetings module is enabled.
pub async fn handle_member_remove(
    http: &Http,
    cache: &Cache,
    pool: &SqlitePool,
    guild_id: GuildId,
    user: &User,
    member: Option<&Member>,
) -> Result<(), BotError> {
    if user.bot {
        return Ok(());
    }
    if !settings::is_module_enabled(pool, guild_id, Module::Greetings).await? {
        return Ok(());
    }
    send_event_greeting(
        http,
        cache,
        pool,
        GreetingKind::Goodbye,
        guild_id,
        user,
        member,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> GreetingValues {
        GreetingValues {
            user_id: UserId::new(42),
            display_name: "Nova".to_owned(),
            username: "nova_dev".to_owned(),
            server_name: "REXION".to_owned(),
            member_count: 1234,
        }
    }

    #[test]
    fn templates_expand_all_placeholders_in_one_pass() {
        let text = render_template(
            "Hi {user} ({name} / {username}) in {server} #{count}",
            &values(),
        );
        assert_eq!(text, "Hi <@42> (Nova / nova_dev) in REXION #1234");
    }

    #[test]
    fn placeholder_text_inside_names_is_not_reexpanded() {
        let mut custom = values();
        custom.display_name = "{server} {user}".to_owned();
        custom.username = "{count}".to_owned();
        assert_eq!(
            render_template("{name} / {username} / {server}", &custom),
            "{server} {user} / {count} / REXION"
        );
        assert_eq!(
            render_template("unknown {token} kept", &values()),
            "unknown {token} kept"
        );
    }

    #[test]
    fn defaults_and_validation_work() {
        assert_eq!(
            GreetingKind::Welcome.default_template(),
            "Welcome {user} to **{server}**!"
        );
        assert_eq!(
            GreetingKind::Goodbye.default_template(),
            "**{name}** left the server. Goodbye!"
        );
        assert_eq!(validate_template("  hi  ").unwrap(), "hi");
        assert!(validate_template("   ").is_err());
        assert!(validate_template(&"x".repeat(MAX_TEMPLATE_CHARS + 1)).is_err());
        assert_eq!(truncate_chars("abcdef", 5), "abcd…");
        assert_eq!(truncate_chars("abc", 5), "abc");
    }

    #[test]
    fn gif_validation_checks_magic_and_size() {
        assert!(validate_gif(b"GIF89a....").is_ok());
        assert!(validate_gif(b"GIF87a....").is_ok());
        assert!(validate_gif(b"PNG....").is_err());
        assert!(validate_gif(b"").is_err());
        let mut too_big = b"GIF89a".to_vec();
        too_big.resize(MAX_GIF_BYTES + 1, 0);
        assert!(validate_gif(&too_big).is_err());
    }

    #[test]
    fn blank_row_message_falls_back_to_default() {
        let row = GreetingSettings {
            guild_id: "1".to_owned(),
            kind: "welcome".to_owned(),
            channel_id: Some("2".to_owned()),
            message: "   ".to_owned(),
            color: 0,
            enabled: 1,
            has_gif: 0,
            updated_at: String::new(),
        };
        assert_eq!(
            effective_template(GreetingKind::Welcome, &row),
            DEFAULT_WELCOME
        );
    }
}
