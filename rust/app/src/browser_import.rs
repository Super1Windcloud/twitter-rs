mod setup;

use std::{
    collections::HashSet,
    env,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
const WAIT: Duration = Duration::from_secs(5 * 60);
const IO_TIMEOUT: Duration = Duration::from_secs(1);
const WAITING: &str = "Start `tweetctl feed --from-browser --interactive` before sending posts.";

#[derive(Serialize, Deserialize)]
struct Request {
    port: u16,
    inbox_key: [u8; 32],
    host_key: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    posts: Vec<Post>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    id: String,
    handle: String,
    text: String,
    timestamp: Option<String>,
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
    result: Receiver<Result<Vec<Value>>>,
    _cancel: Sender<()>,
    _lease: Lease,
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
                Error::input("Another tweetctl is waiting for browser posts.")
            }
            TryLockError::Error(error) => local_error(error),
        })?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(local_error)?;
        listener.set_nonblocking(true).map_err(local_error)?;
        let mut request = Request {
            port: listener.local_addr().map_err(local_error)?.port(),
            inbox_key: [0; 32],
            host_key: [0; 32],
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
        let (cancel, cancelled) = mpsc::channel();
        thread::Builder::new()
            .name("tweetctl-browser-import".into())
            .spawn(move || {
                let _ = sender.send(receive(listener, &request, limit, cancelled));
            })
            .map_err(local_error)?;
        Ok(Self {
            result,
            _cancel: cancel,
            _lease: lease,
        })
    }

    pub(crate) fn poll(&self) -> Option<Result<Vec<Value>>> {
        match self.result.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Error::api("Browser import stopped."))),
        }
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
    limit: Option<usize>,
    cancelled: Receiver<()>,
) -> Result<Vec<Value>> {
    let deadline = Instant::now() + WAIT;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                if let Ok(Some(posts)) = receive_posts(&mut stream, request, limit) {
                    return Ok(posts);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(local_error(error)),
        }
        if cancelled.recv_timeout(Duration::from_millis(40)) != Err(mpsc::RecvTimeoutError::Timeout)
        {
            return Err(Error::api("Browser import cancelled."));
        }
    }
    Err(Error::api(
        "Browser import expired. Run the command again to retry.",
    ))
}

fn receive_posts(
    stream: &mut TcpStream,
    request: &Request,
    limit: Option<usize>,
) -> io::Result<Option<Vec<Value>>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.write_all(&request.inbox_key)?;
    let mut key = [0; 32];
    stream.read_exact(&mut key)?;
    if key != request.host_key {
        return Ok(None);
    }
    let posts = read_frame(stream)
        .ok()
        .and_then(|body| parse_posts(&body, limit));
    stream.write_all(&[u8::from(posts.is_some())])?;
    Ok(posts)
}

fn parse_posts(body: &[u8], limit: Option<usize>) -> Option<Vec<Value>> {
    let Snapshot { posts } = serde_json::from_slice(body).ok()?;
    if posts.is_empty() || posts.len() > MAX_POSTS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut timeline = Vec::new();
    for post in posts {
        if post.id.is_empty()
            || post.id.len() > 20
            || !post.id.bytes().all(|byte| byte.is_ascii_digit())
            || post.handle.is_empty()
            || post.handle.len() > 15
            || !post
                .handle
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return None;
        }
        if seen.insert(post.id.clone()) {
            let created_at = post
                .timestamp
                .as_deref()
                .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                .map(|date| date.format("%a %b %d %H:%M:%S %z %Y").to_string());
            timeline.push(json!({
                "id": post.id,
                "author": { "screenName": post.handle },
                "text": post.text,
                "createdAt": created_at,
            }));
        }
    }
    timeline.truncate(limit.unwrap_or(MAX_POSTS));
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
    let result = import_directory()
        .map_err(|_| WAITING)
        .and_then(|directory| forward(&mut io::stdin().lock(), &directory));
    let response = match result {
        Ok(()) => json!({"ok": true}),
        Err(message) => json!({"ok": false, "error": message}),
    };
    let status = serde_json::to_vec(&response)
        .ok()
        .is_some_and(|body| write_frame(&mut io::stdout().lock(), &body).is_ok());
    Some(if status {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn forward(input: &mut impl Read, directory: &Path) -> std::result::Result<(), &'static str> {
    let body =
        read_frame(input).map_err(|_| "The browser sent an invalid or oversized snapshot.")?;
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
    write_frame(&mut stream, &body).map_err(|_| lost)?;
    let mut accepted = [0];
    stream.read_exact(&mut accepted).map_err(|_| lost)?;
    if accepted == [1] {
        Ok(())
    } else {
        Err("The terminal rejected the snapshot. Reload the extension and try again.")
    }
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
    use std::time::Duration;

    use super::{Inbox, REQUEST_FILE, WAITING, forward, json, write_frame};

    #[test]
    fn imports_a_snapshot_after_rejecting_invalid_posts() {
        let root = tempfile::tempdir().unwrap();
        let inbox = Inbox::start_at(root.path(), Some(1)).unwrap();
        assert!(Inbox::start_at(root.path(), None).is_err());

        let mut invalid = Vec::new();
        write_frame(
            &mut invalid,
            br#"{"posts":[{"id":"bad","handle":"demo","text":"invalid"}]}"#,
        )
        .unwrap();
        assert!(forward(&mut invalid.as_slice(), root.path()).is_err());

        let mut snapshot = Vec::new();
        let posts = json!({"posts": [
            {"id":"42","handle":"demo","text":"浏览器 👋\nnext line","timestamp":"2026-12-08T10:30:00.000Z"},
            {"id":"43","handle":"another","text":"second post"},
        ]});
        write_frame(&mut snapshot, &serde_json::to_vec(&posts).unwrap()).unwrap();
        forward(&mut snapshot.as_slice(), root.path()).unwrap();
        let posts = inbox
            .result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(
            posts,
            vec![json!({
                "id":"42", "author":{"screenName":"demo"}, "text":"浏览器 👋\nnext line",
                "createdAt":"Tue Dec 08 10:30:00 +0000 2026",
            })]
        );

        drop(inbox);
        assert!(!root.path().join(REQUEST_FILE).exists());
        assert_eq!(forward(&mut snapshot.as_slice(), root.path()), Err(WAITING));
        assert!(Inbox::start_at(root.path(), None).is_ok());
    }
}
