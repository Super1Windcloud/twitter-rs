//! X web timelines, post detail, Explore News, and interactive timeline actions.

mod session;

use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::PathBuf,
    sync::LazyLock,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use regex::Regex;
use reqwest::{
    Url,
    blocking::{Client, RequestBuilder},
    header::{AUTHORIZATION, COOKIE, HeaderValue, RETRY_AFTER},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    client::{Reaction, http_client, numeric_id},
    error::{Error, Result},
    local::{RateLimit, cache_directory, write_owner_only},
    parser::{array, parse_bookmark_folders, parse_browser_timeline, parse_timeline, parse_tweet},
};

pub(crate) use session::{credential_source, session_path};

const GRAPHQL_URL: &str = "https://x.com/i/api/graphql/";
const PUBLIC_METADATA_URL: &str = "https://raw.githubusercontent.com/fa0311/twitter-openapi/refs/heads/main/src/config/placeholder.json";
const CACHE_FILE: &str = "query_ids_cache.json";
const CACHE_TTL: f64 = 86_400.0;
const MAX_COUNT: usize = 10_000;
const FALLBACK_COUNT: usize = 15;
const FEATURES: &[&str] = &[
    "responsive_web_graphql_exclude_directive_enabled",
    "creator_subscriptions_tweet_preview_api_enabled",
    "responsive_web_graphql_timeline_navigation_enabled",
    "c9s_tweet_anatomy_moderator_badge_enabled",
    "tweetypie_unmention_optimization_enabled",
    "responsive_web_edit_tweet_api_enabled",
    "graphql_is_translatable_rweb_tweet_is_translatable_enabled",
    "view_counts_everywhere_api_enabled",
    "longform_notetweets_consumption_enabled",
    "responsive_web_twitter_article_tweet_consumption_enabled",
    "longform_notetweets_rich_text_read_enabled",
    "longform_notetweets_inline_media_enabled",
    "rweb_video_timestamps_enabled",
    "responsive_web_media_download_video_enabled",
    "freedom_of_speech_not_reach_fetch_enabled",
    "standardized_nudges_misinfo",
];

#[derive(Clone, Copy)]
enum Operation {
    Home,
    Following,
    Explore,
    ExploreTimeline,
    TweetDetail,
    Article,
    Bookmarks,
    BookmarkFolders,
    BookmarkFolder,
    List,
    React(Reaction),
    Reply,
}

impl Operation {
    fn route(self) -> (&'static str, &'static str) {
        match self {
            Self::Home => ("HomeTimeline", "KmJCeZ__ef1fNos7tKN_fg"),
            Self::Following => ("HomeLatestTimeline", "IVA5BUbeYPTrpYekQH7jiA"),
            Self::Explore => ("ExplorePage", "CVExg1KY6Ec9BioRBbI8Jg"),
            Self::ExploreTimeline => ("GenericTimelineById", "UToImY30uYcerTaw8gu21w"),
            Self::TweetDetail => ("TweetDetail", "dQDdKtt882nl-Km98FJGSQ"),
            Self::Article => ("TweetResultByRestId", "U8lc5aomF5krJzZ9vJ9wxg"),
            Self::Bookmarks => ("Bookmarks", "fjf5b5Lu82lYMSBRhppK2g"),
            Self::BookmarkFolders => ("BookmarkFoldersSlice", "i78YDd0Tza-dV4SYs58kRg"),
            Self::BookmarkFolder => ("BookmarkFolderTimeline", "hNY7X2xE2N7HVF6Qb_mu6w"),
            Self::List => ("ListLatestTweetsTimeline", "UMc_lPEeKz_WiKSY8ZT7yw"),
            Self::React(Reaction::Like) => ("FavoriteTweet", "lI07N6Otwv1PhnEgXILM7A"),
            Self::React(Reaction::Unlike) => ("UnfavoriteTweet", "ZYKSe-w7KEslx3JhSIk5LA"),
            Self::React(Reaction::Bookmark) => ("CreateBookmark", "aoDbu3RHznuiSkQ9aNM67Q"),
            Self::React(Reaction::Unbookmark) => ("DeleteBookmark", "Wlmlj2-xzyS1GN3a6cj-mQ"),
            Self::Reply => ("CreateTweet", "wR5Z_lEibLvkew3tF9w-Sg"),
        }
    }

    fn is_write(self) -> bool {
        matches!(self, Self::React(_) | Self::Reply)
    }

    fn query(self, variables: &Value) -> Vec<(&'static str, String)> {
        let mut features = match self {
            Self::Article => json!({
                "longform_notetweets_consumption_enabled": true,
                "responsive_web_twitter_article_tweet_consumption_enabled": true,
                "longform_notetweets_rich_text_read_enabled": true,
                "longform_notetweets_inline_media_enabled": true,
                "articles_preview_enabled": true,
                "responsive_web_graphql_exclude_directive_enabled": true,
                "verified_phone_label_enabled": false,
            }),
            _ => FEATURES
                .iter()
                .map(|&name| (name.to_owned(), Value::Bool(true)))
                .collect::<serde_json::Map<_, _>>()
                .into(),
        };
        let field_toggles = match self {
            Self::TweetDetail => {
                for name in [
                    "verified_phone_label_enabled",
                    "responsive_web_graphql_skip_user_profile_image_extensions_enabled",
                    "tweet_awards_web_tipping_enabled",
                    "responsive_web_enhance_cards_enabled",
                ] {
                    features[name] = Value::Bool(false);
                }
                Some(json!({
                    "withArticleRichContentState": true,
                    "withArticlePlainText": false,
                    "withGrokAnalyze": false,
                    "withDisallowedReplyControls": false,
                }))
            }
            Self::Article => Some(json!({
                "withArticleRichContentState": true,
                "withArticlePlainText": true,
            })),
            _ => None,
        };
        let mut query = vec![
            ("variables", variables.to_string()),
            ("features", features.to_string()),
        ];
        if let Some(toggles) = field_toggles {
            query.push(("fieldToggles", toggles.to_string()));
        }
        query
    }
}

#[derive(Clone)]
pub(crate) struct Credentials {
    authorization: HeaderValue,
    cookie: HeaderValue,
    csrf: HeaderValue,
}

