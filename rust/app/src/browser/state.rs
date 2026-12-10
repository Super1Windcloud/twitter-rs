use std::collections::HashSet;

use serde_json::{Value, json};

use crate::{
    client::{Reaction, item_id},
    error::{Error, Result},
    feed::{Interaction, Loader, Page, Request},
    local::TimeStyle,
    text::tweet_weighted_length,
};

use super::{
    images::MediaVisibility,
    view::{self, Viewport},
};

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
    PreviousPost,
    NextPost,
    Refresh,
    WebLogin,
    ToggleImages,
    ToggleVideos,
    React(Reaction),
    Reply,
    Quit,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Load {
    Initial(Option<String>),
    Older(String),
    Prefetch(String),
    Refresh,
}

impl Load {
    fn cursor(&self) -> Option<&str> {
        match self {
            Self::Initial(cursor) => cursor.as_deref(),
            Self::Older(cursor) | Self::Prefetch(cursor) => Some(cursor),
            Self::Refresh => None,
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Initial(_) => "Loading timeline…",
            Self::Older(_) | Self::Prefetch(_) => "Loading older posts…",
            Self::Refresh => "Refreshing timeline…",
        }
    }
}

pub(super) const REPLY_LIMIT: usize = 280;

pub(super) struct Draft {
    id: String,
    pub author: String,
    pub text: String,
}

pub(super) struct State {
    pub posts: Vec<Value>,
    pub top: Position,
    pub selected: usize,
    pub time: TimeStyle,
    pub media: Option<MediaVisibility>,
    pub pending: Option<Load>,
    pub writing: Option<&'static str>,
    pub draft: Option<Draft>,
    pub message: Option<String>,
    pub next: Option<String>,
    ids: HashSet<String>,
    used_cursors: HashSet<String>,
    retry: Option<Load>,
    deferred_refresh: bool,
    refresh_armed: bool,
}

impl State {
    pub(super) fn new(time: TimeStyle) -> Self {
        Self {
            posts: Vec::new(),
            top: Position::default(),
            selected: 0,
            time,
            media: None,
            pending: None,
            writing: None,
            draft: None,
            message: None,
            next: None,
            ids: HashSet::new(),
            used_cursors: HashSet::new(),
            retry: None,
            deferred_refresh: false,
            refresh_armed: true,
        }
    }

