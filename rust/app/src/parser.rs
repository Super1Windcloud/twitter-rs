use std::collections::HashMap;

use serde_json::{Value, json};

use crate::article;
use crate::local::{format_iso8601, format_local_time};

const TIMELINE_PATHS: &[&str] = &[
    "/data/home/home_timeline_urt/instructions",
    "/data/bookmark_timeline/timeline/instructions",
    "/data/bookmark_timeline_v2/timeline/instructions",
    "/data/bookmark_collection_timeline/timeline/instructions",
    "/data/user/result/timeline/timeline/instructions",
    "/data/user/result/timeline_v2/timeline/instructions",
    "/data/search_by_raw_query/search_timeline/timeline/instructions",
    "/data/tweetResult/result/timeline/instructions",
    "/data/threaded_conversation_with_injections_v2/instructions",
    "/data/list/tweets_timeline/timeline/instructions",
];

/// GraphQL may omit lists or return null in their place.
pub(crate) fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn first_text<'a>(values: &[&'a Value]) -> Option<&'a str> {
    values.iter().find_map(|value| nonempty(value))
}

fn integer(value: &Value) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(number) => number.replace(',', "").trim().parse::<f64>().ok(),
        _ => None,
    }?;
    number.is_finite().then_some(number as i64)
}

fn count(value: &Value) -> i64 {
    integer(value).unwrap_or(0)
}

