//! Command-line options and shell completion for `tweetctl`.

use std::io::{self, Write};
use std::path::PathBuf;

use clap::builder::{PathBufValueParser, PossibleValuesParser, TypedValueParser as _};
use clap::{Args, CommandFactory as _, Parser, Subcommand, ValueEnum, ValueHint, value_parser};
use clap_complete::{Generator as _, Shell};

const DEFAULT_FEED_TYPE: &str = "for-you";

#[derive(Debug, Parser)]
#[command(
    name = "tweetctl",
    bin_name = "tweetctl",
    version,
    about = "tweetctl — Twitter/X CLI tool 🐦",
    after_help = "Run without a subcommand to open the interactive home timeline.",
    disable_help_subcommand = true,
    args_override_self = true
)]
pub(crate) struct Cli {
    /// Enable debug logging.
    #[arg(short, long)]
    pub verbose: bool,

    /// Compact output with minimal fields.
    #[arg(short, long)]
    pub compact: bool,

    /// Timestamp style in human-readable output. Defaults to config display.time.
    #[arg(long = "time", value_parser = ["relative", "absolute", "iso"])]
    pub time_style: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Fetch a Twitter Article.
    Article(ArticleArgs),
    /// Publish an X Article from a Markdown file.
    ArticlePublish(ArticlePublishArgs),
    /// Bookmark a tweet.
    Bookmark(ActionArgs),
    /// Fetch bookmarked tweets, or manage bookmark folders.
    Bookmarks(BookmarksArgs),
    /// Prepare the Chrome and Firefox extension and register its local bridge.
    BrowserSetup,
    /// Print a shell completion script for SHELL.
    Completion(CompletionArgs),
    /// Delete a tweet.
    Delete(DeleteArgs),
    /// Run local diagnostics for dependencies, config, auth presence, and caches.
    Doctor(DoctorArgs),
    /// Bookmark (favorite) a tweet.
    Favorite(ActionArgs),
    /// Fetch bookmarked (favorite) tweets.
    Favorites(TimelineArgs),
    /// Fetch home timeline with optional filtering.
    Feed(FeedArgs),
    /// Follow a user.
    Follow(UserArgs),
    /// List followers of a user.
    Followers(UserListArgs),
    /// List accounts a user is following.
    Following(UserListArgs),
    /// Like a tweet.
    Like(ActionArgs),
    /// Show tweets liked by a user.
    Likes(LikesArgs),
    /// Fetch tweets from a Twitter List.
    List(ListArgs),
    /// Fetch personalized stories from Explore > News.
    News(NewsArgs),
    /// Post a new tweet.
    Post(PostArgs),
    /// Quote-tweet a tweet.
    Quote(TweetWriteArgs),
    /// Reply to a tweet.
    Reply(TweetWriteArgs),
    /// Retweet a tweet.
    Retweet(ActionArgs),
    /// Search tweets by QUERY string with optional advanced filters.
    Search(SearchArgs),
    /// View tweet #INDEX from the last feed/search results.
    Show(ShowArgs),
    /// Check whether the current Twitter/X session is authenticated.
    Status(OutputArgs),
    /// View a tweet and its replies.
    Tweet(TweetArgs),
    /// Remove a tweet from bookmarks.
    Unbookmark(ActionArgs),
    /// Remove a tweet from bookmarks (unfavorite).
    Unfavorite(ActionArgs),
    /// Unfollow a user.
    Unfollow(UserArgs),
    /// Unlike a tweet.
    Unlike(ActionArgs),
    /// Undo a retweet.
    Unretweet(ActionArgs),
    /// View a user's profile.
    User(UserArgs),
    /// List a user's tweets.
    UserPosts(UserPostsArgs),
    /// Show the currently authenticated user's profile.
    Whoami(OutputArgs),
}

#[derive(Clone, Copy, Debug, Default, Args)]
pub(crate) struct OutputArgs {
    /// Output as JSON.
    #[arg(long = "json")]
    pub as_json: bool,

