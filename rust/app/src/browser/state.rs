use std::collections::HashSet;

use serde_json::Value;

use crate::{
    error::{Error, Result},
    feed::{Loader, Page},
    local::TimeStyle,
};

use super::view::{self, Viewport};

#[derive(Debug, Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Position {
    pub post: usize,
    pub line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Up(usize),
    Down(usize),
    Top,
    Bottom,
    Refresh,
    WebLogin,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Load {
    Initial(Option<String>),
    Older(String),
    Refresh,
}

impl Load {
    fn cursor(&self) -> Option<&str> {
        match self {
            Self::Initial(cursor) => cursor.as_deref(),
            Self::Older(cursor) => Some(cursor),
            Self::Refresh => None,
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Initial(_) => "Loading timeline…",
            Self::Older(_) => "Loading older posts…",
            Self::Refresh => "Refreshing timeline…",
        }
    }
}

pub(super) struct State {
    pub posts: Vec<Value>,
    pub top: Position,
    pub time: TimeStyle,
    pub pending: Option<Load>,
    pub message: Option<String>,
    pub next: Option<String>,
    ids: HashSet<String>,
    used_cursors: HashSet<String>,
    retry: Option<Load>,
    refresh_armed: bool,
}

impl State {
    pub(super) fn new(time: TimeStyle) -> Self {
        Self {
            posts: Vec::new(),
            top: Position::default(),
            time,
            pending: None,
            message: None,
            next: None,
            ids: HashSet::new(),
            used_cursors: HashSet::new(),
            retry: None,
            refresh_armed: true,
        }
    }

    pub(super) fn start(&mut self, loader: &Loader, load: Load) {
        match loader.requests.try_send(load.cursor().map(str::to_owned)) {
            Ok(()) => {
                self.pending = Some(load);
                self.message = None;
            }
            Err(_) => self.complete(load, Err(Error::api("The timeline loader is unavailable."))),
        }
    }

    pub(super) fn complete(&mut self, load: Load, result: Result<Page>) {
        let (posts, next) = match result {
            Ok(page) => page,
            Err(error) => {
                self.message = Some(error.message);
                self.retry = Some(load);
                return;
            }
        };
        self.retry = None;
        self.message = None;

        match load {
            Load::Initial(cursor) => {
                self.replace(posts, next, cursor);
            }
            Load::Older(cursor) => {
                let more = self.unseen(posts);
                self.posts.extend(more);
                self.used_cursors.insert(cursor);
                self.next =
                    next.filter(|value| !value.is_empty() && !self.used_cursors.contains(value));
            }
            Load::Refresh => {
                if !posts.is_empty()
                    && !self.posts.is_empty()
                    && !posts
                        .iter()
                        .any(|post| post_id(post).is_some_and(|id| self.ids.contains(id)))
                {
                    self.replace(posts, next, None);
                    self.message = Some("Timeline refreshed from the newest page".into());
                } else if self.posts.is_empty() {
                    self.replace(posts, next, None);
                } else {
                    let new = self.unseen(posts);
                    let count = new.len();
                    if self.top != Position::default() {
                        self.top.post += count;
                    }
                    self.posts.splice(..0, new);
                    self.message = Some(if count == 0 {
                        "No new posts".into()
                    } else {
                        format!("{count} new posts")
                    });
                }
            }
        }
    }

    fn replace(&mut self, posts: Vec<Value>, next: Option<String>, consumed: Option<String>) {
        self.ids.clear();
        self.posts = self.unseen(posts);
        self.top = Position::default();
        self.used_cursors.clear();
        self.next = next.filter(|value| !value.is_empty() && consumed.as_ref() != Some(value));
        self.used_cursors.extend(consumed);
    }

    fn unseen(&mut self, posts: Vec<Value>) -> Vec<Value> {
        posts
            .into_iter()
            .filter(|post| post_id(post).is_none_or(|id| self.ids.insert(id.to_owned())))
            .collect()
    }

    pub(super) fn act(&mut self, action: Action, viewport: Viewport, online: bool) -> Option<Load> {
        let at_top = self.top == Position::default();
        let mut load = None;
        match action {
            Action::Up(lines) => {
                self.move_up(lines, viewport.width);
                if at_top && self.refresh_armed && self.retry.is_none() {
                    load = Some(Load::Refresh);
                    if online && self.pending.is_none() {
                        self.refresh_armed = false;
                    }
                }
            }
            Action::Down(lines) => {
                let bottom = self.bottom(viewport);
                self.move_down(lines, viewport.width, bottom);
                if self.top == bottom {
                    load = self.next.clone().map(Load::Older);
                }
            }
            Action::Top => self.top = Position::default(),
            Action::Bottom => {
                self.top = self.bottom(viewport);
                load = self.next.clone().map(Load::Older);
            }
            Action::Refresh if online && self.pending.is_none() => {
                load = Some(self.retry.take().unwrap_or(Load::Refresh));
            }
            Action::Refresh | Action::WebLogin | Action::Quit => {}
        }

        if self.top != Position::default() {
            self.refresh_armed = true;
        }
        if online && self.pending.is_none() {
            load
        } else {
            None
        }
    }

    pub(super) fn clamp_top(&mut self, viewport: Viewport) {
        let Some(post) = self.posts.get(self.top.post) else {
            self.top = Position::default();
            return;
        };
        self.top.line = self
            .top
            .line
            .min(view::rows(post, viewport.width, self.time).len() - 1);
        self.top = self.top.min(self.bottom(viewport));
    }