fn fallback_count(primary: &Value, alternate: &Value) -> i64 {
    match count(primary) {
        0 => count(alternate),
        count => count,
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

fn add_relationships(output: &mut Value, user: &Value) {
    for (wire, field) in [
        ("following", "viewerFollowing"),
        ("followed_by", "viewerFollowedBy"),
    ] {
        if let Some(value) = user["legacy"][wire]
            .as_bool()
            .or_else(|| user["relationship_perspectives"][wire].as_bool())
        {
            output[field] = json!(value);
        }
    }
}

fn author(user: &Value) -> Value {
    let legacy = &user["legacy"];
    let core = &user["core"];
    let relationships = &user["relationship_counts"];
    let mut result = json!({
        "id": user["rest_id"].as_str().unwrap_or_default(),
        "name": first_text(&[&core["name"], &legacy["name"], &user["name"]]).unwrap_or("Unknown"),
        "screenName": first_text(&[&core["screen_name"], &legacy["screen_name"], &user["screen_name"]])
            .unwrap_or("unknown"),
        "profileImageUrl": first_text(&[&user["avatar"]["image_url"], &legacy["profile_image_url_https"]])
            .unwrap_or_default(),
        "verified": truthy(&user["is_blue_verified"]) || truthy(&legacy["verified"]),
        "followers": fallback_count(&legacy["followers_count"], &relationships["followers"]),
        "following": fallback_count(&legacy["friends_count"], &relationships["following"]),
    });
    add_relationships(&mut result, user);
    result
}

/// Parse both the legacy and the post-legacy user response shapes.
#[cfg(test)]
pub(crate) fn parse_user(user: &Value) -> Option<Value> {
    if user["__typename"] == "UserUnavailable" {
        return None;
    }
    let id = nonempty(&user["rest_id"])?;
    let legacy = &user["legacy"];
    let core = &user["core"];
    let relationships = &user["relationship_counts"];
    let legacy_url = &legacy["entities"]["url"]["urls"][0]["expanded_url"];
    let created = first_text(&[&core["created_at"], &legacy["created_at"]]).unwrap_or_default();
    let mut result = json!({
        "id": id,
        "name": first_text(&[&core["name"], &legacy["name"]]).unwrap_or_default(),
        "screenName": first_text(&[&core["screen_name"], &legacy["screen_name"]]).unwrap_or_default(),
        "bio": first_text(&[&legacy["description"], &user["profile_bio"]["description"]])
            .unwrap_or_default(),
        "location": first_text(&[&user["location"]["location"], &legacy["location"]]).unwrap_or_default(),
        "url": first_text(&[legacy_url, &user["website"]["url"]]).unwrap_or_default(),
        "followers": count(&legacy["followers_count"]).max(count(&relationships["followers"])),
        "following": count(&legacy["friends_count"]).max(count(&relationships["following"])),
        "tweets": count(&legacy["statuses_count"]).max(count(&user["tweet_counts"]["tweets"])),
        "likes": count(&legacy["favourites_count"]).max(count(&user["action_counts"]["favorites_count"])),
        "verified": truthy(&user["is_blue_verified"])
            || truthy(&legacy["verified"])
            || truthy(&user["verification"]["verified"]),
        "profileImageUrl": first_text(&[&user["avatar"]["image_url"], &legacy["profile_image_url_https"]])
            .unwrap_or_default(),
        "createdAt": created,
        "createdAtISO": format_iso8601(created),
    });
    add_relationships(&mut result, user);
    Some(result)
}

#[derive(Default)]
struct MediaWarnings {
    adult: bool,
    graphic: bool,
    other: bool,
}

impl MediaWarnings {
    fn read(item: &Value) -> Self {
        let mut result = Self::default();
        let media_result = item
            .get("media_results")
            .or_else(|| item.get("mediaResults"));
        let media_result = media_result.map(|result| result.get("result").unwrap_or(result));
        for source in [Some(item), media_result].into_iter().flatten() {
            for key in [
                "ext_sensitive_media_warning",
                "sensitive_media_warning",
                "extSensitiveMediaWarning",
                "sensitiveMediaWarning",
            ] {
                let Some(warnings) = source[key].as_object() else {
                    continue;
                };
                for (key, flag) in warnings {
                    if !(flag == true
                        || flag.as_f64() == Some(1.0)
                        || flag == "true"
                        || flag == "True")
                    {
                        continue;
                    }
                    match key.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
                        "adultcontent" => result.adult = true,
                        "graphicviolence" => result.graphic = true,
                        "other" | "otherwarning" => result.other = true,
                        _ => {}
                    }
                }
            }
        }
        result
    }
}

fn parse_media(item: &Value) -> Option<Value> {
    let kind = item["type"].as_str()?;
    let thumbnail = item["media_url_https"].as_str().unwrap_or_default();
    let url = match kind {
        "photo" => thumbnail,
        "video" | "animated_gif" => array(&item["video_info"]["variants"])
            .iter()
            .rev()
            .filter(|variant| variant["content_type"] == "video/mp4")
            .filter_map(|variant| Some((count(&variant["bitrate"]), variant["url"].as_str()?)))
            .max_by_key(|(bitrate, _)| *bitrate)
            .map_or(thumbnail, |(_, url)| url),
        _ => return None,
    };
    let warnings = MediaWarnings::read(item);
    let mut result = json!({
        "type": kind,
        "url": url,
        "width": item["original_info"]["width"],
        "height": item["original_info"]["height"],
        "adultContent": warnings.adult,
        "graphicViolence": warnings.graphic,
        "otherWarning": warnings.other,
    });
    if kind != "photo" && !thumbnail.is_empty() {
        result["posterUrl"] = json!(thumbnail);
    }
    if let Some(alt) = nonempty(&item["ext_alt_text"]) {
        result["altText"] = json!(alt);
    }
    if let Some(duration) = integer(&item["video_info"]["duration_millis"]) {
        result["durationMs"] = json!(duration);
    }
    Some(result)
}

fn visibility(result: &Value) -> (&Value, bool) {
    if result["__typename"] == "TweetWithVisibilityResults" && truthy(&result["tweet"]) {
        return (&result["tweet"], truthy(&result["tweetInterstitial"]));
    }
    (result, false)
}

fn tweet_author(tweet: &Value) -> &Value {
    &tweet["core"]["user_results"]["result"]
}

/// Parse a GraphQL tweet, including retweet, quote and visibility wrappers.
pub(crate) fn parse_tweet(result: &Value) -> Option<Value> {
    parse_tweet_at_depth(result, 0, TweetView::Export)
}

#[derive(Clone, Copy)]
enum TweetView {
    Export,
    Browser,
}

fn parse_tweet_at_depth(result: &Value, depth: usize, view: TweetView) -> Option<Value> {
    let (tweet, subscriber_only) = visibility(result);
    if depth > 2
        || tweet["__typename"] == "TweetTombstone"
        || !tweet["legacy"].is_object()
        || !tweet["core"].is_object()
    {
        return None;
    }

    let retweet_result = &tweet["legacy"]["retweeted_status_result"]["result"];
    let is_retweet = truthy(retweet_result);
    let (retweet, retweet_subscriber_only) = visibility(retweet_result);
    let actual = if retweet["legacy"].is_object() && retweet["core"].is_object() {
        retweet
    } else {
        tweet
    };
    let retweeted_by = is_retweet.then(|| {
        let user = tweet_author(tweet);
        nonempty(&user["core"]["screen_name"])
            .or_else(|| user["legacy"]["screen_name"].as_str())
            .unwrap_or("unknown")
    });
    let legacy = &actual["legacy"];
    let note_text = &actual["note_tweet"]["note_tweet_results"]["result"]["text"];
    let text = first_text(&[note_text, &legacy["full_text"]]).unwrap_or_default();
    let created = legacy["created_at"].as_str().unwrap_or_default();
    let media: Vec<Value> = array(&legacy["extended_entities"]["media"])
        .iter()
        .filter_map(parse_media)
        .collect();
    let urls: Vec<&str> = array(&legacy["entities"]["urls"])
        .iter()
        .map(|item| item["expanded_url"].as_str().unwrap_or_default())
        .collect();
    let mut result = json!({
        "id": actual["rest_id"].as_str().unwrap_or_default(),
        "text": text,
        "author": author(tweet_author(actual)),
        "metrics": {
            "likes": count(&legacy["favorite_count"]),
            "retweets": count(&legacy["retweet_count"]),
            "replies": count(&legacy["reply_count"]),
            "quotes": count(&legacy["quote_count"]),
            "views": count(&actual["views"]["count"]),
            "bookmarks": count(&legacy["bookmark_count"]),
        },
        "createdAt": created,
        "createdAtLocal": format_local_time(created),
        "createdAtISO": format_iso8601(created),
        "media": media,
        "urls": urls,
        "isRetweet": is_retweet,
        "retweetedBy": retweeted_by,
        "lang": legacy["lang"].as_str().unwrap_or_default(),
        "score": null,
        "isSubscriberOnly": subscriber_only || retweet_subscriber_only,
        "isPromoted": false,
        "possiblySensitive": truthy(&legacy["possibly_sensitive"]) || truthy(&legacy["possiblySensitive"]),
    });
    crate::local::record_missing_metrics(
        &mut result,
        [
            ("likes", integer(&legacy["favorite_count"]).is_some()),
            ("retweets", integer(&legacy["retweet_count"]).is_some()),
            ("replies", integer(&legacy["reply_count"]).is_some()),
            ("quotes", integer(&legacy["quote_count"]).is_some()),
            ("views", integer(&actual["views"]["count"]).is_some()),
            ("bookmarks", integer(&legacy["bookmark_count"]).is_some()),
        ],
    );
    if matches!(view, TweetView::Browser) {
        for (wire, field) in [("favorited", "liked"), ("bookmarked", "bookmarked")] {
            if let Some(active) = legacy[wire].as_bool() {
                result[field] = json!(active);
            }
        }
    }
    for (wire, field) in [
        ("conversation_id_str", "conversationId"),
        ("in_reply_to_status_id_str", "inReplyToStatusId"),
        ("in_reply_to_user_id_str", "inReplyToUserId"),
        ("in_reply_to_screen_name", "inReplyToScreenName"),
    ] {
        if let Some(value) = nonempty(&legacy[wire]) {
            result[field] = json!(value);
        }
    }
    let (title, markdown) = article::parse(
        &actual["article"]["article_results"]["result"],
        &HashMap::new(),
    );
    if let Some(title) = title {
        result["articleTitle"] = json!(title);
    }
    if let Some(markdown) = markdown {
        result["articleText"] = json!(markdown);
    }
    if let Some(quoted) = parse_tweet_at_depth(
        &actual["quoted_status_result"]["result"],
        depth + 1,
        TweetView::Export,
    ) {
        result["quotedTweet"] = json!({
            "id": quoted["id"],
            "text": quoted["text"],
            "author": {
                "screenName": quoted["author"]["screenName"],
                "name": quoted["author"]["name"],
            },
            "possiblySensitive": quoted["possiblySensitive"],
        });
    }
    Some(result)
}

fn timeline_entries(response: &Value) -> impl Iterator<Item = &Value> {
    let instructions = response
        .as_array()
        .map(Vec::as_slice)
        .or_else(|| {
            TIMELINE_PATHS
                .iter()
                .filter_map(|path| response.pointer(path).and_then(Value::as_array))
                .find(|instructions| !instructions.is_empty())
                .map(Vec::as_slice)
        })
        .unwrap_or_default();
    instructions.iter().flat_map(|instruction| {
        let entries = array(&instruction["entries"]);
        if entries.is_empty() {
            array(&instruction["moduleItems"])
        } else {
            entries
        }
    })
}

fn timeline_items(entry: &Value) -> impl Iterator<Item = (&Value, &Value)> {
    let content = &entry["content"];
    let nested = array(&content["items"])
        .iter()
        .map(|item| (item, &item["item"]["itemContent"]));
    [
        (entry, &content["itemContent"]),
        (entry, &entry["item"]["itemContent"]),
    ]
    .into_iter()
    .chain(nested)
}

fn collect_timeline(
    response: &Value,
    mut parse: impl FnMut(&Value, &Value) -> Option<Value>,
) -> (Vec<Value>, Option<String>) {
    let mut results = Vec::new();
    let mut cursor = None;
    for entry in timeline_entries(response) {
        let content = &entry["content"];
        if content["cursorType"] == "Bottom"
            && let Some(value) = nonempty(&content["value"])
        {
            cursor = Some(value.to_owned());
        }
        results.extend(timeline_items(entry).filter_map(|(entry, item)| parse(entry, item)));
    }
    (results, cursor)
}

/// Parse a page of tweet results and the bottom pagination token.
pub(crate) fn parse_timeline(
    response: &Value,
    include_promoted: bool,
) -> (Vec<Value>, Option<String>) {
    parse_timeline_for(response, include_promoted, TweetView::Export)
}

/// Parse a browser page, including the signed-in user's engagement state.
pub(crate) fn parse_browser_timeline(
    response: &Value,
    include_promoted: bool,
) -> (Vec<Value>, Option<String>) {
    parse_timeline_for(response, include_promoted, TweetView::Browser)
}

fn parse_timeline_for(
    response: &Value,
    include_promoted: bool,
    view: TweetView,
) -> (Vec<Value>, Option<String>) {
    collect_timeline(response, |entry, item| {
        let promoted = entry["entryId"]
            .as_str()
            .is_some_and(|id| id.starts_with("promoted-"))
            || truthy(&item["promotedMetadata"]);
        if promoted && !include_promoted {
            return None;
        }
        let mut tweet = parse_tweet_at_depth(&item["tweet_results"]["result"], 0, view)?;
        tweet["isPromoted"] = json!(promoted);
        Some(tweet)
    })
}

/// Parse a page of follower or following results.
#[cfg(test)]
pub(crate) fn parse_users(response: &Value) -> (Vec<Value>, Option<String>) {
    collect_timeline(response, |_, item| {
        parse_user(&item["user_results"]["result"])
    })
}

/// Parse bookmark collection metadata together with the next collection token.
pub(crate) fn parse_bookmark_folders(response: &Value) -> (Vec<Value>, Option<String>) {
    let slice = &response["data"]["viewer"]["user_results"]["result"]["bookmark_collections_slice"];
    let folders = array(&slice["items"])
        .iter()
        .filter_map(|item| {
            let id = nonempty(&item["id"])?;
            let name = item["name"].as_str().unwrap_or_default();
            Some(json!({"id": id, "name": name}))
        })
        .collect();
    let cursor = nonempty(&slice["slice_info"]["next_cursor"]).map(str::to_owned);
    (folders, cursor)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        parse_bookmark_folders, parse_browser_timeline, parse_timeline, parse_user, parse_users,
    };

    #[test]
    fn browser_viewer_flags_belong_to_the_original_post_and_stay_out_of_exports() {
        let mut payload: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/home_timeline.json"))
                .unwrap();
        let repost = payload.pointer_mut("/data/home/home_timeline_urt/instructions/0/entries/1/content/itemContent/tweet_results/result/legacy").unwrap();
        repost["favorited"] = json!(false);
        let original = &mut repost["retweeted_status_result"]["result"]["legacy"];
        original["favorited"] = json!(true);
        original["bookmarked"] = json!(false);
        let (browser, _) = parse_browser_timeline(&payload, false);
        assert!(browser[0].get("liked").is_none());
        assert_eq!(browser[1]["id"], "20");
        assert_eq!(browser[1]["liked"], true);
        assert_eq!(browser[1]["bookmarked"], false);
        let (export, _) = parse_timeline(&payload, false);
        assert!(export[1].get("liked").is_none());
        assert!(export[1].get("bookmarked").is_none());
    }

    #[test]
    fn parses_a_legacy_bookmark_collection_page() {
        let response = json!({"data":{"viewer":{"user_results":{"result":{
            "bookmark_collections_slice": {
                "items":[{"id":"12","name":"Work"},{"name":"Ignored"}],
                "slice_info":{"next_cursor":"next"},
            }
        }}}}});
        let (folders, cursor) = parse_bookmark_folders(&response);
        assert_eq!(folders, vec![json!({"id":"12","name":"Work"})]);
        assert_eq!(cursor.as_deref(), Some("next"));
    }

    #[test]
    fn parses_timeline_fixtures() {
        let fixtures = [
            (
                include_str!("../../../tests/fixtures/home_timeline.json"),
                vec!["1", "20"],
                "cursor-bottom-1",
            ),
            (
                include_str!("../../../tests/fixtures/tweet_detail.json"),
                vec!["100", "101"],
                "conversation-cursor",
            ),
            (
                include_str!("../../../tests/fixtures/search_timeline.json"),
                vec!["500"],
                "search-cursor",
            ),
            (
                include_str!("../../../tests/fixtures/list_timeline.json"),
                vec!["700"],
                "list-cursor",
            ),
        ];
        for (raw, expected_ids, expected_cursor) in fixtures {
            let payload = serde_json::from_str(raw).expect("valid reference fixture");
            let (tweets, cursor) = parse_timeline(&payload, false);
            let ids: Vec<&str> = tweets
                .iter()
                .filter_map(|tweet| tweet["id"].as_str())
                .collect();
            assert_eq!(ids, expected_ids);
            assert_eq!(cursor.as_deref(), Some(expected_cursor));
            match ids[0] {
                "1" => {
                    let body = tweets[0]["text"].as_str().expect("tweet body");
                    assert!(body.starts_with("Hello\nworld\n"));
                    assert!(body.contains("Show More"));
                    assert_eq!(tweets[0]["urls"], json!(["https://example.com/post"]));
                    assert_eq!(tweets[0]["media"][0]["type"], "photo");
                    assert_eq!(tweets[1]["isRetweet"], true);
                    assert_eq!(tweets[1]["retweetedBy"], "bob");
                    assert_eq!(tweets[1]["quotedTweet"]["id"], "30");
                }
                "500" => assert_eq!(tweets[0]["media"][0]["url"], "https://video-high.mp4"),
                "700" => {
                    assert_eq!(tweets[0]["author"]["verified"], true);
                    assert_eq!(tweets[0]["isSubscriberOnly"], true);
                    assert_eq!(tweets[0]["lang"], "zh");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn promoted_filter_preserves_pagination() {
        let mut payload: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/home_timeline.json"))
                .expect("valid home fixture");
        let first =
            &mut payload["data"]["home"]["home_timeline_urt"]["instructions"][0]["entries"][0];
        first["content"]["itemContent"]["promotedMetadata"] = json!({"impressionId": "example"});
        let (filtered, cursor) = parse_timeline(&payload, false);
        let (included, included_cursor) = parse_timeline(&payload, true);
        assert_eq!(filtered.len(), 1);
        assert_eq!(included[0]["isPromoted"], true);
        assert_eq!(cursor, included_cursor);
    }

    #[test]
    fn parses_legacy_and_modern_user_shapes() {
        let payload =
            serde_json::from_str(include_str!("../../../tests/fixtures/followers_page.json"))
                .expect("valid followers fixture");
        let (users, cursor) = parse_users(&payload);
        assert_eq!(users[0]["screenName"], "follower1");
        assert_eq!(users[0]["verified"], true);
        assert_eq!(cursor.as_deref(), Some("followers-cursor"));

        let profile = parse_user(&json!({
            "rest_id": "1",
            "core": {"name": "Name", "screen_name": "example"},
            "legacy": {"following": false, "followers_count": 25},
            "relationship_counts": {"followers": "1,200", "following": 12},
            "relationship_perspectives": {"following": true, "followed_by": false},
            "verification": {"verified": true},
        }))
        .expect("modern user");
        assert_eq!(profile["followers"], 1200);
        assert_eq!(profile["viewerFollowing"], false);
        assert_eq!(profile["viewerFollowedBy"], false);
        assert_eq!(profile["verified"], true);
    }
}

fn v2_time(raw: &Value) -> String {
    let raw = raw.as_str().unwrap_or_default();
    chrono::DateTime::parse_from_rfc3339(raw).map_or_else(
        |_| raw.to_owned(),
        |time| time.format("%a %b %d %H:%M:%S %z %Y").to_string(),
    )
}

fn v2_relationships(output: &mut Value, user: &Value) {
    if let Some(status) = user["connection_status"].as_array() {
        output["viewerFollowing"] = json!(status.iter().any(|item| item == "following"));
        output["viewerFollowedBy"] = json!(status.iter().any(|item| item == "followed_by"));
    }
}

/// Convert an X API v2 user object into the CLI's existing profile schema.
pub(crate) fn parse_v2_user(user: &Value) -> Option<Value> {
    let id = nonempty(&user["id"])?;
    let metrics = &user["public_metrics"];
    let url = first_text(&[
        &user["entities"]["url"]["urls"][0]["expanded_url"],
        &user["url"],
    ])
    .unwrap_or_default();
    let created = v2_time(&user["created_at"]);
    let mut output = json!({
        "id": id,
        "name": user["name"].as_str().unwrap_or_default(),
        "screenName": user["username"].as_str().unwrap_or_default(),
        "bio": user["description"].as_str().unwrap_or_default(),
        "location": user["location"].as_str().unwrap_or_default(),
        "url": url,
        "followers": count(&metrics["followers_count"]),
        "following": count(&metrics["following_count"]),
        "tweets": fallback_count(&metrics["post_count"], &metrics["tweet_count"]),
        "likes": fallback_count(&metrics["like_count"], &metrics["favourites_count"]),
        "verified": user["verified"] == true,
        "profileImageUrl": user["profile_image_url"].as_str().unwrap_or_default(),
        "createdAt": created,
        "createdAtISO": format_iso8601(&created),
    });
    v2_relationships(&mut output, user);
    Some(output)
}

struct V2Includes<'a> {
    users: HashMap<&'a str, &'a Value>,
    posts: HashMap<&'a str, &'a Value>,
    media: HashMap<&'a str, &'a Value>,
}

impl<'a> V2Includes<'a> {
    fn new(response: &'a Value) -> Self {
        let includes = &response["includes"];
        let key_by = |field, item: &'a Value| Some((nonempty(&item[field])?, item));
        Self {
            users: array(&includes["users"])
                .iter()
                .filter_map(|item| key_by("id", item))
                .collect(),
            posts: array(&includes["tweets"])
                .iter()
                .chain(array(&includes["posts"]))
                .chain(array(&response["data"]))
                .filter_map(|item| key_by("id", item))
                .collect(),
            media: array(&includes["media"])
                .iter()
                .filter_map(|item| key_by("media_key", item))
                .collect(),
        }
    }

    fn author(&self, id: &str) -> Value {
        let user = self.users.get(id).copied().unwrap_or(&Value::Null);
        let metrics = &user["public_metrics"];
        let mut output = json!({
            "id": id,
            "name": nonempty(&user["name"]).unwrap_or("Unknown"),
            "screenName": nonempty(&user["username"]).unwrap_or("unknown"),
            "profileImageUrl": user["profile_image_url"].as_str().unwrap_or_default(),
            "verified": user["verified"] == true,
            "followers": count(&metrics["followers_count"]),
            "following": count(&metrics["following_count"]),
        });
        v2_relationships(&mut output, user);
        output
    }

    fn username(&self, id: &str) -> Option<&'a str> {
        nonempty(&self.users.get(id)?["username"])
    }

    fn post(&self, id: &str) -> Option<&'a Value> {
        self.posts.get(id).copied()
    }

    fn media(&self, post: &Value) -> Vec<Value> {
        array(&post["attachments"]["media_keys"])
            .iter()
            .filter_map(|key| {
                self.media
                    .get(key.as_str()?)
                    .and_then(|media| v2_media(media))
            })
            .collect()
    }
}

fn v2_media(item: &Value) -> Option<Value> {
    let kind = item["type"].as_str()?;
    let poster = nonempty(&item["preview_image_url"]);
    let url = match kind {
        "photo" => nonempty(&item["url"]).or(poster),
        "video" | "animated_gif" => array(&item["variants"])
            .iter()
            .rev()
            .filter(|variant| variant["content_type"] == "video/mp4")
            .filter_map(|variant| Some((count(&variant["bit_rate"]), nonempty(&variant["url"])?)))
            .max_by_key(|(bitrate, _)| *bitrate)
            .map(|(_, url)| url)
            .or(poster),
        _ => return None,
    };
    let mut media = json!({
        "type": kind,
        "url": url.unwrap_or_default(),
        "width": item["width"],
        "height": item["height"],
        "adultContent": false,
        "graphicViolence": false,
        "otherWarning": false,
    });
    if let Some(poster) = poster.filter(|_| kind != "photo") {
        media["posterUrl"] = json!(poster);
    }
    if let Some(alt) = nonempty(&item["alt_text"]) {
        media["altText"] = json!(alt);
    }
    if let Some(duration) = integer(&item["duration_ms"]) {
        media["durationMs"] = json!(duration);
    }
    Some(media)
}

fn v2_reference<'a>(post: &'a Value, kind: &str) -> Option<&'a str> {
    array(&post["referenced_posts"])
        .iter()
        .chain(array(&post["referenced_tweets"]))
        .find(|reference| reference["type"] == kind)
        .and_then(|reference| nonempty(&reference["id"]))
}

