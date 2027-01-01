//! Pure message filters and the in-memory flood/duplicate tracker used by AutoMod.

use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use poise::serenity_prelude::{GuildId, UserId};
use regex::Regex;

use crate::db::models::BlockedWord;

/// Minimum number of alphabetic characters before the caps filter can fire.
pub const MIN_CAPS_LETTERS: u32 = 10;
/// Hard ceiling on tracked users in one [`SpamTracker`].
pub const MAX_TRACKED_USERS: usize = 20_000;
/// Message timestamps kept per user, enough for the largest configurable threshold.
const MAX_HITS_PER_USER: usize = 64;

static INVITE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:https?://)?(?:www\.)?(?:discord\.(?:gg|io|me|li)|discord(?:app)?\.com/invite)/[a-z0-9-]+",
    )
    .expect("valid invite regex")
});

static LINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:https?://|www\.)[^\s<>()\[\]]+").expect("valid link regex")
});

static MENTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<@[!&]?\d+>").expect("valid mention regex"));

/// Inputs to the static (stateless) filter pass.
pub struct StaticFilterConfig<'a> {
    pub block_invites: bool,
    pub block_links: bool,
    pub block_caps: bool,
    pub caps_percent: u8,
    pub mention_limit: u32,
    pub blocked_words: &'a [BlockedWord],
}

/// One detected rule violation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterHit {
    Invite,
    Link,
    BlockedWord(String),
    Mentions(u32),
    Caps { uppercase: u32, letters: u32 },
}

impl FilterHit {
    /// Short human-readable reason used in case reasons and log embeds.
    pub fn summary(&self) -> String {
        match self {
            FilterHit::Invite => "invite link".to_owned(),
            FilterHit::Link => "external link".to_owned(),
            FilterHit::BlockedWord(word) => format!("blocked word `{word}`"),
            FilterHit::Mentions(count) => format!("{count} mentions"),
            FilterHit::Caps { uppercase, letters } => {
                format!("excessive caps ({uppercase}/{letters})")
            }
        }
    }
}

pub fn contains_invite(content: &str) -> bool {
    INVITE_RE.is_match(content)
}

pub fn contains_link(content: &str) -> bool {
    LINK_RE.is_match(content)
}

/// Case-insensitive blocked-word lookup.
///
/// With `whole_word` enabled the match must not be bordered by alphanumeric characters or `_`
/// on either side, so `"ass"` does not fire on `"class"` but does fire on `"ass!"`.
pub fn contains_blocked_word(content: &str, word: &str, whole_word: bool) -> bool {
    let needle = word.trim().to_lowercase();
    if needle.is_empty() {
        return false;
    }
    let haystack = content.to_lowercase();
    if !whole_word {
        return haystack.contains(&needle);
    }

    let is_word_char = |ch: char| ch.is_alphanumeric() || ch == '_';
    for (start, matched) in haystack.match_indices(&needle) {
        let end = start + matched.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !is_word_char(ch));
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|ch| !is_word_char(ch));
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

/// Counts user, role, `@everyone` and `@here` mentions.
pub fn mention_count(content: &str) -> u32 {
    let mut count = MENTION_RE.find_iter(content).count() as u32;
    let lower = content.to_lowercase();
    count += lower.matches("@everyone").count() as u32;
    count += lower.matches("@here").count() as u32;
    count
}

/// Returns `(uppercase_letters, total_letters)` across the message.
pub fn caps_stats(content: &str) -> (u32, u32) {
    let mut letters = 0u32;
    let mut uppercase = 0u32;
    for ch in content.chars().filter(|ch| ch.is_alphabetic()) {
        letters += 1;
        if ch.is_uppercase() {
            uppercase += 1;
        }
    }
    (uppercase, letters)
}

pub fn caps_exceeds(uppercase: u32, letters: u32, percent: u8) -> bool {
    if letters < MIN_CAPS_LETTERS {
        return false;
    }
    u64::from(uppercase) * 100 >= u64::from(percent) * u64::from(letters)
}

