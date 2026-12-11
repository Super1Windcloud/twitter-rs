mod setup;

use std::{
    collections::HashSet,
    env,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        LazyLock,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError},
    },
    thread,
    time::Duration,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    error::{Error, Result},
    local::{cache_directory, write_owner_only},
};

pub(crate) use setup::setup;

const HOST_MANIFEST: &str = "com.tweetctl.browser_import.json";
const CHROME_ORIGIN: &str = "chrome-extension://nbccpgohiljgofkcopbbifppehofnhgh";
const FIREFOX_ID: &str = "browser-import@tweetctl.local";
const REQUEST_FILE: &str = "waiting.json";
const MAX_MESSAGE: usize = 1024 * 1024;
const MAX_POSTS: usize = 50;
const IO_TIMEOUT: Duration = Duration::from_secs(1);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE_TIMEOUT: Duration = Duration::from_secs(25);
const WAITING: &str = "Start `tweetctl feed --from-browser --interactive` before sending posts.";
const INVALID_SNAPSHOT: &str = "The browser sent an invalid or oversized snapshot.";

#[derive(Serialize, Deserialize)]
struct Request {
    port: u16,
    inbox_key: [u8; 32],
    host_key: [u8; 32],
    #[serde(default)]
    include_likes: bool,
    #[serde(default)]
    include_details: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenConnection {
    connect: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    posts: Vec<Post>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Post {
    id: String,
    handle: String,
    text: String,
    timestamp: Option<String>,
    avatar_url: Option<String>,
    likes: Option<ImportedCount>,
    details: Option<ImportedDetails>,
    #[serde(default)]
    images: Vec<ImportedImage>,
    video: Option<ImportedVideo>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedCount {
    count: Option<u64>,
    display: Option<String>,
}

impl ImportedCount {
    fn insert(self, metrics: &mut Map<String, Value>, key: &str) {
        static DISPLAY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\A\p{Nd}[\p{Nd}.,٫٬'’ ]{0,15}(?:[\p{L}\p{M}.]{1,8})?\+?\z")
                .expect("metric display regex")
        });
        if let Some(count) = self.count {
            metrics.insert(key.to_owned(), json!(count));
        } else if let Some(display) = self.display.filter(|text| DISPLAY.is_match(text)) {
            metrics.insert(format!("{key}Display"), json!(display));
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedDetails {
    name: Option<String>,
    context: Option<String>,
    quote: Option<ImportedQuote>,
    replies: Option<ImportedCount>,
    reposts: Option<ImportedCount>,
    views: Option<ImportedCount>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedQuote {
    id: Option<String>,
    handle: String,
    text: String,
}

fn valid_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 15
        && handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn valid_post_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 20 && id.bytes().all(|byte| byte.is_ascii_digit())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedImage {
    url: String,
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedVideo {
    url: String,
    poster: Option<String>,
    width: u32,
    height: u32,
}

struct Lease {
    descriptor: PathBuf,
    _lock: File,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.descriptor);
    }
}

pub(crate) struct Inbox {
    result: Receiver<Result<Update>>,
    commands: SyncSender<Command>,
    _lease: Lease,
}

#[derive(PartialEq, Eq, Clone, Copy)]
#[repr(u8)]
pub(crate) enum Command {
    Next = 1,
    Refresh = 2,
}

pub(crate) enum Update {
    Posts(Vec<Value>),
    Refreshed(Vec<Value>),
    Disconnected,
}

impl Inbox {
    pub(crate) fn start(limit: Option<usize>) -> Result<Self> {
        Self::start_at(&import_directory()?, limit)
    }

    fn start_at(directory: &Path, limit: Option<usize>) -> Result<Self> {
        fs::create_dir_all(directory).map_err(local_error)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("import.lock"))
            .map_err(local_error)?;
        lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => {
                Error::input("Another tweetctl is already using browser import.")
            }
            TryLockError::Error(error) => local_error(error),
        })?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(local_error)?;
        listener.set_nonblocking(true).map_err(local_error)?;
        let mut request = Request {
            port: listener.local_addr().map_err(local_error)?.port(),
            inbox_key: [0; 32],
            host_key: [0; 32],
            include_likes: true,
            include_details: true,
        };
        getrandom::fill(&mut request.inbox_key)
            .and_then(|()| getrandom::fill(&mut request.host_key))
            .map_err(|_| Error::api("Could not generate browser import keys."))?;
        let lease = Lease {
            descriptor: directory.join(REQUEST_FILE),
            _lock: lock,
        };
        let descriptor = serde_json::to_vec(&request)
            .map_err(|_| Error::api("Could not prepare the browser import."))?;
        write_owner_only(&lease.descriptor, &descriptor).map_err(local_error)?;

        let (sender, result) = mpsc::channel();
        // A refresh can queue behind a page that the worker has yet to receive.
        let (commands, requests) = mpsc::sync_channel(2);
        thread::Builder::new()
            .name("tweetctl-browser-import".into())
            .spawn(move || {
                if let Err(error) = receive(
                    listener,
                    &request,
                    limit.unwrap_or(MAX_POSTS),
                    requests,
                    &sender,
                ) {
                    let _ = sender.send(Err(error));
                }
            })
            .map_err(local_error)?;
        Ok(Self {
            result,
            commands,
            _lease: lease,
        })
    }

    pub(crate) fn poll(&self) -> Option<Result<Update>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Error::api("Browser import stopped."))),
        }
    }

    pub(crate) fn request(&self, command: Command) -> Result<()> {
        self.commands
            .try_send(command)
            .map_err(|_| Error::api("Browser import is unavailable."))
    }
}

