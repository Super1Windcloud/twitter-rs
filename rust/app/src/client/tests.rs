use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

use reqwest::{Url, blocking::Client, header::HeaderValue, redirect::Policy};
use serde_json::{Value, json};

use super::{Action, FollowOutcome, MediaFile, PageRequest, XClient};
use crate::local::RateLimit;

struct Expected {
    method: &'static str,
    path: &'static str,
    query: Vec<(&'static str, &'static str)>,
    body: Option<Value>,
    multipart_fields: &'static [&'static str],
    status: &'static str,
    headers: &'static str,
    reply: Value,
}

impl Expected {
    fn get(path: &'static str, reply: Value) -> Self {
        Self {
            method: "GET",
            path,
            query: Vec::new(),
            body: None,
            multipart_fields: &[],
            status: "200 OK",
            headers: "",
            reply,
        }
    }

    fn post(path: &'static str, body: Value, reply: Value) -> Self {
        Self {
            method: "POST",
            body: Some(body),
            ..Self::get(path, reply)
        }
    }

    fn delete(path: &'static str, reply: Value) -> Self {
        Self {
            method: "DELETE",
            ..Self::get(path, reply)
        }
    }
}

fn serve(listener: &TcpListener, expected: Expected) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut connection = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!(
                "Missing request {} {}: {error}",
                expected.method, expected.path
            ),
        }
    };
    connection.set_nonblocking(false).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut reader = BufReader::new(&mut connection);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let mut parts = request_line.split_whitespace();
    assert_eq!(parts.next(), Some(expected.method));
    let url = Url::parse(&format!("http://localhost{}", parts.next().unwrap())).unwrap();
    assert_eq!(url.path(), expected.path);
    for &(key, value) in &expected.query {
        assert!(
            url.query_pairs().any(|(k, v)| k == key && v == value),
            "{url} missing {key}={value}"
        );
    }
    let mut content_length = 0;
    let mut authorization = false;
    loop {
        let mut header = String::new();
        assert!(reader.read_line(&mut header).unwrap() > 0);
        if header == "\r\n" {
            break;
        }
        let (name, value) = header.trim_end().split_once(':').unwrap();
        if name.eq_ignore_ascii_case("Content-Length") {
            content_length = value.trim().parse().unwrap();
        } else if name.eq_ignore_ascii_case("Authorization") {
            assert_eq!(value.trim(), "Bearer fixture-token");
            authorization = true;
        }
    }
    assert!(authorization, "expected fixture OAuth token");
    let mut bytes = vec![0; content_length];
    reader.read_exact(&mut bytes).unwrap();
    if let Some(body) = &expected.body {
        assert_eq!(&serde_json::from_slice::<Value>(&bytes).unwrap(), body);
    } else if expected.multipart_fields.is_empty() {
        assert!(bytes.is_empty());
    } else {
        let body = String::from_utf8(bytes).unwrap();
        for fragment in expected.multipart_fields {
            assert!(
                body.contains(fragment),
                "missing multipart fragment {fragment}"
            );
        }
    }
    write_response(&mut connection, &expected);
}

fn write_response(stream: &mut TcpStream, expected: &Expected) {
    let body = if expected.status.starts_with("204 ") {
        String::new()
    } else {
        expected.reply.to_string()
    };
    write!(stream, "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n{}",
        expected.status, body.len(), expected.headers, body).unwrap();
}

