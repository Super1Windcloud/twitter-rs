use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::Path,
};

use ratatui::{style::Style, text::Span};
use serde_json::{Value, json};

use crate::{
    args::OutputArgs,
    error::{Error, Result},
    local::{MISSING_METRICS, TimeStyle, format_local_time, format_time},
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

    pub fn success(self, mut data: Value, cursor: Option<String>) -> Result<()> {
        remove_display_metadata(&mut data);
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
        let has_display_metadata = |value: &Value| value.get(MISSING_METRICS).is_some();
        if has_display_metadata(value)
            || value
                .as_array()
                .is_some_and(|items| items.iter().any(has_display_metadata))
        {
            let mut public = value.clone();
            remove_display_metadata(&mut public);
            return save_text(path, &self.format(&public)?);
        }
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

fn remove_display_metadata(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.shift_remove(MISSING_METRICS);
        }
        Value::Array(items) => items.iter_mut().for_each(remove_display_metadata),
        _ => {}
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
    let noun = if tweets.len() == 1 { "tweet" } else { "tweets" };
    human_line(&format!("{title} — {} {noun}", tweets.len()))?;
    if tweets.is_empty() {
        return human_line("No tweets to display.");
    }
    let width = terminal_width();
    for (index, tweet) in tweets.iter().enumerate() {
        let author = &tweet["author"];
        let id = text(tweet, "id");
        let heading = format!("{:>3}  {}", index + 1, author_heading(author));
        let date = format_time(text(tweet, "createdAt"), time_style);
        let counts = engagement(tweet, false);
        let details: Vec<_> = Some(date.as_str())
            .filter(|date| !date.is_empty())
            .into_iter()
            .chain(counts.iter().map(String::as_str))
            .collect();
        let summary = details.join("  ");
        if details.is_empty() {
            wrapped(&heading, width)?;
        } else if Span::raw(&heading).width() + 2 + Span::raw(&summary).width() <= width {
            human_line(&format!("{heading}  {summary}"))?;
        } else {
            wrapped(&heading, width)?;
            wrapped_groups(details, width)?;
        }
        post_context(tweet, width)?;
        let mut body = preview(text(tweet, "text"), full, 120);
        if let Some(media) = tweet["media"].as_array() {
            for item in media {
                body.push(' ');
                body.push_str(media_icon(item));
            }
        }
        if !body.is_empty() {
            wrapped(&body, width)?;
        }
        quote_summary(&tweet["quotedTweet"], full, width)?;
        if let Some(score) = tweet["score"].as_f64() {
            human_line(&format!("Score {score:.1}"))?;
        }
        if let Some(url) = post_link(text(author, "screenName"), id) {
            human_line(&url)?;
        }
    }
    if hint {
        human_line("Use `tweetctl show <N>` to view a tweet from this list.")?;
    }
    Ok(())
}

fn terminal_width() -> usize {
    crossterm::terminal::size()
        .ok()
        .map(|(width, _)| usize::from(width))
        .filter(|width| *width > 0)
        .unwrap_or(80)
}

fn wrapped(value: &str, width: usize) -> Result<()> {
    for line in terminal(value).replace('\t', "    ").split('\n') {
        for row in textwrap::wrap(line, width) {
            human_line(&row)?;
        }
    }
    Ok(())
}

fn wrapped_groups<'a>(groups: impl IntoIterator<Item = &'a str>, width: usize) -> Result<()> {
    let mut row = String::new();
    let mut columns = 0;
    for group in groups {
        let size = Span::raw(group).width();
        if !row.is_empty() && columns + 2 + size > width {
            wrapped(&row, width)?;
            row.clear();
            columns = 0;
        }
        if !row.is_empty() {
            row.push_str("  ");
            columns += 2;
        }
        row.push_str(group);
        columns += size;
    }
    if !row.is_empty() {
        wrapped(&row, width)?;
    }
    Ok(())
}

fn preview(value: &str, full: bool, limit: usize) -> String {
    let value = terminal(value).replace('\t', "    ");
    if full {
        return value;
    }
    let flat = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let span = Span::raw(&flat);
    if span.width() <= limit {
        return flat;
    }
    let mut remaining = limit - 3;
    let mut prefix: String = span
        .styled_graphemes(Style::default())
        .take_while(|grapheme| {
            let width = Span::raw(grapheme.symbol).width();
            if let Some(left) = remaining.checked_sub(width) {
                remaining = left;
                true
            } else {
                false
            }
        })
        .map(|grapheme| grapheme.symbol)
        .collect();
    prefix.push_str("...");
    prefix
}

fn author_heading(author: &Value) -> String {
    let handle = terminal(text(author, "screenName")).replace(['\n', '\t'], " ");
    let name = terminal(text(author, "name")).replace(['\n', '\t'], " ");
    let badge = if author["verified"] == true {
        " ✓"
    } else {
        ""
    };
    if name.trim().is_empty() || name.eq_ignore_ascii_case(&handle) {
        format!("@{handle}{badge}")
    } else {
        format!("{name} @{handle}{badge}")
    }
}

