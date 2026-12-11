use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use reqwest::Url;
use serde_json::Value;

use crate::{
    client::Reaction,
    local::{TimeStyle, format_time},
    output::{terminal, text},
    text::tweet_weighted_length,
};

use super::{
    images::{
        ImageKind, ImageRows, MAX_PREFETCH_IMAGES, MediaVisibility, Preview, avatar_url, previews,
    },
    state::{Action, Draft, REPLY_LIMIT, State},
};

const AVATAR_WIDTH: u16 = 4;
const AVATAR_HEIGHT: u16 = 2;
const AVATAR_INDENT: u16 = AVATAR_WIDTH + 1;
const AVATAR_MIN_WIDTH: usize = 24;

#[derive(Clone, Copy, Default)]
pub(super) struct Viewport {
    pub width: usize,
    pub height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Click {
    Post {
        index: usize,
        action: Option<Action>,
    },
    Video(usize),
    SendReply,
    CancelReply,
}

#[derive(Default)]
pub(super) struct Rendered {
    pub viewport: Viewport,
    pub text_area: Rect,
    pub images: Vec<ImageRows>,
    pub upcoming_images: Vec<Url>,
    hits: Vec<(Rect, Click)>,
    indented_text: Vec<Rect>,
}

impl Rendered {
    pub(super) fn text_left(&self, row: u16) -> u16 {
        self.indented_text
            .iter()
            .find(|area| (area.top()..area.bottom()).contains(&row))
            .map_or(self.text_area.x, |area| area.x)
    }

    pub fn target(&self, column: u16, row: u16) -> Option<Click> {
        let position = Position::new(column, row);
        if let Some(index) = self
            .images
            .iter()
            .position(|preview| preview.video.is_some() && preview.area.contains(position))
        {
            return Some(Click::Video(index));
        }
        self.hits
            .iter()
            .find_map(|(area, target)| area.contains(position).then_some(*target))
    }

    fn image_row(&mut self, area: Rect, post: usize, preview: Preview<'_>, row: u16, height: u16) {
        if let Some(last) = self.images.last_mut()
            && last.kind == ImageKind::Media
            && last.post == post
            && last.poster.as_deref() == preview.poster
            && last.video.as_deref() == preview.video
            && last.area.bottom() == area.y
            && last.row + last.area.height == row
        {
            last.area.height += 1;
        } else {
            self.images.push(ImageRows {
                kind: ImageKind::Media,
                poster: preview.poster.map(str::to_owned),
                video: preview.video.map(str::to_owned),
                post,
                row,
                area: Rect::new(area.x, area.y, preview.columns(area.width), 1),
                height,
            });
        }
    }

    fn buttons(
        &mut self,
        area: Rect,
        buttons: &[(&'static str, Click)],
        enabled: bool,
    ) -> Line<'static> {
        let mut line = Line::default();
        let style = if enabled {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        for (index, &(label, target)) in buttons.iter().enumerate() {
            let gap = u16::from(index > 0);
            let offset = line.width() as u16 + gap;
            let span = Span::styled(label, style);
            let width = span.width() as u16;
            if area.height == 0 || offset + width > area.width {
                break;
            }
            if enabled {
                self.hits
                    .push((Rect::new(area.x + offset, area.y, width, 1), target));
            }
            if gap > 0 {
                line.push_span(" ");
            }
            line.push_span(span);
        }
        line
    }
}

enum PostRow<'a> {
    Text(Line<'static>),
    Image {
        preview: Preview<'a>,
        row: u16,
        height: u16,
    },
    Engagement,
    Gap,
}

pub(super) struct PostRows<'a> {
    avatar: Option<Url>,
    lines: Vec<PostRow<'a>>,
}

impl PostRows<'_> {
    pub(super) fn len(&self) -> usize {
        self.lines.len()
    }

