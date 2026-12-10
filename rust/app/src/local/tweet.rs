use std::fmt::Write as _;
use std::{fs, io::ErrorKind, path::Path};

use chrono::{DateTime, NaiveDate};
use serde_json::{Value, json};

use super::{
    FilterConfig, FilterMode, Weights, format_iso8601, format_local_time, number_text, time, truthy,
};

pub(crate) const MISSING_METRICS: &str = "_missingMetrics";

pub(crate) fn record_missing_metrics(tweet: &mut Value, presence: [(&str, bool); 6]) {
    let missing: Vec<_> = presence
        .into_iter()
        .filter_map(|(key, present)| (!present).then_some(key))
        .collect();
    if !missing.is_empty() {
        tweet[MISSING_METRICS] = json!(missing);
    }
}

pub(crate) fn normalize_tweet_id(value: &str) -> Result<String, String> {
    let raw = value.trim();
    if raw.is_empty() {
        return Err("Tweet ID or URL is required".into());
    }

    let parsed = reqwest::Url::parse(raw).ok().filter(|url| url.has_host());
    let candidate = if let Some(url) = &parsed {
        let path = url.path().trim_end_matches('/');
        let (prefix, id) = path
            .rsplit_once('/')
            .ok_or_else(|| format!("Invalid tweet URL: {value}"))?;
        if !(prefix.ends_with("/status") || prefix.ends_with("/article")) || !valid_id(id) {
            return Err(format!("Invalid tweet URL: {value}"));
        }
        id
    } else {
        let last_segment = raw
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        last_segment.split(['?', '#']).next().unwrap_or_default()
    };
    if !valid_id(candidate) {
        return Err(format!("Invalid tweet ID: {value}"));
    }
    Ok(candidate.to_owned())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn filter_since(tweets: Vec<Value>, since: &str) -> Result<Vec<Value>, String> {
    let date = NaiveDate::parse_from_str(since, "%Y-%m-%d");
    let cutoff = date
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .ok_or_else(|| "Invalid --since date format. Use YYYY-MM-DD (e.g. 2026-01-15).".to_owned())?
        .and_utc();
    Ok(tweets
        .into_iter()
        .filter(|tweet| {
            tweet["createdAt"].as_str().is_some_and(|raw| {
                time::parse_twitter_time(raw)
                    .or_else(|| DateTime::parse_from_rfc2822(raw).ok())
                    .is_some_and(|stamp| stamp >= cutoff)
            })
        })
        .collect())
}

pub(crate) fn filter_tweets(tweets: Vec<Value>, config: &FilterConfig) -> Vec<Value> {
    let mut scored: Vec<(f64, Value)> = tweets
        .into_iter()
        .filter(|tweet| {
            let eligible_language = config.languages.is_empty()
                || config
                    .languages
                    .iter()
                    .any(|language| tweet["lang"].as_str() == Some(language));
            eligible_language && !(config.exclude_retweets && truthy(&tweet["isRetweet"]))
        })
        .map(|mut tweet| {
            let score = score_tweet(&tweet, &config.weights);
            // Decimal formatting rounds the original float, including ties like Python round().
            let score = format!("{score:.1}").parse::<f64>().unwrap_or(score);
            tweet["score"] = json!(score);
            (score, tweet)
        })
        .collect();
    scored.sort_by(|(left, _), (right, _)| {
        right.partial_cmp(left).unwrap_or(std::cmp::Ordering::Equal)
    });
    match config.mode {
        FilterMode::Top => scored.truncate(config.top_n),
        FilterMode::Score => scored.retain(|(score, _)| *score >= config.min_score),
        FilterMode::All => {}
    }
    scored.into_iter().map(|(_, tweet)| tweet).collect()
}

fn score_tweet(tweet: &Value, weights: &Weights) -> f64 {
    let metrics = &tweet["metrics"];
    let metric = |key: &str| metrics[key].as_f64().unwrap_or_default();
    weights.likes * metric("likes")
        + weights.retweets * metric("retweets")
        + weights.replies * metric("replies")
        + weights.bookmarks * metric("bookmarks")
        + weights.views_log * metric("views").max(1.0).log10()
}

pub(crate) fn load_tweets_from_json(path: &Path) -> Result<Vec<Value>, String> {
    let raw = fs::read_to_string(path).map_err(|error| {
        if error.kind() == ErrorKind::NotFound {
            format!("Input file not found: {}", path.display())
        } else {
            format!("Invalid tweet JSON file {}: {error}", path.display())
        }
    })?;
    parse_tweets(&raw)
        .map_err(|error| format!("Invalid tweet JSON file {}: {error}", path.display()))
}

fn parse_tweets(raw: &str) -> Result<Vec<Value>, String> {
    let parsed: Value = serde_json::from_str(raw).map_err(|error| error.to_string())?;
    let payload = match &parsed {
        Value::Object(map) if map.get("ok") == Some(&Value::Bool(true)) => &parsed["data"],
        _ => &parsed,
    };
    payload
        .as_array()
        .ok_or_else(|| "Tweet JSON payload must be a list".to_owned())?
        .iter()
        .filter(|item| item.is_object())
        .map(twt_from_export)
        .collect()
}

fn twt_from_export(tweet: &Value) -> Result<Value, String> {
    let author = import_mapping(&tweet["author"], "author")?;
    let metrics = import_mapping(&tweet["metrics"], "metrics")?;
    let get_text = |key: &str| required_text(&tweet[key]);
    let created = get_text("createdAt");
    let media: Vec<Value> = import_iterable(&tweet["media"], "media")?
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item.is_object())
        .map(media_from_export)
        .collect();
    let urls: Vec<String> = match import_iterable(&tweet["urls"], "urls")? {
        Value::Array(items) => items.iter().map(text).collect(),
        Value::String(chars) => chars.chars().map(|char| char.to_string()).collect(),
        Value::Object(map) => map.keys().cloned().collect(),
        _ => Vec::new(),
    };
    let score = if tweet["score"].is_null() {
        None
    } else {
        Some(float(&tweet["score"]).ok_or_else(|| "Invalid tweet score".to_owned())?)
    };
    let mut author_data = json!({
        "id": required_text(&author["id"]),
        "name": required_text(&author["name"]),
        "screenName": required_text(&author["screenName"]),
        "profileImageUrl": required_text(&author["profileImageUrl"]),
        "verified": truthy(&author["verified"]),
        "followers": integer_or_zero(&author["followers"], "followers")?,
        "following": integer_or_zero(&author["following"], "following")?,
    });
    for key in ["viewerFollowing", "viewerFollowedBy"] {
        if let Some(flag) = author[key].as_bool() {
            author_data[key] = Value::Bool(flag);
        }
    }
    let mut result = json!({
        "id": get_text("id"),
        "text": get_text("text"),
        "author": author_data,
        "metrics": {
            "likes": integer_or_zero(&metrics["likes"], "likes")?,
            "retweets": integer_or_zero(&metrics["retweets"], "retweets")?,
            "replies": integer_or_zero(&metrics["replies"], "replies")?,
            "quotes": integer_or_zero(&metrics["quotes"], "quotes")?,
            "views": integer_or_zero(&metrics["views"], "views")?,
            "bookmarks": integer_or_zero(&metrics["bookmarks"], "bookmarks")?,
        },
        "createdAt": created,
        "createdAtLocal": format_local_time(&created),
        "createdAtISO": format_iso8601(&created),
        "media": media,
        "urls": urls,
        "isRetweet": truthy(&tweet["isRetweet"]),
        "retweetedBy": optional_text(&tweet["retweetedBy"]),
        "lang": get_text("lang"),
        "score": score,
        "isSubscriberOnly": truthy(&tweet["isSubscriberOnly"]),
        "isPromoted": truthy(&tweet["isPromoted"]),
        "possiblySensitive": truthy(&tweet["possiblySensitive"]),
    });
    record_missing_metrics(
        &mut result,
        [
            "likes",
            "retweets",
            "replies",
            "quotes",
            "views",
            "bookmarks",
        ]
        .map(|key| (key, integer(&metrics[key]).is_some())),
    );
    for key in [
        "conversationId",
        "inReplyToStatusId",
        "inReplyToUserId",
        "inReplyToScreenName",
        "articleTitle",
        "articleText",
    ] {
        if let Some(value) = optional_text(&tweet[key]) {
            result[key] = Value::String(value);
        }
    }
    let quote = &tweet["quotedTweet"];
    if quote.is_object() {
        let author = import_mapping(&quote["author"], "quotedTweet.author")?;
        result["quotedTweet"] = json!({
            "id": required_text(&quote["id"]),
            "text": required_text(&quote["text"]),
            "author": {
                "screenName": required_text(&author["screenName"]),
                "name": required_text(&author["name"]),
            },
            "possiblySensitive": truthy(&quote["possiblySensitive"]),
        });
    }
    Ok(result)
}