    fn bottom(&self, viewport: Viewport) -> Position {
        let mut remaining = viewport.height.max(1);
        for (index, post) in self.posts.iter().enumerate().rev() {
            let height = view::rows(post, viewport.width, self.time).len();
            if height >= remaining {
                return Position {
                    post: index,
                    line: height - remaining,
                };
            }
            remaining -= height;
        }
        Position::default()
    }

    fn move_up(&mut self, lines: usize, width: usize) {
        let mut remaining = lines;
        while remaining > 0 && self.top != Position::default() {
            let from_post = self.top.line.min(remaining);
            self.top.line -= from_post;
            remaining -= from_post;
            if remaining > 0 && self.top.post > 0 {
                self.top.post -= 1;
                self.top.line = view::rows(&self.posts[self.top.post], width, self.time).len() - 1;
                remaining -= 1;
            }
        }
    }

    fn move_down(&mut self, lines: usize, width: usize, bottom: Position) {
        let mut remaining = lines;
        while remaining > 0 && self.top < bottom {
            let end = if self.top.post == bottom.post {
                bottom.line
            } else {
                view::rows(&self.posts[self.top.post], width, self.time).len() - 1
            };
            let from_post = (end - self.top.line).min(remaining);
            self.top.line += from_post;
            remaining -= from_post;
            if remaining > 0 && self.top.post < bottom.post {
                self.top.post += 1;
                self.top.line = 0;
                remaining -= 1;
            }
        }
    }
}

fn post_id(post: &Value) -> Option<&str> {
    post["id"].as_str().filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Action, Error, Load, Position, State, TimeStyle, Viewport, post_id};

    const VIEW: Viewport = Viewport {
        width: 30,
        height: 4,
    };

    fn post(id: &str) -> Value {
        json!({"id": id, "text": "A short post", "author": {"screenName": "test"}})
    }

    fn ids(state: &State) -> Vec<&str> {
        state.posts.iter().filter_map(post_id).collect()
    }

    #[test]
    fn scrolling_loads_older_posts_once_and_keeps_the_preceding_rows() {
        let mut state = State::new(TimeStyle::Relative);
        state.complete(
            Load::Initial(None),
            Ok((vec![post("5"), post("4")], Some("a".into()))),
        );
        assert_eq!(state.act(Action::Down(1), VIEW, true), None);
        let load = state.act(Action::Down(100), VIEW, true).unwrap();
        assert_eq!(load, Load::Older("a".into()));
        let anchor = state.top;

        state.pending = Some(load);
        assert_eq!(state.act(Action::Down(100), VIEW, true), None);
        let load = state.pending.take().unwrap();
        state.complete(load, Ok((vec![post("4"), post("3")], Some("b".into()))));
        assert_eq!(ids(&state), ["5", "4", "3"]);
        assert_eq!(state.top, anchor);

        let load = state.act(Action::Bottom, VIEW, true).unwrap();
        assert_eq!(load, Load::Older("b".into()));
        state.complete(load, Ok((vec![post("2")], Some("a".into()))));
        assert_eq!(ids(&state), ["5", "4", "3", "2"]);
        assert_eq!(state.act(Action::Bottom, VIEW, true), None);
    }

    #[test]
    fn new_posts_preserve_the_view_when_the_reader_moves_during_refresh() {
        let mut state = State::new(TimeStyle::Relative);
        state.complete(
            Load::Initial(None),
            Ok((vec![post("5"), post("4")], Some("a".into()))),
        );
        let refresh = state.act(Action::Up(1), VIEW, true).unwrap();
        assert_eq!(refresh, Load::Refresh);
        assert_eq!(state.act(Action::Up(1), VIEW, true), None);

        state.pending = Some(refresh);
        state.act(Action::Down(2), VIEW, true);
        let anchored = state.top;
        let refresh = state.pending.take().unwrap();
        state.complete(
            refresh,
            Ok((vec![post("6"), post("5")], Some("new".into()))),
        );

        assert_eq!(ids(&state), ["6", "5", "4"]);
        assert_eq!(
            state.top,
            Position {
                post: anchored.post + 1,
                line: anchored.line
            }
        );
        assert_eq!(state.next.as_deref(), Some("a"));
        state.act(Action::Top, VIEW, true);
        assert_eq!(state.act(Action::Up(1), VIEW, true), Some(Load::Refresh));
    }

    #[test]
    fn a_disconnected_refresh_restarts_the_cursor_chain() {
        let mut state = State::new(TimeStyle::Relative);
        state.complete(
            Load::Initial(Some("old-start".into())),
            Ok((vec![post("4")], Some("old-tail".into()))),
        );
        state.complete(
            Load::Refresh,
            Ok((vec![post("9"), post("8")], Some("new-tail".into()))),
        );
        assert_eq!(ids(&state), ["9", "8"]);
        assert_eq!(state.top, Position::default());
        assert_eq!(
            state.act(Action::Bottom, VIEW, true),
            Some(Load::Older("new-tail".into()))
        );
    }

    #[test]
    fn a_failed_page_retries_the_same_cursor() {
        let mut state = State::new(TimeStyle::Relative);
        state.complete(Load::Initial(None), Ok((vec![post("5")], Some("a".into()))));
        state.complete(Load::Older("a".into()), Err(Error::api("Fixture failure")));
        assert_eq!(ids(&state), ["5"]);
        assert_eq!(state.next.as_deref(), Some("a"));
        assert_eq!(
            state.act(Action::Refresh, VIEW, true),
            Some(Load::Older("a".into()))
        );
    }
}