    /// Output as YAML.
    #[arg(long = "yaml")]
    pub as_yaml: bool,
}

#[derive(Clone, Debug, Default, Args)]
pub(crate) struct TimelineArgs {
    /// Max number of tweets to fetch.
    #[arg(
        short = 'n',
        long = "max",
        value_name = "INTEGER",
        allow_negative_numbers = true
    )]
    pub max_count: Option<i64>,

    /// Save tweets to JSON file.
    #[arg(short = 'o', long = "output", value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output_file: Option<PathBuf>,

    /// Enable score-based filtering.
    #[arg(long = "filter")]
    pub do_filter: bool,

    /// Show full tweet text in table output.
    #[arg(long)]
    pub full_text: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct FeedArgs {
    /// Feed type: for-you (algorithmic) or following (chronological).
    #[arg(short = 't', long = "type", default_value = DEFAULT_FEED_TYPE, value_parser = ["for-you", "following"])]
    pub feed_type: String,

    /// Browse the timeline interactively and load older posts as you scroll.
    #[arg(long, conflicts_with_all = ["as_json", "as_yaml", "output_file"])]
    pub interactive: bool,

    /// Browse an X tab you connect from Chrome or Firefox and load more as you scroll.
    #[arg(
        long,
        requires = "interactive",
        conflicts_with_all = ["input_file", "cursor", "feed_type", "include_promoted", "no_include_promoted", "do_filter"]
    )]
    pub from_browser: bool,

    /// Pagination cursor for continuing a previous feed request.
    #[arg(long)]
    pub cursor: Option<String>,

    /// Load tweets from JSON file.
    #[arg(short = 'i', long = "input", value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub input_file: Option<PathBuf>,

    /// Include promoted tweets when the endpoint exposes them.
    #[arg(long, overrides_with = "no_include_promoted")]
    pub include_promoted: bool,

    /// Exclude promoted tweets (the default).
    #[arg(
        long = "no-include-promoted",
        id = "no_include_promoted",
        overrides_with = "include_promoted"
    )]
    _no_include_promoted: bool,

    #[command(flatten)]
    pub timeline: TimelineArgs,
}

