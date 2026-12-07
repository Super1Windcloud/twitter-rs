use std::{fmt, str::FromStr};

use chrono::{DateTime, FixedOffset, Local, SecondsFormat, Utc};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum TimeStyle {
    #[default]
    Relative,
    Absolute,
    Iso,
}

impl FromStr for TimeStyle {
    type Err = &'static str;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "relative" => Ok(Self::Relative),
            "absolute" => Ok(Self::Absolute),
            "iso" => Ok(Self::Iso),
            _ => Err("Time style must be relative, absolute, or iso"),
        }
    }
}

impl fmt::Display for TimeStyle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Relative => "relative",
            Self::Absolute => "absolute",
            Self::Iso => "iso",
        })
    }
}

pub(super) fn parse_twitter_time(raw: &str) -> Option<DateTime<FixedOffset>> {
    let (weekday, value) = raw.split_once(char::is_whitespace)?;
    // The Python parser recognizes the weekday but accepts a calendar date that disagrees.
    if !["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        .iter()
        .any(|day| weekday.eq_ignore_ascii_case(day))
    {
        return None;
    }
    let timestamp = DateTime::parse_from_str(value.trim_start(), "%b %d %H:%M:%S %z %Y").ok()?;
    (timestamp.timestamp_subsec_nanos() == 0).then_some(timestamp)
}

pub(crate) fn format_local_time(raw: &str) -> String {
    parse_twitter_time(raw).map_or_else(
        || raw.to_owned(),
        |dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        },
    )
}

pub(crate) fn format_iso8601(raw: &str) -> String {
    parse_twitter_time(raw).map_or_else(
        || raw.to_owned(),
        |dt| dt.to_rfc3339_opts(SecondsFormat::Secs, false),
    )
}

pub(crate) fn format_time(raw: &str, style: TimeStyle) -> String {
    match style {
        TimeStyle::Absolute => format_local_time(raw),
        TimeStyle::Iso => format_iso8601(raw),
        TimeStyle::Relative => parse_twitter_time(raw).map_or_else(
            || raw.to_owned(),
            |dt| relative(Utc::now().signed_duration_since(dt).num_seconds()),
        ),
    }
}

fn relative(seconds: i64) -> String {
    match seconds {
        ..0 => "just now".into(),
        0..60 => format!("{seconds}s ago"),
        60..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        86_400..2_592_000 => format!("{}d ago", seconds / 86_400),
        2_592_000..31_104_000 => format!("{}mo ago", seconds / 2_592_000),
        _ => format!("{}y ago", seconds / 31_536_000),
    }
}

#[cfg(test)]
mod tests {
    use super::{format_iso8601, relative};

    #[test]
    fn preserves_offset_and_accepts_unmatched_weekday() {
        assert_eq!(
            format_iso8601("Sat Mar 08 12:00:00 +0000 2026"),
            "2026-03-08T12:00:00+00:00"
        );
        assert_eq!(
            format_iso8601("Thu Jan 22 04:00:00 -0530 2026"),
            "2026-01-22T04:00:00-05:30"
        );
        assert_eq!(format_iso8601("not a date"), "not a date");
    }

    #[test]
    fn relative_time_preserves_the_legacy_month_and_year_boundaries() {
        assert_eq!(relative(-1), "just now");
        assert_eq!(relative(0), "0s ago");
        assert_eq!(relative(60), "1m ago");
        assert_eq!(relative(3_600), "1h ago");
        assert_eq!(relative(86_400), "1d ago");
        assert_eq!(relative(2_592_000), "1mo ago");
        assert_eq!(relative(31_104_000), "0y ago");
        assert_eq!(relative(31_536_000), "1y ago");
    }
}
