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
    assert!(String::from_utf8_lossy(&result.stdout).contains("Are you sure"));
    assert_eq!(String::from_utf8_lossy(&result.stderr).trim(), "Aborted!");
}

#[test]
fn human_feed_keeps_fields_on_stderr_and_cleans_control_characters() {
    let dir = tempfile::tempdir().unwrap();
    let input = json!([{
        "id": "51",
        "author": {"screenName":"fixture", "verified":true},
        "text":"body", "createdAt":"date\u{001B}",
        "isRetweet":true, "retweetedBy":"reposter",
        "media":[{"type":"photo","url":"https://example.com/example.png"}],
        "metrics":{"views":123456},
        "quotedTweet":{"author":{"screenName":"quoted"},"text":"quoted body"},
        "score":3.5,
    }]);
    fs::write(dir.path().join("input.json"), input.to_string()).unwrap();
    let result = twitter(dir.path())
        .env("OUTPUT", "rich")
        .args(["feed", "--input", "input.json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(result.stdout.is_empty());
    let rendered = String::from_utf8(result.stderr).unwrap();
    for matching in ["@fixture ✓", "@reposter", "📷", "quoted body", "Score 3.5"] {
        assert!(rendered.contains(matching), "{rendered} missing {matching}");
    }
    assert!(!rendered.contains('\u{001B}'));
}

#[test]
fn doctor_recognizes_explicit_web_credentials_without_printing_them() {
    let dir = tempfile::tempdir().unwrap();
    let result = twitter(dir.path())
        .env("TWITTER_AUTH_TOKEN", "fixture-private-session")
        .env("TWITTER_CT0", "fixture-private-csrf")
        .env("TWITTER_WEB_BEARER_TOKEN", "fixture-private-bearer")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let raw = String::from_utf8(result.stdout).unwrap();
    let report: Value = serde_json::from_str(&raw).unwrap();
    let checks = report["data"]["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|check| check["category"] == "auth" && check["status"] == "pass")
    );
    assert!(!raw.contains("fixture-private"));
}
