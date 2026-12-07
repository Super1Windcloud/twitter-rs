mod state;
mod view;
mod web_login;

use std::{
    io::{self, IsTerminal as _},
    sync::{Arc, mpsc::TryRecvError},
    time::Duration,
};

use crossterm::{
    cursor::{Hide, Show},
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use serde_json::Value;

use crate::{
    client,
    error::{Error, Result},
    feed::{Loader, Options, Settings},
    local::{FilterConfig, RateLimit, TimeStyle},
    web,
};

use self::state::{Action, Load, State};

pub(crate) fn require_terminal() -> Result<()> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        Ok(())
    } else {
        Err(Error::usage(
            "The interactive timeline requires a terminal on stdin and stdout. Use `tweetctl feed` for one-shot output.",
        ))
    }
}

pub(crate) fn offline(posts: Vec<Value>, time: TimeStyle) -> Result<()> {
    let mut state = State::new(time);
    state.complete(Load::Initial(None), Ok((posts, None)));
    run("Offline timeline", state, None, None)
}

pub(crate) fn online(
    title: &str,
    time: TimeStyle,
    options: Options,
    rate: RateLimit,
    filter: Option<FilterConfig>,
    cursor: Option<String>,
) -> Result<()> {
    run(
        title,
        State::new(time),
        Some(Arc::new(Settings {
            options,
            rate,
            filter,
        })),
        Some(Load::Initial(cursor)),
    )
}

fn run(
    mut title: &str,
    mut state: State,
    online: Option<Arc<Settings>>,
    first: Option<Load>,
) -> Result<()> {
    let mut loader = online
        .as_ref()
        .map(|settings| Loader::start(Arc::clone(settings), None))
        .transpose()?;
    let mut login: Option<web_login::Session> = None;
    terminal::enable_raw_mode().map_err(terminal_error)?;
    let _restore = RestoreTerminal;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture, Hide).map_err(terminal_error)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout)).map_err(terminal_error)?;

    if online.is_some() && client::token().is_none() && matches!(web::credential_source(), Ok(None))
    {
        if let Err(error) = open_login(&mut login) {
            state.message = Some(error.message);
        }
    } else if let (Some(loader), Some(load)) = (&loader, first) {
        state.start(loader, load);
    }
    let mut viewport = view::Viewport::default();
    let mut dirty = true;
    loop {
        if let (Some(settings), Some(session)) = (&online, &login) {
            let result = match session.result.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(Error::api(
                    "Web sign-in stopped. Press l to try again.",
                ))),
            };
            if let Some(result) = result {
                login = None;
                match result
                    .and_then(|credentials| Loader::start(Arc::clone(settings), Some(credentials)))
                {
                    Ok(replacement) => {
                        title = if settings.options.following {
                            "Following"
                        } else {
                            "For You"
                        };
                        state = State::new(state.time);
                        state.start(&replacement, Load::Initial(None));
                        loader = Some(replacement);
                    }
                    Err(error) => state.message = Some(error.message),
                }
                dirty = true;
            }
        }
        if let Some(loader) = &loader
            && let Some(load) = state.pending.take()
        {
            match loader.results.try_recv() {
                Ok(result) => {
                    state.complete(load, result.map_err(timeline_error));
                    dirty = true;
                }
                Err(TryRecvError::Empty) => state.pending = Some(load),
                Err(TryRecvError::Disconnected) => {
                    state.complete(load, Err(Error::api("The timeline loader stopped.")));
                    dirty = true;
                }
            }
        }
        if dirty {
            terminal
                .draw(|frame| {
                    let login_url = login.as_ref().map(|session| session.url.as_str());
                    viewport = view::render(frame, title, &mut state, loader.is_some(), login_url);
                })
                .map_err(terminal_error)?;
            dirty = false;
        }

        if !event::poll(Duration::from_millis(80)).map_err(terminal_error)? {
            continue;
        }
        let input = event::read().map_err(terminal_error)?;
        if matches!(input, Event::Resize(..)) {
            dirty = true;
        } else if let Some(action) = action(input, viewport.height) {
            if action == Action::Quit {
                return Ok(());
            }
            if action == Action::WebLogin && online.is_some() {
                if let Err(error) = open_login(&mut login) {
                    state.message = Some(error.message);
                }
                dirty = true;
                continue;
            }
            let next = state.act(action, viewport, loader.is_some());
            if let (Some(loader), Some(load)) = (&loader, next) {
                state.start(loader, load);
            }
            dirty = true;
        }
    }
}

fn action(event: Event, height: usize) -> Option<Action> {
    match event {
        Event::Key(key) if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) => {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Some(Action::Quit),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Some(Action::Quit)
                }
                KeyCode::Up | KeyCode::Char('k') => Some(Action::Up(1)),
                KeyCode::Down | KeyCode::Char('j') => Some(Action::Down(1)),
                KeyCode::PageUp => Some(Action::Up(height.saturating_sub(1).max(1))),
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    Some(Action::Down(height.saturating_sub(1).max(1)))
                }
                KeyCode::Home => Some(Action::Top),
                KeyCode::End => Some(Action::Bottom),
                KeyCode::Char('r') if key.kind == KeyEventKind::Press => Some(Action::Refresh),
                KeyCode::Char('l') if key.kind == KeyEventKind::Press => Some(Action::WebLogin),
                _ => None,
            }
        }
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => Some(Action::Up(3)),
            MouseEventKind::ScrollDown => Some(Action::Down(3)),
            _ => None,
        },
        _ => None,
    }
}

fn open_login(login: &mut Option<web_login::Session>) -> Result<()> {
    let session = match login {
        Some(session) => session,
        None => {
            let path = web::session_path().ok_or_else(|| {
                Error::api("Could not locate the home directory to save the X session.")
            })?;
            login.insert(web_login::Session::start(path)?)
        }
    };
    // The URL is also shown in the TUI for environments without a browser launcher.
    let _ = open::that_detached(&session.url);
    Ok(())
}

fn timeline_error(mut error: Error) -> Error {
    if error.code == "not_authenticated" && error.status.is_none() {
        error.message =
            "Press l to connect an X web session, or set TWITTER_API_TOKEN for OAuth.".into();
    }
    error
}

fn terminal_error(error: io::Error) -> Error {
    Error::api(format!("Timeline terminal error: {error}"))
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            LeaveAlternateScreen,
            Show
        );
        let _ = terminal::disable_raw_mode();
    }
}
