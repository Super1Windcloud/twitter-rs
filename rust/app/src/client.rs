use std::{
    collections::HashSet,
    env,
    fs::File,
    io::{BufReader, Read},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use reqwest::{
    Method, Url,
    blocking::{Client, RequestBuilder, Response, multipart},
    header::{HeaderValue, RETRY_AFTER},
    redirect::Policy,
};
use serde_json::{Value, json};

use crate::{
    article,
    error::{Error, Result},
    local::RateLimit,
    parser::{parse_v2_tweet, parse_v2_tweets, parse_v2_tweets_keyed, parse_v2_user},
};

const API: &str = "https://api.x.com/2/";
const USER_FIELDS: &str = "connection_status,created_at,description,entities,location,profile_image_url,public_metrics,url,verified";
const POST_FIELDS: &str = "article,article_title,attachments,conversation_id,created_at,entities,lang,note_post,possibly_sensitive,public_metrics";
const POST_QUERY: &[(&str, &str)] = &[
    ("post.fields", POST_FIELDS),
    ("user.fields", USER_FIELDS),
    (
        "media.fields",
        "alt_text,duration_ms,height,preview_image_url,url,variants,width",
    ),
    (
        "expansions",
        "author_id,in_reply_to_user_id,attachments.media_keys,referenced_posts,article.cover_media,article.media_entities",
    ),
];

pub(crate) fn token() -> Option<HeaderValue> {
    let raw = env::var("TWITTER_API_TOKEN").ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {}", raw.trim())).ok()?;
    header.set_sensitive(true);
    Some(header)
}

pub(crate) fn http_client() -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(concat!(
            env!("CARGO_PKG_NAME"),
            "/",
            env!("CARGO_PKG_VERSION")
        ))
        .redirect(Policy::none())
        .timeout(Duration::from_secs(30))
        .no_proxy();
    if let Ok(proxy) = env::var("TWITTER_PROXY")
        && !proxy.trim().is_empty()
    {
        let proxy =
            reqwest::Proxy::all(proxy.trim()).map_err(|_| Error::input("Invalid TWITTER_PROXY"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|_| Error::new("network_error", "Could not initialize HTTP client"))
}

pub(crate) struct XClient<'a> {
    http: Client,
    base: Url,
    authorization: HeaderValue,
    rate: &'a RateLimit,
}

pub(crate) struct PageRequest<'a> {
    pub path: &'a str,
    pub count: usize,
    pub min: usize,
    pub max: usize,
    pub cursor: Option<&'a str>,
    pub cursor_key: &'a str,
}

impl<'a> PageRequest<'a> {
    pub fn new(path: &'a str, count: usize) -> Self {
        Self {
            path,
            count,
            min: 1,
            max: 100,
            cursor: None,
            cursor_key: "pagination_token",
        }
    }

    pub fn first_page_cursor(&self) -> String {
        PartialPage::encode(self.min, 0, None)
    }
}

struct PartialPage<'a> {
    size: usize,
    skip: usize,
    token: Option<&'a str>,
}

impl<'a> PartialPage<'a> {
    const PREFIX: &'static str = "v2-page:";

    fn decode(cursor: &'a str, min: usize, max: usize) -> Result<Option<Self>> {
        let Some(value) = cursor.strip_prefix(Self::PREFIX) else {
            return Ok(None);
        };
        let invalid = || Error::input("Invalid pagination cursor");
        let mut parts = value.splitn(3, ':');
        let size = parts
            .next()
            .and_then(|size| size.parse().ok())
            .ok_or_else(invalid)?;
        let skip = parts
            .next()
            .and_then(|skip| skip.parse().ok())
            .ok_or_else(invalid)?;
        let token = parts.next().ok_or_else(invalid)?;
        if !(min..=max).contains(&size) || skip >= size {
            return Err(invalid());
        }
        Ok(Some(Self {
            size,
            skip,
            token: (!token.is_empty()).then_some(token),
        }))
    }

