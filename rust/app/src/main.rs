mod args;
mod article;
mod browser;
mod browser_import;
mod client;
mod error;
mod feed;
mod local;
mod output;
mod parser;
mod text;
mod web;

use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

use clap::Parser as _;
use serde_json::{Value, json};

use crate::{
    args::{BookmarkCommand, Cli, Command, FeedArgs, MediaArgs, OutputArgs, TimelineArgs},
    client::{Action, FollowOutcome, MediaFile, PageRequest, XClient, item_id, numeric_id},
    error::{Error, Result},
    local::{Config, SearchOptions, TimeStyle},
    output::{Mode, human_line, line, text},
};

fn main() -> ExitCode {
    if let Some(status) = browser_import::native_host() {
        return status;
    }
    let cli = Cli::parse();
    let command = cli
        .command
        .unwrap_or_else(|| Command::Feed(FeedArgs::interactive_home()));
    if let Command::Delete(args) = &command
        && let Err(error) = confirm_delete(args.yes)
    {
        eprintln!("{error}");
        return ExitCode::from(1);
    }
    let flags = output_args(&command);
    let format_conflict = flags.as_json && flags.as_yaml;
    let accepts_compact = cli.compact
        && matches!(
            &command,
            Command::Feed(_)
                | Command::Favorites(_)
                | Command::Bookmarks(_)
                | Command::UserPosts(_)
                | Command::Likes(_)
                | Command::Search(_)
                | Command::List(_)
                | Command::Tweet(_)
                | Command::Show(_)
        );
    let effective_flags = if format_conflict && accepts_compact {
        OutputArgs::default()
    } else {
        flags
    };
    let mode = match Mode::resolve(&effective_flags) {
        Ok(mode) => mode,
        Err(error) => {
            Mode::Human.error(&error);
            return ExitCode::from(2);
        }
    };
    let config = Config::load();
    let time = cli
        .time_style
        .as_deref()
        .and_then(|value| value.parse().ok())
        .unwrap_or(config.time_style);
    if cli.verbose {
        let source = Config::path().map_or("built-in defaults".to_owned(), |path| {
            path.display().to_string()
        });
        eprintln!("DEBUG tweetctl: config loaded from {source}");
    }
    let app = App {
        config,
        mode,
        compact: cli.compact,
        time,
    };
    match app.run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if format_conflict && accepts_compact && !error.usage {
                Mode::Human.error(&Error::usage("Use only one of --json or --yaml."));
                return ExitCode::from(2);
            }
            mode.error(&error);
            ExitCode::from(if error.usage { 2 } else { 1 })
        }
    }
}

fn inherit_output(parent: OutputArgs, child: OutputArgs) -> OutputArgs {
    OutputArgs {
        as_json: parent.as_json || child.as_json,
        as_yaml: parent.as_yaml || child.as_yaml,
    }
}

fn output_args(command: &Command) -> OutputArgs {
    match command {
        Command::Article(args) => args.output,
        Command::ArticlePublish(args) => args.output,
        Command::Bookmarks(args) => match &args.section {
            None => args.timeline.output,
            Some(BookmarkCommand::Folders(folders)) => {
                inherit_output(args.timeline.output, folders.timeline.output)
            }
        },
        Command::Feed(args) => args.timeline.output,
        Command::Favorites(args) => args.output,
        Command::Likes(args) => args.timeline.output,
        Command::Search(args) => args.timeline.output,
        Command::User(args) | Command::Follow(args) | Command::Unfollow(args) => args.output,
        Command::Followers(args) | Command::Following(args) => args.output,
        Command::UserPosts(args) => args.output,
        Command::List(args) => args.output,
        Command::Tweet(args) => args.output,
        Command::Show(args) => args.output,
        Command::Post(args) => args.output,
        Command::Reply(args) | Command::Quote(args) => args.output,
        Command::Delete(args) => args.output,
        Command::Like(args)
        | Command::Unlike(args)
        | Command::Retweet(args)
        | Command::Unretweet(args)
        | Command::Bookmark(args)
        | Command::Favorite(args)
        | Command::Unbookmark(args)
        | Command::Unfavorite(args) => args.output,
        Command::News(args) => args.output,
        Command::Status(args) | Command::Whoami(args) => *args,
        Command::Doctor(args) => args.output,
        Command::BrowserSetup | Command::Completion(_) => OutputArgs::default(),
    }
}