impl Credentials {
    pub(crate) fn from_browser(auth_token: &str, ct0: &str, bearer: &str) -> Result<Self> {
        if unquote(auth_token).starts_with("auth_token=") || unquote(ct0).starts_with("ct0=") {
            return Err(Error::input("Enter the cookie values only."));
        }
        Self::from_explicit("", auth_token, ct0, web_bearer_value(bearer))?
            .ok_or_else(|| Error::input("Enter auth_token, ct0, and the web bearer token."))
    }

    fn from_env() -> Result<Option<Self>> {
        Self::from_explicit(
            &env::var("TWITTER_COOKIE_STRING").unwrap_or_default(),
            &env::var("TWITTER_AUTH_TOKEN").unwrap_or_default(),
            &env::var("TWITTER_CT0").unwrap_or_default(),
            &env::var("TWITTER_WEB_BEARER_TOKEN").unwrap_or_default(),
        )
    }

    fn from_explicit(cookie: &str, auth: &str, csrf: &str, bearer: &str) -> Result<Option<Self>> {
        if [cookie, auth, csrf, bearer]
            .iter()
            .all(|value| value.trim().is_empty())
        {
            return Ok(None);
        }
        if cookie.contains(['\r', '\n']) {
            return Err(Error::input("Invalid TWITTER_COOKIE_STRING"));
        }
        let cookie = cookie.trim();
        let cookie = match cookie.split_once(':') {
            Some((header, value)) if header.eq_ignore_ascii_case("cookie") => value,
            _ => cookie,
        };
        let cookie_value = |name: &str| {
            cookie
                .split(';')
                .filter_map(|part| part.split_once('='))
                .filter(|(key, _)| key.trim() == name)
                .map(|(_, value)| unquote(value))
                .rfind(|value| !value.is_empty())
                .unwrap_or_default()
        };
        let auth = unquote(auth);
        let auth = if auth.is_empty() {
            cookie_value("auth_token")
        } else {
            auth
        };
        let csrf = unquote(csrf);
        let csrf = if csrf.is_empty() {
            cookie_value("ct0")
        } else {
            csrf
        };
        let bearer = bearer.trim();
        if auth.is_empty() || csrf.is_empty() || bearer.is_empty() {
            return Err(Error::new(
                "not_authenticated",
                "Web reads require TWITTER_WEB_BEARER_TOKEN and either TWITTER_COOKIE_STRING with auth_token and ct0 or TWITTER_AUTH_TOKEN with TWITTER_CT0.",
            ));
        }
        if !valid_cookie_value(auth) || !valid_cookie_value(csrf) {
            return Err(Error::input("Invalid X web session cookie"));
        }
        if bearer.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err(Error::input("Invalid TWITTER_WEB_BEARER_TOKEN"));
        }
        Ok(Some(Self {
            authorization: sensitive_header(&format!("Bearer {bearer}"))?,
            cookie: sensitive_header(&format!("auth_token={auth}; ct0={csrf}"))?,
            csrf: sensitive_header(csrf)?,
        }))
    }
}

fn web_bearer_value(bearer: &str) -> &str {
    let bearer = bearer.trim();
    match bearer.split_once(' ') {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => token.trim(),
        _ => bearer,
    }
}

fn unquote(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value)
}

fn valid_cookie_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b',' | b';' | b'\\'))
}

fn sensitive_header(value: &str) -> Result<HeaderValue> {
    let mut header =
        HeaderValue::from_str(value).map_err(|_| Error::input("Invalid X web credentials"))?;
    header.set_sensitive(true);
    Ok(header)
}

pub(crate) struct Web<'a> {
    http: Client,
    graphql_url: &'a str,
    credentials: Credentials,
    rate: &'a RateLimit,
}

impl<'a> Web<'a> {
    pub(crate) fn configured(rate: &'a RateLimit) -> Result<Option<Self>> {
        Credentials::configured()?
            .map(|(credentials, _)| Self::with_credentials(rate, credentials))
            .transpose()
    }

