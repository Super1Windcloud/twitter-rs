mod images;
mod selection;
mod state;
mod video;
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
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use serde_json::Value;

use crate::{
    browser_import::{Command as BrowserCommand, Inbox, Update},
    client::{self, Reaction},
    error::{Error, Result},
    feed::{Loader, Options, Response, Settings},
    local::{FilterConfig, RateLimit, TimeStyle},
    output, web,
};

use self::{
    images::{Images, MediaVisibility},
    selection::{TextSelection, copy_to_clipboard},
    state::{Action, Load, State},
    video::Playback,
    view::{Click, Rendered, TimelineSource, Viewport},
};

const VIDEO_LOADING: &str = "Loading video preview…";
const VIDEO_PLAYING: &str = "Muted video preview   v Stop";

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
    run("Offline timeline", state, None, None, None)
}

pub(crate) fn from_browser(time: TimeStyle, limit: Option<usize>) -> Result<()> {
    let inbox = Inbox::start(limit)?;
    let mut state = State::new(time);
    state.message = Some("Waiting for Tweetctl to connect from an X tab…".into());
    run("Browser timeline", state, None, None, Some(inbox))
}

#[derive(PartialEq, Eq)]
enum BrowserPaging {
    AwaitingTab,
    Ready,
    Loading,
    Refreshing,
    RetryAtBottom,
}

impl BrowserPaging {
    fn should_request(&self, state: &State, viewport: Viewport, moved_down: bool) -> bool {
        match self {
            Self::Ready => state.at_bottom(viewport) || (moved_down && state.near_bottom(viewport)),
            Self::RetryAtBottom => state.at_bottom(viewport),
            Self::AwaitingTab | Self::Loading | Self::Refreshing => false,
        }
    }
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
        None,
    )
}

