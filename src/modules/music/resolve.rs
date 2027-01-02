//! yt-dlp lookup: turns a search query or a URL into a playable [`TrackInfo`].

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;

/// Longest accepted search string (characters).
pub const MAX_QUERY_CHARS: usize = 200;
/// Environment variable that overrides yt-dlp binary discovery.
pub const YTDLP_ENV: &str = "YTDLP_PATH";

const YTDLP_TIMEOUT: Duration = Duration::from_secs(25);
const YOUTUBE_WATCH_PREFIX: &str = "https://www.youtube.com/watch?v=";
const YTDLP_CANDIDATES: [&str; 8] = [
    "data/bin/yt-dlp",
    "data/bin/yt-dlp.exe",
    "./data/bin/yt-dlp",
    "./data/bin/yt-dlp.exe",
    "yt-dlp",
    "yt-dlp.exe",
    "./yt-dlp",
    "./yt-dlp.exe",
];

/// Everything Songbird and the embeds need to know about one resolved track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackInfo {
    pub id: String,
    pub title: String,
    /// Watch URL handed to Songbird's yt-dlp input.
    pub url: String,
    pub duration: Option<u64>,
    pub author: Option<String>,
    pub thumbnail: Option<String>,
    pub live: bool,
}

impl TrackInfo {
    /// Human duration for embeds: `3:33`, `1:02:05`, `LIVE` or `unknown`.
    pub fn duration_label(&self) -> String {
        match self.duration {
            Some(seconds) => format_clock(seconds),
            None if self.live => "LIVE".to_owned(),
            None => "unknown".to_owned(),
        }
    }
}

/// Formats seconds as `m:ss` or `h:mm:ss`.
pub fn format_clock(total_seconds: u64) -> String {
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// A validated user input: either a direct http(s) URL or a search string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputKind {
    Url(String),
    Search(String),
}

/// Why a lookup could not produce a playable track.
///
/// Messages are safe to show in Discord: they never include yt-dlp's stderr.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
    #[error("give me a song name or a link to play")]
    EmptyQuery,
    #[error("that search is too long (max {max} characters)")]
    QueryTooLong { max: usize },
    #[error("only http and https links are supported")]
    UnsupportedUrl,
    #[error("that link is not valid")]
    InvalidUrl,
    #[error("no playable result was found")]
    NoResults,
    #[error("yt-dlp did not return usable track data")]
    Parse,
    #[error("yt-dlp is not installed or could not be started")]
    Process,
    #[error("yt-dlp exited with an error")]
    Failed,
    #[error("looking up that track timed out; try again")]
    Timeout,
}

/// Validates and classifies raw user input before anything is spawned.
pub fn classify_input(raw: &str) -> Result<InputKind, ResolveError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ResolveError::EmptyQuery);
    }
    if trimmed.chars().count() > MAX_QUERY_CHARS {
        return Err(ResolveError::QueryTooLong {
            max: MAX_QUERY_CHARS,
        });
    }
    if trimmed.contains("://") {
        let lower = trimmed.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return Err(ResolveError::UnsupportedUrl);
        }
        let parsed = url::Url::parse(trimmed).map_err(|_| ResolveError::InvalidUrl)?;
        if parsed.host_str().is_none() {
            return Err(ResolveError::InvalidUrl);
        }
        return Ok(InputKind::Url(trimmed.to_owned()));
    }
    Ok(InputKind::Search(trimmed.to_owned()))
}

/// Builds the yt-dlp argument list. The target is always the last argument.
pub fn ytdlp_args(kind: &InputKind) -> Vec<String> {
    let mut args = vec!["-J".to_owned()];
    let target = match kind {
        InputKind::Url(url) => url.clone(),
        InputKind::Search(query) => {
            args.push("--flat-playlist".to_owned());
            format!("ytsearch1:{query}")
        }
    };
    args.extend([
        "--no-playlist".to_owned(),
        "--no-warnings".to_owned(),
        "--no-progress".to_owned(),
        target,
    ]);
    args
}

/// Picks the yt-dlp binary: explicit override, bundled data paths, local files, then `PATH`.
pub fn choose_ytdlp_path(env_override: Option<&str>, exists: impl Fn(&Path) -> bool) -> String {
    if let Some(value) = env_override.map(str::trim).filter(|v| !v.is_empty()) {
        return value.to_owned();
    }
    for candidate in YTDLP_CANDIDATES {
        if exists(Path::new(candidate)) {
            return candidate.to_owned();
        }
    }
    "yt-dlp".to_owned()
}

/// Resolves the yt-dlp binary against the real environment.
pub fn resolve_ytdlp_path() -> String {
    let env_override = std::env::var(YTDLP_ENV).ok();
    choose_ytdlp_path(env_override.as_deref(), |path| path.exists())
}

/// Resolves a raw user input into track metadata, spawning yt-dlp once.
pub async fn resolve_track(program: &str, raw_input: &str) -> Result<TrackInfo, ResolveError> {
    let kind = classify_input(raw_input)?;
    let args = ytdlp_args(&kind);
    let output = run_ytdlp(program, &args).await?;
    parse_output(&output)
}