    pub(crate) fn with_credentials(rate: &'a RateLimit, credentials: Credentials) -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            graphql_url: GRAPHQL_URL,
            credentials,
            rate,
        })
    }

    pub(crate) fn feed(
        &self,
        following: bool,
        count: usize,
        include_promoted: bool,
        cursor: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let operation = feed_operation(following);
        timeline_pages(
            self.rate,
            count,
            cursor,
            Timeline::Feed { include_promoted },
            |variables| self.graphql(operation, variables),
        )
    }

    pub(crate) fn browse_feed_page(
        &self,
        following: bool,
        count: usize,
        include_promoted: bool,
        cursor: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let timeline = Timeline::Feed { include_promoted };
        let mut variables = timeline.variables(count.min(self.rate.max_count).clamp(1, 40));
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            variables["cursor"] = json!(cursor);
        }
        let response = self.graphql(feed_operation(following), &variables)?;
        // Keep every returned post so the next server cursor cannot skip a truncated tail.
        Ok(parse_browser_timeline(&response, include_promoted))
    }

    pub(crate) fn react(&self, reaction: Reaction, id: &str) -> Result<()> {
        numeric_id(id, "tweet ID")?;
        let mut variables = json!({"tweet_id": id});
        if reaction == Reaction::Unlike {
            variables["dark_request"] = json!(false);
        }
        let field = match reaction {
            Reaction::Like => "favorite_tweet",
            Reaction::Unlike => "unfavorite_tweet",
            Reaction::Bookmark => "tweet_bookmark_put",
            Reaction::Unbookmark => "tweet_bookmark_delete",
        };
        let response = self.graphql(Operation::React(reaction), &variables)?;
        if response["data"][field] == "Done" {
            Ok(())
        } else {
            Err(Error::api("X did not confirm the requested change."))
        }
    }

    pub(crate) fn reply(&self, id: &str, text: &str) -> Result<()> {
        numeric_id(id, "tweet ID")?;
        let response = self.graphql(
            Operation::Reply,
            &json!({
                "tweet_text": text,
                "media": {"media_entities": [], "possibly_sensitive": false},
                "semantic_annotation_ids": [],
                "dark_request": false,
                "disallowed_reply_options": null,
                "reply": {"in_reply_to_tweet_id": id, "exclude_reply_user_ids": []},
            }),
        )?;
        let result = &response["data"]["create_tweet"]["tweet_results"]["result"];
        let created = result["rest_id"]
            .as_str()
            .or_else(|| result["tweet"]["rest_id"].as_str());
        if created.is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            Ok(())
        } else {
            Err(Error::api("X did not confirm that the reply was posted."))
        }
    }

    pub(crate) fn thread(
        &self,
        id: &str,
        count: usize,
        cursor: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        timeline_pages(
            self.rate,
            count,
            cursor,
            Timeline::Thread { id },
            |variables| self.graphql(Operation::TweetDetail, variables),
        )
    }

    pub(crate) fn article(&self, id: &str) -> Result<Value> {
        let response = self.graphql(
            Operation::Article,
            &json!({
                "tweetId": id,
                "withCommunity": false,
                "includePromotedContent": false,
                "withVoice": false,
            }),
        )?;
        article_result(&response, id)
    }

    pub(crate) fn bookmarks(
        &self,
        count: usize,
        cursor: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        timeline_pages(self.rate, count, cursor, Timeline::Bookmarks, |variables| {
            self.graphql(Operation::Bookmarks, variables)
        })
    }

    pub(crate) fn folders(&self) -> Result<Vec<Value>> {
        folder_pages(|variables| self.graphql(Operation::BookmarkFolders, variables))
    }

    pub(crate) fn folder_posts(&self, id: &str, count: usize) -> Result<Vec<Value>> {
        let (posts, _) = timeline_pages(
            self.rate,
            count,
            None,
            Timeline::BookmarkFolder { id },
            |variables| self.graphql(Operation::BookmarkFolder, variables),
        )?;
        Ok(posts)
    }

    pub(crate) fn list(
        &self,
        id: &str,
        count: usize,
        cursor: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        timeline_pages(
            self.rate,
            count,
            cursor,
            Timeline::List { id },
            |variables| self.graphql(Operation::List, variables),
        )
    }

    pub(crate) fn news(&self, count: usize) -> Result<Vec<Value>> {
        let count = count.min(self.rate.max_count).min(MAX_COUNT);
        if count == 0 {
            return Ok(Vec::new());
        }
        let response = self.graphql(
            Operation::Explore,
            &json!({"cursor": "", "context": "news"}),
        )?;
        let timeline_id = array(&response["data"]["explore_page"]["body"]["timelines"])
            .iter()
            .find(|tab| tab["id"] == "news")
            .and_then(|tab| tab["timeline"]["id"].as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::api("Explore News timeline was not found"))?;
        let response = self.graphql(
            Operation::ExploreTimeline,
            &json!({
                "timelineId": timeline_id,
                "count": (count + 5).min(40),
                "withQuickPromoteEligibilityTweetFields": true,
            }),
        )?;
        let instructions = &response["data"]["timeline"]["timeline"]["instructions"];
        Ok(news_stories(instructions, count))
    }

    fn graphql(&self, operation: Operation, variables: &Value) -> Result<Value> {
        let (name, fallback) = operation.route();
        if let Ok(query_id) = env::var(format!("TWITTER_QID_{name}")) {
            let query_id = query_id.trim();
            if !query_id.is_empty() {
                if !valid_query_id(query_id) {
                    return Err(Error::input(format!("Invalid TWITTER_QID_{name}")));
                }
                return self.send(operation, query_id, variables);
            }
        }

        let cached = cache_path()
            .and_then(|path| read_cache(&path).ok())
            .filter(|cache| cache.age() <= CACHE_TTL);
        let query_id = cached
            .as_ref()
            .and_then(|cache| cache.query_ids.get(name))
            .map(String::as_str)
            .filter(|value| valid_query_id(value))
            .unwrap_or(fallback);
        match self.send(operation, query_id, variables) {
            Err(error)
                if is_stale_query(&error)
                    && (!operation.is_write() || error.status != Some(422)) =>
            {
                if let Ok(ids) = fetch_query_ids(&self.http)
                    && let Some(next) = ids.get(name).filter(|next| *next != query_id)
                {
                    let result = self.send(operation, next, variables);
                    if result.is_ok() {
                        let _ = save_cache(ids);
                    }
                    return result;
                }
                if query_id != fallback {
                    return self.send(operation, fallback, variables);
                }
                Err(error)
            }
            result => result,
        }
    }

    fn request(&self, operation: Operation, query_id: &str, variables: &Value) -> RequestBuilder {
        let (name, _) = operation.route();
        let url = format!("{}{query_id}/{name}", self.graphql_url);
        let request = if operation.is_write() {
            let mut body = json!({"queryId": query_id, "variables": variables});
            if matches!(operation, Operation::Reply) {
                body["features"] = reply_features();
            }
            self.http
                .post(url)
                .json(&body)
                .header("origin", "https://x.com")
                .header("referer", "https://x.com/")
                .header("x-twitter-active-user", "yes")
        } else {
            self.http.get(url).query(&operation.query(variables))
        };
        // Attach credentials only to the fixed X origin. The shared client disables redirects.
        request
            .header(AUTHORIZATION, self.credentials.authorization.clone())
            .header(COOKIE, self.credentials.cookie.clone())
            .header("x-csrf-token", self.credentials.csrf.clone())
            .header("x-twitter-auth-type", "OAuth2Session")
    }

    fn send(&self, operation: Operation, query_id: &str, variables: &Value) -> Result<Value> {
        let mut attempts = 0;
        loop {
            let response = self
                .request(operation, query_id, variables)
                .send()
                .map_err(|_| Error::new("network_error", "X web API request failed"))?;
            let status = response.status();
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            let value: Value = if status.is_success() || status.as_u16() == 400 {
                match response.json() {
                    Ok(value) => value,
                    Err(_) if !status.is_success() => return Err(Error::http(status.as_u16())),
                    Err(_) => return Err(Error::api("X web API returned invalid JSON")),
                }
            } else {
                Value::Null
            };
            let graphql_error = &value["errors"][0];
            if status.as_u16() == 429 || graphql_error["code"].as_u64() == Some(88) {
                if operation.is_write() {
                    return Err(Error::http(429));
                }
                let delay = retry_after.map_or_else(
                    || self.rate.retry_base_delay * 2_f64.powi(attempts),
                    |seconds| seconds as f64,
                );
                if attempts as usize >= self.rate.max_retries.min(8) || delay > 300.0 {
                    return Err(Error::http(429));
                }
                thread::sleep(Duration::from_secs_f64(delay.max(0.0)));
                attempts += 1;
                continue;
            }
            if (status.is_success() || status.as_u16() == 400) && stale_payload(graphql_error) {
                return Err(Error::new(
                    "query_id_error",
                    "X did not recognize the GraphQL query ID",
                ));
            }
            if !status.is_success() {
                return Err(Error::http(status.as_u16()));
            }
            if !graphql_error.is_null() || !value.is_object() {
                return Err(Error::api("X web API returned a GraphQL error"));
            }
            if operation.is_write()
                && !(value["errors"].is_null()
                    || value["errors"].as_array().is_some_and(Vec::is_empty))
            {
                return Err(Error::api("X web API returned an invalid write response"));
            }
            return Ok(value);
        }
    }
}