    pub(super) fn start(&mut self, loader: &Loader, load: Load) {
        match loader
            .requests
            .try_send(Request::Page(load.cursor().map(str::to_owned)))
        {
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
            Load::Older(cursor) | Load::Prefetch(cursor) => {
                self.append_posts(posts);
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
                    self.refresh_engagement(&posts);
                    let new = self.unseen(posts);
                    let count = new.len();
                    if self.top != Position::default() {
                        self.top.post += count;
                    }
                    if self.selected != 0 || self.top != Position::default() {
                        self.selected += count;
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
        self.selected = 0;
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

    pub(super) fn append_posts(&mut self, posts: Vec<Value>) -> usize {
        let more = self.unseen(posts);
        let count = more.len();
        self.posts.extend(more);
        count
    }

    pub(super) fn append_browser_posts(&mut self, mut posts: Vec<Value>) -> usize {
        // A shared tab can discover more assets and counts after the first import.
        for update in &mut posts {
            let Some(id) = post_id(update).filter(|id| self.ids.contains(*id)) else {
                continue;
            };
            let Some(post) = self.posts.iter_mut().find(|post| post_id(post) == Some(id)) else {
                continue;
            };
            if post["author"]["profileImageUrl"].is_null()
                && update["author"]["profileImageUrl"].is_string()
            {
                post["author"]["profileImageUrl"] = update["author"]["profileImageUrl"].take();
            }
            if update["author"]["name"].is_string() {
                post["author"]["name"] = update["author"]["name"].take();
            }
            for field in ["socialContext", "quotedTweet"] {
                if !update[field].is_null() {
                    post[field] = update[field].take();
                }
            }
            if let Some(incoming) = update["metrics"].as_object_mut() {
                if post["metrics"].is_null() {
                    post["metrics"] = json!({});
                }
                if let Some(current) = post["metrics"].as_object_mut() {
                    for (exact, display) in [
                        ("likes", "likesDisplay"),
                        ("replies", "repliesDisplay"),
                        ("retweets", "retweetsDisplay"),
                        ("views", "viewsDisplay"),
                    ] {
                        if let Some(count) = incoming.remove(exact) {
                            current.remove(display);
                            current.insert(exact.to_owned(), count);
                        } else if let Some(label) = incoming.remove(display) {
                            current.remove(exact);
                            current.insert(display.to_owned(), label);
                        }
                    }
                }
            }
            if update["media"]
                .as_array()
                .is_some_and(|media| media.iter().any(|item| item["type"] == "video"))
            {
                post["media"] = update["media"].take();
            }
        }
        self.append_posts(posts)
    }

    pub(super) fn at_bottom(&self, viewport: Viewport) -> bool {
        self.top == self.bottom(viewport)
    }

    pub(super) fn near_bottom(&self, viewport: Viewport) -> bool {
        viewport.height > 0
            && self.top
                >= self.bottom(Viewport {
                    height: viewport.height.saturating_mul(2),
                    ..viewport
                })
    }

    pub(super) fn can_interact(&self) -> bool {
        self.writing.is_none() && matches!(self.pending, None | Some(Load::Prefetch(_)))
    }

    pub(super) fn take_deferred_refresh(&mut self) -> Option<Load> {
        if self.deferred_refresh && self.pending.is_none() && self.writing.is_none() {
            self.deferred_refresh = false;
            Some(Load::Refresh)
        } else {
            None
        }
    }

    fn refresh_engagement(&mut self, fresh: &[Value]) {
        for update in fresh {
            let Some(id) = post_id(update) else { continue };
            let Some(post) = self.posts.iter_mut().find(|post| post_id(post) == Some(id)) else {
                continue;
            };
            for field in ["liked", "bookmarked"] {
                if let Some(active) = update[field].as_bool() {
                    post[field] = json!(active);
                }
            }
            if update["metrics"].is_object() {
                post["metrics"] = update["metrics"].clone();
            }
        }
    }

    fn target(&self) -> Result<(&Value, &str)> {
        let post = self
            .posts
            .get(self.selected)
            .ok_or_else(|| Error::input("Select a post first."))?;
        Ok((post, item_id(post)?))
    }

    pub(super) fn open_reply(&mut self) {
        match self.target() {
            Ok((post, id)) => {
                self.draft = Some(Draft {
                    id: id.to_owned(),
                    author: post["author"]["screenName"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    text: String::new(),
                });
                self.message = None;
            }
            Err(error) => self.message = Some(error.message),
        }
    }

    pub(super) fn cancel_reply(&mut self) {
        self.draft = None;
        self.message = None;
    }

    pub(super) fn react(&mut self, loader: &Loader, reaction: Reaction) {
        let (id, reaction) = match self.target() {
            Ok((post, id)) => {
                let reaction = match reaction {
                    Reaction::Like if post["liked"] == true => Reaction::Unlike,
                    Reaction::Bookmark if post["bookmarked"] == true => Reaction::Unbookmark,
                    other => other,
                };
                (id.to_owned(), reaction)
            }
            Err(error) => {
                self.message = Some(error.message);
                return;
            }
        };
        self.start_interaction(loader, id, Interaction::React(reaction));
    }

    pub(super) fn submit_reply(&mut self, loader: &Loader) {
        let Some(draft) = &self.draft else { return };
        let body = draft.text.trim();
        if body.is_empty() {
            self.message = Some("Enter a reply before posting.".into());
        } else if tweet_weighted_length(body) > REPLY_LIMIT {
            self.message = Some(format!(
                "Replies can use up to {REPLY_LIMIT} weighted characters."
            ));
        } else {
            self.start_interaction(
                loader,
                draft.id.clone(),
                Interaction::Reply(body.to_owned()),
            );
        }
    }

    fn start_interaction(&mut self, loader: &Loader, id: String, interaction: Interaction) {
        if !self.can_interact() {
            return;
        }
        let label = match interaction {
            Interaction::React(_) => "Saving change…",
            Interaction::Reply(_) => "Posting reply…",
        };
        match loader
            .requests
            .try_send(Request::Interact { id, interaction })
        {
            Ok(()) => {
                self.writing = Some(label);
                self.message = None;
            }
            Err(_) => self.message = Some("The timeline loader is unavailable.".into()),
        }
    }

    pub(super) fn complete_interaction(
        &mut self,
        id: &str,
        interaction: Interaction,
        result: Result<()>,
    ) {
        self.writing = None;
        if let Err(error) = result {
            self.message = Some(error.message);
            return;
        }
        let message = match interaction {
            Interaction::React(reaction) => {
                let (field, metric, active, message) = match reaction {
                    Reaction::Like => ("liked", "likes", true, "Liked"),
                    Reaction::Unlike => ("liked", "likes", false, "Like removed"),
                    Reaction::Bookmark => ("bookmarked", "bookmarks", true, "Bookmarked"),
                    Reaction::Unbookmark => ("bookmarked", "bookmarks", false, "Bookmark removed"),
                };
                if let Some(post) = self.posts.iter_mut().find(|post| post_id(post) == Some(id)) {
                    if post[field].as_bool() == Some(!active) {
                        adjust_count(post, metric, if active { 1 } else { -1 });
                    }
                    post[field] = json!(active);
                }
                message
            }
            Interaction::Reply(_) => {
                self.draft = None;
                if let Some(post) = self.posts.iter_mut().find(|post| post_id(post) == Some(id)) {
                    adjust_count(post, "replies", 1);
                }
                "Reply posted"
            }
        };
        self.message = Some(message.into());
    }

    pub(super) fn act(&mut self, action: Action, viewport: Viewport, online: bool) -> Option<Load> {
        let can_load = online && self.pending.is_none() && self.writing.is_none();
        let previous_top = self.top;
        let at_top = previous_top == Position::default();
        let mut load = None;
        match action {
            Action::Up(lines) => {
                self.move_up(lines, viewport.width);
                if at_top && self.refresh_armed && self.retry.is_none() {
                    load = Some(Load::Refresh);
                    if can_load {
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
            Action::Top => {
                self.top = Position::default();
                self.selected = 0;
            }
            Action::Bottom => {
                self.top = self.bottom(viewport);
                self.selected = self.posts.len().saturating_sub(1);
                load = self.next.clone().map(Load::Older);
            }
            Action::PreviousPost | Action::NextPost if !self.posts.is_empty() => {
                let index = if action == Action::PreviousPost {
                    self.selected.saturating_sub(1)
                } else {
                    (self.selected + 1).min(self.posts.len() - 1)
                };
                if index != self.selected {
                    self.selected = index;
                    self.clamp_top(viewport);
                }
            }
            Action::Refresh if can_load => {
                load = Some(self.retry.take().unwrap_or(Load::Refresh));
            }
            Action::Refresh if matches!(self.pending, Some(Load::Prefetch(_))) => {
                self.deferred_refresh = true;
            }
            Action::ToggleImages => {
                if let Some(media) = &mut self.media {
                    media.images = !media.images;
                }
            }
            Action::ToggleVideos => {
                if let Some(media) = &mut self.media {
                    media.videos = !media.videos;
                }
            }
            _ => {}
        }

        if matches!(action, Action::Up(_) | Action::Down(_)) && self.top != previous_top {
            self.selected = self.top.post;
        }
        if self.top != Position::default() {
            self.refresh_armed = true;
        }
        if can_load
            && load.is_none()
            && self.retry.is_none()
            && matches!(action, Action::Down(_) | Action::NextPost)
            && self.top > previous_top
            && self.near_bottom(viewport)
        {
            load = self.next.clone().map(Load::Prefetch);
        }
        if can_load { load } else { None }
    }

    pub(super) fn clamp_top(&mut self, viewport: Viewport) {
        let Some(post) = self.posts.get(self.top.post) else {
            self.top = Position::default();
            return;
        };
        self.top.line = self
            .top
            .line
            .min(self.post_rows(post, viewport.width).len() - 1);
        let bottom = self.bottom(viewport);
        self.top = self.top.min(bottom);
        if self.selected < self.top.post || self.selected_below_viewport(viewport) {
            self.top = Position {
                post: self.selected,
                line: 0,
            }
            .min(bottom);
        }
    }

    fn selected_below_viewport(&self, viewport: Viewport) -> bool {
        let Some(preceding) = self.posts.get(self.top.post..self.selected) else {
            return false;
        };
        let mut rows = 0;
        for post in preceding {
            rows += self.post_rows(post, viewport.width).len();
            if rows.saturating_sub(self.top.line) >= viewport.height {
                return true;
            }
        }
        false
    }

    fn bottom(&self, viewport: Viewport) -> Position {
        let mut remaining = viewport.height.max(1);
        for (index, post) in self.posts.iter().enumerate().rev() {
            let height = self.post_rows(post, viewport.width).len();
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
                self.top.line = self.post_rows(&self.posts[self.top.post], width).len() - 1;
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
                self.post_rows(&self.posts[self.top.post], width).len() - 1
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

    pub(super) fn post_rows<'a>(&self, post: &'a Value, width: usize) -> view::PostRows<'a> {
        view::rows(post, width, self.time, self.media)
    }
}

fn adjust_count(post: &mut Value, metric: &str, delta: i64) {
    if let Some(count) = post["metrics"][metric].as_i64() {
        post["metrics"][metric] = json!(count.saturating_add(delta).max(0));
    }
}

fn post_id(post: &Value) -> Option<&str> {
    post["id"].as_str().filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use serde_json::{Value, json};

    use super::{
        Action, Error, Interaction, Load, Loader, Position, Reaction, Request, State, TimeStyle,
        Viewport, post_id,
    };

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
    fn sharing_a_browser_post_again_fills_in_missing_assets_without_duplication() {
        let mut state = State::new(TimeStyle::Relative);
        state.append_browser_posts(vec![post("5"), post("4")]);
        let mut updated = post("5");
        let media = json!([{"type":"video", "url":"https://video.twimg.com/example.mp4"}]);
        let avatar = "https://pbs.twimg.com/profile_images/123/avatar.jpg";
        updated["media"] = media.clone();
        updated["author"]["profileImageUrl"] = avatar.into();
        updated["metrics"] = json!({"likes":1234});
        assert_eq!(state.append_browser_posts(vec![updated]), 0);
        assert_eq!(ids(&state), ["5", "4"]);
        assert_eq!(state.posts[0]["media"], media);
        assert_eq!(state.posts[0]["author"]["profileImageUrl"], avatar);
        assert_eq!(state.posts[0]["metrics"]["likes"], 1234);
    }

    #[test]
    fn scrolling_prefetches_older_posts_once_without_moving_the_view() {
        let mut state = State::new(TimeStyle::Relative);
        state.complete(
            Load::Initial(None),
            Ok((vec![post("6"), post("5"), post("4")], Some("a".into()))),
        );
        assert_eq!(state.act(Action::Down(1), VIEW, true), None);
        let load = state.act(Action::Down(3), VIEW, true).unwrap();
        assert_eq!(load, Load::Prefetch("a".into()));
        assert!(!state.at_bottom(VIEW));

        state.pending = Some(load);
        assert!(state.can_interact());
        assert_eq!(state.act(Action::Down(1), VIEW, true), None);
        let anchor = state.top;
        assert_eq!(state.act(Action::Refresh, VIEW, true), None);
        assert_eq!(state.take_deferred_refresh(), None);
        let load = state.pending.take().unwrap();
        state.complete(load, Ok((vec![post("4"), post("3")], Some("b".into()))));
        assert_eq!(ids(&state), ["6", "5", "4", "3"]);
        assert_eq!(state.top, anchor);
        assert_eq!(state.take_deferred_refresh(), Some(Load::Refresh));

        let load = state.act(Action::Bottom, VIEW, true).unwrap();
        assert_eq!(load, Load::Older("b".into()));
        state.complete(load, Ok((vec![post("2")], Some("a".into()))));
        assert_eq!(ids(&state), ["6", "5", "4", "3", "2"]);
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

    #[test]
    fn actions_apply_to_the_selected_post_only_after_confirmation() {
        let (requests, incoming) = mpsc::sync_channel(1);
        let (_, results) = mpsc::sync_channel(1);
        let loader = Loader { requests, results };
        let mut state = State::new(TimeStyle::Relative);
        let mut target = post("4");
        target["liked"] = json!(true);
        target["metrics"] = json!({"likes": 3, "bookmarks": 3});
        state.complete(Load::Initial(None), Ok((vec![post("5"), target], None)));
        state.act(Action::NextPost, VIEW, true);
        state.react(&loader, Reaction::Like);
        assert!(
            matches!(incoming.try_recv(), Ok(Request::Interact { id, interaction: Interaction::React(Reaction::Unlike) }) if id == "4")
        );
        assert_eq!(state.posts[1]["liked"], true);
        assert_eq!(state.act(Action::Refresh, VIEW, true), None);
        state.act(Action::Top, VIEW, true);
        state.complete_interaction("4", Interaction::React(Reaction::Unlike), Ok(()));
        assert!(state.posts[0]["liked"].is_null());
        assert_eq!(state.posts[1]["liked"], false);
        assert_eq!(state.posts[1]["metrics"]["likes"], 2);

        state.act(Action::NextPost, VIEW, true);
        state.react(&loader, Reaction::Bookmark);
        assert!(
            matches!(incoming.try_recv(), Ok(Request::Interact { id, interaction: Interaction::React(Reaction::Bookmark) }) if id == "4")
        );
        state.complete_interaction(
            "4",
            Interaction::React(Reaction::Bookmark),
            Err(Error::http(429)),
        );
        assert!(state.posts[1]["bookmarked"].is_null());
        state.react(&loader, Reaction::Bookmark);
        assert!(
            matches!(incoming.try_recv(), Ok(Request::Interact { id, interaction: Interaction::React(Reaction::Bookmark) }) if id == "4")
        );
        state.complete_interaction("4", Interaction::React(Reaction::Bookmark), Ok(()));
        assert_eq!(state.posts[1]["bookmarked"], true);
        assert_eq!(state.posts[1]["metrics"]["bookmarks"], 3);
        state.react(&loader, Reaction::Bookmark);
        assert!(
            matches!(incoming.try_recv(), Ok(Request::Interact { id, interaction: Interaction::React(Reaction::Unbookmark) }) if id == "4")
        );
    }
}
