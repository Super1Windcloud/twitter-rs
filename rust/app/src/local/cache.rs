use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tempfile::NamedTempFile;

const CACHE_NAME: &str = "last_results.json";
const CACHE_TTL: f64 = 3_600.0;

pub(crate) fn cache_directory() -> Option<PathBuf> {
    env::home_dir().map(|home| home.join(".twitter-cli"))
}

/// Atomically replace a cache file and keep its contents private on Unix.
pub(crate) fn write_owner_only(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Cache needs a directory"))?;
    create_cache_directory(directory)?;
    let mut file = NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.flush()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn create_cache_directory(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        builder.mode(0o700).create(directory)?;
        // The user may configure a symlink to an existing directory. Preserve its mode.
        if !fs::symlink_metadata(directory)?.file_type().is_symlink() {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    builder.create(directory)
}

#[derive(Clone, Copy)]
pub(crate) enum CacheContent {
    IndexOnly,
    OfflinePosts,
}

pub(crate) fn save_tweet_cache(tweets: &[Value], content: CacheContent) {
    if let Some(directory) = cache_directory() {
        let _ = save_at(&directory.join(CACHE_NAME), tweets, unix_time(), content);
    }
}

fn save_at(path: &Path, tweets: &[Value], now: f64, content: CacheContent) -> io::Result<()> {
    let entries: Vec<Value> = tweets
        .iter()
        .enumerate()
        .filter_map(|(index, tweet)| {
            let id = tweet["id"].as_str().filter(|id| !id.is_empty())?;
            let text: String = tweet["text"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect();
            let author = tweet["author"]["screenName"].as_str().unwrap_or_default();
            let mut entry = json!({"index": index + 1, "id": id, "author": author, "text": text});
            if matches!(content, CacheContent::OfflinePosts) {
                entry["post"] = tweet.clone();
            }
            Some(entry)
        })
        .collect();
    let bytes = serde_json::to_vec_pretty(&json!({"created_at": now, "tweets": entries}))?;
    write_owner_only(path, &bytes)
}

#[derive(Debug, PartialEq)]
pub(crate) struct CachedTweet {
    pub id: String,
    pub offline_post: Option<Value>,
}

pub(crate) fn resolve_cached_tweet(index: usize) -> (Option<CachedTweet>, usize) {
    cache_directory().map_or((None, 0), |directory| {
        resolve_at(&directory.join(CACHE_NAME), index, unix_time())
    })
}

fn resolve_at(path: &Path, index: usize, now: f64) -> (Option<CachedTweet>, usize) {
    let Ok(raw) = fs::read(path) else {
        return (None, 0);
    };
    let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
        return (None, 0);
    };
    if now - payload["created_at"].as_f64().unwrap_or_default() > CACHE_TTL {
        return (None, 0);
    }
    let Some(entries) = payload["tweets"].as_array() else {
        return (None, 0);
    };
    let size = entries.iter().filter(|entry| entry.is_object()).count();
    let entry = entries
        .iter()
        .find(|entry| entry["index"].as_u64() == Some(index as u64));
    let tweet = entry.and_then(|entry| {
        let id = match &entry["id"] {
            Value::Null => return None,
            Value::String(text) => text.clone(),
            value => value.to_string(),
        };
        let post = &entry["post"];
        let offline_post = (post["id"].as_str() == Some(id.as_str())).then(|| post.clone());
        Some(CachedTweet { id, offline_post })
    });
    (tweet, size)
}

fn unix_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::{CACHE_TTL, CacheContent, CachedTweet, resolve_at, save_at};

    #[test]
    fn cache_preserves_index_gaps_and_expires_after_one_hour() {
        let temporary = tempfile::tempdir().expect("test temp directory");
        let cache = temporary.path().join(".twitter-cli/last_results.json");
        let tweets = [
            json!({"id": "100"}),
            json!({}),
            json!({"id": "300", "text": "鳥".repeat(90)}),
        ];
        let now = 1_000_000.0;
        save_at(&cache, &tweets, now, CacheContent::IndexOnly).expect("cache written");

        let cached = |id: &str| {
            Some(CachedTweet {
                id: id.into(),
                offline_post: None,
            })
        };
        assert_eq!(resolve_at(&cache, 1, now), (cached("100"), 2));
        assert_eq!(resolve_at(&cache, 2, now), (None, 2));
        assert_eq!(resolve_at(&cache, 3, now + CACHE_TTL), (cached("300"), 2));
        assert_eq!(resolve_at(&cache, 3, now + CACHE_TTL + 1.0), (None, 0));
        let payload: serde_json::Value =
            serde_json::from_slice(&fs::read(&cache).unwrap()).unwrap();
        assert_eq!(payload["tweets"][1]["text"], "鳥".repeat(80));
        fs::write(&cache, "{ malformed").unwrap();
        assert_eq!(resolve_at(&cache, 1, now), (None, 0));
    }

    #[cfg(unix)]
    #[test]
    fn replacement_does_not_follow_cache_file_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temporary = tempfile::tempdir().expect("test temp directory");
        let directory = temporary.path().join(".twitter-cli");
        fs::create_dir(&directory).unwrap();
        let cache = directory.join("last_results.json");
        let other = temporary.path().join("other");
        fs::write(&other, "keep this").unwrap();
        symlink(&other, &cache).unwrap();
        save_at(
            &cache,
            &[json!({"id": "100"})],
            1_000_000.0,
            CacheContent::IndexOnly,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(other).unwrap(), "keep this");
        assert_eq!(
            cache.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            directory.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}