fn reply_features() -> Value {
    json!({
        "premium_content_api_read_enabled": false,
        "communities_web_enable_tweet_community_results_fetch": true,
        "c9s_tweet_anatomy_moderator_badge_enabled": true,
        "responsive_web_grok_analyze_button_fetch_trends_enabled": false,
        "responsive_web_grok_analyze_post_followups_enabled": true,
        "rweb_cashtags_composer_attachment_enabled": true,
        "responsive_web_jetfuel_frame": true,
        "rweb_sports_post_context_enabled": true,
        "responsive_web_grok_share_attachment_enabled": true,
        "responsive_web_grok_annotations_enabled": true,
        "responsive_web_edit_tweet_api_enabled": true,
        "rweb_conversational_replies_downvote_enabled": false,
        "graphql_is_translatable_rweb_tweet_is_translatable_enabled": true,
        "view_counts_everywhere_api_enabled": true,
        "longform_notetweets_consumption_enabled": true,
        "responsive_web_twitter_article_tweet_consumption_enabled": true,
        "content_disclosure_indicator_enabled": true,
        "content_disclosure_ai_generated_indicator_enabled": true,
        "responsive_web_grok_show_grok_translated_post": true,
        "responsive_web_grok_analysis_button_from_backend": true,
        "post_ctas_fetch_enabled": false,
        "longform_notetweets_rich_text_read_enabled": true,
        "longform_notetweets_inline_media_enabled": false,
        "profile_label_improvements_pcf_label_in_post_enabled": true,
        "responsive_web_profile_redirect_enabled": true,
        "rweb_tipjar_consumption_enabled": false,
        "verified_phone_label_enabled": false,
        "responsive_web_nested_quote_preview_enabled": true,
        "articles_preview_enabled": true,
        "rweb_cashtags_enabled": true,
        "responsive_web_grok_community_note_auto_translation_is_enabled": true,
        "freedom_of_speech_not_reach_fetch_enabled": true,
        "standardized_nudges_misinfo": true,
        "tweet_with_visibility_results_prefer_gql_limited_actions_policy_enabled": true,
        "responsive_web_grok_image_annotation_enabled": true,
        "responsive_web_grok_imagine_annotation_enabled": true,
        "responsive_web_graphql_timeline_navigation_enabled": true,
    })
}

fn feed_operation(following: bool) -> Operation {
    if following {
        Operation::Following
    } else {
        Operation::Home
    }
}