    fn upcoming_images(&self, start: usize, end: usize) -> impl Iterator<Item = Url> {
        self.avatar
            .iter()
            .filter(move |_| start < usize::from(AVATAR_HEIGHT))
            .cloned()
            .chain(
                self.lines[start..end]
                    .iter()
                    .enumerate()
                    .filter_map(|(index, row)| {
                        let PostRow::Image { preview, row, .. } = row else {
                            return None;
                        };
                        if index == 0 || *row == 0 {
                            preview.poster.and_then(|url| ImageKind::Media.url(url))
                        } else {
                            None
                        }
                    }),
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TimelineSource {
    Offline,
    Online,
    Browser,
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    title: &str,
    state: &mut State,
    source: TimelineSource,
    login_url: Option<&str>,
) -> Rendered {
    let online = source == TimelineSource::Online;
    let [header, content, editor, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(if state.draft.is_some() { 4 } else { 0 }),
        Constraint::Length(if online && state.draft.is_none() {
            3
        } else {
            2
        }),
    ])
    .areas(frame.area());
    let margin = Margin::new(2, 0);
    let area = content.inner(margin);
    let viewport = Viewport {
        width: usize::from(area.width).max(1),
        height: usize::from(area.height),
    };
    let mut rendered = Rendered {
        viewport,
        ..Rendered::default()
    };
    state.clamp_top(viewport);

    let count = state.posts.len();
    let mut heading = vec![Line::from(vec![
        Span::styled(
            title,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("   {count} loaded"),
            Style::default().fg(Color::DarkGray),
        ),
    ])];
    if let Some(media) = state.media
        && state.draft.is_none()
        && login_url.is_none()
    {
        let images = if media.images { "on" } else { "off" };
        let videos = if media.videos { "on" } else { "off" };
        heading.push(Line::styled(
            format!("i Images {images}   V Videos {videos}"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    frame.render_widget(Paragraph::new(heading), header.inner(margin));

    let mut visible = Vec::with_capacity(viewport.height);
    let mut ahead = if area.width > 0
        && state.media.is_some_and(|media| media.images)
        && state.draft.is_none()
        && login_url.is_none()
    {
        viewport.height
    } else {
        0
    };
    let selecting = online && state.draft.is_none() && login_url.is_none();
    let actions_enabled = selecting && state.can_interact();
    for (index, post) in state.posts.iter().enumerate().skip(state.top.post) {
        let skip = if index == state.top.post {
            state.top.line
        } else {
            0
        };
        let post_rows = state.post_rows(post, viewport.width);
        let available = viewport.height - visible.len();
        let start = skip + available;
        let rows_ahead = post_rows.len().saturating_sub(start).min(ahead);
        if rows_ahead > 0 {
            ahead -= rows_ahead;
            for url in post_rows.upcoming_images(start, start + rows_ahead) {
                if !rendered.upcoming_images.contains(&url) {
                    rendered.upcoming_images.push(url);
                }
                if rendered.upcoming_images.len() == MAX_PREFETCH_IMAGES {
                    ahead = 0;
                    break;
                }
            }
        }
        if available == 0 {
            if ahead == 0 {
                break;
            }
            continue;
        }
        let indent = if let Some(avatar) = post_rows.avatar {
            let y = area.y + visible.len() as u16;
            let visible_rows = post_rows.lines.len().saturating_sub(skip).min(available);
            rendered.indented_text.push(Rect::new(
                area.x + AVATAR_INDENT,
                y,
                area.width - AVATAR_INDENT,
                visible_rows as u16,
            ));
            let height = usize::from(AVATAR_HEIGHT)
                .saturating_sub(skip)
                .min(available);
            if height > 0 {
                rendered.images.push(ImageRows {
                    kind: ImageKind::Avatar,
                    poster: Some(avatar.into()),
                    video: None,
                    post: index,
                    row: skip as u16,
                    area: Rect::new(area.x, y, AVATAR_WIDTH, height as u16),
                    height: AVATAR_HEIGHT,
                });
            }
            AVATAR_INDENT
        } else {
            0
        };
        for row in post_rows.lines.into_iter().skip(skip).take(available) {
            let area = Rect::new(area.x, area.y + visible.len() as u16, area.width, 1);
            let text_area = Rect::new(area.x + indent, area.y, area.width - indent, 1);
            let mut line = match row {
                PostRow::Text(line) => line,
                PostRow::Image {
                    preview,
                    row,
                    height,
                } => {
                    rendered.image_row(text_area, index, preview, row, height);
                    Line::default()
                }
                PostRow::Engagement if online => {
                    let buttons = post_buttons(post, index, text_area.width);
                    let mut line = rendered.buttons(text_area, &buttons, actions_enabled);
                    line.push_span("   ");
                    line.push_span(metrics(post, false));
                    line
                }
                PostRow::Engagement => Line::from(metrics(post, state.media.is_some())),
                PostRow::Gap => {
                    visible.push(Line::default());
                    continue;
                }
            };
            if indent > 0 && !line.spans.is_empty() {
                line.spans
                    .insert(0, Span::raw(" ".repeat(usize::from(indent))));
            }
            if selecting {
                rendered.hits.push((
                    area,
                    Click::Post {
                        index,
                        action: None,
                    },
                ));
            }
            if online
                && index == state.selected
                && area.width > 0
                && let Some(cell) = frame.buffer_mut().cell_mut((content.x, area.y))
            {
                cell.set_char('│').set_fg(Color::Cyan);
            }
            visible.push(line);
        }
        if visible.len() == viewport.height && ahead == 0 {
            break;
        }
    }
    if state.draft.is_none() && login_url.is_none() {
        rendered.text_area = Rect::new(area.x, area.y, area.width, visible.len() as u16);
    }
    frame.render_widget(Paragraph::new(visible), area);
    if let Some(draft) = &state.draft {
        render_reply(frame, editor.inner(margin), draft);
    }
    render_footer(
        frame,
        footer.inner(margin),
        state,
        source,
        login_url,
        &mut rendered,
    );
    rendered
}

fn post_buttons(post: &Value, index: usize, width: u16) -> [(&'static str, Click); 3] {
    let liked = post["liked"] == true;
    let bookmarked = post["bookmarked"] == true;
    let labels = [
        if liked { "[Unlike]" } else { "[Like]" },
        if bookmarked {
            "[Unbookmark]"
        } else {
            "[Bookmark]"
        },
        "[Reply]",
    ];
    let labels = if labels.iter().map(|label| label.len()).sum::<usize>() + 2 <= usize::from(width)
    {
        labels
    } else {
        [
            if liked { "[♥]" } else { "[♡]" },
            if bookmarked { "[◆]" } else { "[◇]" },
            "[↩]",
        ]
    };
    let actions = [
        Action::React(Reaction::Like),
        Action::React(Reaction::Bookmark),
        Action::Reply,
    ];
    std::array::from_fn(|position| {
        (
            labels[position],
            Click::Post {
                index,
                action: Some(actions[position]),
            },
        )
    })
}

fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &State,
    source: TimelineSource,
    login_url: Option<&str>,
    rendered: &mut Rendered,
) {
    let muted = Style::default().fg(Color::DarkGray);
    let status = if let Some(url) = login_url {
        Span::styled(url, Style::default().fg(Color::Cyan))
    } else if let Some(label) = state.writing {
        Span::styled(label, Style::default().fg(Color::Cyan))
    } else if let Some(load) = &state.pending {
        Span::styled(load.label(), Style::default().fg(Color::Cyan))
    } else if let Some(message) = &state.message {
        Span::styled(one_line(message), Style::default().fg(Color::Yellow))
    } else if state.posts.is_empty() && state.next.is_some() {
        Span::styled("No posts on this page · ↓ to continue", muted)
    } else if state.posts.is_empty() {
        Span::styled("No posts to display", muted)
    } else if rendered
        .images
        .iter()
        .any(|preview| preview.video.is_some())
    {
        Span::styled(
            "v Play/stop video   Click video to play   Ctrl+Y Copy",
            muted,
        )
    } else if source == TimelineSource::Online && state.next.is_none() {
        Span::styled("End of timeline", muted)
    } else {
        Span::styled("Drag to select text   Ctrl+Y Copy", muted)
    };
    let mut lines = vec![Line::from(status)];
    let controls: &[&str] = if login_url.is_some() {
        &["Complete web sign-in in your browser   q Quit"]
    } else if state.draft.is_some() {
        let buttons_area =
            area.intersection(Rect::new(area.x, area.y.saturating_add(1), area.width, 1));
        let mut buttons = rendered.buttons(
            buttons_area,
            &[
                ("[Send]", Click::SendReply),
                ("[Cancel]", Click::CancelReply),
            ],
            state.writing.is_none(),
        );
        buttons.push_span(Span::styled(
            "   Enter Send   Esc Cancel   Alt+Enter New line",
            muted,
        ));
        lines.push(buttons);
        &[]
    } else if source == TimelineSource::Online {
        &[
            "↑↓ Scroll   Click/Tab Select   f Like   b Bookmark   c Reply   q Quit",
            "Shift+Tab Previous   F Unlike   B Unbookmark   r Refresh   l Web login",
        ]
    } else if source == TimelineSource::Browser {
        &["r Refresh   ↑↓ Scroll   PgUp/PgDn Page   q Quit"]
    } else {
        &["↑↓ Scroll   PgUp/PgDn Page   q Quit"]
    };
    lines.extend(controls.iter().map(|&control| Line::styled(control, muted)));
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_reply(frame: &mut Frame<'_>, area: Rect, draft: &Draft) {
    let [heading, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    let count = tweet_weighted_length(draft.text.trim());
    let author = one_line(&draft.author);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!("Reply to @{author}   "),
                Style::default().fg(Color::Cyan),
            ),
            Span::styled(
                format!("{count}/{REPLY_LIMIT}"),
                Style::default().fg(if count > REPLY_LIMIT {
                    Color::Yellow
                } else {
                    Color::Gray
                }),
            ),
        ])),
        heading,
    );
    let preview = format!("{}▏", draft.text);
    let rows = textwrap::wrap(&preview, usize::from(body.width).max(1));
    let skip = rows.len().saturating_sub(usize::from(body.height));
    frame.render_widget(
        Paragraph::new(
            rows.into_iter()
                .skip(skip)
                .map(Line::raw)
                .collect::<Vec<_>>(),
        ),
        body,
    );
}

pub(super) fn rows(
    post: &Value,
    width: usize,
    time: TimeStyle,
    media: Option<MediaVisibility>,
) -> PostRows<'_> {
    let author = &post["author"];
    let avatar = if width >= AVATAR_MIN_WIDTH && media.is_some_and(|media| media.images) {
        author["profileImageUrl"].as_str().and_then(avatar_url)
    } else {
        None
    };
    let width = width
        - if avatar.is_some() {
            usize::from(AVATAR_INDENT)
        } else {
            0
        };
    let handle = one_line(text(author, "screenName"));
    let timestamp = one_line(&format_time(text(post, "createdAt"), time));
    let verified = if author["verified"] == true {
        " ✓"
    } else {
        ""
    };
    let author_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);
    let handle_span = Span::styled(format!("@{handle}{verified}"), author_style);
    let timestamp_span = Span::styled(
        format!("   {timestamp}"),
        Style::default().fg(Color::DarkGray),
    );
    let name = one_line(text(author, "name"));
    let name_span = Span::styled(format!("{name} "), author_style);
    let mut heading = Line::default();
    if !name.trim().is_empty()
        && !name.eq_ignore_ascii_case(&handle)
        && name_span.width() + handle_span.width() + timestamp_span.width() <= width
    {
        heading.push_span(name_span);
    }
    heading.push_span(handle_span);
    heading.push_span(timestamp_span);
    let mut lines = vec![PostRow::Text(heading)];
    let context = one_line(text(post, "socialContext"));
    if !context.trim().is_empty() {
        lines.push(PostRow::Text(Line::styled(
            context,
            Style::default().fg(Color::DarkGray),
        )));
    }

    let body = terminal(text(post, "text")).replace('\t', "    ");
    for line in body.lines() {
        if line.trim().is_empty() {
            lines.push(PostRow::Text(Line::default()));
        } else {
            lines.extend(
                textwrap::wrap(line, width.max(1))
                    .into_iter()
                    .map(|row| PostRow::Text(Line::raw(row.into_owned()))),
            );
        }
    }
    if let Some(quote) = post["quotedTweet"].as_object() {
        let quote_author = quote
            .get("author")
            .map_or("", |author| text(author, "screenName"));
        let quote_text = quote
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let quote_author = one_line(quote_author);
        let quote_text = one_line(quote_text);
        let summary = if quote_text.trim().is_empty() {
            format!("↪ @{quote_author}")
        } else {
            format!("↪ @{quote_author}: {quote_text}")
        };
        lines.extend(
            textwrap::wrap(&summary, width.max(1))
                .into_iter()
                .map(|line| {
                    PostRow::Text(Line::styled(
                        line.into_owned(),
                        Style::default().fg(Color::Gray),
                    ))
                }),
        );
    }
    if let Some(media) = media {
        for preview in previews(post, media) {
            let height = preview.rows(width as u16);
            lines.extend((0..height).map(|row| PostRow::Image {
                preview,
                row,
                height,
            }));
        }
    }
    lines.extend([PostRow::Engagement, PostRow::Gap]);
    PostRows { avatar, lines }
}

fn metrics(post: &Value, show_views: bool) -> Span<'static> {
    let metrics = &post["metrics"];
    let summary = [
        ("♥", "likes", "likesDisplay"),
        ("↻", "retweets", "retweetsDisplay"),
        ("↩", "replies", "repliesDisplay"),
    ]
    .into_iter()
    .chain(show_views.then_some(("Views", "views", "viewsDisplay")))
    .filter_map(|(symbol, key, display)| {
        let count = metrics[key]
            .as_u64()
            .map(|count| count.to_string())
            .or_else(|| metrics[display].as_str().map(one_line))?;
        Some(format!("{symbol} {count}"))
    })
    .collect::<Vec<_>>()
    .join("   ");
    Span::styled(summary, Style::default().fg(Color::Gray))
}

fn one_line(value: &str) -> String {
    terminal(value).replace(['\n', '\t'], " ")
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    use serde_json::json;

    use super::{Click, ImageKind, Rect, Rendered, State, TimeStyle, TimelineSource, render};
    use crate::browser::state::{Action, Load};

    #[test]
    fn browser_timeline_renders_post_context_and_only_known_counts() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.media = Some(Default::default());
        let avatar = "https://pbs.twimg.com/profile_images/123/demo_normal.jpg";
        state.append_browser_posts(vec![
            json!({"id":"1", "author":{"screenName":"demo", "name":"Demo Name", "profileImageUrl":avatar},
                "metrics":{"likes":1234, "replies":2, "retweetsDisplay":"3.4K", "views":8500},
                "socialContext":"Alice reposted", "quotedTweet":{"author":{"screenName":"quote"},"text":"Original post"}}),
            json!({"id":"2", "metrics":{"likesDisplay":"1.2万"}}),
            json!({"id":"3", "metrics":{"likes":0}}),
            json!({"id":"4"}),
        ]);
        let mut rendered = Rendered::default();
        terminal
            .draw(|frame| {
                rendered = render(
                    frame,
                    "Browser timeline",
                    &mut state,
                    TimelineSource::Browser,
                    None,
                )
            })
            .unwrap();
        let content = terminal.backend().to_string();
        assert_eq!(rendered.images[0].poster.as_deref(), Some(avatar));
        assert!(content.contains("Demo Name @demo"));
        assert!(content.contains("Alice reposted"));
        assert!(content.contains("↪ @quote: Original post"));
        assert!(content.contains("♥ 1234"));
        assert!(content.contains("↻ 3.4K   ↩ 2   Views 8500"));
        assert!(content.contains("♥ 1.2万"));
        assert_eq!(content.matches("♥ 0").count(), 1);
        assert!(!content.contains("↻ 0"));
        assert!(!content.contains("↩ 0"));

        let mut narrow = Terminal::new(TestBackend::new(20, 24)).unwrap();
        narrow
            .draw(|frame| {
                render(
                    frame,
                    "Browser timeline",
                    &mut state,
                    TimelineSource::Browser,
                    None,
                );
            })
            .unwrap();
        let narrow_content = narrow.backend().to_string();
        assert!(narrow_content.contains("@demo"));
        assert!(!narrow_content.contains("Demo Name"));
    }

