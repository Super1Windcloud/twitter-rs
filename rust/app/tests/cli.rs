use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

fn tweetctl(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tweetctl"));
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
    let legacy_export = json!({"ok":true,"schema_version":"1","data":input});
    fs::write(root.join("input.json"), legacy_export.to_string()).unwrap();
    fs::write(root.join("config.yaml"), "filter: {mode: top, topN: 1}\n").unwrap();
    let result = tweetctl(root)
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

    let cache_path = root.join(".twitter-cli/last_results.json");
    let cached = fs::read(&cache_path).unwrap();
    let result = tweetctl(root)
        .args([
            "--compact",
            "feed",
            "--input",
            "ranked.json",
            "--json",
            "--yaml",
        ])
        .output()
        .unwrap();
    let compact: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        compact,
        json!([{"id":"19", "author":"@fixture", "text":"你好 👋", "likes":15, "rts":0, "time":""}])
    );
    assert_eq!(fs::read(cache_path).unwrap(), cached);
}

#[test]
fn piped_feed_selects_the_expected_format_and_keeps_string_types() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("input.json"),
        r#"[{"id":"19","text":"yes","createdAt":"Sun Mar 08 12:00:00 +0000 2026"}]"#,
    )
    .unwrap();
    for (env, flag, yaml) in [
        ("auto", None, true),
        ("json", None, false),
        ("json", Some("--yaml"), true),
        ("yaml", Some("--json"), false),
    ] {
        let mut command = tweetctl(root);
        command
            .env("OUTPUT", env)
            .args(["feed", "--input", "input.json"]);
        if let Some(flag) = flag {
            command.arg(flag);
        }
        let result = command.output().unwrap();
        assert!(result.status.success(), "OUTPUT={env}, flag={flag:?}");
        let raw = String::from_utf8(result.stdout).unwrap();
        let data: Value = if yaml {
            assert!(serde_json::from_str::<Value>(&raw).is_err(), "{raw}");
            serde_saphyr::from_str(&raw).unwrap()
        } else {
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(data["ok"], true);
        assert_eq!(data["data"][0]["id"], "19");
        assert_eq!(data["data"][0]["text"], "yes");
        assert_eq!(data["data"][0]["createdAtISO"], "2026-03-08T12:00:00+00:00");
    }
}