fn import_directory() -> Result<PathBuf> {
    cache_directory()
        .map(|path| path.join("browser-import"))
        .ok_or_else(|| Error::api("Could not locate the home directory for browser import."))
}

fn receive(
    listener: TcpListener,
    request: &Request,
    limit: usize,
    requests: Receiver<Command>,
    updates: &mpsc::Sender<Result<Update>>,
) -> Result<()> {
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                // Drop any request queued for a tab that just disconnected.
                if matches!(requests.try_recv(), Err(TryRecvError::Disconnected)) {
                    return Ok(());
                }
                if let Ok(Some(posts)) = attach(&mut stream, request) {
                    serve_pages(stream, posts, limit, &requests, updates);
                    if updates.send(Ok(Update::Disconnected)).is_err() {
                        return Ok(());
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(local_error(error)),
        }
        if requests.recv_timeout(Duration::from_millis(40)) == Err(RecvTimeoutError::Disconnected) {
            return Ok(());
        }
    }
}

fn attach(stream: &mut TcpStream, request: &Request) -> io::Result<Option<Vec<Value>>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(&request.inbox_key)?;
    let mut key = [0; 32];
    stream.read_exact(&mut key)?;
    if key != request.host_key {
        return Ok(None);
    }
    stream.set_read_timeout(Some(SNAPSHOT_TIMEOUT))?;
    let posts = read_frame(stream)
        .ok()
        .and_then(|body| parse_posts(&body))
        .filter(|posts| !posts.is_empty());
    stream.write_all(&[u8::from(posts.is_some())])?;
    Ok(posts)
}

fn serve_pages(
    mut stream: TcpStream,
    posts: Vec<Value>,
    limit: usize,
    requests: &Receiver<Command>,
    updates: &mpsc::Sender<Result<Update>>,
) {
    let mut remaining = posts.into_iter();
    let mut update = Update::Posts(remaining.by_ref().take(limit).collect());
    loop {
        if updates.send(Ok(update)).is_err() {
            return;
        }
        let command = loop {
            match requests.recv_timeout(Duration::from_millis(80)) {
                Ok(command) => break command,
                Err(RecvTimeoutError::Timeout) if connection_open(&stream) => {}
                _ => return,
            }
        };
        if command == Command::Refresh || remaining.len() == 0 {
            let Some(posts) = fetch_page(&mut stream, command) else {
                return;
            };
            if command == Command::Next || !posts.is_empty() {
                remaining = posts.into_iter();
            } else {
                update = Update::Refreshed(posts);
                continue;
            }
        }
        let posts = remaining.by_ref().take(limit).collect();
        update = match command {
            Command::Next => Update::Posts(posts),
            Command::Refresh => Update::Refreshed(posts),
        };
    }
}