    fn encode(size: usize, skip: usize, token: Option<&str>) -> String {
        format!(
            "{}{size}:{skip}:{}",
            Self::PREFIX,
            token.unwrap_or_default()
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Like,
    Unlike,
    Repost,
    Unrepost,
    Bookmark,
    Unbookmark,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reaction {
    Like,
    Unlike,
    Bookmark,
    Unbookmark,
}

impl From<Reaction> for Action {
    fn from(reaction: Reaction) -> Self {
        match reaction {
            Reaction::Like => Self::Like,
            Reaction::Unlike => Self::Unlike,
            Reaction::Bookmark => Self::Bookmark,
            Reaction::Unbookmark => Self::Unbookmark,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FollowOutcome {
    Complete,
    Pending,
}

fn seconds(value: f64) -> Duration {
    Duration::from_secs_f64(value.clamp(0.0, 300.0))
}

fn network_error(error: reqwest::Error) -> Error {
    let reason = if error.is_timeout() {
        "request timed out"
    } else if error.is_connect() {
        "could not connect"
    } else {
        "request failed"
    };
    Error::new(
        "network_error",
        format!("Twitter API network error: {reason}"),
    )
}

fn decode(response: Response) -> Result<Value> {
    let status = response.status();
    if !status.is_success() {
        return Err(Error::http(status.as_u16()));
    }
    let bytes = response.bytes().map_err(network_error)?;
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let payload: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Error::api("Twitter API returned invalid JSON"))?;
    if payload["data"].is_null()
        && let Some(error) = reported_error(&payload)
    {
        return Err(error);
    }
    Ok(payload)
}

fn reported_error(payload: &Value) -> Option<Error> {
    let problem = payload["errors"].get(0).or_else(|| {
        (payload["code"].is_number() && payload["message"].is_string()).then_some(payload)
    })?;
    let status = if matches!(problem["code"].as_u64(), Some(88 | 348 | 349)) {
        429
    } else {
        problem["status"]
            .as_u64()
            .and_then(|status| u16::try_from(status).ok())
            .filter(|status| (400..600).contains(status))
            .unwrap_or(400)
    };
    Some(Error::http(status))
}

fn decode_write(response: Response) -> Result<Value> {
    let payload = decode(response)?;
    if let Some(error) = reported_error(&payload) {
        return Err(error);
    }
    if !payload.is_object() || !matches!(payload["errors"], Value::Null | Value::Array(_)) {
        return Err(Error::api("Twitter API returned an invalid write response"));
    }
    Ok(payload)
}

fn confirm_write(response: &Value, field: &str, expected: bool) -> Result<()> {
    if response["data"][field].as_bool() == Some(expected) {
        Ok(())
    } else {
        Err(Error::api(format!(
            "Twitter API did not confirm the requested state ({field}={expected})"
        )))
    }
}

pub(crate) fn item_id(value: &Value) -> Result<&str> {
    value["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.bytes().all(|digit| digit.is_ascii_digit()))
        .ok_or_else(|| Error::api("Twitter API response did not include a valid resource ID"))
}

pub(crate) fn numeric_id(raw: &str, name: &str) -> Result<()> {
    if !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(Error::input(format!("Invalid {name}: {raw}")))
    }
}

impl<'a> XClient<'a> {
    pub fn new(rate: &'a RateLimit) -> Result<Self> {
        let authorization = token().ok_or_else(|| {
            Error::new(
                "not_authenticated",
                "Set TWITTER_API_TOKEN to an X OAuth 2.0 user access token.",
            )
        })?;
        let base = Url::parse(API).map_err(|_| Error::api("Invalid X API origin"))?;
        Ok(Self {
            http: http_client()?,
            base,
            authorization,
            rate,
        })
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| Error::api("Invalid X API origin"))?
            .pop_if_empty()
            .extend(path.split('/'));
        Ok(self
            .http
            .request(method, url)
            .header("authorization", self.authorization.clone()))
    }

    pub fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        for attempt in 0..=self.rate.max_retries.min(8) {
            let response = self
                .request(Method::GET, path)?
                .query(params)
                .send()
                .map_err(network_error)?;
            if response.status().as_u16() != 429 || attempt == self.rate.max_retries.min(8) {
                return decode(response);
            }
            let backoff = self.rate.retry_base_delay * 2_f64.powi(attempt as i32);
            let wait = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|s| s.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .map_or(backoff, |s| s as f64);
            if wait > 300.0 {
                return Err(Error::http(429));
            }
            thread::sleep(seconds(wait));
        }
        Err(Error::http(429))
    }

    fn change(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let mut request = self.request(method, path)?;
        if let Some(body) = body {
            request = request.json(&body);
        }
        decode_write(request.send().map_err(network_error)?)
    }

    pub fn me(&self) -> Result<Value> {
        let response = self.get("users/me", &[("user.fields", USER_FIELDS)])?;
        parse_v2_user(&response["data"])
            .ok_or_else(|| Error::api("Failed to fetch current user info"))
    }

    pub fn user(&self, identifier: &str) -> Result<Value> {
        let name = identifier.trim_start_matches('@');
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(Error::input(format!("Invalid user: {identifier}")));
        }
        let path = if name.bytes().all(|ch| ch.is_ascii_digit()) {
            format!("users/{name}")
        } else {
            format!("users/by/username/{name}")
        };
        let response = self.get(&path, &[("user.fields", USER_FIELDS)])?;
        parse_v2_user(&response["data"])
            .ok_or_else(|| Error::missing(format!("User {identifier} not found")))
    }

    pub fn resolve_user(&self, identifier: &str) -> Result<String> {
        let raw = identifier.trim_start_matches('@');
        if numeric_id(raw, "user ID").is_ok() {
            return Ok(raw.to_owned());
        }
        Ok(item_id(&self.user(identifier)?)?.to_owned())
    }

    pub fn post(&self, id: &str) -> Result<(Value, String)> {
        numeric_id(id, "tweet ID")?;
        let response = self.get(&format!("tweets/{id}"), POST_QUERY)?;
        let resource = &response["data"];
        let post = parse_v2_tweet(resource, &response)
            .ok_or_else(|| Error::missing(format!("Tweet {id} not found")))?;
        let conversation = resource["conversation_id"].as_str().unwrap_or(id);
        numeric_id(conversation, "conversation ID")?;
        Ok((post, conversation.to_owned()))
    }

    pub fn thread(
        &self,
        id: &str,
        count: usize,
        cursor: Option<&str>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let (focal, conversation) = self.post(id)?;
        let root = conversation == id;
        let query = if root {
            format!("conversation_id:{conversation} is:reply -is:retweet")
        } else {
            format!("in_reply_to_tweet_id:{id} -is:retweet")
        };
        let show_focal = cursor.is_none();
        let count = count.min(self.rate.max_count).min(10_000);
        let reply_count = count.saturating_sub(usize::from(show_focal));
        let page = PageRequest {
            min: 10,
            cursor,
            ..PageRequest::new("tweets/search/recent", reply_count)
        };
        if show_focal && reply_count == 0 {
            let next = (focal["metrics"]["replies"].as_u64().unwrap_or_default() > 0)
                .then(|| page.first_page_cursor());
            return Ok((vec![focal], next));
        }
        let (mut posts, next) = self.posts_matching(
            page,
            &[("query", &query), ("sort_order", "relevancy")],
            |post| {
                post["id"].as_str() != Some(id)
                    && (root || post["inReplyToStatusId"].as_str() == Some(id))
            },
        )?;
        if show_focal {
            posts.insert(0, focal);
        }
        Ok((posts, next))
    }

    pub fn posts(
        &self,
        page: PageRequest<'_>,
        params: &[(&str, &str)],
    ) -> Result<(Vec<Value>, Option<String>)> {
        self.posts_matching(page, params, |_| true)
    }

    fn posts_matching(
        &self,
        page: PageRequest<'_>,
        params: &[(&str, &str)],
        matches: impl Fn(&Value) -> bool,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let mut query = POST_QUERY.to_vec();
        query.extend_from_slice(params);
        self.paginate(page, &query, |response| {
            parse_v2_tweets(response)
                .into_iter()
                .filter(&matches)
                .collect()
        })
    }

    pub fn users(&self, page: PageRequest<'_>, params: &[(&str, &str)]) -> Result<Vec<Value>> {
        let mut query = vec![("user.fields", USER_FIELDS)];
        query.extend_from_slice(params);
        let (items, _) = self.paginate(page, &query, |response| {
            array(&response["data"])
                .iter()
                .filter_map(parse_v2_user)
                .collect()
        })?;
        Ok(items)
    }

    pub fn folders(&self, user: &str) -> Result<Vec<Value>> {
        let path = format!("users/{user}/bookmarks/folders");
        let (folders, _) = self.paginate(PageRequest::new(&path, 1000), &[], |response| {
            array(&response["data"]).iter()
                .filter(|folder| item_id(folder).is_ok())
                .map(|folder| json!({"id": folder["id"], "name": folder["name"].as_str().unwrap_or("")}))
                .collect()
        })?;
        Ok(folders)
    }

    pub fn folder_posts(&self, page: PageRequest<'_>) -> Result<(Vec<Value>, Option<String>)> {
        let (references, next) =
            self.paginate(page, &[], |response| array(&response["data"]).to_vec())?;
        let mut posts = Vec::with_capacity(references.len());
        for batch in references.chunks(100) {
            let ids = batch
                .iter()
                .filter_map(|item| item_id(item).ok())
                .collect::<Vec<_>>();
            let joined = ids.join(",");
            let mut query = POST_QUERY.to_vec();
            query.push(("ids", &joined));
            let response = self.get("tweets", &query)?;
            let mut by_id: std::collections::HashMap<_, _> =
                parse_v2_tweets_keyed(&response).into_iter().collect();
            posts.extend(ids.into_iter().filter_map(|id| by_id.remove(id)));
        }
        Ok((posts, next))
    }

    pub fn news(&self, count: usize) -> Result<Vec<Value>> {
        let query = env::var("TWITTER_NEWS_QUERY").unwrap_or_else(|_| "news".into());
        let count = count.min(self.rate.max_count).min(100).to_string();
        let response = self.get("news/search", &[("query", &query), ("max_results", &count)])?;
        Ok(array(&response["data"])
            .iter()
            .enumerate()
            .map(|(index, story)| {
                let title = story["name"].as_str().unwrap_or_default();
                let id = item_id(story).ok();
                json!({
                "rank": index + 1, "title": title, "name": title,
                "category": story["category"].as_str().unwrap_or_default(),
                    "context": story["summary"].as_str().unwrap_or_default(),
                    "query": title, "url": id.map(|id| format!("https://x.com/i/trending/{id}")),
                    "post_count": null, "trend_id": id,
                "is_ai_trend": false, "type": "News"
                })
            })
            .collect())
    }

    fn paginate(
        &self,
        page: PageRequest<'_>,
        params: &[(&str, &str)],
        normalize: impl Fn(&Value) -> Vec<Value>,
    ) -> Result<(Vec<Value>, Option<String>)> {
        let limit = page.count.min(self.rate.max_count).min(10_000);
        if limit == 0 {
            return Ok((Vec::new(), page.cursor.map(str::to_owned)));
        }
        let mut items = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut seen_tokens = HashSet::new();
        let partial = page
            .cursor
            .map(|cursor| PartialPage::decode(cursor, page.min, page.max))
            .transpose()?
            .flatten();
        let mut cursor = match &partial {
            Some(partial) => partial.token,
            None => page.cursor,
        }
        .map(str::to_owned);
        let mut continuation = None;
        for attempt in 0..limit.div_ceil(page.max).saturating_mul(2).max(10) {
            if let Some(cursor) = &cursor
                && !seen_tokens.insert(cursor.clone())
            {
                break;
            }
            if attempt > 0 {
                thread::sleep(seconds(self.rate.request_delay));
            }
            let mut query = params.to_vec();
            let resume = partial.as_ref().filter(|_| attempt == 0);
            let size = resume.map_or_else(
                || (limit - items.len()).clamp(page.min, page.max),
                |page| page.size,
            );
            let size_parameter = size.to_string();
            query.push(("max_results", &size_parameter));
            if let Some(cursor) = &cursor {
                query.push((page.cursor_key, cursor));
            }
            let response = self.get(page.path, &query)?;
            let mut page_items = normalize(&response)
                .into_iter()
                .enumerate()
                .skip(resume.map_or(0, |page| page.skip))
                .peekable();
            while let Some((index, item)) = page_items.next() {
                if let Ok(id) = item_id(&item)
                    && seen_ids.insert(id.to_owned())
                {
                    items.push(item);
                }
                if items.len() == limit {
                    if page_items.peek().is_some() && index + 1 < size {
                        return Ok((
                            items,
                            Some(PartialPage::encode(size, index + 1, cursor.as_deref())),
                        ));
                    }
                    break;
                }
            }
            continuation = response["meta"]["next_token"]
                .as_str()
                .filter(|next| !next.is_empty() && !seen_tokens.contains(*next))
                .map(str::to_owned);
            if items.len() >= limit || continuation.is_none() {
                break;
            }
            cursor = continuation.clone();
        }
        Ok((items, continuation))
    }

    pub fn follow(&self, target: &str, follow: bool) -> Result<FollowOutcome> {
        numeric_id(target, "user ID")?;
        let me = self.me()?;
        let id = item_id(&me)?;
        let response = if follow {
            self.change(
                Method::POST,
                &format!("users/{id}/following"),
                Some(json!({"target_user_id": target})),
            )?
        } else {
            self.change(
                Method::DELETE,
                &format!("users/{id}/following/{target}"),
                None,
            )?
        };
        if response["data"]["pending_follow"] == true {
            return if follow {
                Ok(FollowOutcome::Pending)
            } else {
                Err(Error::api(
                    "Twitter API still reports a pending follow request",
                ))
            };
        }
        confirm_write(&response, "following", follow)?;
        Ok(FollowOutcome::Complete)
    }

    pub fn act(&self, action: Action, tweet: &str) -> Result<()> {
        numeric_id(tweet, "tweet ID")?;
        let (collection, field, add) = match action {
            Action::Like => ("likes", "liked", true),
            Action::Unlike => ("likes", "liked", false),
            Action::Repost => ("retweets", "retweeted", true),
            Action::Unrepost => ("retweets", "retweeted", false),
            Action::Bookmark => ("bookmarks", "bookmarked", true),
            Action::Unbookmark => ("bookmarks", "bookmarked", false),
            Action::Delete => {
                let response = self.change(Method::DELETE, &format!("tweets/{tweet}"), None)?;
                return confirm_write(&response, "deleted", true);
            }
        };
        let me = self.me()?;
        let id = item_id(&me)?;
        let path = format!("users/{id}/{collection}");
        let response = if add {
            self.change(Method::POST, &path, Some(json!({"tweet_id": tweet})))?
        } else {
            self.change(Method::DELETE, &format!("{path}/{tweet}"), None)?
        };
        confirm_write(&response, field, add)
    }

    pub fn create_post(
        &self,
        text: &str,
        reply: Option<&str>,
        quote: Option<&str>,
        files: Vec<MediaFile>,
    ) -> Result<String> {
        if crate::text::tweet_weighted_length(text) == 0 && files.is_empty() {
            return Err(Error::input("A post requires text or media."));
        }
        let mut body = json!({"text": text});
        if let Some(id) = reply {
            body["reply"] = json!({"in_reply_to_tweet_id": id});
        }
        if let Some(id) = quote {
            body["quote_tweet_id"] = json!(id);
        }
        if !files.is_empty() {
            let media_ids = files
                .into_iter()
                .map(|file| self.upload(file))
                .collect::<Result<Vec<_>>>()?;
            body["media"] = json!({"media_ids": media_ids});
        }
        let response = self.change(Method::POST, "tweets", Some(body))?;
        Ok(item_id(&response["data"])?.to_owned())
    }

    pub fn publish_article(&self, title: &str, markdown: &str, draft: bool) -> Result<Value> {
        let content_state = article::markdown_to_v2_content_state(markdown);
        let response = self.change(
            Method::POST,
            "articles/draft",
            Some(json!({
                "title": title, "content_state": content_state
            })),
        )?;
        let id = item_id(&response["data"])?;
        let url = if draft {
            format!("https://x.com/compose/article/edit/{id}")
        } else {
            let published = self
                .change(Method::POST, &format!("articles/{id}/publish"), None)
                .map_err(|error| {
                    error.with_details(
                        json!({"action": "article_publish", "title": title, "draftId": id}),
                    )
                })?;
            let post = published["data"]["post_id"]
                .as_str()
                .filter(|s| numeric_id(s, "tweet ID").is_ok())
                .ok_or_else(|| {
                    Error::api("X did not return the published article's post ID").with_details(
                        json!({"action": "article_publish", "title": title, "draftId": id}),
                    )
                })?;
            format!("https://x.com/i/status/{post}")
        };
        Ok(
            json!({"success": true, "action": "article_publish", "id": id, "title": title, "url": url, "published": !draft}),
        )
    }

    fn upload(&self, item: MediaFile) -> Result<String> {
        const CHUNK: usize = 2 * 1024 * 1024;
        let started = self.change(Method::POST, "media/upload/initialize", Some(json!({
            "total_bytes": item.bytes, "media_type": item.mime, "media_category": item.category
        }))).map_err(media_error)?;
        let id = item_id(&started["data"]).map_err(media_error)?;
        let path = format!("media/upload/{id}");
        let mut input = BufReader::new(item.file);
        let mut remaining = item.bytes;
        let mut segment = 0;
        while remaining > 0 {
            let size = remaining.min(CHUNK as u64) as usize;
            let mut chunk = vec![0; size];
            input.read_exact(&mut chunk).map_err(|_| {
                Error::new(
                    "media_upload_error",
                    "Media file changed or could not be read",
                )
            })?;
            let part = multipart::Part::bytes(chunk)
                .file_name("media")
                .mime_str(item.mime)
                .map_err(media_error_from_request)?;
            let form = multipart::Form::new()
                .text("segment_index", segment.to_string())
                .part("media", part);
            let response = self
                .request(Method::POST, &format!("{path}/append"))?
                .timeout(Duration::from_secs(90))
                .multipart(form)
                .send()
                .map_err(media_error_from_request)?;
            decode_write(response).map_err(media_error)?;
            remaining -= size as u64;
            segment += 1;
        }
        let finalized = self
            .change(Method::POST, &format!("{path}/finalize"), None)
            .map_err(media_error)?;
        confirm_media_id(&finalized, id)?;
        if finalized["data"]["processing_info"].is_null() {
            return Ok(id.to_owned());
        }
        let mut status = finalized;
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let info = &status["data"]["processing_info"];
            match info["state"].as_str() {
                Some("succeeded") => return Ok(id.to_owned()),
                Some("failed") => {
                    return Err(Error::new("media_upload_error", "Media processing failed"));
                }
                Some("pending" | "in_progress") => {}
                _ => {
                    return Err(Error::new(
                        "media_upload_error",
                        "Twitter API did not return a recognized media processing state",
                    ));
                }
            }
            let wait = Duration::from_secs(info["check_after_secs"].as_u64().unwrap_or(3).max(1));
            if wait >= deadline.saturating_duration_since(Instant::now()) {
                return Err(Error::new(
                    "media_upload_error",
                    "Media processing timed out after 300s",
                ));
            }
            thread::sleep(wait);
            let response = self
                .request(Method::GET, "media/upload")?
                .timeout(deadline.saturating_duration_since(Instant::now()))
                .query(&[("command", "STATUS"), ("media_id", id)])
                .send()
                .map_err(media_error_from_request)?;
            status = decode_write(response).map_err(media_error)?;
            confirm_media_id(&status, id)?;
        }
    }
}

fn confirm_media_id(response: &Value, expected: &str) -> Result<()> {
    if response["data"]["id"].as_str() == Some(expected) {
        Ok(())
    } else {
        Err(Error::new(
            "media_upload_error",
            "Twitter API did not confirm the media ID",
        ))
    }
}

pub(crate) fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn media_error(error: Error) -> Error {
    Error::new("media_upload_error", error.message)
}

fn media_error_from_request(error: reqwest::Error) -> Error {
    media_error(network_error(error))
}

pub(crate) struct MediaFile {
    file: File,
    bytes: u64,
    mime: &'static str,
    category: &'static str,
}

impl MediaFile {
    pub fn validate_format(path: &Path, video: bool) -> Result<()> {
        Self::format(path, video).map(|_| ())
    }