#[derive(Clone, Copy)]
enum Timeline<'a> {
    Feed { include_promoted: bool },
    Thread { id: &'a str },
    Bookmarks,
    BookmarkFolder { id: &'a str },
    List { id: &'a str },
}

impl Timeline<'_> {
    fn variables(self, count: usize) -> Value {
        match self {
            Self::Feed { include_promoted } => json!({
                "count": count,
                "includePromotedContent": include_promoted,
                "latestControlAvailable": true,
                "requestContext": "launch",
            }),
            Self::Thread { id } => json!({
                "count": count,
                "focalTweetId": id,
                "referrer": "tweet",
                "with_rux_injections": false,
                "includePromotedContent": true,
                "rankingMode": "Relevance",
                "withCommunity": true,
                "withQuickPromoteEligibilityTweetFields": true,
                "withBirdwatchNotes": true,
                "withVoice": true,
            }),
            Self::Bookmarks => Self::Feed {
                include_promoted: false,
            }
            .variables(count),
            Self::BookmarkFolder { id } => json!({
                "count": count,
                "bookmark_collection_id": id,
                "includePromotedContent": false,
            }),
            Self::List { id } => json!({"count": count, "listId": id}),
        }
    }

    fn parse(self, response: &Value) -> (Vec<Value>, Option<String>) {
        match self {
            Self::Feed { include_promoted } => parse_timeline(response, include_promoted),
            Self::Thread { .. } => {
                let primary =
                    &response["data"]["tweetResult"]["result"]["timeline"]["instructions"];
                let instructions = if array(primary).is_empty() {
                    &response["data"]["threaded_conversation_with_injections_v2"]["instructions"]
                } else {
                    primary
                };
                parse_timeline(instructions, true)
            }
            Self::Bookmarks => {
                let data = &response["data"];
                let instructions = &data["bookmark_timeline"]["timeline"]["instructions"];
                let instructions = if instructions.is_null() {
                    &data["bookmark_timeline_v2"]["timeline"]["instructions"]
                } else {
                    instructions
                };
                parse_timeline(instructions, true)
            }
            Self::BookmarkFolder { .. } => parse_timeline(
                &response["data"]["bookmark_collection_timeline"]["timeline"]["instructions"],
                true,
            ),
            Self::List { .. } => parse_timeline(
                &response["data"]["list"]["tweets_timeline"]["timeline"]["instructions"],
                true,
            ),
        }
    }
}

fn timeline_pages(
    rate: &RateLimit,
    count: usize,
    start_cursor: Option<&str>,
    timeline: Timeline<'_>,
    mut fetch: impl FnMut(&Value) -> Result<Value>,
) -> Result<(Vec<Value>, Option<String>)> {
    let count = count.min(rate.max_count).min(MAX_COUNT);
    if count == 0 {
        return Ok((Vec::new(), None));
    }
    let mut tweets = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_cursors = HashSet::new();
    let mut cursor = start_cursor
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    for attempt in 0..count.div_ceil(20) + 2 {
        if let Some(cursor) = &cursor {
            seen_cursors.insert(cursor.clone());
        }
        if attempt > 0 {
            thread::sleep(Duration::from_secs_f64(
                rate.request_delay.clamp(0.0, 300.0),
            ));
        }
        let mut variables = timeline.variables((count - tweets.len() + 5).min(40));
        if let Some(cursor) = cursor {
            variables["cursor"] = json!(cursor);
        }
        let (page, next_cursor) = timeline.parse(&fetch(&variables)?);
        for tweet in page {
            if let Some(id) = tweet["id"].as_str().filter(|id| !id.is_empty())
                && seen_ids.insert(id.to_owned())
            {
                tweets.push(tweet);
            }
        }
        cursor = next_cursor.filter(|next| !seen_cursors.contains(next));
        if tweets.len() >= count || cursor.is_none() {
            break;
        }
    }
    if let Timeline::Thread { id } = timeline
        && start_cursor.is_none()
    {
        let focal = tweets
            .iter()
            .position(|tweet| tweet["id"] == id)
            .ok_or_else(|| {
                Error::missing(format!(
                    "Tweet {id} was not returned by the TweetDetail response"
                ))
            })?;
        tweets[..=focal].rotate_right(1);
    }
    tweets.truncate(count);
    Ok((tweets, cursor))
}

fn folder_pages(mut fetch: impl FnMut(&Value) -> Result<Value>) -> Result<Vec<Value>> {
    let mut folders = Vec::new();
    let mut cursor = None;
    let mut seen_cursors = HashSet::new();
    for _ in 0..10 {
        let variables = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        let (page, next) = parse_bookmark_folders(&fetch(&variables)?);
        folders.extend(page);
        cursor = next.filter(|next| seen_cursors.insert(next.clone()));
        if cursor.is_none() {
            break;
        }
    }
    Ok(folders)
}

fn article_result(response: &Value, id: &str) -> Result<Value> {
    let result = &response["data"]["tweetResult"]["result"];
    if result.is_null() {
        return Err(Error::missing(format!("Article not found: tweet_id={id}")));
    }
    parse_tweet(result)
        .filter(|post| !post["articleTitle"].is_null() || !post["articleText"].is_null())
        .ok_or_else(|| Error::missing(format!("Tweet {id} has no article content")))
}

fn is_stale_query(error: &Error) -> bool {
    matches!(error.status, Some(404 | 422)) || error.code == "query_id_error"
}

fn stale_payload(error: &Value) -> bool {
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    [
        "query: unspecified",
        "persistedquerynotfound",
        "persisted query not found",
        "query not found",
    ]
    .iter()
    .any(|text| message.contains(text))
}

#[derive(Deserialize, Serialize)]
struct QueryCache {
    created_at: f64,
    query_ids: BTreeMap<String, String>,
}

impl QueryCache {
    fn age(&self) -> f64 {
        now() - self.created_at
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

fn cache_path() -> Option<PathBuf> {
    cache_directory().map(|path| path.join(CACHE_FILE))
}

fn read_cache(path: &std::path::Path) -> std::io::Result<QueryCache> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn save_cache(query_ids: BTreeMap<String, String>) -> std::io::Result<()> {
    let path = cache_path().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "Home directory unavailable")
    })?;
    let payload = QueryCache {
        created_at: now(),
        query_ids,
    };
    write_owner_only(&path, &serde_json::to_vec_pretty(&payload)?)
}

fn valid_query_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn fetch_query_ids(http: &Client) -> Result<BTreeMap<String, String>> {
    // Public metadata is fetched without session headers or bearer credentials.
    let response = http
        .get(PUBLIC_METADATA_URL)
        .send()
        .map_err(|_| Error::new("network_error", "Could not fetch public GraphQL metadata"))?;
    if !response.status().is_success() {
        return Err(Error::http(response.status().as_u16()));
    }
    let metadata: Value = response
        .json()
        .map_err(|_| Error::api("Invalid public GraphQL metadata"))?;
    let items = metadata
        .as_object()
        .ok_or_else(|| Error::api("Invalid public GraphQL metadata"))?;
    Ok(items
        .iter()
        .filter_map(|(name, details)| {
            let id = details["queryId"]
                .as_str()
                .filter(|value| valid_query_id(value))?;
            valid_query_id(name).then(|| (name.clone(), id.to_owned()))
        })
        .collect())
}

pub(crate) fn query_diagnostics(refresh: bool) -> Value {
    let (status, message) = if refresh {
        match http_client().and_then(|http| fetch_query_ids(&http)) {
            Ok(ids) if ids.is_empty() => (
                "warning",
                "Public GraphQL metadata contained no query IDs".to_owned(),
            ),
            Ok(ids) => {
                let count = ids.len();
                if save_cache(ids).is_ok() {
                    (
                        "pass",
                        format!(
                            "Refreshed {count} live query IDs (fallback baseline: {FALLBACK_COUNT})"
                        ),
                    )
                } else {
                    (
                        "warning",
                        format!("Fetched {count} live query IDs but could not save the cache"),
                    )
                }
            }
            Err(error) => ("warning", error.message),
        }
    } else {
        match cache_path().as_deref().map(read_cache) {
            Some(Ok(cache)) => {
                let age = cache.age();
                let count = cache.query_ids.len();
                let (status, freshness) = if age <= CACHE_TTL {
                    ("pass", "fresh")
                } else {
                    ("warning", "expired")
                };
                (
                    status,
                    format!(
                        "Fallback baseline={FALLBACK_COUNT}, disk cache={count} ({freshness}, age={}s)",
                        age as i64
                    ),
                )
            }
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => {
                ("warning", "Query ID cache unreadable".to_owned())
            }
            _ => (
                "pass",
                format!("Fallback baseline={FALLBACK_COUNT}, disk cache=0"),
            ),
        }
    };
    json!({"category": "query_ids", "status": status, "message": message})
}