fn v2_note(post: &Value) -> &Value {
    post.get("note_post").unwrap_or(&post["note_tweet"])
}

fn v2_text(post: &Value) -> &str {
    first_text(&[&v2_note(post)["text"], &post["text"]]).unwrap_or_default()
}

fn v2_quote(id: &str, includes: &V2Includes<'_>) -> Option<Value> {
    let quote = includes.post(id)?;
    let author_id = quote["author_id"].as_str().unwrap_or_default();
    let author = includes.author(author_id);
    Some(json!({
        "id": id,
        "text": v2_text(quote),
        "author": {"screenName": author["screenName"], "name": author["name"]},
        "possiblySensitive": quote["possibly_sensitive"] == true,
    }))
}

fn v2_post(post: &Value, includes: &V2Includes<'_>) -> Option<Value> {
    let post_id = nonempty(&post["id"])?;
    let repost = v2_reference(post, "retweeted");
    let actual = repost.and_then(|id| includes.post(id)).unwrap_or(post);
    let original_id = nonempty(&actual["id"]).unwrap_or(post_id);
    let author_id = actual["author_id"].as_str().unwrap_or_default();
    let created = v2_time(&actual["created_at"]);
    let metrics = &actual["public_metrics"];
    let urls = first_text(&[&v2_note(actual)["text"]]).map_or(&actual["entities"]["urls"], |_| {
        v2_note(actual)["entities"]
            .get("urls")
            .unwrap_or(&actual["entities"]["urls"])
    });
    let urls: Vec<&str> = array(urls)
        .iter()
        .filter_map(|url| first_text(&[&url["expanded_url"], &url["url"]]))
        .collect();
    let mut output = json!({
        "id": original_id,
        "text": v2_text(actual),
        "author": includes.author(author_id),
        "metrics": {
            "likes": count(&metrics["like_count"]),
            "retweets": fallback_count(&metrics["repost_count"], &metrics["retweet_count"]),
            "replies": count(&metrics["reply_count"]),
            "quotes": count(&metrics["quote_count"]),
            "views": count(&metrics["impression_count"]),
            "bookmarks": count(&metrics["bookmark_count"]),
        },
        "createdAt": created,
        "createdAtLocal": format_local_time(&created),
        "createdAtISO": format_iso8601(&created),
        "media": includes.media(actual),
        "urls": urls,
        "isRetweet": repost.is_some(),
        "retweetedBy": repost.map(|_| includes.username(post["author_id"].as_str().unwrap_or_default()).unwrap_or("unknown")),
        "lang": actual["lang"].as_str().unwrap_or_default(),
        "score": null,
        "isSubscriberOnly": false,
        "isPromoted": false,
        "possiblySensitive": actual["possibly_sensitive"] == true,
    });
    crate::local::record_missing_metrics(
        &mut output,
        [
            ("likes", integer(&metrics["like_count"]).is_some()),
            (
                "retweets",
                integer(&metrics["repost_count"]).is_some()
                    || integer(&metrics["retweet_count"]).is_some(),
            ),
            ("replies", integer(&metrics["reply_count"]).is_some()),
            ("quotes", integer(&metrics["quote_count"]).is_some()),
            ("views", integer(&metrics["impression_count"]).is_some()),
            ("bookmarks", integer(&metrics["bookmark_count"]).is_some()),
        ],
    );
    for (key, value) in [
        ("conversationId", nonempty(&actual["conversation_id"])),
        ("inReplyToStatusId", v2_reference(actual, "replied_to")),
        ("inReplyToUserId", nonempty(&actual["in_reply_to_user_id"])),
        (
            "inReplyToScreenName",
            nonempty(&actual["in_reply_to_user_id"]).and_then(|id| includes.username(id)),
        ),
    ] {
        if let Some(value) = value {
            output[key] = json!(value);
        }
    }
    let (title, markdown) = article::parse(&actual["article"], &includes.media);
    if let Some(title) =
        title.or_else(|| first_text(&[&actual["article_title"]["title"], &actual["article_title"]]))
    {
        output["articleTitle"] = json!(title);
    }
    if let Some(markdown) = markdown {
        output["articleText"] = json!(markdown);
    }
    if let Some(quote) = v2_reference(actual, "quoted").and_then(|id| v2_quote(id, includes)) {
        output["quotedTweet"] = quote;
    }
    Some(output)
}