/// Percent of letters that are uppercase, rounded down. Returns 0 when there are no letters.
pub fn caps_ratio(uppercase: u32, letters: u32) -> u32 {
    uppercase
        .saturating_mul(100)
        .checked_div(letters)
        .unwrap_or(0)
}

/// Runs every enabled stateless filter and returns the hits in a stable order.
pub fn detect_static(content: &str, config: &StaticFilterConfig<'_>) -> Vec<FilterHit> {
    let mut hits = Vec::new();

    let invite = contains_invite(content);
    if config.block_invites && invite {
        hits.push(FilterHit::Invite);
    }

    if config.block_links {
        // When invites are already reported, strip them so a plain invite is not counted twice.
        // When invite filtering is off, a bare invite still counts as a link.
        let has_link = if config.block_invites && invite {
            let stripped = INVITE_RE.replace_all(content, " ");
            LINK_RE.is_match(&stripped)
        } else {
            invite || LINK_RE.is_match(content)
        };
        if has_link {
            hits.push(FilterHit::Link);
        }
    }

    for blocked in config.blocked_words {
        if !contains_blocked_word(content, &blocked.word, blocked.whole_word != 0) {
            continue;
        }
        let duplicate = hits.iter().any(
            |hit| matches!(hit, FilterHit::BlockedWord(existing) if existing == &blocked.word),
        );
        if !duplicate {
            hits.push(FilterHit::BlockedWord(blocked.word.clone()));
        }
    }

    if config.mention_limit > 0 {
        let count = mention_count(content);
        if count > config.mention_limit {
            hits.push(FilterHit::Mentions(count));
        }
    }

    if config.block_caps {
        let (uppercase, letters) = caps_stats(content);
        if caps_exceeds(uppercase, letters, config.caps_percent) {
            hits.push(FilterHit::Caps { uppercase, letters });
        }
    }

    hits
}

// ---------------------------------------------------------------------------------------------
// Spam tracking (flood + duplicate)
// ---------------------------------------------------------------------------------------------

/// Thresholds for the spam tracker. A threshold below 2 disables that check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpamPolicy {
    pub flood_threshold: usize,
    pub duplicate_threshold: usize,
    pub window_secs: u64,
}

impl SpamPolicy {
    pub fn enabled(&self) -> bool {
        self.flood_threshold >= 2 || self.duplicate_threshold >= 2
    }
}

/// Result of recording one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpamVerdict {
    Clean,
    Duplicate { count: usize },
    Flood { count: usize },
}

impl SpamVerdict {
    pub fn is_spam(self) -> bool {
        !matches!(self, SpamVerdict::Clean)
    }

    pub fn summary(self) -> Option<String> {
        match self {
            SpamVerdict::Clean => None,
            SpamVerdict::Duplicate { count } => Some(format!("duplicate message x{count}")),
            SpamVerdict::Flood { count } => Some(format!("flood ({count} messages)")),
        }
    }
}

#[derive(Debug)]
struct SpamEntry {
    hits: VecDeque<Instant>,
    last_content: String,
    last_at: Instant,
    duplicate_streak: usize,
}

/// Bounded per-user message tracker. Keyed by `(guild_id, user_id)`.
#[derive(Debug)]
pub struct SpamTracker {
    entries: HashMap<(u64, u64), SpamEntry>,
    max_entries: usize,
}

impl Default for SpamTracker {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: MAX_TRACKED_USERS,
        }
    }
}

