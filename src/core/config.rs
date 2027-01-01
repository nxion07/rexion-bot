use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use poise::serenity_prelude::{ChannelId, GuildId};

/// Default dashboard bind address (loopback only).
pub const DEFAULT_DASHBOARD_ADDR: &str = "127.0.0.1:8080";
/// Default public dashboard URL used to build the OAuth redirect URI.
pub const DEFAULT_DASHBOARD_BASE_URL: &str = "http://127.0.0.1:8080";

/// Startup configuration read from the environment (see `.env.example`).
#[derive(Clone)]
pub struct Config {
    pub discord_token: String,
    pub database_path: PathBuf,
    pub dev_guild_id: Option<GuildId>,
    /// Fallback channel for invite join/leave announcements when a guild has not configured one.
    pub invite_log_channel: Option<ChannelId>,
    /// Present when `DISCORD_CLIENT_ID` and `DISCORD_CLIENT_SECRET` are configured.
    pub dashboard: Option<DashboardConfig>,
}

/// Optional embedded web dashboard configuration (Discord OAuth2 + axum listener).
#[derive(Clone)]
pub struct DashboardConfig {
    pub client_id: String,
    pub client_secret: String,
    /// Public base URL without a trailing slash, e.g. `https://bot.example.com`.
    pub base_url: String,
    pub addr: SocketAddr,
}

impl DashboardConfig {
    /// Session cookies carry `Secure` when the dashboard is served over HTTPS.
    pub fn secure_cookies(&self) -> bool {
        self.base_url.starts_with("https://")
    }

    pub fn redirect_uri(&self) -> String {
        format!("{}/auth/callback", self.base_url)
    }
}

impl fmt::Debug for DashboardConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DashboardConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("addr", &self.addr)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("DISCORD_TOKEN is missing or empty; copy .env.example to .env and fill it in")]
    MissingToken,
    #[error("DEV_GUILD_ID is not a valid guild id: {0}")]
    InvalidDevGuildId(String),
    #[error("INVITE_LOG_CHANNEL_ID is not a valid channel id: {0}")]
    InvalidInviteLogChannel(String),
    #[error(
        "DISCORD_CLIENT_ID and DISCORD_CLIENT_SECRET must both be set to enable the dashboard"
    )]
    IncompleteDashboard,
    #[error("DISCORD_CLIENT_ID is not a valid Discord application id: {0}")]
    InvalidDashboardClientId(String),
    #[error("DASHBOARD_BASE_URL must start with http:// or https:// and contain no spaces: {0}")]
    InvalidDashboardBaseUrl(String),
    #[error("DASHBOARD_ADDR is not a valid socket address such as 127.0.0.1:8080: {0}")]
    InvalidDashboardAddr(String),
}

impl Config {
    /// Reads configuration from process environment variables.
    pub fn from_env() -> Result<Self, ConfigError> {
        let discord_token = std::env::var("DISCORD_TOKEN")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or(ConfigError::MissingToken)?;

        let database_path = std::env::var("DATABASE_PATH")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("data/rexion.db"));

        let dev_guild_id = match std::env::var("DEV_GUILD_ID") {
            Ok(raw) if !raw.trim().is_empty() => {
                let trimmed = raw.trim();
                let id: u64 = trimmed
                    .parse()
                    .map_err(|_| ConfigError::InvalidDevGuildId(trimmed.to_owned()))?;
                Some(GuildId::new(id))
            }
            _ => None,
        };

        let invite_log_channel = parse_optional_channel(
            std::env::var("INVITE_LOG_CHANNEL_ID").ok(),
            ConfigError::InvalidInviteLogChannel,
        )?;

        let dashboard = build_dashboard_config(
            std::env::var("DISCORD_CLIENT_ID").ok(),
            std::env::var("DISCORD_CLIENT_SECRET").ok(),
            std::env::var("DASHBOARD_BASE_URL").ok(),
            resolve_dashboard_addr(
                std::env::var("DASHBOARD_ADDR").ok(),
                std::env::var("SERVER_PORT").ok(),
            ),
        )?;