/// Convert a single X API v2 post and its optional expanded objects.
pub(crate) fn parse_v2_tweet(post: &Value, response: &Value) -> Option<Value> {
    v2_post(post, &V2Includes::new(response))
}

/// Convert a page of X API v2 posts without discarding shared expansions.
pub(crate) fn parse_v2_tweets(response: &Value) -> Vec<Value> {
    v2_posts(response).map(|(_, post)| post).collect()
}

/// Retain the requested IDs for callers that hydrate post references.
pub(crate) fn parse_v2_tweets_keyed(response: &Value) -> Vec<(&str, Value)> {
    v2_posts(response).collect()
}

fn v2_posts(response: &Value) -> impl Iterator<Item = (&str, Value)> {
    let includes = V2Includes::new(response);
    array(&response["data"])
        .iter()
        .filter_map(move |post| Some((nonempty(&post["id"])?, v2_post(post, &includes)?)))
}

#[cfg(test)]
mod v2_tests {
    use serde_json::json;

    use super::{parse_v2_tweet, parse_v2_tweets, parse_v2_tweets_keyed, parse_v2_user};

    #[test]
    fn resolves_v2_reposts_quotes_note_text_and_media() {
        let response = json!({
            "data": [{
                "id":"3", "author_id":"20", "text":"RT @original ...",
                "referenced_posts":[{"type":"retweeted", "id":"2"}],
            }],
            "includes": {
                "posts": [
                    {"id":"2", "author_id":"21", "text":"Short note …", "note_post":{"text":"Long note"},
                     "created_at":"2026-03-08T12:00:00Z",
                     "article":{"title":"Expanded image", "content_state":{
                         "blocks":[{"type":"atomic", "entity_ranges":[{"key":0, "offset":0, "length":1}]}],
                         "entities":[{"key":"0", "value":{"type":"image", "data":{
                             "media_items":[{"media_id":"84"}], "caption":"Diagram"
                         }}}],
                     }},
                     "referenced_posts":[{"type":"quoted","id":"1"}],
                     "attachments":{"media_keys":["7_5"]},
                     "public_metrics":{"repost_count":42,"impression_count":912}},
                    {"id":"1", "author_id":"22", "text":"Quoted", "possibly_sensitive":true},
                ],
                "users": [
                    {"id":"20", "username":"reposter"},
                    {"id":"21", "username":"original", "connection_status":["following"]},
                    {"id":"22", "username":"quoted"}
                ],
                "media": [
                    {"media_key":"7_5","type":"video","preview_image_url":"https://example.com/preview.png",
                     "variants":[{"bit_rate":21,"content_type":"video/mp4","url":"https://example.com/high.mp4"}]},
                    {"media_key":"3_84", "type":"photo", "url":"https://pbs.twimg.com/image.jpg"},
                ],
            },
        });
        let tweets = parse_v2_tweets(&response);
        assert_eq!(tweets.len(), 1);
        assert_eq!(parse_v2_tweets_keyed(&response)[0].0, "3");
        let tweet = &tweets[0];
        assert_eq!(tweet["id"], "2");
        assert_eq!(tweet["author"]["viewerFollowing"], true);
        assert_eq!(tweet["author"]["viewerFollowedBy"], false);
        assert_eq!(tweet["retweetedBy"], "reposter");
        assert_eq!(tweet["text"], "Long note");
        assert_eq!(tweet["metrics"]["retweets"], 42);
        assert_eq!(tweet["metrics"]["views"], 912);
        assert_eq!(tweet["media"][0]["url"], "https://example.com/high.mp4");
        assert_eq!(
            tweet["media"][0]["posterUrl"],
            "https://example.com/preview.png"
        );
        assert_eq!(tweet["quotedTweet"]["author"]["screenName"], "quoted");
        assert_eq!(tweet["quotedTweet"]["possiblySensitive"], true);
        assert_eq!(
            tweet["articleText"],
            "![Diagram](https://pbs.twimg.com/image.jpg)"
        );
        assert_eq!(tweet["createdAtISO"], "2026-03-08T12:00:00+00:00");
    }