fn run(
    mut title: &str,
    mut state: State,
    online: Option<Arc<Settings>>,
    first: Option<Load>,
    mut inbox: Option<Inbox>,
) -> Result<()> {
    let mut loader = online
        .as_ref()
        .map(|settings| Loader::start(Arc::clone(settings), None))
        .transpose()?;
    let mut login: Option<web_login::Session> = None;
    state.media = (online.is_some() || inbox.is_some()).then(MediaVisibility::default);
    terminal::enable_raw_mode().map_err(terminal_error)?;
    let _restore = RestoreTerminal;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        Hide
    )
    .map_err(terminal_error)?;
    let mut images = state.media.map(|_| Images::start());
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout)).map_err(terminal_error)?;

    if online.is_some() && client::token().is_none() && matches!(web::credential_source(), Ok(None))
    {
        if let Err(error) = open_login(&mut login) {
            state.message = Some(error.message);
        }
    } else if let (Some(loader), Some(load)) = (&loader, first) {
        state.start(loader, load);
    }
    let mut rendered = Rendered::default();
    let mut pressed = None;
    let mut selection = TextSelection::default();
    let mut selected_text = None;
    let mut dirty = true;
    let mut mouse_dirty = false;
    let mut browser_paging = BrowserPaging::AwaitingTab;
    let mut playback: Option<Playback> = None;
    loop {
        if let Some(update) = inbox.as_ref().and_then(Inbox::poll) {
            match update {
                Ok(Update::Posts(posts)) => {
                    let added = state.append_browser_posts(posts);
                    // A page that was already in flight must not clear the refresh status.
                    if browser_paging != BrowserPaging::Refreshing {
                        if added == 0 && browser_paging == BrowserPaging::Loading {
                            state.message = Some(
                                "No new browser posts yet. Scroll to the bottom to retry.".into(),
                            );
                            browser_paging = BrowserPaging::RetryAtBottom;
                        } else {
                            state.message = None;
                            browser_paging = BrowserPaging::Ready;
                        }
                    }
                }
                Ok(Update::Refreshed(posts)) => {
                    browser_paging = BrowserPaging::Ready;
                    if posts.is_empty() {
                        state.message =
                            Some("No posts found after refresh. Press r to retry.".into());
                    } else {
                        state.complete(Load::Initial(None), Ok((posts, None)));
                        state.message = Some("Browser timeline refreshed.".into());
                    }
                }
                Ok(Update::Disconnected) => {
                    state.message = Some("Browser disconnected. Waiting for an X tab…".into());
                    browser_paging = BrowserPaging::AwaitingTab;
                }
                Err(error) => {
                    inbox = None;
                    state.message = Some(error.message);
                }
            }
            dirty = true;
        }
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
                        let mut replacement_state = State::new(state.time);
                        replacement_state.media = state.media;
                        state = replacement_state;
                        state.start(&replacement, Load::Initial(None));
                        loader = Some(replacement);
                    }
                    Err(error) => state.message = Some(error.message),
                }
                dirty = true;
            }
        }
        if let Some(loader) = &loader
            && (state.pending.is_some() || state.writing.is_some())
        {
            match loader.results.try_recv() {
                Ok(Response::Page(result)) => {
                    if let Some(load) = state.pending.take() {
                        state.complete(load, result.map_err(timeline_error));
                    }
                    dirty = true;
                }
                Ok(Response::Interaction {
                    id,
                    interaction,
                    result,
                }) => {
                    state.complete_interaction(&id, interaction, result);
                    dirty = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    let error = Error::api("The timeline loader stopped.");
                    if let Some(load) = state.pending.take() {
                        state.complete(load, Err(error));
                    } else {
                        state.writing = None;
                        state.message = Some(error.message);
                    }
                    dirty = true;
                }
            }
        }
        if let Some(loader) = &loader
            && let Some(refresh) = state.take_deferred_refresh()
        {
            state.start(loader, refresh);
            dirty = true;
        }
        if dirty {
            // A layout change can move text or change which actions a row offers.
            pressed = None;
            selection = TextSelection::default();
        }
        let image_dirty = images.as_mut().is_some_and(Images::poll);
        let video_dirty = match playback.as_mut().map(Playback::poll) {
            Some(video::Update::Frame) => {
                if state.message.as_deref() == Some(VIDEO_LOADING) {
                    state.message = Some(VIDEO_PLAYING.into());
                }
                true
            }
            Some(outcome @ (video::Update::Finished | video::Update::Failed)) => {
                playback = None;
                state.message = Some(
                    if matches!(outcome, video::Update::Failed) {
                        "Could not play this video source."
                    } else {
                        "Video preview ended."
                    }
                    .into(),
                );
                true
            }
            _ => false,
        };
        if dirty || mouse_dirty || image_dirty || video_dirty {
            let mut stopped = false;
            terminal
                .draw(|frame| {
                    let login_url = login.as_ref().map(|session| session.url.as_str());
                    let source = if loader.is_some() {
                        TimelineSource::Online
                    } else if inbox.is_some() {
                        TimelineSource::Browser
                    } else {
                        TimelineSource::Offline
                    };
                    rendered = view::render(frame, title, &mut state, source, login_url);
                    if let Some(active) = &playback
                        && (state.draft.is_some()
                            || login.is_some()
                            || !rendered.images.iter().any(|preview| {
                                active.matches(preview.post, preview.video.as_deref())
                            }))
                    {
                        playback = None;
                        if matches!(
                            state.message.as_deref(),
                            Some(VIDEO_LOADING | VIDEO_PLAYING)
                        ) {
                            state.message = None;
                            stopped = true;
                        }
                    }
                    selected_text = selection.paint(frame.buffer_mut(), &rendered);
                    if let Some(images) = &mut images {
                        images.schedule(&rendered.images, &rendered.upcoming_images);
                        images.paint(frame.buffer_mut(), &rendered.images, playback.as_ref());
                    }
                })
                .map_err(terminal_error)?;
            dirty = false;
            mouse_dirty = stopped;
        }

        let poll_interval = if images.as_ref().is_some_and(Images::is_loading) {
            25
        } else {
            80
        };
        if !event::poll(Duration::from_millis(poll_interval)).map_err(terminal_error)? {
            continue;
        }
        let input = event::read().map_err(terminal_error)?;
        if let Event::Mouse(mouse) = input {
            mouse_dirty = selection.handle_mouse(mouse, &rendered);
        }
        if let Event::Key(key) = input
            && key.kind == KeyEventKind::Press
            && key.code == KeyCode::Char('y')
            && key.modifiers == KeyModifiers::CONTROL
            && let Some(text) = &selected_text
        {
            if let Err(error) = copy_to_clipboard(text) {
                state.message = Some(format!("Could not copy selected text: {error}"));
                mouse_dirty = true;
            }
            continue;
        }
        let clicked = mouse_click(&input, &rendered, &mut pressed);
        if matches!(input, Event::Resize(..)) {
            dirty = true;
            continue;
        } else if let Some(loader) = &loader
            && state.draft.is_some()
        {
            dirty = edit_reply(&mut state, loader, input, clicked);
            continue;
        }
        let video_key = matches!(input, Event::Key(key)
            if key.kind == KeyEventKind::Press && key.code == KeyCode::Char('v') && key.modifiers.is_empty());
        let preview = match clicked {
            Some(Click::Video(index)) => rendered.images.get(index),
            _ if video_key => rendered
                .images
                .iter()
                .find(|preview| preview.video.is_some()),
            _ => None,
        };
        if login.is_none() && (video_key || preview.is_some()) {
            let stop = playback.as_ref().is_some_and(|active| {
                video_key
                    || preview.is_some_and(|preview| {
                        active.matches(preview.post, preview.video.as_deref())
                    })
            });
            if stop {
                playback = None;
                if matches!(
                    state.message.as_deref(),
                    Some(VIDEO_LOADING | VIDEO_PLAYING)
                ) {
                    state.message = None;
                }
            } else if let Some(preview) = preview
                && let Some(source) = preview.video.as_deref()
            {
                playback = None;
                match Playback::start(preview.post, source) {
                    Ok(player) => {
                        playback = Some(player);
                        state.message = Some(VIDEO_LOADING.into());
                    }
                    Err(error) => state.message = Some(error.message),
                }
            } else if let Some(media) = state.media {
                state.message = Some(
                    if media.videos {
                        "No playable video in view."
                    } else {
                        "Videos are hidden. Press Shift+V to show them."
                    }
                    .into(),
                );
            }
            mouse_dirty = true;
            continue;
        }
        let viewport = rendered.viewport;
        let action = if let Some(Click::Post { index, action }) = clicked {
            state.selected = index;
            mouse_dirty = true;
            action
        } else {
            action(input, viewport.height)
        };
        if let Some(action) = action {
            match (action, &inbox) {
                (Action::Quit, _) if state.writing.is_none() => return Ok(()),
                (Action::WebLogin, _) if online.is_some() && state.writing.is_none() => {
                    if let Err(error) = open_login(&mut login) {
                        state.message = Some(error.message);
                    }
                }
                (Action::React(reaction), _) if login.is_none() && viewport.height > 0 => {
                    if let Some(loader) = &loader {
                        state.react(loader, reaction);
                    }
                }
                (Action::Reply, _)
                    if loader.is_some()
                        && login.is_none()
                        && viewport.height > 0
                        && state.can_interact() =>
                {
                    state.open_reply()
                }
                (Action::Refresh, Some(inbox)) => match browser_paging {
                    BrowserPaging::AwaitingTab => {
                        state.message =
                            Some("Waiting for Tweetctl to connect from an X tab…".into());
                    }
                    BrowserPaging::Refreshing => {}
                    _ => match inbox.request(BrowserCommand::Refresh) {
                        Ok(()) => {
                            browser_paging = BrowserPaging::Refreshing;
                            state.message = Some("Refreshing posts from your X tab…".into());
                        }
                        Err(error) => state.message = Some(error.message),
                    },
                },
                _ => {
                    let previous_top = state.top;
                    let next = state.act(action, viewport, loader.is_some());
                    if let (Some(loader), Some(load)) = (&loader, next) {
                        state.start(loader, load);
                    }
                    if let Some(inbox) = &inbox
                        && matches!(action, Action::Down(_) | Action::Bottom)
                        && browser_paging.should_request(&state, viewport, state.top > previous_top)
                    {
                        match inbox.request(BrowserCommand::Next) {
                            Ok(()) => {
                                browser_paging = BrowserPaging::Loading;
                                state.message = Some("Loading more posts from your X tab…".into());
                            }
                            Err(error) => state.message = Some(error.message),
                        }
                    }
                }
            }
            dirty = true;
        }
    }
}

