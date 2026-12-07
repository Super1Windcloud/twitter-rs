use chrono::NaiveDate;

/// Operands for composing an advanced X search query.
#[derive(Debug, Default)]
pub(crate) struct SearchOptions<'a> {
    pub(crate) query: &'a str,
    pub(crate) from_user: Option<&'a str>,
    pub(crate) to_user: Option<&'a str>,
    pub(crate) lang: Option<&'a str>,
    pub(crate) since: Option<&'a str>,
    pub(crate) until: Option<&'a str>,
    pub(crate) has: &'a [String],
    pub(crate) exclude: &'a [String],
    pub(crate) min_likes: Option<u64>,
    pub(crate) min_retweets: Option<u64>,
}

pub(crate) fn build_search_query(options: SearchOptions<'_>) -> Result<String, String> {
    let lang = non_empty(options.lang).map(str::to_ascii_lowercase);
    if lang.as_deref().is_some_and(|lang| !valid_language(lang)) {
        return Err("--lang must be an ISO language code like en or zh-cn".into());
    }
    parse_search_date("--since", options.since)?;
    parse_search_date("--until", options.until)?;
    let since = non_empty(options.since);
    let until = non_empty(options.until);
    if since.zip(until).is_some_and(|(since, until)| since > until) {
        return Err("--since must be on or before --until".into());
    }

    let mut parts = Vec::new();
    if let Some(query) = non_empty(Some(options.query)) {
        parts.push(query.to_owned());
    }
    for (operator, value) in [
        ("from", handle(options.from_user)),
        ("to", handle(options.to_user)),
        ("lang", lang.as_deref()),
        ("since", since),
        ("until", until),
    ] {
        if let Some(value) = value {
            parts.push(format!("{operator}:{value}"));
        }
    }
    parts.extend(
        options
            .has
            .iter()
            .map(|value| format!("filter:{}", value.to_lowercase())),
    );
    parts.extend(
        options
            .exclude
            .iter()
            .map(|value| format!("-filter:{}", value.to_lowercase())),
    );
    if let Some(value) = options.min_likes {
        parts.push(format!("min_faves:{value}"));
    }
    if let Some(value) = options.min_retweets {
        parts.push(format!("min_retweets:{value}"));
    }
    Ok(parts.join(" "))
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn handle(value: Option<&str>) -> Option<&str> {
    non_empty(value)
        .map(|value| value.trim_start_matches('@'))
        .filter(|value| !value.is_empty())
}

fn valid_language(lang: &str) -> bool {
    let bytes = lang.as_bytes();
    (2..=15).contains(&bytes.len())
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphabetic() || *b == b'-')
}

pub(crate) fn parse_search_date(
    flag: &str,
    value: Option<&str>,
) -> Result<Option<NaiveDate>, String> {
    let Some(value) = non_empty(value) else {
        return Ok(None);
    };
    let invalid = || format!("{flag} must be in YYYY-MM-DD format");
    if value
        .get(..4)
        .is_none_or(|year| !year.bytes().all(|b| b.is_ascii_digit()) || year == "0000")
    {
        return Err(invalid());
    }
    // date.fromisoformat also accepts compact calendar dates and ISO week dates.
    let parsed = match value.as_bytes() {
        [_, _, _, _, b'-', b'W', _, _, b'-', _] => NaiveDate::parse_from_str(value, "%G-W%V-%u"),
        [_, _, _, _, b'-', _, _, b'-', _, _] => NaiveDate::parse_from_str(value, "%Y-%m-%d"),
        [_, _, _, _, b'W', _, _, _] => NaiveDate::parse_from_str(value, "%GW%V%u"),
        [_, _, _, _, b'-', b'W', _, _] => {
            NaiveDate::parse_from_str(&format!("{value}-1"), "%G-W%V-%u")
        }
        [_, _, _, _, b'W', _, _] => NaiveDate::parse_from_str(&format!("{value}1"), "%GW%V%u"),
        [_, _, _, _, _, _, _, _] => NaiveDate::parse_from_str(value, "%Y%m%d"),
        _ => return Err(invalid()),
    };
    parsed.map(Some).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::{SearchOptions, build_search_query, parse_search_date};

    #[test]
    fn parses_search_dates_for_rfc3339_query_parameters() {
        assert_eq!(parse_search_date("--since", Some("   ")), Ok(None));
        for input in ["20260401", "2026-W14-3", " 2026-04-01 "] {
            let date = parse_search_date("--since", Some(input)).unwrap().unwrap();
            assert_eq!(date.to_string(), "2026-04-01");
        }
    }

    #[test]
    fn orders_search_operators_and_supports_unicode_text() {
        assert_eq!(
            build_search_query(SearchOptions {
                query: "  検索 🐦  ",
                from_user: Some(" @@rustlang "),
                to_user: Some("@demo"),
                lang: Some(" EN "),
                since: Some("2026-01-01"),
                until: Some("2026-02-28"),
                has: &["Links".into(), "images".into()],
                exclude: &["retweets".into()],
                min_likes: Some(5),
                min_retweets: Some(0),
            }),
            Ok("検索 🐦 from:rustlang to:demo lang:en since:2026-01-01 until:2026-02-28 filter:links filter:images -filter:retweets min_faves:5 min_retweets:0".into())
        );
    }

    #[test]
    fn validates_date_range_and_language() {
        for (options, error) in [
            (
                SearchOptions {
                    since: Some("2026-02-29"),
                    ..Default::default()
                },
                "--since must be in YYYY-MM-DD format",
            ),
            (
                SearchOptions {
                    since: Some("2026-03-02"),
                    until: Some("2026-03-01"),
                    ..Default::default()
                },
                "--since must be on or before --until",
            ),
            (
                SearchOptions {
                    lang: Some("英文"),
                    ..Default::default()
                },
                "--lang must be an ISO language code like en or zh-cn",
            ),
        ] {
            assert_eq!(build_search_query(options), Err(error.into()));
        }
        for since in ["20260401", "2026W13", "2026-W13", "2026-W13-2"] {
            assert_eq!(
                build_search_query(SearchOptions {
                    since: Some(since),
                    ..Default::default()
                }),
                Ok(format!("since:{since}"))
            );
        }
    }
}
