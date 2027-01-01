//! Duration parsing/formatting and the database timestamp helpers.

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DurationError {
    #[error("duration is empty")]
    Empty,
    #[error("expected a number at position {0}")]
    ExpectedNumber(usize),
    #[error("missing unit after number (use s, m, h, d or w)")]
    MissingUnit,
    #[error("unknown unit `{0}` (use s, m, h, d or w)")]
    UnknownUnit(String),
    #[error("duration is out of range")]
    OutOfRange,
    #[error("duration must be greater than zero")]
    Zero,
}

/// Parses durations such as `30s`, `10m`, `2h30m`, `1d 12h`, `1w`.
///
/// Units are case-insensitive and may be spelled out (`seconds`, `min`, `hours`, ...).
/// Bare numbers without a unit are rejected.
pub fn parse_duration(input: &str) -> Result<TimeDelta, DurationError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DurationError::Empty);
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut index = 0;
    let mut total_secs: i64 = 0;
    let mut parsed_any = false;

    while index < chars.len() {
        while index < chars.len() && (chars[index].is_whitespace() || chars[index] == ',') {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }

        let number_start = index;
        while index < chars.len() && chars[index].is_ascii_digit() {
            index += 1;
        }
        if index == number_start {
            return Err(DurationError::ExpectedNumber(number_start));
        }
        let number: String = chars[number_start..index].iter().collect();
        let value: i64 = number.parse().map_err(|_| DurationError::OutOfRange)?;

        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        if index >= chars.len() {
            return Err(DurationError::MissingUnit);
        }

        let unit_start = index;
        while index < chars.len() && chars[index].is_alphabetic() {
            index += 1;
        }
        if index == unit_start {
            return Err(DurationError::MissingUnit);
        }
        let unit: String = chars[unit_start..index]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();

        let multiplier: i64 = match unit.as_str() {
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "d" | "day" | "days" => 86_400,
            "w" | "week" | "weeks" => 604_800,
            _ => return Err(DurationError::UnknownUnit(unit)),
        };

        let part = value
            .checked_mul(multiplier)
            .ok_or(DurationError::OutOfRange)?;
        total_secs = total_secs
            .checked_add(part)
            .ok_or(DurationError::OutOfRange)?;
        parsed_any = true;
    }

    if !parsed_any {
        return Err(DurationError::Empty);
    }
    if total_secs == 0 {
        return Err(DurationError::Zero);
    }
    TimeDelta::try_seconds(total_secs).ok_or(DurationError::OutOfRange)
}

/// Compact human-readable duration: `2d 3h 15m 4s`.
pub fn format_duration(duration: TimeDelta) -> String {
    let mut secs = duration.num_seconds();
    if secs <= 0 {
        return "0s".to_owned();
    }

    let weeks = secs / 604_800;
    secs %= 604_800;
    let days = secs / 86_400;
    secs %= 86_400;
    let hours = secs / 3_600;
    secs %= 3_600;
    let minutes = secs / 60;
    secs %= 60;

    let mut parts = Vec::new();
    if weeks > 0 {
        parts.push(format!("{weeks}w"));
    }
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if secs > 0 {
        parts.push(format!("{secs}s"));
    }
    parts.join(" ")
}

/// Formats a UTC timestamp for storage. Fixed-width seconds with `Z` so SQL comparisons work.
pub fn to_db(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Current UTC time in storage format.
pub fn now_db() -> String {
    to_db(Utc::now())
}

/// Parses a timestamp written by [`to_db`].
pub fn parse_db(value: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
    Ok(DateTime::parse_from_rfc3339(value)?.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_units() {
        assert_eq!(parse_duration("45s").unwrap(), TimeDelta::seconds(45));
        assert_eq!(parse_duration("10m").unwrap(), TimeDelta::seconds(600));
        assert_eq!(parse_duration("2h").unwrap(), TimeDelta::seconds(7_200));
        assert_eq!(parse_duration("3d").unwrap(), TimeDelta::seconds(259_200));
        assert_eq!(parse_duration("1w").unwrap(), TimeDelta::seconds(604_800));
    }

    #[test]
    fn parses_combined_and_spelled_units() {
        assert_eq!(parse_duration("2h30m").unwrap(), TimeDelta::seconds(9_000));
        assert_eq!(
            parse_duration("1d 12h").unwrap(),
            TimeDelta::seconds(129_600)
        );
        assert_eq!(
            parse_duration("1w, 2 days, 3 hours").unwrap(),
            TimeDelta::seconds(604_800 + 172_800 + 10_800)
        );
        assert_eq!(
            parse_duration("90 Minutes").unwrap(),
            TimeDelta::seconds(5_400)
        );
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(parse_duration(""), Err(DurationError::Empty));
        assert_eq!(parse_duration("   "), Err(DurationError::Empty));
        assert_eq!(parse_duration("30"), Err(DurationError::MissingUnit));
        assert_eq!(parse_duration("h"), Err(DurationError::ExpectedNumber(0)));
        assert_eq!(
            parse_duration("5x"),
            Err(DurationError::UnknownUnit("x".to_owned()))
        );
        assert_eq!(parse_duration("0s"), Err(DurationError::Zero));
        assert_eq!(
            parse_duration("99999999999999999999999d"),
            Err(DurationError::OutOfRange)
        );
        assert_eq!(
            parse_duration("999999999999d"),
            Err(DurationError::OutOfRange)
        );
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(TimeDelta::seconds(0)), "0s");
        assert_eq!(format_duration(TimeDelta::seconds(-5)), "0s");
        assert_eq!(format_duration(TimeDelta::seconds(9_000)), "2h 30m");
        assert_eq!(
            format_duration(TimeDelta::seconds(604_800 + 86_400 + 3_600 + 60 + 1)),
            "1w 1d 1h 1m 1s"
        );
        assert_eq!(format_duration(TimeDelta::seconds(45)), "45s");
    }

    #[test]
    fn timestamps_round_trip() {
        let stamp = now_db();
        assert!(stamp.ends_with('Z'));
        assert_eq!(stamp.len(), 20);
        let parsed = parse_db(&stamp).unwrap();
        let drift = (Utc::now() - parsed).num_seconds().abs();
        assert!(drift < 5, "timestamp drifted by {drift}s");
    }
}