impl FeedArgs {
    pub(crate) fn interactive_home() -> Self {
        Self {
            feed_type: DEFAULT_FEED_TYPE.into(),
            interactive: true,
            from_browser: false,
            cursor: None,
            input_file: None,
            include_promoted: false,
            _no_include_promoted: false,
            timeline: TimelineArgs::default(),
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct BookmarksArgs {
    /// Pagination cursor to continue a previous bookmarks fetch.
    #[arg(long)]
    pub cursor: Option<String>,

    #[command(flatten)]
    pub timeline: TimelineArgs,

    #[command(subcommand)]
    pub section: Option<BookmarkCommand>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum BookmarkCommand {
    /// List bookmark folders, or fetch tweets from a folder.
    Folders(FoldersArgs),
}

#[derive(Debug, Args)]
pub(crate) struct FoldersArgs {
    /// Folder ID. Omit to list folders.
    pub folder_id: Option<String>,

    /// Only show tweets after this date (YYYY-MM-DD).
    #[arg(long)]
    pub since: Option<String>,

    #[command(flatten)]
    pub timeline: TimelineArgs,
}

impl FoldersArgs {
    /// Use options supplied on `bookmarks` unless the folder command supplied a value.
    pub fn inherit(&mut self, parent: &TimelineArgs) {
        self.timeline.max_count = self.timeline.max_count.or(parent.max_count);
        if self.timeline.output_file.is_none() {
            self.timeline.output_file.clone_from(&parent.output_file);
        }
        self.timeline.do_filter |= parent.do_filter;
        self.timeline.full_text |= parent.full_text;
        self.timeline.output.as_json |= parent.output.as_json;
        self.timeline.output.as_yaml |= parent.output.as_yaml;
    }
}

#[derive(Debug, Args)]
pub(crate) struct UserArgs {
    pub screen_name: String,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct UserPostsArgs {
    pub screen_name: String,

    /// Max number of tweets to fetch.
    #[arg(
        short = 'n',
        long = "max",
        value_name = "INTEGER",
        allow_negative_numbers = true
    )]
    pub max_count: Option<i64>,

    /// Save tweets to JSON file.
    #[arg(short = 'o', long = "output", value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output_file: Option<PathBuf>,

    /// Show full tweet text in table output.
    #[arg(long)]
    pub full_text: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct SearchArgs {
    /// Search keywords, optional when using advanced filters.
    #[arg(default_value = "", hide_default_value = true)]
    pub query: String,

    /// Search tab: Top, Latest, Photos, or Videos.
    #[arg(short = 't', long = "type", default_value = "Top", ignore_case = true,
          value_parser = PossibleValuesParser::new(["Top", "Latest", "Photos", "Videos"]).map(canonical_product))]
    pub product: String,

    /// Only tweets from this user.
    #[arg(long = "from")]
    pub from_user: Option<String>,

    /// Only tweets directed at this user.
    #[arg(long = "to")]
    pub to_user: Option<String>,

    /// Filter by language (ISO code, e.g. en, fr, ja).
    #[arg(long)]
    pub lang: Option<String>,

    /// Tweets since date (YYYY-MM-DD).
    #[arg(long)]
    pub since: Option<String>,

    /// Tweets until date (YYYY-MM-DD).
    #[arg(long)]
    pub until: Option<String>,

    /// Require content type. Repeatable.
    #[arg(long, ignore_case = true,
          value_parser = PossibleValuesParser::new(["links", "images", "videos", "media"]).map(|value| value.to_ascii_lowercase()))]
    pub has: Vec<String>,

    /// Exclude content type. Repeatable.
    #[arg(long, ignore_case = true,
          value_parser = PossibleValuesParser::new(["retweets", "replies", "links"]).map(|value| value.to_ascii_lowercase()))]
    pub exclude: Vec<String>,

    /// Minimum number of likes.
    #[arg(long, value_name = "INTEGER", allow_negative_numbers = true)]
    pub min_likes: Option<u64>,

    /// Minimum number of retweets.
    #[arg(long, value_name = "INTEGER", allow_negative_numbers = true)]
    pub min_retweets: Option<u64>,

    /// Pagination cursor to continue the same search.
    #[arg(long)]
    pub cursor: Option<String>,

    #[command(flatten)]
    pub timeline: TimelineArgs,
}

fn canonical_product(mut value: String) -> String {
    value.make_ascii_lowercase();
    if let Some(first) = value.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    value
}

#[derive(Debug, Args)]
pub(crate) struct LikesArgs {
    pub screen_name: String,

    #[command(flatten)]
    pub timeline: TimelineArgs,
}

#[derive(Debug, Args)]
pub(crate) struct TweetArgs {
    pub tweet_id: String,