#[test]
fn distinguishes_input_failures_from_invalid_cli_options() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("broken.json"), "[invalid]").unwrap();
    for (file, message) in [
        ("missing.json", "Input file not found:"),
        ("broken.json", "Invalid tweet JSON file"),
    ] {
        let result = tweetctl(root)
            .args(["feed", "--input", file, "--json"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{file}");
        let payload: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(payload["error"]["code"], "api_error");
        assert!(
            payload["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with(message)
        );
    }
    for (args, message) in [
        (
            ["feed", "--input", "broken.json", "--json", "--yaml"],
            "Use only one of --json or --yaml",
        ),
        (
            ["post", "hello", "--image", "broken.json", "--json"],
            "Unsupported image format",
        ),
    ] {
        let result = tweetctl(root).args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(message),
            "{args:?}"
        );
    }
}

#[test]
fn missing_oauth_and_invalid_write_target_have_structured_errors() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let result = tweetctl(root).args(["status", "--json"]).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(error["error"]["code"], "not_authenticated");

    let result = tweetctl(root)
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
    let mut child = tweetctl(temp.path())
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
    let result = tweetctl(dir.path())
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
fn offline_timeline_preserves_paragraphs_and_opens_only_the_cached_page() {
    let dir = tempfile::tempdir().unwrap();
    let input = json!([
        {"id":"51", "author":{"screenName":"demo", "name":"Demo Name"},
         "text":"第一段\n\n第二段", "metrics":{"likes":0,"views":null},
         "inReplyToStatusId":"20", "inReplyToScreenName":"parent", "possiblySensitive":true,
         "quotedTweet":{"id":"29", "author":{"screenName":"quoted"}, "text":"Quoted text"},
         "media":[{"type":"video", "url":"https://video.twimg.com/demo.mp4", "durationMs":65000, "altText":"Example caption"}]},
        {"id":"52", "text":"Outside the requested page"}
    ]);
    fs::write(dir.path().join("input.json"), input.to_string()).unwrap();
    let feed = tweetctl(dir.path())
        .env("OUTPUT", "rich")
        .args([
            "feed",
            "--input",
            "input.json",
            "--max",
            "1",
            "--full-text",
            "--output",
            "export.json",
        ])
        .output()
        .unwrap();
    assert!(feed.status.success());
    let listing = String::from_utf8(feed.stderr).unwrap();
    assert!(listing.contains("Demo Name @demo"));
    assert!(listing.contains("第一段\n\n第二段"));
    assert!(listing.contains("♥ 0"));
    assert!(!listing.contains("👁 0"));
    assert!(!listing.contains("Outside the requested page"));
    assert!(listing.contains("https://x.com/parent/status/20"));
    assert!(listing.contains("https://x.com/quoted/status/29"));
    assert!(listing.contains("Sensitive content"));

    let raw = fs::read_to_string(dir.path().join("export.json")).unwrap();
    let export: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(export.as_array().unwrap().len(), 1);
    assert_eq!(export[0]["metrics"]["views"], 0);
    assert!(export[0].get("_missingMetrics").is_none());

    let detail = tweetctl(dir.path())
        .env("OUTPUT", "rich")
        .args(["show", "1"])
        .output()
        .unwrap();
    assert!(detail.status.success());
    let detail = String::from_utf8(detail.stderr).unwrap();
    assert!(detail.contains("第一段\n\n第二段"));
    assert!(detail.contains("1:05"));
    assert!(detail.contains("Example caption"));
    let json_detail = tweetctl(dir.path())
        .args(["show", "1", "--json"])
        .output()
        .unwrap();
    let envelope: Value = serde_json::from_slice(&json_detail.stdout).unwrap();
    assert_eq!(envelope["data"][0]["id"], "51");
    assert!(envelope["data"][0].get("_missingMetrics").is_none());

    let indexed = tweetctl(dir.path())
        .args(["like", "--index", "1", "--json"])
        .output()
        .unwrap();
    let error: Value = serde_json::from_slice(&indexed.stdout).unwrap();
    assert_eq!(error["error"]["code"], "not_authenticated");
    assert_eq!(error["error"]["details"]["id"], "51");
    let absent = tweetctl(dir.path()).args(["show", "2"]).output().unwrap();
    assert!(!absent.status.success());
    assert!(String::from_utf8_lossy(&absent.stderr).contains("out of range"));
}

#[test]
fn doctor_recognizes_explicit_web_credentials_without_printing_them() {
    let dir = tempfile::tempdir().unwrap();
    let result = tweetctl(dir.path())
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

#[test]
fn doctor_loads_saved_web_credentials_without_printing_them() {
    let home = tempfile::tempdir().unwrap();
    let directory = home.path().join(".twitter-cli");
    fs::create_dir(&directory).unwrap();
    let config = directory.join("web-session.json");
    fs::write(&config, r#"{"cookie":"auth_token=fixture-private-auth; ct0=fixture-private-csrf","bearer":"fixture-private-key"}"#).unwrap();

    let result = tweetctl(home.path())
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(output.contains("Credentials present (web-session.json)"));
    assert!(!output.contains("fixture-private"));

    fs::write(&config, "{invalid fixture-private}").unwrap();
    let from_env = tweetctl(home.path())
        .env(
            "TWITTER_COOKIE_STRING",
            "auth_token=fixture-private-auth; ct0=fixture-private-csrf",
        )
        .env("TWITTER_WEB_BEARER_TOKEN", "fixture-private-key")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(from_env.status.success());
    let output = String::from_utf8(from_env.stdout).unwrap();
    assert!(output.contains("Credentials present (explicit X web session)"));
    assert!(!output.contains("fixture-private"));
}

#[test]
fn interactive_feed_requires_a_terminal_and_accepts_no_structured_output_flag() {
    let dir = tempfile::tempdir().unwrap();
    for (args, message) in [
        (vec![], "requires a terminal"),
        (vec!["feed", "--interactive"], "requires a terminal"),
        (
            vec!["feed", "--from-browser", "--interactive"],
            "requires a terminal",
        ),
        (vec!["feed", "--from-browser"], "--interactive"),
        (
            vec![
                "feed",
                "--from-browser",
                "--interactive",
                "--input",
                "export.json",
            ],
            "cannot be used with",
        ),
        (
            vec!["feed", "--interactive", "--json"],
            "cannot be used with",
        ),
        (
            vec!["-c", "feed", "--interactive"],
            "cannot be combined with --compact",
        ),
    ] {
        let result = tweetctl(dir.path()).args(&args).output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        assert!(result.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(message),
            "{args:?}"
        );
    }
}

#[test]
fn help_and_version_exit_without_a_terminal() {
    let dir = tempfile::tempdir().unwrap();

    let help = tweetctl(dir.path()).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("interactive home timeline"));

    let version = tweetctl(dir.path()).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("tweetctl "));
}