    #[test]
    fn prefetches_only_the_next_screen_without_creating_visible_hit_targets() {
        let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.media = Some(Default::default());
        let avatar = |id| format!("https://pbs.twimg.com/profile_images/{id}/avatar.jpg");
        let photo = "https://pbs.twimg.com/media/upcoming.jpg";
        state.complete(Load::Initial(None), Ok((vec![
            json!({"id":"1", "text":"Visible post", "author":{"profileImageUrl":avatar(1)}}),
            json!({"id":"2", "text":"Upcoming post", "author":{"profileImageUrl":avatar(2)},
                "media":[{"type":"photo", "url":photo, "width":800, "height":20}]}),
            json!({"id":"3", "text":"Distant post", "author":{"profileImageUrl":avatar(3)}}),
        ], None)));
        let mut rendered = Rendered::default();
        terminal
            .draw(|frame| {
                rendered = render(frame, "Timeline", &mut state, TimelineSource::Offline, None)
            })
            .unwrap();
        assert_eq!(rendered.images.len(), 1);
        assert_eq!(rendered.images[0].post, 0);
        assert_eq!(
            rendered
                .upcoming_images
                .iter()
                .map(reqwest::Url::as_str)
                .collect::<Vec<_>>(),
            [avatar(2), format!("{photo}?name=small")]
        );
        assert!(rendered.hits.is_empty());

        state.act(Action::ToggleImages, rendered.viewport, false);
        terminal
            .draw(|frame| {
                rendered = render(frame, "Timeline", &mut state, TimelineSource::Offline, None)
            })
            .unwrap();
        assert!(rendered.upcoming_images.is_empty());
    }