    /// Max replies to fetch.
    #[arg(
        short = 'n',
        long = "max",
        value_name = "INTEGER",
        allow_negative_numbers = true
    )]
    pub max_count: Option<i64>,

    /// Pagination cursor for continuing a thread fetch.
    #[arg(long)]
    pub cursor: Option<String>,

    /// Show full reply text in table output.
    #[arg(long)]
    pub full_text: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ShowArgs {
    #[arg(value_parser = value_parser!(u64).range(1..), allow_negative_numbers = true)]
    pub index: u64,

    /// Max replies to fetch.
    #[arg(
        short = 'n',
        long = "max",
        value_name = "INTEGER",
        allow_negative_numbers = true
    )]
    pub max_count: Option<i64>,

    /// Show full reply text in table output.
    #[arg(long)]
    pub full_text: bool,

    /// Save tweet detail as JSON to file.
    #[arg(short = 'o', long = "output", value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output_file: Option<PathBuf>,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ArticleArgs {
    pub tweet_id: String,

    /// Output article as Markdown.
    #[arg(short = 'm', long = "markdown")]
    pub as_markdown: bool,

    /// Save article Markdown to file.
    #[arg(short = 'o', long = "output", value_name = "FILE", value_hint = ValueHint::FilePath)]
    pub output_file: Option<PathBuf>,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ArticlePublishArgs {
    #[arg(value_hint = ValueHint::FilePath, value_parser = PathBufValueParser::new().try_map(existing_nondirectory))]
    pub markdown_file: PathBuf,

    /// Article title.
    #[arg(short = 't', long)]
    pub title: String,

    /// Create a draft without publishing.
    #[arg(long)]
    pub draft: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ListArgs {
    pub list_id: String,

    /// Max tweets to fetch.
    #[arg(
        short = 'n',
        long = "max",
        value_name = "INTEGER",
        allow_negative_numbers = true
    )]
    pub max_count: Option<i64>,

    /// Pagination cursor for continuing a previous list request.
    #[arg(long)]
    pub cursor: Option<String>,

    /// Enable score-based filtering.
    #[arg(long = "filter")]
    pub do_filter: bool,

    /// Show full tweet text in table output.
    #[arg(long)]
    pub full_text: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct UserListArgs {
    pub screen_name: String,

    /// Max users to fetch.
    #[arg(
        short = 'n',
        long = "max",
        value_name = "INTEGER",
        allow_negative_numbers = true
    )]
    pub max_count: Option<i64>,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct MediaArgs {
    /// Attach an image (up to 4). Repeatable.
    #[arg(short = 'i', long = "image", value_name = "FILE", value_hint = ValueHint::FilePath,
          value_parser = PathBufValueParser::new().try_map(existing_nondirectory))]
    pub images: Vec<PathBuf>,

    /// Attach a video (one MP4, MOV, or WebM up to 512 MB).
    #[arg(short = 'V', long = "video", value_name = "FILE", value_hint = ValueHint::FilePath,
          value_parser = PathBufValueParser::new().try_map(existing_nondirectory))]
    pub videos: Vec<PathBuf>,
}

fn existing_nondirectory(path: PathBuf) -> io::Result<PathBuf> {
    if path.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is a directory",
        ));
    }
    Ok(path)
}

#[derive(Debug, Args)]
pub(crate) struct PostArgs {
    pub text: String,

    /// Reply to this tweet ID.
    #[arg(short = 'r', long)]
    pub reply_to: Option<String>,

    #[command(flatten)]
    pub media: MediaArgs,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct TweetWriteArgs {
    pub tweet_id: String,
    pub text: String,

    #[command(flatten)]
    pub media: MediaArgs,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct DeleteArgs {
    pub tweet_id: String,

    /// Confirm the action without prompting.
    #[arg(long)]
    pub yes: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct ActionArgs {
    /// Post ID or URL.
    #[arg(required_unless_present = "index")]
    pub tweet_id: Option<String>,

    /// Use the numbered entry from the most recent timeline results.
    #[arg(long, conflicts_with = "tweet_id", value_parser = value_parser!(u64).range(1..))]
    pub index: Option<u64>,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct NewsArgs {
    /// Max stories to return.
    #[arg(short = 'n', long = "max", default_value_t = 20, value_name = "INTEGER",
          value_parser = value_parser!(u64).range(1..), allow_negative_numbers = true)]
    pub max_count: u64,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Args)]
pub(crate) struct CompletionArgs {
    #[arg(value_enum)]
    pub shell: CompletionShell,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum CompletionShell {
    Bash,
    Fish,
    Zsh,
}

pub(crate) fn write_completion(shell: CompletionShell, writer: &mut impl Write) -> io::Result<()> {
    let shell = match shell {
        CompletionShell::Bash => Shell::Bash,
        CompletionShell::Fish => Shell::Fish,
        CompletionShell::Zsh => Shell::Zsh,
    };
    let mut command = Cli::command();
    command.build();
    shell.try_generate(&command, writer)
}

#[derive(Debug, Args)]
pub(crate) struct DoctorArgs {
    /// Refresh cached GraphQL query IDs from live sources.
    #[arg(long)]
    pub refresh: bool,

