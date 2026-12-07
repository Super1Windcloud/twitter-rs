//! Configuration and local tweet operations shared by the CLI commands.

mod cache;
mod search;
mod time;
mod tweet;

use std::{env, fs, path::PathBuf};

use serde_yaml_ng::Value;

pub(crate) use self::cache::{
    cache_directory, resolve_cached_tweet, save_tweet_cache, write_owner_only,
};
pub(crate) use self::search::{SearchOptions, build_search_query};
pub(crate) use self::time::{TimeStyle, format_iso8601, format_local_time, format_time};
pub(crate) use self::tweet::{
    filter_since, filter_tweets, load_tweets_from_json, normalize_tweet_id,
};

#[derive(Debug, Default)]
pub(crate) enum FilterMode {
    #[default]
    Top,
    Score,
    All,
}

#[derive(Debug)]
pub(crate) struct Weights {
    pub(crate) likes: f64,
    pub(crate) retweets: f64,
    pub(crate) replies: f64,
    pub(crate) bookmarks: f64,
    pub(crate) views_log: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Self {
            likes: 1.0,
            retweets: 3.0,
            replies: 2.0,
            bookmarks: 5.0,
            views_log: 0.5,
        }
    }
}

#[derive(Debug)]
pub(crate) struct FilterConfig {
    pub(crate) mode: FilterMode,
    pub(crate) top_n: usize,
    pub(crate) min_score: f64,
    pub(crate) languages: Vec<String>,
    pub(crate) exclude_retweets: bool,
    pub(crate) weights: Weights,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            mode: FilterMode::Top,
            top_n: 20,
            min_score: 50.0,
            languages: Vec::new(),
            exclude_retweets: false,
            weights: Weights::default(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct RateLimit {
    pub(crate) request_delay: f64,
    pub(crate) max_retries: usize,
    pub(crate) retry_base_delay: f64,
    pub(crate) max_count: usize,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            request_delay: 2.5,
            max_retries: 3,
            retry_base_delay: 5.0,
            max_count: 200,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Config {
    pub(crate) fetch_count: usize,
    pub(crate) time_style: TimeStyle,
    pub(crate) filter: FilterConfig,
    pub(crate) rate_limit: RateLimit,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fetch_count: 50,
            time_style: TimeStyle::Relative,
            filter: FilterConfig::default(),
            rate_limit: RateLimit::default(),
        }
    }
}

impl Config {
    pub(crate) fn path() -> Option<PathBuf> {
        let working = env::current_dir().ok().map(|path| path.join("config.yaml"));
        let user = cache_directory().map(|path| path.join("config.yaml"));
        [working, user]
            .into_iter()
            .flatten()
            .find(|path| path.exists())
    }

    pub(crate) fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::from_yaml(include_str!("../../../config.yaml"));
        };
        fs::read_to_string(path).map_or_else(|_| Self::default(), |raw| Self::from_yaml(&raw))
    }

    pub(crate) fn fetch_count(&self, requested: Option<i64>) -> Result<usize, String> {
        match requested {
            Some(count) if count <= 0 => Err("--max must be greater than 0".into()),
            Some(count) => usize::try_from(count).map_err(|_| "--max is too large".into()),
            None => Ok(self.fetch_count),
        }
    }

    fn from_yaml(raw: &str) -> Self {
        let Ok(mut root) = serde_yaml_ng::from_str::<Value>(raw) else {
            return Self::default();
        };
        if root.apply_merge().is_err() {
            return Self::default();
        }
        let mut config = Self::default();
        config.fetch_count = yaml_count(&root["fetch"]["count"], config.fetch_count, 1);
        config.time_style = root["display"]["time"]
            .as_str()
            .and_then(|style| style.trim().to_ascii_lowercase().parse().ok())
            .unwrap_or_default();

        let filter = &root["filter"];
        config.filter.mode = match filter["mode"].as_str() {
            Some("score") => FilterMode::Score,
            Some("all") => FilterMode::All,
            _ => FilterMode::Top,
        };
        config.filter.top_n = yaml_count(&filter["topN"], config.filter.top_n, 1);
        config.filter.min_score = yaml_float(&filter["minScore"], config.filter.min_score);
        config.filter.exclude_retweets = yaml_truthy(&filter["excludeRetweets"]);
        config.filter.languages = filter["lang"]
            .as_sequence()
            .into_iter()
            .flatten()
            .map(yaml_text)
            .filter(|lang| !lang.is_empty())
            .collect();
        let weights = &filter["weights"];
        let defaults = Weights::default();
        config.filter.weights = Weights {
            likes: yaml_float(&weights["likes"], defaults.likes),
            retweets: yaml_float(&weights["retweets"], defaults.retweets),
            replies: yaml_float(&weights["replies"], defaults.replies),
            bookmarks: yaml_float(&weights["bookmarks"], defaults.bookmarks),
            views_log: yaml_float(&weights["views_log"], defaults.views_log),
        };

        let rate = &root["rateLimit"];
        config.rate_limit.request_delay =
            yaml_float(&rate["requestDelay"], config.rate_limit.request_delay).max(0.0);
        config.rate_limit.max_retries =
            yaml_count(&rate["maxRetries"], config.rate_limit.max_retries, 0);
        config.rate_limit.retry_base_delay =
            yaml_float(&rate["retryBaseDelay"], config.rate_limit.retry_base_delay).max(1.0);
        config.rate_limit.max_count = yaml_count(&rate["maxCount"], config.rate_limit.max_count, 1);
        config
    }
}

