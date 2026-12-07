use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::Path,
};

use serde_json::{Value, json};

use crate::{
    args::OutputArgs,
    error::{Error, Result},
    local::{TimeStyle, format_local_time, format_time},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Json,
    Yaml,
    Human,
}

impl Mode {
    pub fn resolve(args: &OutputArgs) -> Result<Self> {
        match (args.as_json, args.as_yaml) {
            (true, true) => return Err(Error::usage("Use only one of --json or --yaml.")),
            (true, false) => return Ok(Self::Json),
            (false, true) => return Ok(Self::Yaml),
            (false, false) => {}
        }
        Ok(
            match env::var("OUTPUT")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "json" => Self::Json,
                "yaml" => Self::Yaml,
                "rich" => Self::Human,
                _ if io::stdout().is_terminal() => Self::Human,
                _ => Self::Yaml,
            },
        )
    }

    fn format(self, payload: &Value) -> Result<String> {
        match self {
            // Keep strings such as ISO timestamps and "yes" typed as strings in YAML 1.1 readers.
            Self::Yaml => {
                serde_saphyr::to_string(payload).map_err(|err| Error::api(err.to_string()))
            }
            Self::Json | Self::Human => {
                serde_json::to_string_pretty(payload).map_err(|err| Error::api(err.to_string()))
            }
        }
    }

    pub fn success(self, data: Value, cursor: Option<String>) -> Result<()> {
        if self == Self::Human {
            return line(&self.format(&data)?);
        }
        let mut payload = json!({"ok": true, "schema_version": "1", "data": data});
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            payload["pagination"] = json!({"nextCursor": cursor});
        }
        line(&self.format(&payload)?)
    }

    pub fn error(self, error: &Error) {
        if error.usage || self == Self::Human {
            eprintln!("Error: {}", error.message);
            return;
        }
        let mut payload = json!({
            "ok": false, "schema_version": "1",
            "error": {"code": error.code, "message": error.message}
        });
        if let Some(details) = &error.details {
            payload["error"]["details"] = details.clone();
        }
        if let Ok(text) = self.format(&payload) {
            let _ = line(&text);
        }
    }

    pub fn save(self, path: &Path, value: &Value) -> Result<()> {
        save_text(path, &self.format(value)?)
    }

    pub fn result(self, data: Value, title: &str) -> Result<()> {
        if self != Self::Human {
            return self.success(data, None);
        }
        human_line(title)?;
        if let Some(url) = data["url"].as_str() {
            human_line(url)?;
        }
        Ok(())
    }
}

pub(crate) fn save_text(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text)
        .map_err(|err| Error::api(format!("Failed to write {}: {err}", path.display())))
}

pub(crate) fn line(value: &str) -> Result<()> {
    write_line(io::stdout().lock(), value)
}

pub(crate) fn human_line(value: &str) -> Result<()> {
    write_line(io::stderr().lock(), &terminal(value))
}

fn write_line(mut stream: impl Write, value: &str) -> Result<()> {
    match writeln!(stream, "{value}") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(Error::api(format!("Could not write output: {err}"))),
    }
}

pub(crate) fn terminal(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect()
}

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn compact_post(tweet: &Value) -> Value {
    let body = text(tweet, "text").replace('\n', " ");
    let body = body.trim();
    let body = if body.chars().count() > 140 {
        format!("{}...", body.chars().take(137).collect::<String>())
    } else {
        body.to_owned()
    };
    let raw = text(tweet, "createdAt");
    let parts: Vec<_> = raw.split_whitespace().collect();
    let time = match parts.as_slice() {
        [_, month, day, clock, ..] => format!(
            "{month} {day} {}",
            clock.chars().take(5).collect::<String>()
        ),
        _ => raw.to_owned(),
    };
    json!({
        "id": tweet["id"],
        "author": format!("@{}", text(&tweet["author"], "screenName")),
        "text": body,
        "likes": tweet["metrics"]["likes"],
        "rts": tweet["metrics"]["retweets"],
        "time": time
    })
}

pub(crate) fn compact(tweets: &[Value]) -> Result<()> {
    let reduced = Value::Array(tweets.iter().map(compact_post).collect());
    line(&Mode::Json.format(&reduced)?)
}

pub(crate) fn table_posts(
    tweets: &[Value],
    title: &str,
    full: bool,
    time_style: TimeStyle,
    hint: bool,
) -> Result<()> {
    human_line(&format!("{title} — {} tweets", tweets.len()))?;
    if tweets.is_empty() {
        return human_line("No tweets to display.");
    }
    for (index, tweet) in tweets.iter().enumerate() {
        let author = text(&tweet["author"], "screenName");
        let verified = if tweet["author"]["verified"] == true {
            " ✓"
        } else {
            ""
        };
        let timestamp = format_time(text(tweet, "createdAt"), time_style);
        let metrics = &tweet["metrics"];
        human_line(&format!(
            "{:>3}  @{author}{verified}  {timestamp}  ♥ {}  ↻ {}  ↩ {}  👁 {}",
            index + 1,
            metrics["likes"],
            metrics["retweets"],
            metrics["replies"],
            metrics["views"],
        ))?;
        if tweet["isRetweet"] == true
            && let Some(by) = tweet["retweetedBy"].as_str()
        {
            human_line(&format!("🔄 @{by}"))?;
        }
        let body = text(tweet, "text").replace('\n', " ");
        let mut shown = truncate_text(body.trim(), full, 120);
        if let Some(media) = tweet["media"].as_array() {
            for item in media {
                shown.push(' ');
                shown.push_str(media_icon(item));
            }
        }
        human_line(&shown)?;
        if let Some(quote) = tweet["quotedTweet"].as_object() {
            let quote_body = quote
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .replace('\n', " ");
            let quote_author = quote
                .get("author")
                .map_or("", |author| text(author, "screenName"));
            human_line(&format!(
                "┌ @{quote_author}: {}",
                truncate_text(&quote_body, full, 60)
            ))?;
        }
        if let Some(score) = tweet["score"].as_f64() {
            human_line(&format!("Score {score:.1}"))?;
        }
        human_line(&format!(
            "https://x.com/{author}/status/{}",
            text(tweet, "id")
        ))?;
    }
    if hint {
        human_line("Use `tweetctl show <N>` to view a tweet from this list.")?;
    }
    Ok(())
}