fn connection_open(stream: &TcpStream) -> bool {
    // There is no unsolicited data between requests. EOF means the tab detached.
    stream
        .set_read_timeout(Some(Duration::from_millis(1)))
        .is_ok()
        && stream.peek(&mut [0]).is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            )
        })
}

fn fetch_page(stream: &mut TcpStream, command: Command) -> Option<Vec<Value>> {
    stream.set_read_timeout(Some(PAGE_TIMEOUT)).ok()?;
    stream.write_all(&[command as u8]).ok()?;
    parse_posts(&read_frame(stream).ok()?)
}

fn parse_posts(body: &[u8]) -> Option<Vec<Value>> {
    let Snapshot { posts } = serde_json::from_slice(body).ok()?;
    if posts.len() > MAX_POSTS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut timeline = Vec::new();
    for post in posts {
        if !valid_post_id(&post.id) || !valid_handle(&post.handle) {
            return None;
        }
        if seen.insert(post.id.clone()) {
            let created_at = post
                .timestamp
                .as_deref()
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .map(|date| date.format("%a %b %d %H:%M:%S %z %Y").to_string());
            let mut post_data = json!({
                "id": post.id,
                "author": { "screenName": post.handle },
                "text": post.text,
                "createdAt": created_at,
            });
            if let Some(avatar) = post.avatar_url {
                post_data["author"]["profileImageUrl"] = json!(avatar);
            }
            let details = post.details.unwrap_or_default();
            if let Some(name) = details.name.filter(|name| !name.trim().is_empty()) {
                post_data["author"]["name"] = json!(name);
            }
            if let Some(context) = details.context.filter(|context| !context.trim().is_empty()) {
                post_data["socialContext"] = json!(context);
            }
            if let Some(quote) = details.quote.filter(|quote| valid_handle(&quote.handle)) {
                post_data["quotedTweet"] = json!({
                    "id": quote.id.filter(|id| valid_post_id(id)),
                    "author": {"screenName": quote.handle},
                    "text": quote.text,
                });
            }
            let mut metrics = Map::new();
            for (key, count) in [
                ("likes", post.likes),
                ("replies", details.replies),
                ("retweets", details.reposts),
                ("views", details.views),
            ] {
                if let Some(count) = count {
                    count.insert(&mut metrics, key);
                }
            }
            if !metrics.is_empty() {
                post_data["metrics"] = Value::Object(metrics);
            }
            if !post.images.is_empty() || post.video.is_some() {
                let mut media: Vec<_> = post.images.into_iter().take(4).map(|image| json!({
                    "type": "photo", "url": image.url, "width": image.width, "height": image.height,
                })).collect();
                if let Some(video) = post.video {
                    media.insert(
                        0,
                        json!({
                            "type": "video", "url": video.url, "posterUrl": video.poster,
                            "width": video.width, "height": video.height,
                        }),
                    );
                }
                post_data["media"] = json!(media);
            }
            timeline.push(post_data);
        }
    }
    Some(timeline)
}