    #[test]
    fn author_avatar_stays_beside_the_post_and_clips_while_scrolling() {
        let mut terminal = Terminal::new(TestBackend::new(80, 9)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.media = Some(Default::default());
        state.complete(Load::Initial(None), Ok((vec![json!({
            "id":"1", "text":"First line\nSecond line\nThird line\nFourth line",
            "author":{"screenName":"demo", "profileImageUrl":"https://pbs.twimg.com/profile_images/123/demo.jpg"},
        })], None)));
        let draw = |terminal: &mut Terminal<TestBackend>, state: &mut State| {
            let mut rendered = Rendered::default();
            terminal
                .draw(|frame| {
                    rendered = render(frame, "Timeline", state, TimelineSource::Online, None)
                })
                .unwrap();
            rendered
        };

        let rendered = draw(&mut terminal, &mut state);
        let [avatar] = rendered.images.as_slice() else {
            panic!("Expected one visible author avatar");
        };
        assert!(avatar.kind == ImageKind::Avatar);
        assert_eq!(avatar.area, Rect::new(2, 2, 4, 2));
        assert_eq!(terminal.backend().buffer()[(7, 2)].symbol(), "@");
        assert_eq!(rendered.text_left(3), 7);
        assert_eq!(
            rendered.target(2, 2),
            Some(Click::Post {
                index: 0,
                action: None
            })
        );

        state.act(Action::Down(1), rendered.viewport, false);
        let rendered = draw(&mut terminal, &mut state);
        assert_eq!(rendered.images[0].row, 1);
        assert_eq!(rendered.images[0].area, Rect::new(2, 2, 4, 1));

        state.act(Action::ToggleImages, rendered.viewport, false);
        let rendered = draw(&mut terminal, &mut state);
        assert!(rendered.images.is_empty());
        assert_eq!(rendered.text_left(2), 2);

        state.act(Action::ToggleImages, rendered.viewport, false);
        let mut narrow = Terminal::new(TestBackend::new(23, 9)).unwrap();
        let rendered = draw(&mut narrow, &mut state);
        assert!(rendered.images.is_empty());
        assert_eq!(rendered.text_left(2), 2);
    }

    #[test]
    fn preview_rows_scroll_with_the_post_and_clip_to_the_viewport() {
        let mut terminal = Terminal::new(TestBackend::new(24, 9)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.media = Some(Default::default());
        state.complete(Load::Initial(None), Ok((vec![json!({
            "id":"1", "text":"Video post", "media":[{
                "type":"video", "url":"https://video.twimg.com/tweet_video/demo.mp4",
                "posterUrl":"https://pbs.twimg.com/media/demo.jpg", "width":800, "height":1200,
            }],
        })], None)));
        let mut rendered = Rendered::default();
        terminal
            .draw(|frame| {
                rendered = render(
                    frame,
                    "Browser timeline",
                    &mut state,
                    TimelineSource::Browser,
                    None,
                )
            })
            .unwrap();
        let [image] = rendered.images.as_slice() else {
            panic!("Expected a visible image preview");
        };
        assert_eq!(image.area.y, 4);
        assert_eq!(image.area.bottom(), 7);
        assert_eq!(image.row, 0);
        assert_eq!(rendered.target(2, 4), Some(Click::Video(0)));
        state.act(Action::Down(4), rendered.viewport, false);
        terminal
            .draw(|frame| {
                rendered = render(
                    frame,
                    "Browser timeline",
                    &mut state,
                    TimelineSource::Browser,
                    None,
                )
            })
            .unwrap();
        let [image] = rendered.images.as_slice() else {
            panic!("Expected the scrolled image preview");
        };
        assert_eq!(image.area.y, 2);
        assert_eq!(image.area.bottom(), 7);
        assert_eq!(image.row, 2);
        assert_eq!(rendered.target(2, 2), Some(Click::Video(0)));
    }

    #[test]
    fn selected_post_and_reply_target_are_visible_in_the_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.complete(Load::Initial(None), Ok((vec![
            json!({"id":"1", "text":"First post", "author":{"screenName":"one"}}),
            json!({"id":"2", "text":"Second post", "author":{"screenName":"two"}, "liked":true, "bookmarked":true}),
        ], None)));
        let mut rendered = Rendered::default();
        terminal
            .draw(|frame| {
                rendered = render(frame, "For You", &mut state, TimelineSource::Online, None);
            })
            .unwrap();
        state.act(Action::NextPost, rendered.viewport, true);
        terminal
            .draw(|frame| {
                render(frame, "For You", &mut state, TimelineSource::Online, None);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer.cell((2, 2)).unwrap().bg, Color::Reset);
        assert_eq!(buffer.cell((2, 6)).unwrap().bg, Color::Reset);
        assert_eq!(buffer.cell((0, 2)).unwrap().symbol(), " ");
        assert_eq!(buffer.cell((0, 6)).unwrap().symbol(), "│");
        let content = terminal.backend().to_string();
        assert!(content.contains("[Unlike]"));
        assert!(content.contains("[Unbookmark]"));

        state.open_reply();
        state.draft.as_mut().unwrap().text = "你好".into();
        terminal
            .draw(|frame| {
                rendered = render(frame, "For You", &mut state, TimelineSource::Online, None);
            })
            .unwrap();
        let content = terminal.backend().to_string();
        assert!(content.contains("Reply to @two"));
        assert!(content.contains("4/280"));
        assert!(content.contains("Enter Send"));
        assert_eq!(rendered.target(2, 13), Some(Click::SendReply));
        assert_eq!(rendered.target(9, 13), Some(Click::CancelReply));
        assert_eq!(rendered.target(2, 2), None);
    }

    #[test]
    fn post_buttons_follow_visible_rows_after_scroll_and_resize() {
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.complete(
            Load::Initial(None),
            Ok((
                vec![
                    json!({"id":"1", "text":"First post"}),
                    json!({"id":"2", "text":"Second post"}),
                ],
                None,
            )),
        );
        let mut rendered = Rendered::default();
        terminal
            .draw(|frame| {
                rendered = render(frame, "For You", &mut state, TimelineSource::Online, None);
            })
            .unwrap();
        assert_eq!(
            rendered.target(2, 4),
            Some(Click::Post {
                index: 0,
                action: Some(Action::React(crate::client::Reaction::Like))
            })
        );
        assert_eq!(
            rendered.target(8, 4),
            Some(Click::Post {
                index: 0,
                action: None
            })
        );
        state.act(Action::Down(3), rendered.viewport, true);
        terminal.backend_mut().resize(24, 10);
        terminal
            .draw(|frame| {
                rendered = render(frame, "For You", &mut state, TimelineSource::Online, None);
            })
            .unwrap();
        assert_eq!(
            rendered.target(10, 5),
            Some(Click::Post {
                index: 1,
                action: Some(Action::Reply)
            })
        );
        assert_eq!(
            rendered.target(10, 4),
            Some(Click::Post {
                index: 1,
                action: None
            })
        );
        assert_eq!(rendered.target(10, 6), None);
        assert!(terminal.backend().to_string().contains("[↩]"));
    }
}