struct App {
    config: Config,
    mode: Mode,
    compact: bool,
    time: TimeStyle,
}

enum Embed<'a> {
    New { reply: Option<&'a str> },
    Reply(&'a str),
    Quote(&'a str),
}

enum TimelinePage {
    Remote(Option<String>),
    Offline,
}

impl App {
    fn client(&self) -> Result<XClient<'_>> {
        XClient::new(&self.config.rate_limit)
    }

    fn web(&self) -> Result<Option<web::Web<'_>>> {
        if client::token().is_some() {
            return Ok(None);
        }
        web::Web::configured(&self.config.rate_limit)
    }

    fn count(&self, value: Option<i64>) -> Result<usize> {
        self.config.fetch_count(value).map_err(Error::api)
    }

    fn run(self, command: Command) -> Result<()> {
        match command {
            Command::BrowserSetup => browser_import::setup(),
            Command::Feed(args) => {
                let following = args.feed_type == "following";
                if args.interactive {
                    return self.browse_feed(args, following);
                }
                let title = if following {
                    "👥 Following"
                } else {
                    "📱 Twitter"
                };
                if let Some(path) = args.input_file {
                    let posts = local::load_tweets_from_json(&path).map_err(Error::api)?;
                    return self.timeline(posts, TimelinePage::Offline, &args.timeline, title);
                }
                let options = feed::Options {
                    following,
                    count: self.count(args.timeline.max_count)?,
                    include_promoted: args.include_promoted,
                };
                let (posts, next) = feed::Reader::connect(&self.config.rate_limit, options)?
                    .batch(args.cursor.as_deref())?;
                self.timeline(posts, TimelinePage::Remote(next), &args.timeline, title)
            }
            Command::Bookmarks(args) => match args.section {
                None => self.bookmarks(&args.timeline, args.cursor.as_deref()),
                Some(BookmarkCommand::Folders(mut folder)) => {
                    folder.inherit(&args.timeline);
                    self.bookmark_folder(
                        &folder.timeline,
                        folder.folder_id.as_deref(),
                        folder.since.as_deref(),
                    )
                }
            },
            Command::Favorites(timeline) => self.bookmarks(&timeline, None),
            Command::User(args) => {
                let user = self.client()?.user(&args.screen_name)?;
                if self.mode == Mode::Human {
                    output::show_user(&user)
                } else {
                    self.mode.success(user, None)
                }
            }
            Command::UserPosts(args) => {
                let title = format!("@{} tweets", args.screen_name.trim_start_matches('@'));
                let timeline = TimelineArgs {
                    max_count: args.max_count,
                    output_file: args.output_file,
                    full_text: args.full_text,
                    output: args.output,
                    ..TimelineArgs::default()
                };
                self.user_timeline(&args.screen_name, "tweets", &timeline, &title)
            }
            Command::Likes(args) => {
                let title = format!("@{} likes", args.screen_name.trim_start_matches('@'));
                self.user_timeline(&args.screen_name, "liked_tweets", &args.timeline, &title)
            }
            Command::Search(args) => self.search(args),
            Command::List(args) => {
                let count = self.count(args.max_count)?;
                let cursor = args.cursor.as_deref();
                let (posts, next) = if let Some(web) = self.web()? {
                    web.list(&args.list_id, count, cursor)?
                } else {
                    numeric_id(&args.list_id, "list ID")?;
                    let path = format!("lists/{}/tweets", args.list_id);
                    let page = PageRequest {
                        cursor,
                        ..PageRequest::new(&path, count)
                    };
                    self.client()?.posts(page, &[])?
                };
                let timeline = TimelineArgs {
                    max_count: args.max_count,
                    do_filter: args.do_filter,
                    full_text: args.full_text,
                    output: args.output,
                    ..TimelineArgs::default()
                };
                self.timeline(
                    posts,
                    TimelinePage::Remote(next),
                    &timeline,
                    &format!("📋 List {}", args.list_id),
                )
            }
            Command::Tweet(args) => {
                let id = normalized(&args.tweet_id)?;
                self.thread(
                    &id,
                    args.max_count,
                    args.cursor.as_deref(),
                    args.full_text,
                    None,
                )
            }
            Command::Show(args) => {
                let cached = cached_tweet(args.index)?;
                if let Some(post) = cached.offline_post {
                    return self.render_thread(
                        vec![post],
                        None,
                        true,
                        args.full_text,
                        args.output_file.as_deref(),
                    );
                }
                self.thread(
                    &cached.id,
                    args.max_count,
                    None,
                    args.full_text,
                    args.output_file.as_deref(),
                )
            }
            Command::Followers(args) => self.user_list(&args, "followers"),
            Command::Following(args) => self.user_list(&args, "following"),
            Command::Article(args) => self.read_article(args),
            Command::ArticlePublish(args) => {
                let title = args.title.trim();
                if title.is_empty() {
                    return Err(Error::input("Article --title must not be empty.")
                        .with_details(json!({"action": "article_publish", "draft": args.draft})));
                }
                let details =
                    json!({"action": "article_publish", "title": title, "draft": args.draft});
                let result = (|| {
                    let markdown = fs::read_to_string(&args.markdown_file).map_err(|err| {
                        Error::input(format!(
                            "Failed to read UTF-8 Markdown file {}: {err}",
                            args.markdown_file.display()
                        ))
                    })?;
                    if markdown.trim().is_empty() {
                        return Err(Error::input(format!(
                            "Markdown file {} is empty.",
                            args.markdown_file.display()
                        )));
                    }
                    self.client()?.publish_article(title, &markdown, args.draft)
                })()
                .map_err(|err| err.with_details(details))?;
                self.mode.result(
                    result,
                    if args.draft {
                        "✅ Article draft created."
                    } else {
                        "✅ Article published."
                    },
                )
            }
            Command::Post(args) => self.create(
                &args.text,
                Embed::New {
                    reply: args.reply_to.as_deref(),
                },
                &args.media,
            ),
            Command::Reply(args) => {
                self.create(&args.text, Embed::Reply(&args.tweet_id), &args.media)
            }
            Command::Quote(args) => {
                self.create(&args.text, Embed::Quote(&args.tweet_id), &args.media)
            }
            Command::Like(args) => self.action_from_args(Action::Like, "liking_tweet", args),
            Command::Unlike(args) => self.action_from_args(Action::Unlike, "unliking_tweet", args),
            Command::Retweet(args) => self.action_from_args(Action::Repost, "retweeting", args),
            Command::Unretweet(args) => {
                self.action_from_args(Action::Unrepost, "undoing_retweet", args)
            }
            Command::Favorite(args) | Command::Bookmark(args) => {
                self.action_from_args(Action::Bookmark, "bookmarking_tweet", args)
            }
            Command::Unfavorite(args) | Command::Unbookmark(args) => {
                self.action_from_args(Action::Unbookmark, "removing_bookmark", args)
            }
            Command::Delete(args) => self.action(Action::Delete, "deleting_tweet", &args.tweet_id),
            Command::Follow(args) => self.follow(&args.screen_name, true),
            Command::Unfollow(args) => self.follow(&args.screen_name, false),
            Command::Status(_) => self.auth_status(true),
            Command::Whoami(_) => self.auth_status(false),
            Command::News(args) => {
                let count = usize::try_from(args.max_count).unwrap_or(usize::MAX);
                let stories = if let Some(web) = self.web()? {
                    web.news(count)?
                } else {
                    self.client()?.news(count)?
                };
                if self.mode != Mode::Human {
                    return self.mode.success(json!(stories), None);
                }
                human_line("📰 News stories")?;
                for story in &stories {
                    human_line(&format!(
                        "{}. {} — {}",
                        story["rank"],
                        text(story, "title"),
                        text(story, "context")
                    ))?;
                    if let Some(url) = story["url"].as_str() {
                        human_line(url)?;
                    }
                }
                Ok(())
            }
            Command::Doctor(args) => self.doctor(args.refresh),
            Command::Completion(args) => {
                args::write_completion(args.shell, &mut io::stdout().lock())
                    .map_err(|err| Error::api(err.to_string()))
            }
        }
    }

    fn browse_feed(self, args: args::FeedArgs, following: bool) -> Result<()> {
        if self.compact {
            return Err(Error::usage(
                "--interactive cannot be combined with --compact.",
            ));
        }
        browser::require_terminal()?;
        if args.from_browser {
            let limit = args
                .timeline
                .max_count
                .map(|count| self.count(Some(count)))
                .transpose()?;
            return browser::from_browser(self.time, limit);
        }
        if let Some(path) = &args.input_file {
            let mut posts = local::load_tweets_from_json(path).map_err(Error::api)?;
            if args.timeline.do_filter {
                posts = local::filter_tweets(posts, &self.config.filter);
            }
            return browser::offline(posts, self.time);
        }

        let options = feed::Options {
            following,
            count: self.count(args.timeline.max_count)?,
            include_promoted: args.include_promoted,
        };
        let title = if following {
            "Following"
        } else if client::token().is_some() {
            "Home"
        } else {
            "For You"
        };
        browser::online(
            title,
            self.time,
            options,
            self.config.rate_limit,
            args.timeline.do_filter.then_some(self.config.filter),
            args.cursor,
        )
    }

    fn timeline(
        &self,
        mut posts: Vec<Value>,
        page: TimelinePage,
        options: &TimelineArgs,
        title: &str,
    ) -> Result<()> {
        if options.do_filter {
            posts = local::filter_tweets(posts, &self.config.filter);
        }
        let (next, cache_content) = match page {
            TimelinePage::Remote(next) => (next, local::CacheContent::IndexOnly),
            TimelinePage::Offline => {
                if let Some(max) = options.max_count {
                    posts.truncate(self.count(Some(max))?);
                }
                (None, local::CacheContent::OfflinePosts)
            }
        };
        if let Some(path) = &options.output_file {
            Mode::Json.save(path, &json!(posts))?;
        }
        if self.compact {
            return output::compact(&posts);
        }
        local::save_tweet_cache(&posts, cache_content);
        self.display_posts(posts, next, title, options.full_text, true)
    }

    fn display_posts(
        &self,
        posts: Vec<Value>,
        next: Option<String>,
        title: &str,
        full: bool,
        hint: bool,
    ) -> Result<()> {
        if self.mode == Mode::Human {
            output::table_posts(&posts, title, full, self.time, hint)?;
            output::continuation(next.as_deref(), None)
        } else {
            self.mode.success(Value::Array(posts), next)
        }
    }

    fn bookmarks(&self, options: &TimelineArgs, cursor: Option<&str>) -> Result<()> {
        let count = self.count(options.max_count)?;
        let (posts, next) = if let Some(web) = self.web()? {
            web.bookmarks(count, cursor)?
        } else {
            let client = self.client()?;
            let me = client.me()?;
            let path = format!("users/{}/bookmarks", item_id(&me)?);
            client.posts(
                PageRequest {
                    cursor,
                    ..PageRequest::new(&path, count)
                },
                &[],
            )?
        };
        self.timeline(posts, TimelinePage::Remote(next), options, "🔖 Bookmarks")
    }

    fn bookmark_folder(
        &self,
        options: &TimelineArgs,
        folder: Option<&str>,
        since: Option<&str>,
    ) -> Result<()> {
        if folder.is_some()
            && let Some(date) = since
        {
            local::filter_since(Vec::new(), date).map_err(Error::input)?;
        }
        let web = self.web()?;
        let Some(folder) = folder else {
            let folders = if let Some(web) = web {
                web.folders()?
            } else {
                let client = self.client()?;
                let me = client.me()?;
                client.folders(item_id(&me)?)?
            };
            if let Some(path) = &options.output_file {
                Mode::Json.save(path, &json!(folders))?;
            }
            if self.compact {
                return Mode::Human.success(json!(folders), None);
            }
            if self.mode != Mode::Human {
                return self.mode.success(json!(folders), None);
            }
            human_line(&format!("📂 Bookmark folders — {}", folders.len()))?;
            for folder in folders {
                human_line(&format!(
                    "{}  {}",
                    text(&folder, "id"),
                    text(&folder, "name")
                ))?;
            }
            return Ok(());
        };
        let count = self.count(options.max_count)?;
        let mut posts = if let Some(web) = web {
            web.folder_posts(folder, count)?
        } else {
            numeric_id(folder, "folder ID")?;
            let client = self.client()?;
            let me = client.me()?;
            let path = format!("users/{}/bookmarks/folders/{folder}", item_id(&me)?);
            client.folder_posts(PageRequest::new(&path, count))?.0
        };
        if let Some(date) = since {
            posts = local::filter_since(posts, date).map_err(Error::input)?;
        }
        self.timeline(
            posts,
            TimelinePage::Remote(None),
            options,
            "📂 Bookmark folder",
        )
    }

    fn user_timeline(
        &self,
        identifier: &str,
        collection: &str,
        options: &TimelineArgs,
        title: &str,
    ) -> Result<()> {
        let count = self.count(options.max_count)?;
        let client = self.client()?;
        let id = client.resolve_user(identifier)?;
        let path = format!("users/{id}/{collection}");
        let (posts, _) = client.posts(
            PageRequest {
                min: 5,
                ..PageRequest::new(&path, count)
            },
            &[],
        )?;
        self.timeline(posts, TimelinePage::Remote(None), options, title)
    }

    fn user_list(&self, args: &args::UserListArgs, collection: &str) -> Result<()> {
        let count = self.count(args.max_count)?;
        let client = self.client()?;
        let id = client.resolve_user(&args.screen_name)?;
        let users = client.users(
            PageRequest::new(&format!("users/{id}/{collection}"), count),
            &[],
        )?;
        output::detail_users(
            self.mode,
            users,
            &format!(
                "👥 @{} {collection}",
                args.screen_name.trim_start_matches('@')
            ),
        )
    }

    fn search(&self, args: args::SearchArgs) -> Result<()> {
        let reference = local::build_search_query(SearchOptions {
            query: &args.query,
            from_user: args.from_user.as_deref(),
            to_user: args.to_user.as_deref(),
            lang: args.lang.as_deref(),
            since: args.since.as_deref(),
            until: args.until.as_deref(),
            has: &args.has,
            exclude: &args.exclude,
            min_likes: args.min_likes,
            min_retweets: args.min_retweets,
        })
        .map_err(Error::usage)?;
        if reference.is_empty() {
            return Err(Error::usage(
                "Provide a QUERY or at least one advanced filter (e.g. --from, --lang).",
            ));
        }
        let count = self.count(args.timeline.max_count)?;
        let query = oauth_query(&args)?;
        let start = local::parse_search_date("--since", args.since.as_deref())
            .map_err(Error::usage)?
            .map(|date| format!("{date}T00:00:00Z"));
        let end = local::parse_search_date("--until", args.until.as_deref())
            .map_err(Error::usage)?
            .map(|date| format!("{date}T00:00:00Z"));
        let mut params = vec![
            ("query", query.as_str()),
            (
                "sort_order",
                if args.product == "Top" {
                    "relevancy"
                } else {
                    "recency"
                },
            ),
        ];
        if let Some(date) = &start {
            params.push(("start_time", date));
        }
        if let Some(date) = &end {
            params.push(("end_time", date));
        }
        let path = if start.is_some() || end.is_some() {
            "tweets/search/all"
        } else {
            "tweets/search/recent"
        };
        let (posts, next) = self.client()?.posts(
            PageRequest {
                min: 10,
                cursor: args.cursor.as_deref(),
                ..PageRequest::new(path, count)
            },
            &params,
        )?;
        self.timeline(
            posts,
            TimelinePage::Remote(next),
            &args.timeline,
            "🔍 Search results",
        )
    }

    fn thread(
        &self,
        id: &str,
        max: Option<i64>,
        cursor: Option<&str>,
        full: bool,
        destination: Option<&Path>,
    ) -> Result<()> {
        let count = self.count(max)?;
        let (posts, next) = if let Some(web) = self.web()? {
            web.thread(id, count, cursor)?
        } else {
            self.client()?.thread(id, count, cursor)?
        };
        let focused = cursor.is_none();
        if self.mode == Mode::Human && !self.compact {
            self.render_thread(posts, None, focused, full, destination)?;
            return output::continuation(next.as_deref(), Some(&format!("tweetctl tweet {id}")));
        }
        self.render_thread(posts, next, focused, full, destination)
    }

    fn render_thread(
        &self,
        posts: Vec<Value>,
        next: Option<String>,
        focused: bool,
        full: bool,
        destination: Option<&Path>,
    ) -> Result<()> {
        if let Some(path) = destination {
            Mode::Json.save(path, &json!(posts))?;
        }
        if self.compact {
            return output::compact(&posts);
        }
        if self.mode == Mode::Human {
            return output::thread(&posts, focused, full, self.time);
        }
        self.display_posts(posts, next, "🐦 Tweet and replies", full, false)
    }

    fn read_article(&self, args: args::ArticleArgs) -> Result<()> {
        if self.compact {
            return Err(Error::usage(
                "`tweetctl article` does not support --compact. Use --markdown or --output.",
            ));
        }
        if args.as_markdown && (args.output.as_json || args.output.as_yaml) {
            return Err(Error::usage(
                "Use only one of --markdown, --json, or --yaml.",
            ));
        }
        let id = normalized(&args.tweet_id)?;
        let post = if let Some(web) = self.web()? {
            web.article(&id)?
        } else {
            self.client()?.post(&id)?.0
        };
        if post["articleTitle"].is_null() && post["articleText"].is_null() {
            return Err(Error::missing(format!("Tweet {id} has no article content")));
        }
        let markdown = article::article_to_markdown(&post);
        if let Some(path) = &args.output_file {
            if args.as_markdown || self.mode == Mode::Human {
                output::save_text(path, &markdown)?;
            } else {
                self.mode.save(path, &post)?;
            }
        }
        if args.as_markdown {
            return line(markdown.strip_suffix('\n').unwrap_or(&markdown));
        }
        if self.mode == Mode::Human {
            return human_line(markdown.trim_end());
        }
        self.mode.success(post, None)
    }

    fn create(&self, body: &str, embed: Embed<'_>, media: &MediaArgs) -> Result<()> {
        let (action, raw, field) = match embed {
            Embed::New { reply } => ("post", reply, "replyTo"),
            Embed::Reply(id) => ("reply", Some(id), "replyTo"),
            Embed::Quote(id) => ("quote", Some(id), "quotedId"),
        };
        if media.images.len() > 4 {
            return Err(Error::usage(format!(
                "Too many images: max 4, got {}",
                media.images.len()
            )));
        }
        if media.videos.len() > 1 {
            return Err(Error::usage(format!(
                "Too many videos: max 1, got {} (X allows 1 video per tweet)",
                media.videos.len()
            )));
        }
        if !media.images.is_empty() && !media.videos.is_empty() {
            return Err(Error::usage(
                "Attach images OR a video, not both (X allows one media type per tweet)",
            ));
        }
        for path in &media.images {
            MediaFile::validate_format(path, false)?;
        }
        for path in &media.videos {
            MediaFile::validate_format(path, true)?;
        }
        let id = raw
            .map(normalized)
            .transpose()
            .map_err(|err| err.with_details(json!({"action": action, (field): raw})))?;
        let details = json!({"action": action, (field): id});
        let result = (|| {
            let files = media
                .images
                .iter()
                .map(|path| MediaFile::open(path, false))
                .chain(media.videos.iter().map(|path| MediaFile::open(path, true)))
                .collect::<Result<Vec<_>>>()?;
            let (reply, quote) = if action == "quote" {
                (None, id.as_deref())
            } else {
                (id.as_deref(), None)
            };
            let new = self.client()?.create_post(body, reply, quote, files)?;
            let mut data = json!({"success": true, "action": action, "id": new});
            if action != "post" {
                data[field] = json!(id);
            }
            data["url"] = json!(format!("https://x.com/i/status/{new}"));
            self.mode.result(data, "✅ Tweet posted.")
        })();
        result.map_err(|err| err.with_details(details))
    }

    fn action(&self, operation: Action, action: &str, raw: &str) -> Result<()> {
        let id = normalized(raw)
            .map_err(|err| err.with_details(json!({"action": action, "id": raw})))?;
        self.client()
            .and_then(|client| client.act(operation, &id))
            .map_err(|err| err.with_details(json!({"action": action, "id": id})))?;
        self.mode.result(
            json!({"success": true, "action": action, "id": id}),
            "✅ Done.",
        )
    }

    fn action_from_args(
        &self,
        operation: Action,
        action: &str,
        args: args::ActionArgs,
    ) -> Result<()> {
        if let Some(index) = args.index {
            let cached = cached_tweet(index)?;
            self.action(operation, action, &cached.id)
        } else if let Some(id) = args.tweet_id {
            self.action(operation, action, &id)
        } else {
            Err(Error::usage("Provide a post ID or URL, or use --index."))
        }
    }

    fn follow(&self, raw: &str, follow: bool) -> Result<()> {
        let name = raw.trim_start_matches('@');
        let action = if follow { "follow" } else { "unfollow" };
        let result = (|| {
            let client = self.client()?;
            let id = client.resolve_user(name)?;
            let outcome = client.follow(&id, follow)?;
            let mut data =
                json!({"success": true, "action": action, "screenName": name, "userId": id});
            if outcome == FollowOutcome::Pending {
                data["pendingFollow"] = json!(true);
                return self.mode.result(data, "Follow request pending approval.");
            }
            self.mode.result(data, "✅ Done.")
        })();
        result.map_err(|err| err.with_details(json!({"action": action, "screenName": name})))
    }

    fn auth_status(&self, status: bool) -> Result<()> {
        let user = agent_user(self.client()?.me()?);
        if self.mode == Mode::Human {
            if status {
                human_line("✅ Authenticated.")?;
            }
            return output::show_user(&user);
        }
        let payload = if status {
            json!({"authenticated": true, "user": user})
        } else {
            json!({"user": user})
        };
        self.mode.success(payload, None)
    }

    fn doctor(&self, refresh: bool) -> Result<()> {
        let location = Config::path().map_or("built-in defaults".to_owned(), |path| {
            path.display().to_string()
        });
        let (auth, message) = if client::token().is_some() {
            (
                "pass",
                "Credentials present (env:TWITTER_API_TOKEN)".to_owned(),
            )
        } else {
            match web::credential_source() {
                Ok(Some(source)) => ("pass", format!("Credentials present ({source})")),
                Ok(None) => (
                    "warning",
                    "Set TWITTER_API_TOKEN for X API access".to_owned(),
                ),
                Err(error) => ("warning", error.message),
            }
        };
        let checks = vec![
            json!({"category": "deps", "status": "pass", "message": "Rust executable with reqwest/rustls"}),
            json!({"category": "config", "status": "pass", "message": location}),
            json!({"category": "auth", "status": auth, "message": message}),
            web::query_diagnostics(refresh),
        ];
        if self.mode == Mode::Human {
            for check in &checks {
                human_line(&format!(
                    "{}: {} — {}",
                    text(check, "category"),
                    text(check, "status"),
                    text(check, "message")
                ))?;
            }
            Ok(())
        } else {
            self.mode.success(json!({"checks": checks}), None)
        }
    }
}

