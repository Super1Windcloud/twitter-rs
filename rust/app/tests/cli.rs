use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

fn twitter(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_twitter"));
    command
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("OUTPUT")
        .env_remove("TWITTER_API_TOKEN")
        .env_remove("TWITTER_WEB_BEARER_TOKEN")
        .env_remove("TWITTER_COOKIE_STRING")
        .env_remove("TWITTER_AUTH_TOKEN")
        .env_remove("TWITTER_CT0");
    command
}

#[test]
fn exports_legacy_tweets_and_can_read_them_back() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let input = json!([
        {"id":"19", "text":"你好 👋", "author":{"screenName":"fixture"}, "metrics":{"likes":15}},
        {"id":"10", "text":"older", "author":{"screenName":"fixture"}, "metrics":{"likes":2}}
    ]);
    fs::write(root.join("input.json"), input.to_string()).unwrap();
    fs::write(root.join("config.yaml"), "filter: {mode: top, topN: 1}\n").unwrap();
    let result = twitter(root)
        .args([
            "feed",
            "--input",
            "input.json",
            "--filter",
            "--output",
            "ranked.json",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let payload: Value = serde_json::from_slice(&result.stdout).unwrap();
    let file: Value = serde_json::from_slice(&fs::read(root.join("ranked.json")).unwrap()).unwrap();
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["schema_version"], "1");
    assert_eq!(payload["data"], file);
    assert_eq!(file.as_array().unwrap().len(), 1);
    assert_eq!(file[0]["id"], "19");

    let result = twitter(root)
        .args(["--compact", "feed", "--input", "ranked.json"])
        .output()
        .unwrap();
    let compact: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        compact,
        json!([{"id":"19", "author":"@fixture", "text":"你好 👋", "likes":15, "rts":0, "time":""}])
    );
    assert!(root.join(".twitter-cli/last_results.json").exists());
}

#[test]
fn missing_oauth_and_invalid_write_target_have_structured_errors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let result = twitter(root).args(["status", "--json"]).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(error["error"]["code"], "not_authenticated");

    let result = twitter(root)
        .args(["like", "bad-id", "--json"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(error["error"]["code"], "invalid_input");
    assert_eq!(
        error["error"]["details"],
        json!({"action":"liking_tweet","id":"bad-id"})
    );
}

#[test]
fn delete_confirmation_accepts_decline_without_authentication() {
    let temp = tempfile::tempdir().unwrap();
    let mut child = twitter(temp.path())
        .args(["delete", "1234", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"n\n").unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&result.stderr).contains("Are you sure"));
    assert!(String::from_utf8_lossy(&result.stdout).contains("Aborted!"));
}