fn import_mapping<'a>(value: &'a Value, key: &str) -> Result<&'a Value, String> {
    if !truthy(value) || value.is_object() {
        Ok(value)
    } else {
        Err(format!("Tweet {key} must be an object"))
    }
}

fn import_iterable<'a>(value: &'a Value, key: &str) -> Result<&'a Value, String> {
    if !truthy(value) || value.is_array() || value.is_string() || value.is_object() {
        Ok(value)
    } else {
        Err(format!("Tweet {key} must be a list, string, or object"))
    }
}

fn media_from_export(item: &Value) -> Value {
    let mut media = json!({
        "type": required_text(&item["type"]),
        "url": required_text(&item["url"]),
        "width": integer(&item["width"]),
        "height": integer(&item["height"]),
        "adultContent": truthy(&item["adultContent"]),
        "graphicViolence": truthy(&item["graphicViolence"]),
        "otherWarning": truthy(&item["otherWarning"]),
    });
    for key in ["posterUrl", "altText"] {
        if let Some(value) = optional_text(&item[key]) {
            media[key] = Value::String(value);
        }
    }
    if let Some(duration) = integer(&item["durationMs"]) {
        media["durationMs"] = duration;
    }
    media
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(items) => {
            let fields = items
                .iter()
                .map(|(key, value)| format!("{}: {}", quote(key), repr(value)));
            format!("{{{}}}", fields.collect::<Vec<_>>().join(", "))
        }
        _ => value.to_string(),
    }
}