    #[test]
    fn parses_legacy_v2_fields_and_an_unexpanded_reply() {
        let response = json!({"data":{
            "id":"4", "author_id":"9", "text":"Short note",
            "note_tweet":{"text":"Long note"},
            "in_reply_to_user_id":"10",
            "referenced_tweets":[{"type":"replied_to","id":"3"}],
            "public_metrics":{"retweet_count":6},
            "article":{"title":"Example","plain_text":"Article body"},
        }});
        let tweet = parse_v2_tweet(&response["data"], &response).expect("post");
        assert_eq!(tweet["text"], "Long note");
        assert_eq!(tweet["inReplyToStatusId"], "3");
        assert_eq!(tweet["inReplyToUserId"], "10");
        assert_eq!(tweet["author"]["id"], "9");
        assert_eq!(tweet["metrics"]["retweets"], 6);
        assert_eq!(tweet["articleText"], "Article body");
        let user = parse_v2_user(&json!({
            "id":"9", "username":"user", "name":"Test user", "verified":true,
            "public_metrics":{"tweet_count":45,"like_count":14},
            "entities":{"url":{"urls":[{"expanded_url":"https://example.com"}]}},
        }))
        .expect("profile");
        assert_eq!(user["url"], "https://example.com");
        assert_eq!(user["tweets"], 45);
        assert_eq!(user["likes"], 14);
    }
}