pub(crate) fn native_host() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?;
    let chrome = first
        .to_str()
        .is_some_and(|origin| origin.trim_end_matches('/') == CHROME_ORIGIN);
    let firefox = Path::new(&first)
        .file_name()
        .is_some_and(|name| name == HOST_MANIFEST)
        && args.next().is_some_and(|id| id == FIREFOX_ID);
    if !chrome && !firefox {
        return None;
    }
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let connection = import_directory()
        .map_err(|_| WAITING)
        .and_then(|directory| connect(&mut input, &mut output, &directory));
    let result = match connection {
        Ok(mut stream) => write_frame(&mut output, br#"{"ok":true}"#)
            .and_then(|()| relay(&mut stream, &mut input, &mut output)),
        Err(message) => write_frame(
            &mut output,
            json!({"ok": false, "error": message})
                .to_string()
                .as_bytes(),
        ),
    };
    Some(if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn connect(
    input: &mut impl Read,
    output: &mut impl Write,
    directory: &Path,
) -> std::result::Result<TcpStream, &'static str> {
    let first = read_frame(input).map_err(|_| INVALID_SNAPSHOT)?;
    let file = File::open(directory.join(REQUEST_FILE)).map_err(|_| WAITING)?;
    let request: Request = serde_json::from_reader(file.take(4096)).map_err(|_| WAITING)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, request.port));
    let mut stream = TcpStream::connect_timeout(&address, IO_TIMEOUT).map_err(|_| WAITING)?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|_| WAITING)?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|_| WAITING)?;
    let mut key = [0; 32];
    stream.read_exact(&mut key).map_err(|_| WAITING)?;
    if key != request.inbox_key {
        return Err(WAITING);
    }

    let lost = "The terminal stopped receiving posts. Run the command again to retry.";
    stream.write_all(&request.host_key).map_err(|_| lost)?;
    let body = if serde_json::from_slice::<OpenConnection>(&first).is_ok_and(|open| open.connect) {
        let mut snapshot = json!({"snapshot": true});
        if request.include_likes {
            snapshot["includeLikes"] = json!(true);
        }
        if request.include_details {
            snapshot["includeDetails"] = json!(true);
        }
        write_frame(output, snapshot.to_string().as_bytes()).map_err(|_| lost)?;
        read_frame(input).map_err(|_| INVALID_SNAPSHOT)?
    } else {
        first
    };
    write_frame(&mut stream, &body).map_err(|_| lost)?;
    let mut accepted = [0];
    stream.read_exact(&mut accepted).map_err(|_| lost)?;
    if accepted == [1] {
        Ok(stream)
    } else {
        Err("The terminal rejected the snapshot. Reload the extension and try again.")
    }
}

fn relay(stream: &mut TcpStream, input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    stream.set_read_timeout(None)?;
    let mut code = [0];
    while stream.read(&mut code)? != 0 {
        let message = match code[0] {
            code if code == Command::Next as u8 => br#"{"next":true}"#.as_slice(),
            code if code == Command::Refresh as u8 => br#"{"refresh":true}"#.as_slice(),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid browser command",
                ));
            }
        };
        write_frame(output, message)?;
        write_frame(stream, &read_frame(input)?)?;
    }
    Ok(())
}

fn read_frame(input: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let size = u32::from_ne_bytes(length) as usize;
    if size == 0 || size > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid browser message length",
        ));
    }
    let mut body = vec![0; size];
    input.read_exact(&mut body)?;
    Ok(body)
}

fn write_frame(output: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let length = u32::try_from(body.len()).map_err(io::Error::other)?;
    output.write_all(&length.to_ne_bytes())?;
    output.write_all(body)?;
    output.flush()
}