fn repr(value: &Value) -> String {
    match value {
        Value::String(s) => quote(s),
        _ => text(value),
    }
}

fn quote(value: &str) -> String {
    let delimiter = if value.contains('\'') && !value.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut repr = String::with_capacity(value.len() + 2);
    repr.push(delimiter);
    for ch in value.chars() {
        match ch {
            '\\' => repr.push_str("\\\\"),
            '\n' => repr.push_str("\\n"),
            '\r' => repr.push_str("\\r"),
            '\t' => repr.push_str("\\t"),
            ch if ch == delimiter => {
                repr.push('\\');
                repr.push(ch);
            }
            ch if ch.is_control() || (ch != ' ' && ch.is_whitespace()) => {
                let code = u32::from(ch);
                if code <= 0xff {
                    let _ = write!(repr, "\\x{code:02x}");
                } else {
                    let _ = write!(repr, "\\u{code:04x}");
                }
            }
            ch => repr.push(ch),
        }
    }
    repr.push(delimiter);
    repr
}

fn optional_text(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text = text(value);
    (!text.is_empty()).then_some(text)
}

fn required_text(value: &Value) -> String {
    if truthy(value) {
        text(value)
    } else {
        String::new()
    }
}

fn integer_or_zero(value: &Value, key: &str) -> Result<Value, String> {
    if !truthy(value) {
        return Ok(json!(0));
    }
    integer(value).ok_or_else(|| format!("Invalid tweet integer value for {key}"))
}

fn integer(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(flag) => Some(json!(u8::from(*flag))),
        Value::Number(n) if n.is_i64() || n.is_u64() => Some(Value::Number(n.clone())),
        Value::Number(n) => n.as_f64().and_then(|number| {
            if (i64::MIN as f64..i64::MAX as f64).contains(&number) {
                Some(json!(number as i64))
            } else if (0.0..u64::MAX as f64).contains(&number) {
                Some(json!(number as u64))
            } else {
                None
            }
        }),
        Value::String(s) => {
            let digits = number_text(s)?;
            digits
                .parse::<i64>()
                .map(|number| json!(number))
                .or_else(|_| digits.parse::<u64>().map(|number| json!(number)))
                .ok()
        }
        _ => None,
    }
}