fn truncate_text(text: &str, full: bool, limit: usize) -> String {
    if full || text.chars().count() <= limit {
        text.to_owned()
    } else {
        format!("{}...", text.chars().take(limit - 3).collect::<String>())
    }
}

fn media_icon(media: &Value) -> &'static str {
    match text(media, "type") {
        "photo" => "📷",
        "video" => "📹",
        _ => "🎞️",
    }
}

pub(crate) fn thread(posts: &[Value], focused: bool, full: bool, time: TimeStyle) -> Result<()> {
    if !focused {
        return table_posts(posts, "💬 Replies", full, time, false);
    }
    let Some((post, replies)) = posts.split_first() else {
        return Ok(());
    };
    let author = &post["author"];
    let handle = text(author, "screenName");
    let verified = if author["verified"] == true {
        " ✓"
    } else {
        ""
    };
    human_line(&format!("@{handle}{verified} ({})", text(author, "name")))?;
    if post["isRetweet"] == true
        && let Some(by) = post["retweetedBy"].as_str()
    {
        human_line(&format!("🔄 Retweeted by @{by}"))?;
    }
    human_line(text(post, "text"))?;
    if let Some(media) = post["media"].as_array() {
        for item in media {
            human_line(&format!(
                "{} {}: {}",
                media_icon(item),
                text(item, "type"),
                text(item, "url")
            ))?;
        }
    }
    if let Some(urls) = post["urls"].as_array() {
        for url in urls.iter().filter_map(Value::as_str) {
            human_line(&format!("🔗 {url}"))?;
        }
    }
    let quote = &post["quotedTweet"];
    if quote.is_object() {
        human_line(&format!(
            "┌── Quoted @{} ──",
            text(&quote["author"], "screenName")
        ))?;
        human_line(text(quote, "text"))?;
    }
    let metrics = &post["metrics"];
    human_line(&format!(
        "♥ {}  ↻ {}  ↩ {}  🔖 {}  👁 {}",
        metrics["likes"],
        metrics["retweets"],
        metrics["replies"],
        metrics["bookmarks"],
        metrics["views"]
    ))?;
    let stamp = text(post, "createdAt");
    let mut time_text = format_time(stamp, time);
    if time == TimeStyle::Relative {
        time_text = format!("{} ({time_text})", format_local_time(stamp));
    }
    human_line(&format!(
        "🕐 {time_text} · https://x.com/{handle}/status/{}",
        text(post, "id")
    ))?;
    if !replies.is_empty() {
        table_posts(replies, "💬 Replies", full, time, false)?;
    }
    Ok(())
}

pub(crate) fn user_line(user: &Value) -> Result<()> {
    let name = terminal(text(user, "name"));
    let handle = terminal(text(user, "screenName"));
    human_line(&format!(
        "{name} (@{handle}) — {} followers, {} following",
        user["followers"], user["following"]
    ))
}

pub(crate) fn show_user(user: &Value) -> Result<()> {
    user_line(user)?;
    let bio = terminal(text(user, "bio"));
    if !bio.is_empty() {
        human_line(&bio)?;
    }
    for key in ["location", "url"] {
        let value = terminal(text(user, key));
        if !value.is_empty() {
            human_line(&value)?;
        }
    }
    Ok(())
}

pub(crate) fn detail_users(mode: Mode, users: Vec<Value>, title: &str) -> Result<()> {
    if mode != Mode::Human {
        return mode.success(Value::Array(users), None);
    }
    human_line(&format!("{title} — {}", users.len()))?;
    for user in &users {
        user_line(user)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::Mode;

    #[test]
    fn yaml_preserves_strings_that_yaml_1_1_implicitly_types() {
        let payload = json!({
            "date": "2026-03-08",
            "time": "2026-03-08T12:00:00+00:00",
            "text": ["yes", "12:34", "🐦\nnext"]
        });
        let output = Mode::Yaml.format(&payload).expect("YAML output");
        for value in ["2026-03-08", "2026-03-08T12:00:00+00:00", "yes", "12:34"] {
            assert!(
                output.contains(&format!("'{value}'")) || output.contains(&format!("\"{value}\"")),
                "unquoted value {value:?}: {output}"
            );
        }
        assert_eq!(serde_yaml_ng::from_str::<Value>(&output).unwrap(), payload);
    }
}