        Ok(Self {
            discord_token,
            database_path,
            dev_guild_id,
            invite_log_channel,
            dashboard,
        })
    }
}

/// Parses an optional snowflake environment value; blank values are treated as unset.
fn parse_optional_channel(
    raw: Option<String>,
    make_error: fn(String) -> ConfigError,
) -> Result<Option<ChannelId>, ConfigError> {
    match raw {
        Some(value) if !value.trim().is_empty() => {
            let trimmed = value.trim();
            let id: u64 = trimmed
                .parse()
                .map_err(|_| make_error(trimmed.to_owned()))?;
            Ok(Some(ChannelId::new(id)))
        }
        _ => Ok(None),
    }
}

/// Uses `DASHBOARD_ADDR` when set; otherwise falls back to `0.0.0.0:$SERVER_PORT` for container
/// platforms (such as Bot Uptime) that inject the port to expose.
fn resolve_dashboard_addr(explicit: Option<String>, server_port: Option<String>) -> Option<String> {
    let clean = |value: Option<String>| {
        value
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty())
    };
    if let Some(addr) = clean(explicit) {
        return Some(addr);
    }
    clean(server_port).map(|port| format!("0.0.0.0:{port}"))
}

/// Validates raw dashboard environment values. Returns `Ok(None)` when neither OAuth credential
/// is present, which keeps the dashboard disabled.
pub fn build_dashboard_config(
    client_id: Option<String>,
    client_secret: Option<String>,
    base_url: Option<String>,
    addr: Option<String>,
) -> Result<Option<DashboardConfig>, ConfigError> {
    let clean = |value: Option<String>| {
        value
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty())
    };
    let client_id = clean(client_id);
    let client_secret = clean(client_secret);

    let (client_id, client_secret) = match (client_id, client_secret) {
        (Some(client_id), Some(client_secret)) => (client_id, client_secret),
        (None, None) => return Ok(None),
        _ => return Err(ConfigError::IncompleteDashboard),
    };

    if client_id.parse::<u64>().is_err() {
        return Err(ConfigError::InvalidDashboardClientId(client_id));
    }

    let base_url = clean(base_url)
        .unwrap_or_else(|| DEFAULT_DASHBOARD_BASE_URL.to_owned())
        .trim_end_matches('/')
        .to_owned();
    let valid_base = (base_url.starts_with("http://") || base_url.starts_with("https://"))
        && !base_url.chars().any(char::is_whitespace)
        && base_url
            .split_once("://")
            .is_some_and(|(_, rest)| !rest.is_empty());
    if !valid_base {
        return Err(ConfigError::InvalidDashboardBaseUrl(base_url));
    }

    let addr_raw = clean(addr).unwrap_or_else(|| DEFAULT_DASHBOARD_ADDR.to_owned());
    let addr = addr_raw
        .parse::<SocketAddr>()
        .map_err(|_| ConfigError::InvalidDashboardAddr(addr_raw))?;

    Ok(Some(DashboardConfig {
        client_id,
        client_secret,
        base_url,
        addr,
    }))
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token must never end up in logs.
        f.debug_struct("Config")
            .field("discord_token", &"<redacted>")
            .field("database_path", &self.database_path)
            .field("dev_guild_id", &self.dev_guild_id)
            .field("invite_log_channel", &self.invite_log_channel)
            .field("dashboard", &self.dashboard)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_is_optional() {
        let none = build_dashboard_config(None, None, None, None).expect("disabled");
        assert!(none.is_none());
        let blank = build_dashboard_config(
            Some("  ".to_owned()),
            Some(String::new()),
            Some(" ".to_owned()),
            None,
        )
        .expect("blank treated as unset");
        assert!(blank.is_none());
    }

    #[test]
    fn dashboard_requires_both_oauth_credentials() {
        assert!(matches!(
            build_dashboard_config(Some("123".to_owned()), None, None, None),
            Err(ConfigError::IncompleteDashboard)
        ));
        assert!(matches!(
            build_dashboard_config(None, Some("secret".to_owned()), None, None),
            Err(ConfigError::IncompleteDashboard)
        ));
    }

    #[test]
    fn dashboard_validates_values_and_applies_defaults() {
        let config = build_dashboard_config(
            Some(" 1585679536819802194 ".to_owned()),
            Some(" super-secret ".to_owned()),
            None,
            None,
        )
        .expect("valid")
        .expect("enabled");
        assert_eq!(config.client_id, "1585679536819802194");
        assert_eq!(config.client_secret, "super-secret");
        assert_eq!(config.base_url, DEFAULT_DASHBOARD_BASE_URL);
        assert_eq!(config.addr, "127.0.0.1:8080".parse().unwrap());
        assert!(!config.secure_cookies());
        assert_eq!(config.redirect_uri(), "http://127.0.0.1:8080/auth/callback");

        let public = build_dashboard_config(
            Some("123".to_owned()),
            Some("secret".to_owned()),
            Some("https://bot.example.com/".to_owned()),
            Some("0.0.0.0:9000".to_owned()),
        )
        .expect("valid")
        .expect("enabled");
        assert_eq!(public.base_url, "https://bot.example.com");
        assert_eq!(
            public.redirect_uri(),
            "https://bot.example.com/auth/callback"
        );
        assert_eq!(public.addr, "0.0.0.0:9000".parse().unwrap());
        assert!(public.secure_cookies());

        // Debug output never exposes the secret value.
        let debug = format!("{public:?}");
        assert!(!debug.contains("super-secret"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn dashboard_rejects_bad_values() {
        assert!(matches!(
            build_dashboard_config(
                Some("not-a-number".to_owned()),
                Some("secret".to_owned()),
                None,
                None
            ),
            Err(ConfigError::InvalidDashboardClientId(_))
        ));
        for bad_url in ["ftp://example.com", "example.com", "https://", "http://a b"] {
            assert!(
                matches!(
                    build_dashboard_config(
                        Some("123".to_owned()),
                        Some("secret".to_owned()),
                        Some(bad_url.to_owned()),
                        None
                    ),
                    Err(ConfigError::InvalidDashboardBaseUrl(_))
                ),
                "base url {bad_url} should be rejected"
            );
        }
        assert!(matches!(
            build_dashboard_config(
                Some("123".to_owned()),
                Some("secret".to_owned()),
                None,
                Some("not-an-address".to_owned())
            ),
            Err(ConfigError::InvalidDashboardAddr(_))
        ));
    }

    #[test]
    fn dashboard_addr_falls_back_to_server_port() {
        assert_eq!(
            resolve_dashboard_addr(None, Some(" 9123 ".to_owned())).as_deref(),
            Some("0.0.0.0:9123")
        );
        assert_eq!(
            resolve_dashboard_addr(Some("127.0.0.1:8080".to_owned()), Some("9123".to_owned()))
                .as_deref(),
            Some("127.0.0.1:8080")
        );
        assert_eq!(resolve_dashboard_addr(None, None), None);
        assert_eq!(
            resolve_dashboard_addr(Some("  ".to_owned()), Some(String::new())),
            None
        );
    }

    #[test]
    fn invite_log_channel_parsing() {
        assert_eq!(
            parse_optional_channel(None, ConfigError::InvalidInviteLogChannel).expect("unset"),
            None
        );
        assert_eq!(
            parse_optional_channel(Some("  ".to_owned()), ConfigError::InvalidInviteLogChannel)
                .expect("blank"),
            None
        );
        assert_eq!(
            parse_optional_channel(
                Some(" 1392067625965850714 ".to_owned()),
                ConfigError::InvalidInviteLogChannel
            )
            .expect("valid"),
            Some(ChannelId::new(1392067625965850714))
        );
        assert!(matches!(
            parse_optional_channel(
                Some("not-a-channel".to_owned()),
                ConfigError::InvalidInviteLogChannel
            ),
            Err(ConfigError::InvalidInviteLogChannel(_))
        ));
    }
}