fn float(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_bool().map(|flag| f64::from(u8::from(flag))))
        .or_else(|| number_text(value.as_str()?)?.parse().ok())
        .filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        FilterConfig, FilterMode, filter_since, filter_tweets, normalize_tweet_id, parse_tweets,
    };

    #[test]
    fn normalizes_exported_data_and_ignores_non_objects() {
        let tweets = parse_tweets(r#"{"ok":true,"data":[false,{"id":123,"text":"🐦","createdAt":"Sat Mar 08 12:00:00 +0000 2026","author":{"viewerFollowing":true},"metrics":{"likes":"3"},"media":[{"type":"photo","durationMs":"30"}],"quotedTweet":{"id":"10"}}]}"#).unwrap();
        let tweet = &tweets[0];
        assert_eq!(tweets.len(), 1);
        assert_eq!(tweet["id"], "123");
        assert_eq!(tweet["author"]["screenName"], "");
        assert_eq!(tweet["author"]["viewerFollowing"], true);
        assert_eq!(tweet["createdAtISO"], "2026-03-08T12:00:00+00:00");
        assert_eq!(tweet["metrics"]["likes"], 3);
        assert_eq!(tweet["metrics"]["retweets"], 0);
        assert_eq!(tweet["media"][0]["durationMs"], 30);
        assert_eq!(tweet["quotedTweet"]["id"], "10");
        assert_eq!(tweet["score"], Value::Null);
        assert!(parse_tweets("{}").unwrap_err().contains("must be a list"));
        assert!(parse_tweets(r#"[{"metrics":{"likes":"many"}}]"#).is_err());
    }

    #[test]
    fn imports_decimal_numeric_strings_and_rejects_wrong_container_types() {
        let tweets = parse_tweets(
            r#"[{"metrics":{"likes":"١_０00","views":"-1_200"},"score":"1_00.5"},
                {"author":[],"metrics":false,"media":0,"urls":null}]"#,
        )
        .unwrap();
        assert_eq!(tweets[0]["metrics"]["likes"], 1000);
        assert_eq!(tweets[0]["metrics"]["views"], -1200);
        assert_eq!(tweets[0]["score"], 100.5);
        for input in [
            r#"[{"metrics":{"likes":"1__00"}}]"#,
            r#"[{"metrics":{"likes":"_100"}}]"#,
            r#"[{"author":"name"}]"#,
            r#"[{"metrics":[1]}]"#,
            r#"[{"media":1}]"#,
            r#"[{"urls":true}]"#,
            r#"[{"quotedTweet":{"author":"name"}}]"#,
        ] {
            assert!(parse_tweets(input).is_err(), "{input}");
        }
    }

    #[test]
    fn imports_nested_string_coercions() {
        let tweets = parse_tweets(
            r#"[{"text":{"quoted":"don't","items":[true,null,"a\nb"]},
                "articleTitle":["say \"yes\"",false]}]"#,
        )
        .unwrap();
        assert_eq!(
            tweets[0]["text"],
            r#"{'quoted': "don't", 'items': [True, None, 'a\nb']}"#
        );
        assert_eq!(tweets[0]["articleTitle"], r#"['say "yes"', False]"#);
    }

    #[test]
    fn score_filters_use_stable_order_for_ties() {
        let tweets = vec![
            json!({"id":"1","lang":"en","metrics":{"likes":10}}),
            json!({"id":"2","lang":"en","metrics":{"likes":10}}),
            json!({"id":"3","lang":"en","metrics":{"likes":100},"isRetweet":true}),
            json!({"id":"4","lang":"zh","metrics":{"likes":100}}),
            json!({"id":"5","lang":"en","metrics":{"likes":50,"retweets":3,"bookmarks":2,"replies":4,"views":10000}}),
        ];
        let config = FilterConfig {
            mode: FilterMode::Score,
            min_score: 10.0,
            languages: vec!["en".into()],
            exclude_retweets: true,
            ..FilterConfig::default()
        };
        let ranked = filter_tweets(tweets, &config);
        assert_eq!(
            ranked
                .iter()
                .map(|tweet| tweet["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["5", "1", "2"]
        );
        assert_eq!(ranked[0]["score"], 79.0);
    }

    #[test]
    fn accepts_ids_article_urls_and_bookmark_cutoffs() {
        assert_eq!(normalize_tweet_id(" 123 "), Ok("123".into()));
        assert_eq!(
            normalize_tweet_id("https://x.com/i/article/456?x=1"),
            Ok("456".into())
        );
        assert_eq!(normalize_tweet_id("alice/status/456#f"), Ok("456".into()));
        assert!(normalize_tweet_id("https://x.com/456").is_err());
        let tweets = vec![
            json!({"createdAt": "Sat Mar 08 00:00:00 +0000 2026"}),
            json!({"createdAt": "Sat Mar 07 23:00:00 +0000 2026"}),
            json!({"createdAt": "not a date"}),
        ];
        assert_eq!(filter_since(tweets, "2026-03-08").unwrap().len(), 1);
    }
}