fn normalized(raw: &str) -> Result<String> {
    let id = local::normalize_tweet_id(raw).map_err(Error::input)?;
    numeric_id(&id, "tweet ID")?;
    Ok(id)
}

fn cached_tweet(index: u64) -> Result<local::CachedTweet> {
    let index = usize::try_from(index).map_err(|_| Error::usage("Index is too large."))?;
    let (tweet, size) = local::resolve_cached_tweet(index);
    tweet.ok_or_else(|| {
        if size == 0 {
            Error::usage("No cached results found. Run `tweetctl feed`, `tweetctl search`, `tweetctl bookmarks`, or another list command first.")
        } else {
            Error::usage(format!("Index {index} is out of range (cache has {size} tweets)."))
        }
    })
}

fn agent_user(mut user: Value) -> Value {
    if let Some(fields) = user.as_object_mut() {
        if let Some(name) = fields.get("screenName").cloned() {
            fields.insert("username".into(), name);
        }
        for key in ["createdAtISO", "viewerFollowing", "viewerFollowedBy"] {
            fields.shift_remove(key);
        }
    }
    user
}

fn oauth_query(args: &args::SearchArgs) -> Result<String> {
    let base = local::build_search_query(SearchOptions {
        query: &args.query,
        from_user: args.from_user.as_deref(),
        to_user: args.to_user.as_deref(),
        lang: args.lang.as_deref(),
        ..SearchOptions::default()
    })
    .map_err(Error::usage)?;
    let mut terms = Vec::new();
    if !base.is_empty() {
        terms.push(base);
    }
    for name in &args.has {
        let name = if name == "videos" { "video_link" } else { name };
        terms.push(format!("has:{name}"));
    }
    for name in &args.exclude {
        terms.push(
            match name.as_str() {
                "retweets" => "-is:retweet",
                "replies" => "-is:reply",
                _ => "-has:links",
            }
            .to_owned(),
        );
    }
    if args.product == "Photos" {
        terms.push("has:images".into());
    }
    if args.product == "Videos" && !args.has.iter().any(|name| name == "videos") {
        terms.push("has:video_link".into());
    }
    if let Some(minimum) = args.min_likes {
        terms.push(format!("min_likes:{minimum}"));
    }
    if let Some(minimum) = args.min_retweets {
        terms.push(format!("min_reposts:{minimum}"));
    }
    if terms.is_empty() {
        return Err(Error::usage(
            "X API search requires a query term or a content filter.",
        ));
    }
    Ok(terms.join(" "))
}

