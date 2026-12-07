use std::{
    fmt::Write as _,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use serde::Deserialize;
use tiny_http::{Header, Method, Request, Response, Server};

use crate::{
    error::{Error, Result},
    web::Credentials,
};

const PAGE: &str = include_str!("web_login.html");
const MAX_FORM_BYTES: usize = 8192;
const SESSION_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub(super) struct Session {
    pub url: String,
    pub result: Receiver<Result<Credentials>>,
    _cancel: Sender<()>,
}

impl Session {
    pub(super) fn start() -> Result<Self> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| Error::api("Could not start secure web sign-in."))?;
        let mut path = String::from("/connect/");
        for byte in nonce {
            let _ = write!(path, "{byte:02x}");
        }

        let server = Server::http(("127.0.0.1", 0))
            .map_err(|_| Error::api("Could not start the local web sign-in page."))?;
        let host = server.server_addr().to_string();
        let origin = format!("http://{host}");
        let url = format!("{origin}{path}");
        let (outgoing, result) = mpsc::channel();
        let (cancel, cancelled) = mpsc::channel();
        thread::Builder::new()
            .name("tweetctl-web-login".into())
            .spawn(move || {
                let result = receive_session(server, &host, &origin, &path, cancelled);
                let _ = outgoing.send(result);
            })
            .map_err(|_| Error::api("Could not start the web sign-in worker."))?;
        Ok(Self {
            url,
            result,
            _cancel: cancel,
        })
    }
}

fn receive_session(
    server: Server,
    host: &str,
    origin: &str,
    path: &str,
    cancelled: Receiver<()>,
) -> Result<Credentials> {
    let deadline = Instant::now() + SESSION_TIMEOUT;
    while Instant::now() < deadline && matches!(cancelled.try_recv(), Err(TryRecvError::Empty)) {
        let request = server
            .recv_timeout(Duration::from_millis(100))
            .map_err(|_| Error::api("Could not read the local web sign-in request."))?;
        if let Some(request) = request
            && let Some(credentials) = handle(request, host, origin, path)
        {
            return Ok(credentials);
        }
    }
    Err(Error::api("Web sign-in expired. Press l to try again."))
}

fn handle(mut request: Request, host: &str, origin: &str, path: &str) -> Option<Credentials> {
    if header(&request, "Host") != Some(host) || request.url() != path {
        respond(request, 404, "Page not found.".into());
        return None;
    }
    match request.method() {
        Method::Get => respond(request, 200, PAGE.replace("<!--error-->", "")),
        Method::Post if header(&request, "Origin") == Some(origin) => {
            if let Some(credentials) = read_form(&mut request) {
                respond(
                    request,
                    200,
                    "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Session submitted</title><p>Session submitted. Return to tweetctl to see your timeline.</p></html>".into(),
                );
                return Some(credentials);
            }
            let page = PAGE.replace(
                "<!--error-->",
                "<p role=\"alert\">Check the cookie and bearer token, then submit again.</p>",
            );
            respond(request, 400, page);
        }
        _ => respond(request, 403, "Open the sign-in link from tweetctl.".into()),
    }
    None
}

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv(name))
        .map(|header| header.value.as_str())
}

#[derive(Deserialize)]
struct Form {
    cookie: String,
    bearer: String,
}

fn read_form(request: &mut Request) -> Option<Credentials> {
    let length = request.body_length()?;
    if length > MAX_FORM_BYTES
        || header(request, "Content-Type") != Some("application/x-www-form-urlencoded")
    {
        return None;
    }
    let mut body = vec![0; length];
    request.as_reader().read_exact(&mut body).ok()?;
    let form: Form = serde_urlencoded::from_bytes(&body).ok()?;
    Credentials::from_browser(&form.cookie, &form.bearer).ok()
}

fn respond(request: Request, status: u16, body: String) {
    let mut response = Response::from_string(body).with_status_code(status);
    for (name, value) in [
        ("Content-Type", "text/html; charset=utf-8"),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "same-origin"),
        ("X-Content-Type-Options", "nosniff"),
        (
            "Content-Security-Policy",
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
    ] {
        if let Ok(header) = Header::from_bytes(name, value) {
            response.add_header(header);
        }
    }
    let _ = request.respond(response);
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::{Url, blocking::Client};

    #[test]
    fn accepts_one_session_from_its_own_form() {
        let session = Session::start().unwrap();
        let url = Url::parse(&session.url).unwrap();
        let origin = url.origin().ascii_serialization();
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let page = client.get(url.clone()).send().unwrap();
        assert_eq!(page.status(), 200);
        assert_eq!(page.headers()["cache-control"], "no-store");
        assert!(page.text().unwrap().contains("Connect to tweetctl"));

        let form = [
            ("cookie", "auth_token=fixture-auth; ct0=fixture-csrf"),
            ("bearer", "Bearer fixture-bearer"),
        ];
        for (host, source, status) in [
            ("127.0.0.1:1", origin.as_str(), 404),
            (url.authority(), "https://example.com", 403),
        ] {
            let response = client
                .post(url.clone())
                .header("Host", host)
                .header("Origin", source)
                .form(&form)
                .send()
                .unwrap();
            assert_eq!(response.status(), status);
            assert!(matches!(
                session.result.try_recv(),
                Err(TryRecvError::Empty)
            ));
        }
        let invalid = client
            .post(url.clone())
            .header("Origin", &origin)
            .form(&[
                ("cookie", "auth_token=fixture-auth"),
                ("bearer", "fixture-bearer"),
            ])
            .send()
            .unwrap();
        assert_eq!(invalid.status(), 400);
        assert!(!invalid.text().unwrap().contains("fixture-auth"));

        let accepted = client
            .post(url)
            .header("Origin", origin)
            .form(&form)
            .send()
            .unwrap();
        assert_eq!(accepted.status(), 200);
        assert!(!accepted.text().unwrap().contains("fixture-"));
        assert!(
            session
                .result
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_ok()
        );
        assert!(matches!(
            session.result.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}