fn engagement(post: &Value, detail: bool) -> Vec<String> {
    let absent = post[MISSING_METRICS]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    [
        ("♥", "likes"),
        ("↻", "retweets"),
        ("↩", "replies"),
        ("👁", "views"),
    ]
    .into_iter()
    .chain(
        detail
            .then_some([("🔖", "bookmarks"), ("❝", "quotes")])
            .into_iter()
            .flatten(),
    )
    .filter_map(|(symbol, key)| {
        if absent.iter().any(|value| value.as_str() == Some(key)) {
            return None;
        }
        post["metrics"][key]
            .as_number()
            .map(|count| format!("{symbol} {count}"))
    })
    .collect()
}

fn post_link(handle: &str, id: &str) -> Option<String> {
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let handle = if !handle.is_empty()
        && handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        handle
    } else {
        "i"
    };
    Some(format!("https://x.com/{handle}/status/{id}"))
}

fn post_context(post: &Value, width: usize) -> Result<()> {
    if post["isRetweet"] == true
        && let Some(by) = post["retweetedBy"].as_str()
    {
        wrapped(&format!("🔄 Reposted by @{by}"), width)?;
    }
    let handle = text(post, "inReplyToScreenName");
    if let Some(url) = post_link(handle, text(post, "inReplyToStatusId")) {
        if handle.is_empty() {
            human_line(&format!("Reply to {url}"))?;
        } else {
            human_line(&format!("Reply to @{handle} · {url}"))?;
        }
    } else if !handle.is_empty() {
        wrapped(&format!("Reply to @{handle}"), width)?;
    }
    let labels = [
        ("isPromoted", "Promoted"),
        ("isSubscriberOnly", "Subscribers only"),
        ("possiblySensitive", "Sensitive content"),
    ]
    .into_iter()
    .filter_map(|(key, label)| (post[key] == true).then_some(label))
    .collect::<Vec<_>>();
    if !labels.is_empty() {
        wrapped(&labels.join(" · "), width)?;
    }
    Ok(())
}

fn quote_summary(quote: &Value, full: bool, width: usize) -> Result<()> {
    if quote.is_object() {
        let handle = text(&quote["author"], "screenName");
        wrapped(
            &format!(
                "┌ Quoted {author}",
                author = author_heading(&quote["author"])
            ),
            width,
        )?;
        let body = preview(text(quote, "text"), full, 60);
        if !body.is_empty() {
            wrapped(&body, width)?;
        }
        if let Some(url) = post_link(handle, text(quote, "id")) {
            human_line(&url)?;
        }
    }
    Ok(())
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
        return human_line("No tweets to display.");
    };
    let author = &post["author"];
    let width = terminal_width();
    wrapped(&author_heading(author), width)?;
    post_context(post, width)?;
    wrapped(text(post, "text"), width)?;
    if let Some(media) = post["media"].as_array() {
        for item in media {
            let label = format!("{} {}", media_icon(item), text(item, "type"));
            let label = if let Some(ms) = item["durationMs"].as_u64() {
                let seconds = ms / 1_000;
                format!("{label} · {}:{:02}", seconds / 60, seconds % 60)
            } else {
                label
            };
            human_line(&format!("{label}: {}", text(item, "url")))?;
            if let Some(alt) = item["altText"].as_str().filter(|alt| !alt.is_empty()) {
                wrapped(&format!("Alt text: {alt}"), width)?;
            }
        }
    }
    if let Some(urls) = post["urls"].as_array() {
        for url in urls.iter().filter_map(Value::as_str) {
            human_line(&format!("🔗 {url}"))?;
        }
    }
    quote_summary(&post["quotedTweet"], true, width)?;
    let counts = engagement(post, true);
    wrapped_groups(counts.iter().map(String::as_str), width)?;
    let stamp = text(post, "createdAt");
    let mut time_text = format_time(stamp, time);
    if time == TimeStyle::Relative && !stamp.is_empty() {
        time_text = format!("{} ({time_text})", format_local_time(stamp));
    }
    if !time_text.is_empty() {
        wrapped(&format!("🕐 {time_text}"), width)?;
    }
    if let Some(url) = post_link(text(author, "screenName"), text(post, "id")) {
        human_line(&url)?;
    }
    if !replies.is_empty() {
        table_posts(replies, "💬 Replies", full, time, false)?;
    }
    Ok(())
}

pub(crate) fn continuation(cursor: Option<&str>, command: Option<&str>) -> Result<()> {
    if let Some(cursor) = cursor.and_then(|cursor| continuation_text(cursor, command)) {
        human_line(&cursor)?;
    }
    Ok(())
}

fn continuation_text(cursor: &str, command: Option<&str>) -> Option<String> {
    if cursor.is_empty() || cursor.chars().any(char::is_control) {
        return None;
    }
    let argument = cursor.replace('\'', "'\"'\"'");
    let command = command.unwrap_or("repeat this command with");
    Some(format!("Next page: {command} --cursor '{argument}'"))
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

    use super::{Mode, continuation_text};

    #[test]
    fn quotes_opaque_cursors_for_the_terminal() {
        assert_eq!(
            continuation_text("v2-page:10:1:abc'd", Some("tweetctl tweet 42")).as_deref(),
            Some("Next page: tweetctl tweet 42 --cursor 'v2-page:10:1:abc'\"'\"'d'")
        );
        assert!(continuation_text("abc\nxyz", None).is_none());
    }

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