    fn format(path: &Path, video: bool) -> Result<(&'static str, &'static str)> {
        let suffix = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let format = match (video, suffix.as_str()) {
            (true, "mp4") => ("video/mp4", "tweet_video"),
            (true, "mov") => ("video/quicktime", "tweet_video"),
            (true, "webm") => ("video/webm", "tweet_video"),
            (false, "jpg" | "jpeg" | "jpe") => ("image/jpeg", "tweet_image"),
            (false, "png") => ("image/png", "tweet_image"),
            (false, "gif") => ("image/gif", "tweet_gif"),
            (false, "webp") => ("image/webp", "tweet_image"),
            _ => {
                let (kind, supported) = if video {
                    ("video", "mp4, mov, webm")
                } else {
                    ("image", "jpeg, png, gif, webp")
                };
                return Err(Error::usage(format!(
                    "Unsupported {kind} format for --{kind} {} (supported: {supported})",
                    path.display()
                )));
            }
        };
        Ok(format)
    }

    pub fn open(path: &Path, video: bool) -> Result<Self> {
        let (mime, category) = Self::format(path, video)?;
        let invalid = |message: String| Error::new("media_upload_error", message);
        let file =
            File::open(path).map_err(|_| invalid(format!("File not found: {}", path.display())))?;
        let metadata = file.metadata().map_err(|err| invalid(err.to_string()))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(invalid(format!(
                "File is empty or not a regular file: {}",
                path.display()
            )));
        }
        let max_mb = if video { 512 } else { 5 };
        if metadata.len() > max_mb * 1024 * 1024 {
            return Err(invalid(format!(
                "File too large (max {max_mb} MB): {}",
                path.display()
            )));
        }
        Ok(Self {
            file,
            bytes: metadata.len(),
            mime,
            category,
        })
    }
}

#[cfg(test)]
mod tests;