fn mouse_click(input: &Event, rendered: &Rendered, pressed: &mut Option<Click>) -> Option<Click> {
    let Event::Mouse(mouse) = input else {
        return None;
    };
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            *pressed = rendered.target(mouse.column, mouse.row);
            None
        }
        MouseEventKind::Up(MouseButton::Left) => pressed
            .take()
            .filter(|target| rendered.target(mouse.column, mouse.row) == Some(*target)),
        MouseEventKind::Drag(MouseButton::Left) => {
            *pressed = None;
            None
        }
        _ => None,
    }
}

fn edit_reply(state: &mut State, loader: &Loader, input: Event, clicked: Option<Click>) -> bool {
    let Some(draft) = &mut state.draft else {
        return false;
    };
    if state.writing.is_some() {
        return false;
    }
    match (clicked, input) {
        (Some(Click::SendReply), _) => state.submit_reply(loader),
        (Some(Click::CancelReply), _) => state.cancel_reply(),
        (_, Event::Key(key)) if key.kind != KeyEventKind::Release => match key.code {
            KeyCode::Esc => state.cancel_reply(),
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => draft.text.push('\n'),
            KeyCode::Enter if key.kind == KeyEventKind::Press => state.submit_reply(loader),
            KeyCode::Backspace => {
                draft.text.pop();
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) =>
            {
                draft.text.push(ch)
            }
            _ => return false,
        },
        (_, Event::Paste(text)) => {
            let text = text
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\t', "    ");
            draft.text.push_str(&output::terminal(&text));
        }
        _ => return false,
    }
    true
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
                KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    Some(Action::PreviousPost)
                }
                KeyCode::Tab => Some(Action::NextPost),
                KeyCode::BackTab => Some(Action::PreviousPost),
                KeyCode::Char('r') if key.kind == KeyEventKind::Press => Some(Action::Refresh),
                KeyCode::Char('l') if key.kind == KeyEventKind::Press => Some(Action::WebLogin),
                KeyCode::Char(ch)
                    if key.kind == KeyEventKind::Press
                        && !key.modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                        ) =>
                {
                    match ch {
                        'f' => Some(Action::React(Reaction::Like)),
                        'F' => Some(Action::React(Reaction::Unlike)),
                        'b' => Some(Action::React(Reaction::Bookmark)),
                        'B' => Some(Action::React(Reaction::Unbookmark)),
                        'c' => Some(Action::Reply),
                        'i' => Some(Action::ToggleImages),
                        'V' => Some(Action::ToggleVideos),
                        _ => None,
                    }
                }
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
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            Show
        );
        let _ = terminal::disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use crossterm::event::{KeyEvent, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    use serde_json::json;

    use super::{
        Action, BrowserPaging, Click, Event, KeyCode, KeyModifiers, Load, Loader, MouseButton,
        MouseEventKind, Rendered, State, TextSelection, TimeStyle, TimelineSource, Viewport,
        action, edit_reply, mouse_click, view,
    };
    use crate::feed::{Interaction, Request};

    #[test]
    fn browser_prefetch_requires_downward_movement_and_waits_to_retry_at_bottom() {
        let mut state = State::new(TimeStyle::Relative);
        state.append_browser_posts(
            (1..=3)
                .map(|id| json!({"id":id.to_string(), "text":"Post"}))
                .collect(),
        );
        let viewport = Viewport {
            width: 35,
            height: 4,
        };
        state.act(Action::Down(1), viewport, false);
        assert!(!BrowserPaging::Ready.should_request(&state, viewport, true));
        state.act(Action::Down(3), viewport, false);
        assert!(!state.at_bottom(viewport));
        assert!(!BrowserPaging::Ready.should_request(&state, viewport, false));
        assert!(BrowserPaging::Ready.should_request(&state, viewport, true));
        assert!(!BrowserPaging::Loading.should_request(&state, viewport, true));
        assert!(!BrowserPaging::RetryAtBottom.should_request(&state, viewport, true));
        state.act(Action::Bottom, viewport, false);
        assert!(BrowserPaging::RetryAtBottom.should_request(&state, viewport, true));
    }

    #[test]
    fn media_shortcuts_independently_update_previews_and_mouse_targets() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.media = Some(Default::default());
        state.complete(
            Load::Initial(None),
            Ok((
                vec![json!({"id": "1", "text": "Media post", "media": [
                    {"type": "photo", "url": "https://pbs.twimg.com/media/photo.jpg", "width": 800, "height": 50},
                    {"type": "video", "url": "https://video.twimg.com/video.mp4", "posterUrl": "https://pbs.twimg.com/media/poster.jpg", "width": 800, "height": 50},
                    {"type": "video", "posterUrl": "https://pbs.twimg.com/media/poster-only.jpg", "width": 800, "height": 50},
                    {"type": "animated_gif", "url": "https://video.twimg.com/gif.mp4", "width": 800, "height": 50}
                ]})],
                None,
            )),
        );
        let mut redraw = |state: &mut State| {
            let mut rendered = Rendered::default();
            terminal
                .draw(|frame| {
                    rendered = view::render(frame, "Timeline", state, TimelineSource::Offline, None)
                })
                .unwrap();
            rendered
        };
        let press = |state: &mut State, rendered: &Rendered, key, modifiers| {
            let input = Event::Key(KeyEvent::new(KeyCode::Char(key), modifiers));
            let action = action(input, rendered.viewport.height).unwrap();
            assert!(state.act(action, rendered.viewport, false).is_none());
        };

        let rendered = redraw(&mut state);
        assert_eq!(rendered.images.len(), 4);
        assert!(rendered.images[1].poster.is_some());

        press(&mut state, &rendered, 'i', KeyModifiers::NONE);
        let rendered = redraw(&mut state);
        assert_eq!(rendered.images.len(), 2);
        let video = &rendered.images[0];
        assert!(video.poster.is_none());
        let (column, row) = (video.area.x, video.area.y);
        assert_eq!(rendered.target(column, row), Some(Click::Video(0)));

        press(&mut state, &rendered, 'V', KeyModifiers::SHIFT);
        let rendered = redraw(&mut state);
        assert!(rendered.images.is_empty());
        assert_eq!(rendered.target(column, row), None);

        press(&mut state, &rendered, 'i', KeyModifiers::NONE);
        let rendered = redraw(&mut state);
        assert_eq!(rendered.images.len(), 1);
        assert!(rendered.images[0].video.is_none());

        press(&mut state, &rendered, 'V', KeyModifiers::SHIFT);
        let rendered = redraw(&mut state);
        assert_eq!(rendered.images.len(), 4);
        let header = terminal.backend().to_string();
        assert!(header.contains("i Images on   V Videos on"));
    }

    #[test]
    fn mouse_selects_wide_text_across_rows_only_on_drag() {
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.complete(
            Load::Initial(None),
            Ok((
                vec![json!({"id":"1", "text":"alpha 你好\nsecond row"})],
                None,
            )),
        );
        let mut selection = TextSelection::default();
        let mut paint = |terminal: &mut Terminal<TestBackend>, selection: &TextSelection| {
            let mut rendered = Rendered::default();
            let mut selected = None;
            terminal
                .draw(|frame| {
                    rendered = view::render(
                        frame,
                        "Offline timeline",
                        &mut state,
                        TimelineSource::Offline,
                        None,
                    );
                    selected = selection.paint(frame.buffer_mut(), &rendered);
                })
                .unwrap();
            (rendered, selected)
        };
        let (rendered, _) = paint(&mut terminal, &selection);
        let mouse = |kind, column, row| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);

        selection.handle_mouse(mouse(down, 7, 4), &rendered);
        selection.handle_mouse(mouse(drag, 9, 3), &rendered);
        selection.handle_mouse(mouse(up, 9, 3), &rendered);
        let (_, selected) = paint(&mut terminal, &selection);
        assert_eq!(selected.as_deref(), Some("你好\nsecond"));
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(8, 3)].bg, Color::LightCyan);
        assert_eq!(buffer[(7, 3)].bg, Color::Reset);

        for _ in 0..2 {
            selection.handle_mouse(mouse(down, 3, 3), &rendered);
            selection.handle_mouse(mouse(up, 3, 3), &rendered);
            let (_, selected) = paint(&mut terminal, &selection);
            assert_eq!(selected, None);
            assert_eq!(terminal.backend().buffer()[(3, 3)].bg, Color::Reset);
        }

        selection.handle_mouse(mouse(down, 3, 3), &rendered);
        selection.handle_mouse(mouse(drag, 3, 3), &rendered);
        selection.handle_mouse(mouse(up, 3, 3), &rendered);
        let (_, selected) = paint(&mut terminal, &selection);
        assert_eq!(selected, None);
    }

    #[test]
    fn reply_input_is_modal_and_sends_only_on_enter() {
        let (requests, incoming) = mpsc::sync_channel(1);
        let (_, results) = mpsc::sync_channel(1);
        let loader = Loader { requests, results };
        let mut state = State::new(TimeStyle::Relative);
        state.complete(Load::Initial(None), Ok((vec![json!({"id":"42"})], None)));
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let edit = |state: &mut State, input| edit_reply(state, &loader, input, None);
        assert_eq!(action(key(KeyCode::Char('c')), 10), Some(Action::Reply));
        state.open_reply();

        edit(&mut state, key(KeyCode::Enter));
        assert!(incoming.try_recv().is_err());
        edit(&mut state, key(KeyCode::Char('q')));
        edit(&mut state, Event::Paste("你好\r\nX".into()));
        edit(&mut state, key(KeyCode::Backspace));
        edit(&mut state, key(KeyCode::Char('!')));
        assert!(incoming.try_recv().is_err());
        edit(&mut state, key(KeyCode::Enter));
        let Request::Interact {
            id,
            interaction: Interaction::Reply(text),
        } = incoming.try_recv().unwrap()
        else {
            panic!("Enter should send a reply request");
        };
        assert_eq!(id, "42");
        assert_eq!(text, "q你好\n!");
        assert!(!edit(&mut state, key(KeyCode::Enter)));
        assert!(incoming.try_recv().is_err());
        state.complete_interaction(
            &id,
            Interaction::Reply(text),
            Err(crate::error::Error::http(403)),
        );
        assert_eq!(state.draft.as_ref().unwrap().text, "q你好\n!");
        edit(&mut state, key(KeyCode::Esc));
        assert!(state.draft.is_none());
    }

    #[test]
    fn reply_editor_accepts_complete_mouse_clicks_for_send_and_cancel() {
        let (requests, incoming) = mpsc::sync_channel(1);
        let (_, results) = mpsc::sync_channel(1);
        let loader = Loader { requests, results };
        let mut state = State::new(TimeStyle::Relative);
        state.complete(Load::Initial(None), Ok((vec![json!({"id":"42"})], None)));
        state.open_reply();
        state.draft.as_mut().unwrap().text = "reply".into();

        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        let mut rendered = Rendered::default();
        terminal
            .draw(|frame| {
                rendered = view::render(frame, "Home", &mut state, TimelineSource::Online, None);
            })
            .unwrap();
        let mouse = |kind, column| {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row: 11,
                modifiers: KeyModifiers::NONE,
            })
        };
        let down = |column| mouse(MouseEventKind::Down(MouseButton::Left), column);
        let up = |column| mouse(MouseEventKind::Up(MouseButton::Left), column);
        let mut pressed = None;

        assert_eq!(mouse_click(&up(2), &rendered, &mut pressed), None);
        assert_eq!(mouse_click(&down(2), &rendered, &mut pressed), None);
        assert_eq!(mouse_click(&up(9), &rendered, &mut pressed), None);
        assert_eq!(mouse_click(&down(2), &rendered, &mut pressed), None);
        let clicked = mouse_click(&up(2), &rendered, &mut pressed);
        assert_eq!(clicked, Some(Click::SendReply));
        assert!(edit_reply(&mut state, &loader, up(2), clicked));
        assert!(
            matches!(incoming.try_recv(), Ok(Request::Interact { id, interaction: Interaction::Reply(text) }) if id == "42" && text == "reply")
        );
        assert!(!edit_reply(
            &mut state,
            &loader,
            up(9),
            Some(Click::CancelReply)
        ));

        state.complete_interaction(
            "42",
            Interaction::Reply("reply".into()),
            Err(crate::error::Error::http(403)),
        );
        assert_eq!(mouse_click(&down(9), &rendered, &mut pressed), None);
        let clicked = mouse_click(&up(9), &rendered, &mut pressed);
        assert_eq!(clicked, Some(Click::CancelReply));
        assert!(edit_reply(&mut state, &loader, up(9), clicked));
        assert!(state.draft.is_none());
        assert!(incoming.try_recv().is_err());
    }
}