    #[command(flatten)]
    pub output: OutputArgs,
}

#[cfg(test)]
mod tests {
    use super::{BookmarkCommand, Cli, Command, CompletionShell, write_completion};
    use clap::{CommandFactory as _, Parser as _};

    #[test]
    fn command_tree_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn folder_options_inherit_and_override_parent() {
        let cli = Cli::try_parse_from([
            "tweetctl",
            "bookmarks",
            "--json",
            "--filter",
            "-n",
            "7",
            "folders",
            "123",
            "-n",
            "2",
            "--full-text",
        ])
        .expect("bookmark folder arguments should parse");
        let Some(Command::Bookmarks(bookmarks)) = cli.command else {
            panic!("expected bookmarks command, got {:?}", cli.command);
        };
        let Some(BookmarkCommand::Folders(mut folders)) = bookmarks.section else {
            panic!("expected folders subcommand, got {:?}", bookmarks.section);
        };
        folders.inherit(&bookmarks.timeline);
        assert_eq!(folders.folder_id.as_deref(), Some("123"));
        assert_eq!(folders.timeline.max_count, Some(2));
        assert!(folders.timeline.output.as_json);
        assert!(folders.timeline.do_filter);
        assert!(folders.timeline.full_text);
    }

    #[test]
    fn search_normalizes_case_and_retains_multiple_filters() {
        let cli = Cli::try_parse_from([
            "tweetctl",
            "search",
            "--from",
            "bbc",
            "-t",
            "lAtEsT",
            "--has",
            "LINKS",
            "--has",
            "Images",
            "--exclude",
            "Replies",
            "--min-likes",
            "0",
        ])
        .expect("case-insensitive advanced search arguments should parse");
        let Some(Command::Search(search)) = cli.command else {
            panic!("expected search command, got {:?}", cli.command);
        };
        assert_eq!(search.query, "");
        assert_eq!(search.product, "Latest");
        assert_eq!(search.has, ["links", "images"]);
        assert_eq!(search.exclude, ["replies"]);
        assert_eq!(search.min_likes, Some(0));
    }

    #[test]
    fn promoted_flags_use_last_value_and_allow_signed_counts() {
        let cli = Cli::try_parse_from([
            "tweetctl",
            "feed",
            "--include-promoted",
            "--no-include-promoted",
            "-n",
            "-1",
        ])
        .expect("feed arguments should parse before dispatch validation");
        let Some(Command::Feed(feed)) = cli.command else {
            panic!("expected feed command, got {:?}", cli.command);
        };
        assert!(!feed.include_promoted);
        assert_eq!(feed.timeline.max_count, Some(-1));
    }

    #[test]
    fn validates_ranges_and_media_paths_before_dispatch() {
        for arguments in [
            &["news", "-n", "0"][..],
            &["show", "0"],
            &["search", "--min-retweets", "-1"],
            &["post", "example", "--image", "."],
            &["completion", "powershell"],
        ] {
            assert!(
                Cli::try_parse_from(["tweetctl"].into_iter().chain(arguments.iter().copied()))
                    .is_err(),
                "accepted {arguments:?}"
            );
        }
    }

    #[test]
    fn emits_shell_completion_for_each_supported_shell() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Fish,
            CompletionShell::Zsh,
        ] {
            let mut script = Vec::new();
            write_completion(shell, &mut script).expect("completion should generate");
            let script = String::from_utf8(script).expect("shell script should be UTF-8");
            assert!(script.contains("tweetctl"), "completion shell {shell:?}");
            assert!(script.contains("bookmarks"), "completion shell {shell:?}");
        }
    }
}