fn text(value: &Value) -> &str {
    value.as_str().map_or("", str::trim)
}

fn first_text<'a>(values: impl IntoIterator<Item = &'a Value>) -> &'a str {
    values
        .into_iter()
        .map(text)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn post_count(context: &str) -> Option<u64> {
    static COUNT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)([0-9,.]+)\s*([KMB])?\s+(?:posts?|tweets?)")
            .expect("valid post count pattern")
    });
    let captures = COUNT.captures(context)?;
    let number = captures
        .get(1)?
        .as_str()
        .replace(',', "")
        .parse::<f64>()
        .ok()?;
    let magnitude = match captures
        .get(2)
        .map(|m| m.as_str().to_ascii_uppercase())
        .as_deref()
    {
        Some("K") => 1_000.0,
        Some("M") => 1_000_000.0,
        Some("B") => 1_000_000_000.0,
        _ => 1.0,
    };
    let count = (number * magnitude).round_ties_even();
    (count.is_finite() && count < u64::MAX as f64).then_some(count as u64)
}

fn trend_id(value: &str) -> Option<&str> {
    static TREND: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:twitter://trending/|/i/trending/)([0-9]+)").expect("valid trend ID pattern")
    });
    TREND
        .captures(value)?
        .get(1)
        .map(|pattern| pattern.as_str())
}

fn query_param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, value)| key == name && !value.is_empty())
        .map(|(_, value)| value.into_owned())
}

fn quote_url(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut escaped = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            escaped.push(char::from(byte));
        } else {
            escaped.push('%');
            escaped.push(char::from(HEX[usize::from(byte >> 4)]));
            escaped.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    escaped
}

fn rendered_url(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("twitter://trending/") {
        let url = Url::parse(raw).ok()?;
        let id = trend_id(raw)
            .or_else(|| url.path().rsplit('/').next())
            .unwrap_or_default();
        return Some(format!("https://x.com/i/trending/{}", quote_url(id)));
    }
    if raw.starts_with("twitter://search/") || raw.starts_with("twitter://search?") {
        let url = Url::parse(raw).ok()?;
        return Some(query_param(&url, "query").map_or_else(
            || "https://x.com/explore".to_owned(),
            |query| format!("https://x.com/search?q={}", quote_url(&query)),
        ));
    }
    Some(raw.to_owned())
}

fn normalize_story(raw: &Value, rank: usize) -> Option<Value> {
    let title = first_text([
        &raw["name"],
        &raw["title"],
        &raw["headline"],
        &raw["display_text"],
        &raw["text"],
        &raw["content"]["title"],
    ]);
    if title.is_empty() {
        return None;
    }
    let metadata = &raw["trend_metadata"];
    let raw_url = [&metadata["url"], &raw["trend_url"], &raw["url"]]
        .into_iter()
        .find_map(|value| {
            let url = if value.is_object() {
                text(&value["url"])
            } else {
                text(value)
            };
            (!url.is_empty()).then_some(url)
        })
        .unwrap_or_default();
    let category = text(&metadata["domain_context"]);
    let context = first_text([
        &raw["social_context"]["text"],
        &metadata["domain_context"],
        &raw["context"],
        &raw["description"],
    ]);
    let query = Url::parse(raw_url)
        .ok()
        .and_then(|url| query_param(&url, "query").or_else(|| query_param(&url, "q")))
        .unwrap_or_else(|| title.to_owned());
    Some(json!({
        "rank": rank,
        "title": title,
        "name": title,
        "category": category,
        "context": context,
        "query": query,
        "url": rendered_url(raw_url),
        "post_count": post_count(context),
        "trend_id": trend_id(raw_url),
        "is_ai_trend": raw["is_ai_trend"].as_bool().unwrap_or_default(),
        "type": first_text([&raw["__typename"], &raw["itemType"]]),
    }))
}

