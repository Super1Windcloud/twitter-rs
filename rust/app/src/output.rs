use std::{
    env, fs,
    io::{self, IsTerminal, Write},
    path::Path,
};

use serde_json::{Value, json};

use crate::{
    args::OutputArgs,
    error::{Error, Result},
    local::{TimeStyle, format_time},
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
        line(title)?;
        if let Some(url) = data["url"].as_str() {
            line(url)?;
        }
        Ok(())
    }
}

pub(crate) fn save_text(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text)
        .map_err(|err| Error::api(format!("Failed to write {}: {err}", path.display())))
}

pub(crate) fn line(value: &str) -> Result<()> {
    match writeln!(io::stdout().lock(), "{value}") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(Error::api(format!("Could not write output: {err}"))),
    }
}

fn terminal(value: &str) -> String {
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
    line(&format!("{title} — {} tweets", tweets.len()))?;
    if tweets.is_empty() {
        return line("No tweets to display.");
    }
    for (index, tweet) in tweets.iter().enumerate() {
        let author = terminal(text(&tweet["author"], "screenName"));
        let timestamp = format_time(text(tweet, "createdAt"), time_style);
        let body = terminal(text(tweet, "text"));
        let shown = if full || body.chars().count() <= 140 {
            body
        } else {
            format!("{}…", body.chars().take(139).collect::<String>())
        };
        let metrics = &tweet["metrics"];
        line(&format!(
            "{:>3}  @{author}  {timestamp}  ♥ {}  ↻ {}  ↩ {}",
            index + 1,
            metrics["likes"],
            metrics["retweets"],
            metrics["replies"]
        ))?;
        line(&shown)?;
        line(&format!("https://x.com/i/status/{}", text(tweet, "id")))?;
    }
    if hint {
        line("Use `twitter show <N>` to view a tweet from this list.")?;
    }
    Ok(())
}

pub(crate) fn user_line(user: &Value) -> Result<()> {
    let name = terminal(text(user, "name"));
    let handle = terminal(text(user, "screenName"));
    line(&format!(
        "{name} (@{handle}) — {} followers, {} following",
        user["followers"], user["following"]
    ))
}

pub(crate) fn show_user(user: &Value) -> Result<()> {
    user_line(user)?;
    let bio = terminal(text(user, "bio"));
    if !bio.is_empty() {
        line(&bio)?;
    }
    for key in ["location", "url"] {
        let value = terminal(text(user, key));
        if !value.is_empty() {
            line(&value)?;
        }
    }
    Ok(())
}

pub(crate) fn detail_users(mode: Mode, users: Vec<Value>, title: &str) -> Result<()> {
    if mode != Mode::Human {
        return mode.success(Value::Array(users), None);
    }
    line(&format!("{title} — {}", users.len()))?;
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