fn with_server(expected: Vec<Expected>, test: impl FnOnce(XClient<'_>)) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = Url::parse(&format!("http://{}/2/", listener.local_addr().unwrap())).unwrap();
    let server = thread::spawn(move || {
        for step in expected {
            serve(&listener, step);
        }
    });
    let rate = RateLimit {
        request_delay: 0.0,
        retry_base_delay: 0.0,
        max_retries: 1,
        ..RateLimit::default()
    };
    let http = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    test(XClient {
        http,
        base,
        rate: &rate,
        authorization: HeaderValue::from_static("Bearer fixture-token"),
    });
    server.join().unwrap();
}

#[test]
fn retries_rate_limit_and_stops_an_unchanged_cursor() {
    with_server(
        vec![
            Expected {
                status: "429 Too Many Requests",
                headers: "Retry-After: 0\r\n",
                ..Expected::get("/2/lists/8/tweets", json!({}))
            },
            Expected {
                query: vec![("max_results", "3")],
                ..Expected::get(
                    "/2/lists/8/tweets",
                    json!({"data": [{"id":"10", "text":"你好"}], "meta":{"next_token":"next"}}),
                )
            },
            Expected {
                query: vec![("pagination_token", "next"), ("max_results", "2")],
                ..Expected::get(
                    "/2/lists/8/tweets",
                    json!({"data":[{"id":"10"},{"id":"11","text":"world"}],"meta":{"next_token":"next"}}),
                )
            },
        ],
        |client| {
            let (items, cursor) = client
                .posts(PageRequest::new("lists/8/tweets", 3), &[])
                .unwrap();
            assert_eq!(
                items
                    .iter()
                    .map(|post| post["id"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["10", "11"]
            );
            assert_eq!(items[0]["text"], "你好");
            assert_eq!(cursor, None);
        },
    );
}

#[test]
fn hydrates_folder_posts_in_bookmark_order() {
    with_server(
        vec![
            Expected::get(
                "/2/users/7/bookmarks/folders/8",
                json!({"data":[{"id":"12"},{"id":"11"}]}),
            ),
            Expected {
                query: vec![("ids", "12,11")],
                ..Expected::get(
                    "/2/tweets",
                    json!({"data":[{"id":"11","text":"first in response"},{"id":"12","text":"first in folder"}]}),
                )
            },
        ],
        |client| {
            let (posts, _) = client
                .folder_posts(PageRequest::new("users/7/bookmarks/folders/8", 2))
                .unwrap();
            assert_eq!(posts[0]["id"], "12");
            assert_eq!(posts[1]["id"], "11");
        },
    );
}

#[test]
fn uses_documented_write_endpoints_and_does_not_retry_writes() {
    with_server(
        vec![
            Expected::post(
                "/2/tweets",
                json!({"text":"reply","reply":{"in_reply_to_tweet_id":"10"}}),
                json!({"data":{"id":"19"}}),
            ),
            Expected::get(
                "/2/users/me",
                json!({"data":{"id":"7","name":"Fixture","username":"fixture"}}),
            ),
            Expected {
                status: "429 Too Many Requests",
                ..Expected::post("/2/users/7/bookmarks", json!({"tweet_id":"19"}), json!({}))
            },
        ],
        |client| {
            assert_eq!(
                client
                    .create_post("reply", Some("10"), None, vec![])
                    .unwrap(),
                "19"
            );
            let error = client.act(Action::Bookmark, "19").unwrap_err();
            assert_eq!(error.code, "rate_limited");
        },
    );
}

#[test]
fn delete_requires_confirmed_state_even_on_success_status() {
    with_server(
        vec![
            Expected::delete("/2/tweets/19", json!({"data":{"deleted":false}})),
            Expected {
                status: "204 No Content",
                ..Expected::delete("/2/tweets/19", Value::Null)
            },
            Expected::delete("/2/tweets/19", json!({"data":{"deleted":true}})),
        ],
        |client| {
            for _ in 0..2 {
                let error = client.act(Action::Delete, "19").unwrap_err();
                assert_eq!(error.code, "api_error");
                assert!(error.message.contains("deleted=true"));
            }
            client.act(Action::Delete, "19").unwrap();
        },
    );
}

#[test]
fn confirms_requested_state_for_add_and_remove_actions() {
    let cases = [
        (Action::Like, "/2/users/7/likes", "liked", true),
        (Action::Unlike, "/2/users/7/likes/19", "liked", false),
        (Action::Bookmark, "/2/users/7/bookmarks", "bookmarked", true),
        (
            Action::Unbookmark,
            "/2/users/7/bookmarks/19",
            "bookmarked",
            false,
        ),
        (Action::Repost, "/2/users/7/retweets", "retweeted", true),
        (
            Action::Unrepost,
            "/2/users/7/retweets/19",
            "retweeted",
            false,
        ),
    ];
    let requests = cases
        .iter()
        .flat_map(|&(_, path, field, active)| {
            let reply = json!({"data":{(field):active}});
            let mutation = if active {
                Expected::post(path, json!({"tweet_id":"19"}), reply)
            } else {
                Expected::delete(path, reply)
            };
            [current_user(), mutation]
        })
        .collect();
    with_server(requests, |client| {
        for (action, _, _, _) in cases {
            client.act(action, "19").unwrap();
        }
    });
}

#[test]
fn reports_pending_follow_and_verifies_unfollow() {
    with_server(
        vec![
            current_user(),
            Expected::post(
                "/2/users/7/following",
                json!({"target_user_id":"9"}),
                json!({"data":{"following":false,"pending_follow":true}}),
            ),
            current_user(),
            Expected::delete("/2/users/7/following/9", json!({"data":{"following":true}})),
            current_user(),
            Expected::delete(
                "/2/users/7/following/9",
                json!({"data":{"following":false}}),
            ),
        ],
        |client| {
            assert_eq!(client.follow("9", true).unwrap(), FollowOutcome::Pending);
            assert!(client.follow("9", false).is_err());
            assert_eq!(client.follow("9", false).unwrap(), FollowOutcome::Complete);
        },
    );
}

fn current_user() -> Expected {
    Expected::get(
        "/2/users/me",
        json!({"data":{"id":"7","name":"Fixture","username":"fixture"}}),
    )
}

#[test]
fn rejects_reported_problems_on_writes_while_preserving_partial_reads() {
    let problem = json!([{"status":403,"detail":"fixture-token"}]);
    with_server(
        vec![
            Expected::get(
                "/2/users/me",
                json!({"data":{"id":"7","name":"Fixture","username":"fixture"},"errors":problem}),
            ),
            Expected::post(
                "/2/tweets",
                json!({"text":"a post"}),
                json!({"data":{"id":"19"},"errors":problem}),
            ),
        ],
        |client| {
            assert_eq!(client.me().unwrap()["id"], "7");
            let error = client
                .create_post("a post", None, None, vec![])
                .unwrap_err();
            assert_eq!(error.code, "not_authenticated");
            assert!(!error.message.contains("fixture-token"));
        },
    );
}

#[test]
fn does_not_follow_redirects_or_echo_server_bodies() {
    with_server(
        vec![Expected {
            status: "302 Found",
            headers: "Location: http://127.0.0.1:1/sink\r\n",
            ..Expected::get(
                "/2/users/me",
                json!({"errors":[{"detail":"fixture-token"}]}),
            )
        }],
        |client| {
            let error = client.me().unwrap_err();
            assert_eq!(error.status, Some(302));
            assert!(!error.message.contains("fixture-token"));
        },
    );
}

#[test]
fn publishes_markdown_through_draft_then_publish() {
    let content = crate::article::markdown_to_v2_content_state("Example **bold**");
    with_server(
        vec![
            Expected::post(
                "/2/articles/draft",
                json!({"title":"Title","content_state":content}),
                json!({"data":{"id":"21"}}),
            ),
            Expected {
                method: "POST",
                ..Expected::get("/2/articles/21/publish", json!({"data":{"post_id":"22"}}))
            },
        ],
        |client| {
            let article = client
                .publish_article("Title", "Example **bold**", false)
                .unwrap();
            assert_eq!(article["id"], "21");
            assert_eq!(article["url"], "https://x.com/i/status/22");
            assert_eq!(article["published"], true);
        },
    );
}

#[test]
fn uploads_media_before_sending_the_post() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.png");
    std::fs::write(&path, "test-image").unwrap();
    with_server(
        vec![
            Expected::post(
                "/2/media/upload/initialize",
                json!({"total_bytes":10,"media_type":"image/png","media_category":"tweet_image"}),
                json!({"data":{"id":"31"}}),
            ),
            Expected {
                method: "POST",
                status: "204 No Content",
                multipart_fields: &["name=\"segment_index\"", "name=\"media\"", "test-image"],
                ..Expected::get("/2/media/upload/31/append", Value::Null)
            },
            Expected {
                method: "POST",
                ..Expected::get("/2/media/upload/31/finalize", json!({"data":{"id":"31"}}))
            },
            Expected::post(
                "/2/tweets",
                json!({"text":"image post","media":{"media_ids":["31"]}}),
                json!({"data":{"id":"32"}}),
            ),
        ],
        |client| {
            let attachment = MediaFile::open(&path, false).unwrap();
            assert_eq!(
                client
                    .create_post("image post", None, None, vec![attachment])
                    .unwrap(),
                "32"
            );
        },
    );
}

#[test]
fn missing_media_processing_state_does_not_submit_the_post() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.png");
    std::fs::write(&path, "test-image").unwrap();
    with_server(
        vec![
            Expected::post(
                "/2/media/upload/initialize",
                json!({"total_bytes":10,"media_type":"image/png","media_category":"tweet_image"}),
                json!({"data":{"id":"31"}}),
            ),
            Expected {
                method: "POST",
                status: "204 No Content",
                multipart_fields: &["name=\"segment_index\"", "name=\"media\"", "test-image"],
                ..Expected::get("/2/media/upload/31/append", Value::Null)
            },
            Expected {
                method: "POST",
                ..Expected::get(
                    "/2/media/upload/31/finalize",
                    json!({"data":{"id":"31","processing_info":{"state":"pending","check_after_secs":1}}}),
                )
            },
            Expected {
                query: vec![("command", "STATUS"), ("media_id", "31")],
                ..Expected::get("/2/media/upload", json!({"data":{"id":"31"}}))
            },
        ],
        |client| {
            let attachment = MediaFile::open(&path, false).unwrap();
            let error = client
                .create_post("image post", None, None, vec![attachment])
                .unwrap_err();
            assert_eq!(error.code, "media_upload_error");
            assert!(error.message.contains("processing state"));
        },
    );
}

#[test]
fn thread_filters_sibling_replies_and_resumes_within_the_same_page() {
    let focal =
        json!({"data":{"id":"10","conversation_id":"7","public_metrics":{"reply_count":2}}});
    let reply = json!({"data":[
        {"id":"13","conversation_id":"7","referenced_posts":[{"type":"replied_to","id":"8"}]},
        {"id":"12","conversation_id":"7","referenced_posts":[{"type":"replied_to","id":"10"}]},
        {"id":"11","conversation_id":"7","referenced_posts":[{"type":"replied_to","id":"10"}]}
    ]});
    let requests = || Expected {
        query: vec![
            ("query", "in_reply_to_tweet_id:10 -is:retweet"),
            ("sort_order", "relevancy"),
            ("max_results", "10"),
        ],
        ..Expected::get("/2/tweets/search/recent", reply.clone())
    };
    with_server(
        vec![
            Expected::get("/2/tweets/10", focal.clone()),
            requests(),
            Expected::get("/2/tweets/10", focal),
            requests(),
        ],
        |client| {
            let (posts, cursor) = client.thread("10", 2, None).unwrap();
            assert_eq!(posts.len(), 2);
            assert_eq!(posts[0]["id"], "10");
            assert_eq!(posts[1]["id"], "12");
            let (replies, next) = client
                .thread(
                    "10",
                    2,
                    Some(&cursor.expect("the current server page has one more reply")),
                )
                .unwrap();
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0]["id"], "11");
            assert!(next.is_none());
        },
    );
}

#[test]
fn single_post_limit_preserves_a_cursor_for_replies() {
    let focal =
        json!({"data":{"id":"10","conversation_id":"10","public_metrics":{"reply_count":1}}});
    with_server(
        vec![
            Expected::get("/2/tweets/10", focal.clone()),
            Expected::get("/2/tweets/10", focal),
            Expected {
                query: vec![
                    ("query", "conversation_id:10 is:reply -is:retweet"),
                    ("max_results", "10"),
                ],
                ..Expected::get(
                    "/2/tweets/search/recent",
                    json!({"data":[{"id":"11","referenced_posts":[{"type":"replied_to","id":"10"}]}]}),
                )
            },
        ],
        |client| {
            let (posts, cursor) = client.thread("10", 1, None).unwrap();
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0]["id"], "10");
            let (replies, next) = client
                .thread(
                    "10",
                    1,
                    Some(&cursor.expect("a first-page cursor when the focal has replies")),
                )
                .unwrap();
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0]["id"], "11");
            assert!(next.is_none());
        },
    );
}