fn news_stories(instructions: &Value, count: usize) -> Vec<Value> {
    if count == 0 {
        return Vec::new();
    }
    let cards = array(instructions)
        .iter()
        .flat_map(|instruction| array(&instruction["entries"]))
        .flat_map(|entry| {
            let content = &entry["content"];
            std::iter::once(&content["itemContent"]).chain(
                array(&content["items"])
                    .iter()
                    .map(|item| &item["item"]["itemContent"]),
            )
        });
    let mut stories = Vec::new();
    let mut seen = HashSet::new();
    for card in cards {
        let Some(story) = normalize_story(card, stories.len() + 1) else {
            continue;
        };
        if seen.insert((story["title"].to_string(), story["url"].to_string())) {
            stories.push(story);
            if stories.len() >= count {
                break;
            }
        }
    }
    stories
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use reqwest::blocking::Client;
    use serde_json::{Value, json};
    use tiny_http::{Method, Response, Server};

    use super::{
        Credentials, Operation, Timeline, Web, article_result, folder_pages, news_stories,
        stale_payload, timeline_pages, valid_query_id,
    };
    use crate::{client::Reaction, local::RateLimit};

    #[test]
    fn web_interactions_send_post_variables_and_require_confirmation() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}/i/api/graphql/", server.server_addr());
        let rate = RateLimit::default();
        let web = Web {
            http: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap(),
            graphql_url: &base,
            credentials: Credentials::from_browser("test-session", "test-csrf", "test-bearer")
                .unwrap(),
            rate: &rate,
        };
        let serve = thread::spawn(move || {
            let responses = [
                (
                    "FavoriteTweet",
                    json!({"data":{"favorite_tweet":"Done"}}),
                    200,
                ),
                (
                    "UnfavoriteTweet",
                    json!({"data":{"unfavorite_tweet":"Done"}}),
                    200,
                ),
                (
                    "CreateBookmark",
                    json!({"data":{"tweet_bookmark_put":"Done"}}),
                    200,
                ),
                (
                    "DeleteBookmark",
                    json!({"data":{"tweet_bookmark_delete":"Done"}}),
                    200,
                ),
                (
                    "CreateTweet",
                    json!({"data":{"create_tweet":{"tweet_results":{"result":{"rest_id":"100"}}}}}),
                    200,
                ),
                ("CreateTweet", json!({"data":{}}), 200),
                ("CreateTweet", json!({"errors":[{"code":88}]}), 429),
            ];
            for (operation, reply, status) in responses {
                let mut request = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.method(), &Method::Post);
                let body: Value = serde_json::from_reader(request.as_reader()).unwrap();
                let (prefix, name) = request.url().rsplit_once('/').unwrap();
                assert_eq!(name, operation);
                let (base, query_id) = prefix.rsplit_once('/').unwrap();
                assert_eq!(base, "/i/api/graphql");
                assert!(
                    request
                        .headers()
                        .iter()
                        .any(|header| header.field.equiv("X-Csrf-Token")
                            && header.value.as_str() == "test-csrf")
                );
                assert_eq!(body["queryId"], query_id);
                if operation == "CreateTweet" {
                    assert_eq!(body["variables"]["reply"]["in_reply_to_tweet_id"], "42");
                    assert_eq!(body["variables"]["tweet_text"], "你好\nX");
                    assert!(body["features"].is_object());
                } else {
                    assert_eq!(body["variables"]["tweet_id"], "42");
                    if operation == "UnfavoriteTweet" {
                        assert_eq!(body["variables"]["dark_request"], false);
                    }
                }
                request
                    .respond(Response::from_string(reply.to_string()).with_status_code(status))
                    .unwrap();
            }
            assert!(
                server
                    .recv_timeout(Duration::from_millis(150))
                    .unwrap()
                    .is_none()
            );
        });
        for reaction in [
            Reaction::Like,
            Reaction::Unlike,
            Reaction::Bookmark,
            Reaction::Unbookmark,
        ] {
            web.react(reaction, "42").unwrap();
        }
        web.reply("42", "你好\nX").unwrap();
        assert!(web.reply("42", "你好\nX").is_err());
        assert_eq!(web.reply("42", "你好\nX").unwrap_err().status, Some(429));
        serve.join().unwrap();
    }

    #[test]
    fn credentials_forward_only_required_cookies_and_mark_secrets_sensitive() {
        let credentials = Credentials::from_explicit(
            "Cookie: unrelated=keep-private; auth_token=original; ct0=\"csrf\"",
            "override",
            "",
            "token",
        )
        .unwrap()
        .expect("complete credentials");
        assert_eq!(
            credentials.cookie.to_str().unwrap(),
            "auth_token=override; ct0=csrf"
        );
        assert_eq!(credentials.csrf.to_str().unwrap(), "csrf");
        assert!(credentials.cookie.is_sensitive());
        assert!(credentials.csrf.is_sensitive());
        assert!(credentials.authorization.is_sensitive());
        assert!(
            Credentials::from_explicit("", "", "", "")
                .unwrap()
                .is_none()
        );
        assert!(Credentials::from_explicit("", "session", "csrf", "").is_err());
        assert!(Credentials::from_explicit("", "session; other=leak", "csrf", "key").is_err());
        assert!(Credentials::from_explicit("auth_token=session\r\n", "", "csrf", "key").is_err());
    }

    #[test]
    fn metadata_rejects_unsafe_ids_and_detects_stale_graphql_errors() {
        assert!(valid_query_id("example_-Ab2"));
        assert!(!valid_query_id(""));
        assert!(!valid_query_id("../example?bad=true"));
        assert!(stale_payload(&json!({"message": "PersistedQueryNotFound"})));
        assert!(!stale_payload(&json!({"message": "Access denied"})));
    }

    #[test]
    fn feed_keeps_advancing_past_empty_pages_and_stops_on_a_repeated_cursor() {
        let rate = RateLimit {
            request_delay: 0.0,
            ..RateLimit::default()
        };
        let mut cursors = Vec::new();
        let (tweets, cursor) = timeline_pages(
            &rate,
            15,
            Some("older"),
            Timeline::Feed {
                include_promoted: false,
            },
            |variables| {
                cursors.push(variables["cursor"].as_str().map(str::to_owned));
                assert_eq!(variables["count"], 20);
                assert_eq!(variables["includePromotedContent"], false);
                Ok(
                    json!({"data": {"home": {"home_timeline_urt": {"instructions": [
                        {"entries": [{"content": {"cursorType": "Bottom", "value": "next"}}]}
                    ]}}}}),
                )
            },
        )
        .unwrap();
        assert!(tweets.is_empty());
        assert_eq!(cursor, None);
        assert_eq!(cursors, [Some("older".to_owned()), Some("next".to_owned())]);
    }

    #[test]
    fn thread_positions_focal_before_truncation_and_keeps_cursor() {
        let rate = RateLimit {
            max_count: 1,
            ..RateLimit::default()
        };
        let fixture = include_str!("../../../tests/fixtures/tweet_detail.json");
        let (posts, cursor) = timeline_pages(
            &rate,
            20,
            None,
            Timeline::Thread { id: "101" },
            |variables| {
                assert_eq!(variables["focalTweetId"], "101");
                assert_eq!(variables["rankingMode"], "Relevance");
                assert_eq!(variables["count"], 6);
                assert!(variables.get("requestContext").is_none());
                let query = Operation::TweetDetail.query(variables);
                let (_, toggles) = &query[2];
                let toggles: Value = serde_json::from_str(toggles).unwrap();
                assert_eq!(toggles["withArticleRichContentState"], true);
                assert_eq!(toggles["withArticlePlainText"], false);
                Ok(serde_json::from_str(fixture).unwrap())
            },
        )
        .unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0]["id"], "101");
        assert_eq!(cursor.as_deref(), Some("conversation-cursor"));
    }

    #[test]
    fn thread_continuation_accepts_pages_without_focal_and_deduplicates() {
        let rate = RateLimit {
            request_delay: 0.0,
            ..RateLimit::default()
        };
        let legacy: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/tweet_detail.json"))
                .unwrap();
        let mut instructions =
            legacy["data"]["threaded_conversation_with_injections_v2"]["instructions"].clone();
        let items = instructions[0]["entries"][0]["content"]["items"]
            .as_array_mut()
            .unwrap();
        items.push(items[0].clone());
        let mut cursors = Vec::new();
        let (posts, cursor) = timeline_pages(&rate, 3, Some("previous"), Timeline::Thread { id: "900" }, |variables| {
            cursors.push(variables["cursor"].as_str().unwrap().to_owned());
            Ok(json!({
                "data": {"tweetResult": {"result": {"timeline": {"instructions": instructions}}}}
            }))
        }).unwrap();
        assert_eq!(
            posts
                .iter()
                .map(|post| post["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["100", "101"]
        );
        assert_eq!(cursor, None);
        assert_eq!(cursors, ["previous", "conversation-cursor"]);
        let error = timeline_pages(&rate, 3, None, Timeline::Thread { id: "900" }, |_| {
            Ok(json!({}))
        })
        .unwrap_err();
        assert_eq!(error.code, "not_found");
        assert!(error.message.contains("TweetDetail"));
    }

    #[test]
    fn article_read_uses_article_fields_and_requires_article_content() {
        let query = Operation::Article.query(&json!({"tweetId":"101"}));
        let features: Value = serde_json::from_str(&query[1].1).unwrap();
        let toggles: Value = serde_json::from_str(&query[2].1).unwrap();
        assert_eq!(features["articles_preview_enabled"], true);
        assert_eq!(toggles["withArticlePlainText"], true);

        let mut response = json!({"data": {"tweetResult": {"result": {
            "rest_id": "101", "core": {}, "legacy": {"full_text":"Article post"}
        }}}});
        assert_eq!(
            article_result(&response, "101").unwrap_err().code,
            "not_found"
        );
        response["data"]["tweetResult"]["result"]["article"] = json!({
            "article_results": {"result": {
                "title":"Example",
                "content_state":{"blocks":[{"type":"unstyled","text":"Article body"}]}
            }}
        });
        let post = article_result(&response, "101").unwrap();
        assert_eq!(post["id"], "101");
        assert_eq!(post["articleTitle"], "Example");
        assert_eq!(post["articleText"], "Article body");
    }

    #[test]
    fn list_and_bookmark_routes_keep_legacy_payloads_and_cursors() {
        let rate = RateLimit::default();
        let response: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/list_timeline.json"))
                .unwrap();
        let (posts, cursor) = timeline_pages(
            &rate,
            1,
            Some("start"),
            Timeline::List { id: "42" },
            |variables| {
                assert_eq!(
                    variables,
                    &json!({"count": 6, "listId": "42", "cursor": "start"})
                );
                Ok(response.clone())
            },
        )
        .unwrap();
        assert_eq!(posts[0]["id"], "700");
        assert_eq!(cursor.as_deref(), Some("list-cursor"));
        let instructions = &response["data"]["list"]["tweets_timeline"]["timeline"]["instructions"];
        let (posts, cursor) = timeline_pages(&rate, 1, None, Timeline::Bookmarks, |variables| {
            assert_eq!(variables["includePromotedContent"], false);
            assert_eq!(variables["requestContext"], "launch");
            Ok(json!({"data": {"bookmark_timeline_v2": {"timeline": {"instructions": instructions}}}}))
        }).unwrap();
        assert_eq!(posts[0]["id"], "700");
        assert_eq!(cursor.as_deref(), Some("list-cursor"));
        let (posts, _) = timeline_pages(&rate, 1, None, Timeline::BookmarkFolder { id: "folder-id" }, |variables| {
            assert_eq!(variables, &json!({"count": 6, "bookmark_collection_id": "folder-id", "includePromotedContent": false}));
            Ok(json!({"data": {"bookmark_collection_timeline": {"timeline": {"instructions": instructions}}}}))
        }).unwrap();
        assert_eq!(posts[0]["id"], "700");
    }

    #[test]
    fn bookmark_folders_continue_from_the_slice_cursor() {
        let mut requests = Vec::new();
        let folders = folder_pages(|variables| {
            requests.push(variables.clone());
            let (folder_id, next) = if variables["cursor"].is_null() {
                ("1", Some("next"))
            } else {
                ("2", None)
            };
            Ok(json!({"data": {"viewer": {"user_results": {"result": {
                "bookmark_collections_slice": {
                    "items": [{"id": folder_id, "name": "Folder"}],
                    "slice_info": {"next_cursor": next}
                }
            }}}}}))
        })
        .unwrap();
        assert_eq!(requests, [json!({}), json!({"cursor": "next"})]);
        assert_eq!(
            folders,
            [
                json!({"id": "1", "name": "Folder"}),
                json!({"id": "2", "name": "Folder"})
            ]
        );
    }

    #[test]
    fn explore_story_schema_preserves_rank_dedup_count_and_deep_links() {
        let trend = json!({
            "__typename": "TimelineTrend", "is_ai_trend": true, "name": "Major AI story",
            "social_context": {"text": "Trending now · News · 26K posts"},
            "trend_metadata": {"url": {"url": "twitter://trending/123"}},
        });
        let search = json!({"title": "日本 / Rust", "url": "twitter://search?query=%E6%97%A5%E6%9C%AC+%2F+Rust"});
        let stories = news_stories(
            &json!([{"entries": [
                {"content": {"itemContent": trend, "items": [{"item": {"itemContent": trend}}]}},
                {"content": {"items": [{"item": {"itemContent": search}}]}},
            ]}]),
            5,
        );
        assert_eq!(stories.len(), 2);
        assert_eq!(
            stories[0],
            json!({
                "rank": 1, "title": "Major AI story", "name": "Major AI story", "category": "",
                "context": "Trending now · News · 26K posts", "query": "Major AI story",
                "url": "https://x.com/i/trending/123", "post_count": 26_000, "trend_id": "123",
                "is_ai_trend": true, "type": "TimelineTrend",
            })
        );
        assert_eq!(stories[1]["query"], "日本 / Rust");
        assert_eq!(
            stories[1]["url"],
            "https://x.com/search?q=%E6%97%A5%E6%9C%AC%20/%20Rust"
        );
        assert_eq!(stories[1]["rank"], 2);
        assert_eq!(stories[1]["post_count"], Value::Null);
    }
}