/// Parses the JSON emitted by `yt-dlp -J` for both search and video lookups.
pub fn parse_output(output: &str) -> Result<TrackInfo, ResolveError> {
    let value: Value = serde_json::from_str(output).map_err(|_| ResolveError::Parse)?;
    if let Some(entries) = value.get("entries").and_then(Value::as_array) {
        let Some(entry) = entries.first() else {
            return Err(ResolveError::NoResults);
        };
        return parse_entry(entry).ok_or(ResolveError::NoResults);
    }
    parse_entry(&value).ok_or(ResolveError::Parse)
}

fn parse_entry(entry: &Value) -> Option<TrackInfo> {
    let text = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };

    let id = text("id").unwrap_or_default();
    let title = text("title")
        .or_else(|| text("fulltitle"))
        .unwrap_or_else(|| "Unknown title".to_owned());
    let url = match text("webpage_url").or_else(|| text("url")) {
        Some(url) if url.starts_with("http://") || url.starts_with("https://") => url,
        _ if !id.is_empty() => format!("{YOUTUBE_WATCH_PREFIX}{id}"),
        _ => return None,
    };
    let duration = entry
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|duration| duration.is_finite() && *duration > 0.0)
        .map(|duration| duration.round() as u64);
    let author = text("uploader").or_else(|| text("channel"));
    let thumbnail = text("thumbnail")
        .or_else(|| (!id.is_empty()).then(|| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")));
    let live = entry
        .get("is_live")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || matches!(
            text("live_status").as_deref(),
            Some("is_live" | "is_upcoming")
        );

    Some(TrackInfo {
        id,
        title,
        url,
        duration,
        author,
        thumbnail,
        live,
    })
}

async fn run_ytdlp(program: &str, args: &[String]) -> Result<String, ResolveError> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = command.spawn().map_err(|error| {
        tracing::warn!(%error, program, "music: failed to start yt-dlp");
        ResolveError::Process
    })?;

    let output = tokio::time::timeout(YTDLP_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| ResolveError::Timeout)?
        .map_err(|error| {
            tracing::warn!(%error, "music: yt-dlp process failed");
            ResolveError::Process
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::debug!(
            status = output.status.code(),
            stderr = %truncate_for_log(stderr.trim(), 400),
            "music: yt-dlp exited unsuccessfully"
        );
        return Err(ResolveError::Failed);
    }

    String::from_utf8(output.stdout).map_err(|_| ResolveError::Parse)
}

fn truncate_for_log(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_video_json() -> &'static str {
        r#"{
            "id": "dQw4w9WgXcQ",
            "title": "Rick Astley - Never Gonna Give You Up",
            "webpage_url": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "duration": 213,
            "uploader": "Rick Astley",
            "thumbnail": "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.webp",
            "is_live": false,
            "live_status": "not_live"
        }"#
    }

    #[test]
    fn parses_video_json_with_thumbnail() {
        let track = parse_output(sample_video_json()).unwrap();
        assert_eq!(track.id, "dQw4w9WgXcQ");
        assert_eq!(track.title, "Rick Astley - Never Gonna Give You Up");
        assert_eq!(track.url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(track.duration, Some(213));
        assert_eq!(track.author.as_deref(), Some("Rick Astley"));
        assert_eq!(
            track.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.webp")
        );
        assert!(!track.live);
    }

    #[test]
    fn parses_flat_search_entries() {
        let json = r#"{
            "_type": "playlist",
            "entries": [
                {
                    "id": "7FwDP17XPlk",
                    "title": "Rick Astley - Never Gonna Give You Up",
                    "duration": 214,
                    "uploader": "Amazing Lyrics",
                    "channel": "Amazing Lyrics",
                    "url": "https://www.youtube.com/watch?v=7FwDP17XPlk"
                },
                {
                    "id": "other",
                    "title": "Second result",
                    "url": "https://www.youtube.com/watch?v=other"
                }
            ]
        }"#;
        let track = parse_output(json).unwrap();
        assert_eq!(track.id, "7FwDP17XPlk");
        assert_eq!(track.url, "https://www.youtube.com/watch?v=7FwDP17XPlk");
        assert_eq!(track.duration, Some(214));
        assert_eq!(track.author.as_deref(), Some("Amazing Lyrics"));
        assert_eq!(
            track.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/7FwDP17XPlk/hqdefault.jpg")
        );
    }

    #[test]
    fn empty_search_results_are_reported() {
        assert_eq!(
            parse_output(r#"{"_type":"playlist","entries":[]}"#),
            Err(ResolveError::NoResults)
        );
        assert_eq!(
            parse_output(r#"{"_type":"playlist","entries":null}"#),
            Err(ResolveError::Parse)
        );
    }

    #[test]
    fn malformed_or_empty_objects_are_rejected() {
        assert_eq!(parse_output("not json"), Err(ResolveError::Parse));
        assert_eq!(parse_output("{}"), Err(ResolveError::Parse));
        assert_eq!(
            parse_output(r#"{"id":"abc","title":"No URL"}"#)
                .unwrap()
                .url,
            "https://www.youtube.com/watch?v=abc"
        );
    }

    #[test]
    fn live_and_partial_durations_are_handled() {
        let live = parse_output(
            r#"{"id":"live1234567","title":"Live now","is_live":true,"duration":null}"#,
        )
        .unwrap();
        assert!(live.live);
        assert_eq!(live.duration, None);
        assert_eq!(live.duration_label(), "LIVE");

        let upcoming =
            parse_output(r#"{"id":"up","title":"Soon","live_status":"is_upcoming"}"#).unwrap();
        assert!(upcoming.live);

        let unknown = parse_output(r#"{"id":"x","title":"Zero","duration":0}"#).unwrap();
        assert_eq!(unknown.duration, None);
        assert_eq!(unknown.duration_label(), "unknown");

        let fractional = parse_output(r#"{"id":"x","title":"Frac","duration":212.6}"#).unwrap();
        assert_eq!(fractional.duration, Some(213));
    }

    #[test]
    fn title_falls_back_to_fulltitle_then_placeholder() {
        let full = parse_output(r#"{"url":"https://example.com/a","fulltitle":"Full"}"#).unwrap();
        assert_eq!(full.title, "Full");
        let none = parse_output(r#"{"url":"https://example.com/a"}"#).unwrap();
        assert_eq!(none.title, "Unknown title");
    }

    #[test]
    fn classifies_search_and_url_inputs() {
        assert_eq!(
            classify_input("  never gonna give you up  "),
            Ok(InputKind::Search("never gonna give you up".to_owned()))
        );
        assert_eq!(
            classify_input("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Ok(InputKind::Url(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned()
            ))
        );
        assert_eq!(classify_input("   "), Err(ResolveError::EmptyQuery));
        assert_eq!(
            classify_input("ftp://example.com/file"),
            Err(ResolveError::UnsupportedUrl)
        );
        assert_eq!(classify_input("https://"), Err(ResolveError::InvalidUrl));
        assert_eq!(
            classify_input("https://[::1"),
            Err(ResolveError::InvalidUrl)
        );
    }

    #[test]
    fn enforces_query_length_limit() {
        let max = "a".repeat(MAX_QUERY_CHARS);
        assert!(classify_input(&max).is_ok());
        let over = "a".repeat(MAX_QUERY_CHARS + 1);
        assert_eq!(
            classify_input(&over),
            Err(ResolveError::QueryTooLong {
                max: MAX_QUERY_CHARS
            })
        );
    }

    #[test]
    fn builds_ytdlp_arguments() {
        let search = ytdlp_args(&InputKind::Search("lofi beats".to_owned()));
        assert_eq!(search[0], "-J");
        assert!(search.contains(&"--flat-playlist".to_owned()));
        assert!(search.contains(&"--no-playlist".to_owned()));
        assert!(search.contains(&"--no-warnings".to_owned()));
        assert_eq!(search.last().unwrap(), "ytsearch1:lofi beats");

        let url = ytdlp_args(&InputKind::Url("https://youtu.be/dQw4w9WgXcQ".to_owned()));
        assert_eq!(url[0], "-J");
        assert!(!url.contains(&"--flat-playlist".to_owned()));
        assert_eq!(url.last().unwrap(), "https://youtu.be/dQw4w9WgXcQ");
    }

    #[test]
    fn chooses_ytdlp_binary_in_priority_order() {
        let override_path = choose_ytdlp_path(Some(" /opt/bin/yt-dlp "), |_| true);
        assert_eq!(override_path, "/opt/bin/yt-dlp");

        let bundled = choose_ytdlp_path(None, |path| path == Path::new("data/bin/yt-dlp"));
        assert_eq!(bundled, "data/bin/yt-dlp");

        let local = choose_ytdlp_path(None, |path| path == Path::new("./yt-dlp.exe"));
        assert_eq!(local, "./yt-dlp.exe");

        let path_fallback = choose_ytdlp_path(None, |_| false);
        assert_eq!(path_fallback, "yt-dlp");

        let blank_override = choose_ytdlp_path(Some("   "), |_| false);
        assert_eq!(blank_override, "yt-dlp");
    }

    #[test]
    fn formats_clock_durations() {
        assert_eq!(format_clock(0), "0:00");
        assert_eq!(format_clock(59), "0:59");
        assert_eq!(format_clock(213), "3:33");
        assert_eq!(format_clock(3_600), "1:00:00");
        assert_eq!(format_clock(3_725), "1:02:05");
    }

    #[test]
    fn truncates_log_text_by_characters() {
        assert_eq!(truncate_for_log("abcdef", 3), "abc");
        assert_eq!(truncate_for_log("héllo", 2), "hé");
    }
}