impl SpamTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tracker with a custom user ceiling (used by tests).
    pub fn with_limit(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries: max_entries.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Records a message at `now` and returns whether it completed a duplicate or flood burst.
    ///
    /// Triggering clears the burst so the next message starts a fresh window.
    pub fn record_and_check(
        &mut self,
        guild_id: GuildId,
        user_id: UserId,
        content: &str,
        policy: SpamPolicy,
        now: Instant,
    ) -> SpamVerdict {
        if !policy.enabled() {
            return SpamVerdict::Clean;
        }

        let key = (guild_id.get(), user_id.get());
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.evict_oldest();
        }

        let window = Duration::from_secs(policy.window_secs.max(1));
        let entry = self.entries.entry(key).or_insert_with(|| SpamEntry {
            hits: VecDeque::new(),
            last_content: String::new(),
            last_at: now,
            duplicate_streak: 0,
        });

        let normalized = normalize_content(content);
        let within_window = now.saturating_duration_since(entry.last_at) <= window;
        if entry.last_content == normalized && within_window {
            entry.duplicate_streak = entry.duplicate_streak.saturating_add(1);
        } else {
            entry.duplicate_streak = 1;
        }
        entry.last_content = normalized;
        entry.last_at = now;

        if policy.duplicate_threshold >= 2 && entry.duplicate_streak >= policy.duplicate_threshold {
            let count = entry.duplicate_streak;
            entry.duplicate_streak = 0;
            entry.hits.clear();
            return SpamVerdict::Duplicate { count };
        }

        if policy.flood_threshold >= 2 {
            entry.hits.push_back(now);
            while let Some(front) = entry.hits.front() {
                if now.saturating_duration_since(*front) > window {
                    entry.hits.pop_front();
                } else {
                    break;
                }
            }
            while entry.hits.len() > MAX_HITS_PER_USER {
                entry.hits.pop_front();
            }
            if entry.hits.len() >= policy.flood_threshold {
                let count = entry.hits.len();
                entry.hits.clear();
                entry.duplicate_streak = 0;
                return SpamVerdict::Flood { count };
            }
        }

        SpamVerdict::Clean
    }

    fn evict_oldest(&mut self) {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_at)
            .map(|(key, _)| *key);
        if let Some(key) = oldest {
            self.entries.remove(&key);
        }
    }
}

fn normalize_content(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    for (index, word) in content.split_whitespace().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push_str(&word.to_lowercase());
    }
    out
}

static GLOBAL_SPAM: LazyLock<Mutex<SpamTracker>> = LazyLock::new(|| Mutex::new(SpamTracker::new()));

/// Records a live message against the process-wide tracker.
pub fn check_spam(
    guild_id: GuildId,
    user_id: UserId,
    content: &str,
    policy: SpamPolicy,
) -> SpamVerdict {
    check_spam_at(guild_id, user_id, content, policy, Instant::now())
}