fn yaml_count(value: &Value, default: usize, minimum: usize) -> usize {
    let count = value
        .as_i64()
        .or_else(|| value.as_u64().map(|n| i64::try_from(n).unwrap_or(i64::MAX)))
        .or_else(|| value.as_f64().filter(|n| n.is_finite()).map(|n| n as i64))
        .or_else(|| value.as_bool().map(i64::from))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()));
    count.map_or(default, |n| match usize::try_from(n) {
        Ok(n) => n.max(minimum),
        Err(_) if n < 0 => minimum,
        Err(_) => usize::MAX,
    })
}

fn yaml_float(value: &Value, default: f64) -> f64 {
    value
        .as_f64()
        .or_else(|| value.as_bool().map(|flag| f64::from(u8::from(flag))))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| n.is_finite())
        .unwrap_or(default)
}

fn yaml_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Sequence(items) => !items.is_empty(),
        Value::Mapping(items) => !items.is_empty(),
        Value::Tagged(tag) => yaml_truthy(&tag.value),
    }
}

fn yaml_text(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        _ => serde_yaml_ng::to_string(value).map_or_else(|_| String::new(), |s| s.trim().into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, FilterMode, TimeStyle};

    #[test]
    fn normalizes_sections_and_coerces_supported_types() {
        let config = Config::from_yaml(
            "fetch: {count: -5}\n\
             display: {time: ' ISO '}\n\
             filter: {mode: bogus, topN: -1, minScore: abc, lang: zh, weights: {likes: bad, retweets: '4'}}\n\
             rateLimit: {requestDelay: -2, maxRetries: bad, retryBaseDelay: 0.1, maxCount: 0}",
        );
        assert_eq!(config.fetch_count, 1);
        assert_eq!(config.time_style, TimeStyle::Iso);
        assert!(matches!(config.filter.mode, FilterMode::Top));
        assert_eq!(config.filter.top_n, 1);
        assert_eq!(config.filter.min_score, 50.0);
        assert!(config.filter.languages.is_empty());
        assert_eq!(config.filter.weights.likes, 1.0);
        assert_eq!(config.filter.weights.retweets, 4.0);
        assert_eq!(config.rate_limit.request_delay, 0.0);
        assert_eq!(config.rate_limit.max_retries, 3);
        assert_eq!(config.rate_limit.retry_base_delay, 1.0);
        assert_eq!(config.rate_limit.max_count, 1);
        assert_eq!(config.fetch_count(None), Ok(1));
        assert_eq!(config.fetch_count(Some(25)), Ok(25));
        assert!(config.fetch_count(Some(0)).is_err());
    }

    #[test]
    fn invalid_config_returns_defaults_and_block_lists_are_supported() {
        assert_eq!(Config::from_yaml("fetch: [").fetch_count, 50);
        assert_eq!(Config::from_yaml("- fetch").fetch_count, 50);
        let config = Config::from_yaml("fetch: {count: 25}\nfilter:\n  lang:\n    - en\n    - zh");
        assert_eq!(config.fetch_count, 25);
        assert_eq!(config.filter.languages, ["en", "zh"]);
    }
}