fn confirm_delete(yes: bool) -> std::result::Result<(), String> {
    if yes {
        return Ok(());
    }
    loop {
        {
            let mut stdout = io::stdout().lock();
            write!(
                stdout,
                "Are you sure you want to delete this tweet? [y/N]: "
            )
            .and_then(|()| stdout.flush())
            .map_err(|err| err.to_string())?;
        }
        let mut answer = String::new();
        if io::stdin()
            .read_line(&mut answer)
            .map_err(|err| err.to_string())?
            == 0
        {
            return Err("Aborted!".into());
        }
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(()),
            "" | "n" | "no" => return Err("Aborted!".into()),
            _ => line("Error: invalid input").map_err(|err| err.message)?,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use serde_json::json;

    use super::{Cli, Command, agent_user, oauth_query};

    #[test]
    fn account_status_keeps_both_username_spellings() {
        let profile = json!({"screenName": "fixture", "id": "7", "createdAtISO": "", "viewerFollowing": false});
        assert_eq!(
            agent_user(profile),
            json!({"screenName": "fixture", "username": "fixture", "id": "7"})
        );
    }

    #[test]
    fn oauth_search_sends_engagement_and_media_filters_to_the_provider() {
        let cli = Cli::try_parse_from([
            "tweetctl",
            "search",
            "rust",
            "--type",
            "videos",
            "--has",
            "videos",
            "--exclude",
            "retweets",
            "--min-likes",
            "7",
            "--min-retweets",
            "5",
        ])
        .unwrap();
        let Some(Command::Search(args)) = cli.command else {
            panic!("search options must parse as a search command");
        };
        assert_eq!(
            oauth_query(&args).unwrap(),
            "rust has:video_link -is:retweet min_likes:7 min_reposts:5"
        );
    }
}