fn local_error(error: io::Error) -> Error {
    Error::api(format!("Browser import: {error}"))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{self, Read as _, Write as _},
        net::TcpListener,
        time::Duration,
    };

    use super::{
        Command, Inbox, REQUEST_FILE, Update, WAITING, connect, json, read_frame, relay,
        write_frame,
    };

    #[test]
    fn native_relay_forwards_refresh_and_its_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut inbox = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut host, _) = listener.accept().unwrap();
        let snapshot = br#"{"posts":[{"id":"42","handle":"demo","text":"refreshed"}]}"#;
        let mut input = Vec::new();
        write_frame(&mut input, snapshot).unwrap();
        inbox.write_all(&[Command::Refresh as u8]).unwrap();
        inbox.shutdown(std::net::Shutdown::Write).unwrap();

        let mut output = Vec::new();
        relay(&mut host, &mut input.as_slice(), &mut output).unwrap();
        assert_eq!(
            read_frame(&mut output.as_slice()).unwrap(),
            br#"{"refresh":true}"#
        );
        assert_eq!(read_frame(&mut inbox).unwrap(), snapshot);
    }

    #[test]
    fn loads_multiple_batches_on_one_browser_connection() {
        let root = tempfile::tempdir().unwrap();
        let inbox = Inbox::start_at(root.path(), Some(1)).unwrap();
        assert!(Inbox::start_at(root.path(), None).is_err());

        let mut invalid = Vec::new();
        write_frame(
            &mut invalid,
            br#"{"posts":[{"id":"bad","handle":"demo","text":"invalid"}]}"#,
        )
        .unwrap();
        assert!(connect(&mut invalid.as_slice(), &mut io::sink(), root.path()).is_err());

        let mut snapshot = Vec::new();
        let posts = json!({"posts": [
            {"id":"42","handle":"demo","text":"浏览器 👋\nnext line","timestamp":"2026-12-08T10:30:00.000Z",
                "avatarUrl":"https://pbs.twimg.com/profile_images/123/demo_normal.jpg",
                "likes":{"count":1234},
                "details":{"name":"Demo Name", "context":"Alice reposted", "replies":{"count":0},
                    "reposts":{"display":"1.2万"}, "views":{"count":9200},
                    "quote":{"id":"40","handle":"quoted","text":"A quoted post"}},
                "images":[{"url":"https://pbs.twimg.com/media/demo.jpg","width":800,"height":600}]},
            {"id":"43","handle":"another","text":"second post",
                "video":{"url":"https://video.twimg.com/tweet_video/demo.mp4",
                    "poster":"https://pbs.twimg.com/tweet_video_thumb/demo.jpg","width":640,"height":360}},
        ]});
        write_frame(&mut snapshot, &serde_json::to_vec(&posts).unwrap()).unwrap();
        let mut browser = connect(&mut snapshot.as_slice(), &mut io::sink(), root.path()).unwrap();
        let update = || {
            inbox
                .result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
        };
        let Update::Posts(posts) = update() else {
            panic!("Expected the initial browser posts");
        };
        assert_eq!(
            posts,
            vec![json!({
                "id":"42", "text":"浏览器 👋\nnext line",
                "author":{"screenName":"demo", "name":"Demo Name", "profileImageUrl":"https://pbs.twimg.com/profile_images/123/demo_normal.jpg"},
                "createdAt":"Tue Dec 08 10:30:00 +0000 2026",
                "metrics":{"likes":1234, "replies":0, "retweetsDisplay":"1.2万", "views":9200},
                "socialContext":"Alice reposted",
                "quotedTweet":{"id":"40","author":{"screenName":"quoted"},"text":"A quoted post"},
                "media":[{"type":"photo","url":"https://pbs.twimg.com/media/demo.jpg","width":800,"height":600}],
            })]
        );

        inbox.request(Command::Next).unwrap();
        let Update::Posts(posts) = update() else {
            panic!("Expected the buffered post without scrolling the X tab");
        };
        assert_eq!(posts[0]["id"], "43");
        assert_eq!(posts[0]["author"], json!({"screenName":"another"}));
        assert!(posts[0]["metrics"].is_null());
        assert_eq!(
            posts[0]["media"][0],
            json!({
                "type":"video", "url":"https://video.twimg.com/tweet_video/demo.mp4",
                "posterUrl":"https://pbs.twimg.com/tweet_video_thumb/demo.jpg", "width":640, "height":360,
            })
        );

        for payload in [
            br#"{"posts":[]}"#.as_slice(),
            r#"{"posts":[{"id":"44","handle":"demo","text":"third post","likes":{"display":"1.2万"}}]}"#.as_bytes(),
        ] {
            inbox.request(Command::Next).unwrap();
            let mut command = [0];
            browser.read_exact(&mut command).unwrap();
            assert_eq!(command, [Command::Next as u8]);
            write_frame(&mut browser, payload).unwrap();
            let Update::Posts(posts) = update() else {
                panic!("Expected a response on the same browser connection");
            };
            if let Some(post) = posts.first() {
                assert_eq!(post["id"], "44");
                assert_eq!(post["metrics"], json!({"likesDisplay":"1.2万"}));
            } else {
                assert_eq!(payload, br#"{"posts":[]}"#);
            }
        }
        drop(browser);
        assert!(matches!(update(), Update::Disconnected));
        let mut reconnected =
            connect(&mut snapshot.as_slice(), &mut io::sink(), root.path()).unwrap();
        assert!(matches!(update(), Update::Posts(_)));

        // Refresh bypasses the buffered page. An empty response leaves it available for retry.
        for (payload, expected_id) in [
            (
                br#"{"posts":[{"id":"45","handle":"demo","text":"newest"},{"id":"46","handle":"demo","text":"next"}]}"#.as_slice(),
                Some("45"),
            ),
            (br#"{"posts":[]}"#.as_slice(), None),
        ] {
            inbox.request(Command::Refresh).unwrap();
            let mut command = [0];
            reconnected.read_exact(&mut command).unwrap();
            assert_eq!(command, [Command::Refresh as u8]);
            write_frame(&mut reconnected, payload).unwrap();
            let Update::Refreshed(posts) = update() else {
                panic!("Expected a refresh response");
            };
            assert_eq!(posts.first().and_then(|post| post["id"].as_str()), expected_id);
        }
        inbox.request(Command::Next).unwrap();
        let Update::Posts(posts) = update() else {
            panic!("Expected the next post from the refreshed snapshot");
        };
        assert_eq!(posts[0]["id"], "46");

        drop(reconnected);
        drop(inbox);
        assert!(!root.path().join(REQUEST_FILE).exists());
        assert_eq!(
            connect(&mut snapshot.as_slice(), &mut io::sink(), root.path()).unwrap_err(),
            WAITING
        );
        assert!(Inbox::start_at(root.path(), None).is_ok());
    }

    #[test]
    fn automatic_connection_requests_posts_only_when_the_inbox_is_listening() {
        let root = tempfile::tempdir().unwrap();
        let mut input = Vec::new();
        write_frame(&mut input, br#"{"connect":true}"#).unwrap();
        let mut control = input.as_slice();
        let mut output = Vec::new();
        assert_eq!(
            connect(&mut control, &mut output, root.path()).unwrap_err(),
            WAITING
        );
        assert!(output.is_empty());

        write_frame(
            &mut input,
            br#"{"posts":[{"id":"42","handle":"demo","text":"hello"}]}"#,
        )
        .unwrap();
        for (include_likes, include_details) in [(true, true), (true, false), (false, false)] {
            let inbox = Inbox::start_at(root.path(), None).unwrap();
            if !include_details {
                let path = root.path().join(REQUEST_FILE);
                let mut descriptor: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                let descriptor_fields = descriptor.as_object_mut().unwrap();
                descriptor_fields.remove("include_details");
                if !include_likes {
                    descriptor_fields.remove("include_likes");
                }
                fs::write(path, serde_json::to_vec(&descriptor).unwrap()).unwrap();
            }
            output.clear();
            let _browser = connect(&mut input.as_slice(), &mut output, root.path()).unwrap();
            let snapshot: serde_json::Value =
                serde_json::from_slice(&read_frame(&mut output.as_slice()).unwrap()).unwrap();
            assert_eq!(snapshot["snapshot"], true);
            assert_eq!(
                snapshot["includeLikes"].as_bool(),
                include_likes.then_some(true)
            );
            assert_eq!(
                snapshot["includeDetails"].as_bool(),
                include_details.then_some(true)
            );
            let Update::Posts(posts) = inbox
                .result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap()
            else {
                panic!("Expected posts after opening the browser connection");
            };
            assert_eq!(posts[0]["id"], "42");
        }
    }
}