pub fn check_spam_at(
    guild_id: GuildId,
    user_id: UserId,
    content: &str,
    policy: SpamPolicy,
    now: Instant,
) -> SpamVerdict {
    let mut tracker = GLOBAL_SPAM
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    tracker.record_and_check(guild_id, user_id, content, policy, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, whole_word: bool) -> BlockedWord {
        BlockedWord {
            guild_id: "1".to_owned(),
            word: text.to_owned(),
            whole_word: i64::from(whole_word),
            created_at: String::new(),
        }
    }

    fn config<'a>(words: &'a [BlockedWord]) -> StaticFilterConfig<'a> {
        StaticFilterConfig {
            block_invites: false,
            block_links: false,
            block_caps: false,
            caps_percent: 70,
            mention_limit: 0,
            blocked_words: words,
        }
    }

    #[test]
    fn blocked_words_substring_and_whole_word() {
        assert!(contains_blocked_word("Buy SCAM tokens now", "scam", false));
        assert!(contains_blocked_word("buy scam tokens", "scam", true));
        assert!(!contains_blocked_word("class assignment", "ass", true));
        assert!(contains_blocked_word("you are an ass!", "ass", true));
        assert!(contains_blocked_word("ass", "ass", true));
        assert!(!contains_blocked_word("snake_case", "case", true));
        assert!(!contains_blocked_word("anything", "   ", true));
    }

    #[test]
    fn invite_and_link_detection() {
        for sample in [
            "join discord.gg/abc123",
            "https://discord.com/invite/rexion",
            "discordapp.com/invite/xyz",
            "WWW.DISCORD.GG/Test",
        ] {
            assert!(contains_invite(sample), "{sample}");
        }
        assert!(!contains_invite("discord is cool"));
        assert!(contains_link("see https://example.com/page"));
        assert!(contains_link("visit www.example.com now"));
        assert!(!contains_link("no links here"));

        let words: Vec<BlockedWord> = Vec::new();
        let mut cfg = config(&words);
        cfg.block_invites = true;
        cfg.block_links = true;
        // A pure invite is reported once, as an invite.
        assert_eq!(
            detect_static("join discord.gg/abc", &cfg),
            vec![FilterHit::Invite]
        );
        // An invite plus another link reports both.
        assert_eq!(
            detect_static("join discord.gg/abc and https://example.com", &cfg),
            vec![FilterHit::Invite, FilterHit::Link]
        );
        // With invite blocking off, links still catch invites.
        cfg.block_invites = false;
        assert_eq!(
            detect_static("join discord.gg/abc", &cfg),
            vec![FilterHit::Link]
        );
    }

    #[test]
    fn caps_filter_needs_ten_letters() {
        assert_eq!(caps_stats("HELLO world"), (5, 10));
        assert!(caps_exceeds(10, 10, 70));
        assert!(!caps_exceeds(6, 10, 70));
        assert!(caps_exceeds(7, 10, 70));
        // Short all-caps messages are ignored.
        assert!(!caps_exceeds(2, 2, 70));
        assert_eq!(caps_ratio(5, 10), 50);
        assert_eq!(caps_ratio(0, 0), 0);

        let words: Vec<BlockedWord> = Vec::new();
        let mut cfg = config(&words);
        cfg.block_caps = true;
        let hits = detect_static("THIS IS ALL SHOUTING", &cfg);
        assert_eq!(
            hits,
            vec![FilterHit::Caps {
                uppercase: 17,
                letters: 17
            }]
        );
        let hits = detect_static("THIS MESSAGE IS VERY LOUD INDEED", &cfg);
        assert!(matches!(hits.as_slice(), [FilterHit::Caps { .. }]));
        assert!(detect_static("hello there friends", &cfg).is_empty());
    }

    #[test]
    fn mention_counting_and_limit() {
        assert_eq!(mention_count("hey <@123> and <@!456>"), 2);
        assert_eq!(mention_count("<@&789> role"), 1);
        assert_eq!(mention_count("@everyone look @here"), 2);
        assert_eq!(mention_count("plain text"), 0);

        let words: Vec<BlockedWord> = Vec::new();
        let mut cfg = config(&words);
        cfg.mention_limit = 2;
        assert!(detect_static("<@1> <@2>", &cfg).is_empty());
        assert_eq!(
            detect_static("<@1> <@2> <@3>", &cfg),
            vec![FilterHit::Mentions(3)]
        );
    }

    #[test]
    fn static_detect_combines_hits_in_order() {
        let words = vec![word("scam", true), word("free nitro", false)];
        let mut cfg = config(&words);
        cfg.block_invites = true;
        cfg.block_caps = true;
        cfg.caps_percent = 60;
        cfg.mention_limit = 1;
        let hits = detect_static(
            "FREE NITRO SCAM NOW OK GO LETS discord.gg/abc <@1> <@2>",
            &cfg,
        );
        assert_eq!(
            hits,
            vec![
                FilterHit::Invite,
                FilterHit::BlockedWord("scam".to_owned()),
                FilterHit::BlockedWord("free nitro".to_owned()),
                FilterHit::Mentions(2),
                FilterHit::Caps {
                    uppercase: 24,
                    letters: 36
                },
            ]
        );
    }

    #[test]
    fn flood_tracker_triggers_at_threshold_and_resets() {
        let mut tracker = SpamTracker::new();
        let guild = GuildId::new(1);
        let user = UserId::new(2);
        let policy = SpamPolicy {
            flood_threshold: 4,
            duplicate_threshold: 0,
            window_secs: 5,
        };
        let start = Instant::now();
        for index in 0..3 {
            let verdict = tracker.record_and_check(
                guild,
                user,
                &format!("message {index}"),
                policy,
                start + Duration::from_millis(index * 500),
            );
            assert_eq!(verdict, SpamVerdict::Clean);
        }
        let verdict = tracker.record_and_check(
            guild,
            user,
            "message 3",
            policy,
            start + Duration::from_millis(1_500),
        );
        assert_eq!(verdict, SpamVerdict::Flood { count: 4 });
        // Burst resets after firing.
        let verdict = tracker.record_and_check(
            guild,
            user,
            "message 4",
            policy,
            start + Duration::from_millis(1_600),
        );
        assert_eq!(verdict, SpamVerdict::Clean);
    }

    #[test]
    fn flood_window_expires_old_messages() {
        let mut tracker = SpamTracker::new();
        let guild = GuildId::new(1);
        let user = UserId::new(2);
        let policy = SpamPolicy {
            flood_threshold: 3,
            duplicate_threshold: 0,
            window_secs: 5,
        };
        let start = Instant::now();
        assert_eq!(
            tracker.record_and_check(guild, user, "a", policy, start),
            SpamVerdict::Clean
        );
        assert_eq!(
            tracker.record_and_check(guild, user, "b", policy, start + Duration::from_secs(3)),
            SpamVerdict::Clean
        );
        // First message is now older than the 5s window and must not count.
        assert_eq!(
            tracker.record_and_check(guild, user, "c", policy, start + Duration::from_secs(6)),
            SpamVerdict::Clean
        );
        assert_eq!(
            tracker.record_and_check(guild, user, "d", policy, start + Duration::from_secs(7)),
            SpamVerdict::Flood { count: 3 }
        );
    }

    #[test]
    fn duplicate_tracker_is_case_and_space_insensitive() {
        let mut tracker = SpamTracker::new();
        let guild = GuildId::new(1);
        let user = UserId::new(2);
        let policy = SpamPolicy {
            flood_threshold: 0,
            duplicate_threshold: 3,
            window_secs: 10,
        };
        let start = Instant::now();
        assert_eq!(
            tracker.record_and_check(guild, user, "Buy  now", policy, start),
            SpamVerdict::Clean
        );
        assert_eq!(
            tracker.record_and_check(
                guild,
                user,
                "buy now",
                policy,
                start + Duration::from_secs(1)
            ),
            SpamVerdict::Clean
        );
        assert_eq!(
            tracker.record_and_check(
                guild,
                user,
                "  BUY NOW ",
                policy,
                start + Duration::from_secs(2)
            ),
            SpamVerdict::Duplicate { count: 3 }
        );
        // Different users and different content do not share streaks.
        assert_eq!(
            tracker.record_and_check(
                GuildId::new(3),
                user,
                "BUY NOW",
                policy,
                start + Duration::from_secs(3)
            ),
            SpamVerdict::Clean
        );
        assert_eq!(
            tracker.record_and_check(
                guild,
                user,
                "something else",
                policy,
                start + Duration::from_secs(3)
            ),
            SpamVerdict::Clean
        );
    }

    #[test]
    fn tracker_stays_bounded() {
        let mut tracker = SpamTracker::with_limit(3);
        let policy = SpamPolicy {
            flood_threshold: 2,
            duplicate_threshold: 0,
            window_secs: 5,
        };
        let start = Instant::now();
        for id in 0..10u64 {
            let _ = tracker.record_and_check(
                GuildId::new(1),
                UserId::new(id + 1),
                "hello",
                policy,
                start + Duration::from_millis(id),
            );
        }
        assert_eq!(tracker.len(), 3);
        assert!(!tracker.is_empty());
    }

    #[test]
    fn disabled_policy_does_nothing() {
        let mut tracker = SpamTracker::new();
        let policy = SpamPolicy {
            flood_threshold: 0,
            duplicate_threshold: 1,
            window_secs: 5,
        };
        assert!(!policy.enabled());
        let start = Instant::now();
        for _ in 0..5 {
            assert_eq!(
                tracker.record_and_check(GuildId::new(1), UserId::new(2), "same", policy, start),
                SpamVerdict::Clean
            );
        }
        assert!(tracker.is_empty());
    }
}
