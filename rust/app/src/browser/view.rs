use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use serde_json::Value;

use crate::{
    local::{TimeStyle, format_time},
    output::{terminal, text},
    text::tweet_weighted_length,
};

use super::state::{Draft, REPLY_LIMIT, State};

#[derive(Clone, Copy, Default)]
pub(super) struct Viewport {
    pub width: usize,
    pub height: usize,
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    title: &str,
    state: &mut State,
    online: bool,
    login_url: Option<&str>,
) -> Viewport {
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
    state.clamp_top(viewport);

    let count = state.posts.len();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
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
        ])),
        header.inner(margin),
    );

    let mut visible = Vec::with_capacity(viewport.height);
    for (index, post) in state.posts.iter().enumerate().skip(state.top.post) {
        let skip = if index == state.top.post {
            state.top.line
        } else {
            0
        };
        visible.extend(
            rows(post, viewport.width, state.time)
                .into_iter()
                .skip(skip)
                .take(viewport.height - visible.len())
                .map(|line| {
                    if index == state.selected && online {
                        line.style(Style::default().bg(Color::DarkGray).fg(Color::White))
                    } else {
                        line
                    }
                }),
        );
        if visible.len() == viewport.height {
            break;
        }
    }
    frame.render_widget(Paragraph::new(visible), area);
    if let Some(draft) = &state.draft {
        render_reply(frame, editor.inner(margin), draft);
    }
    render_footer(frame, footer.inner(margin), state, online, login_url);
    viewport
}

fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &State,
    online: bool,
    login_url: Option<&str>,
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
    } else if online && state.next.is_none() {
        Span::styled("End of timeline", muted)
    } else {
        Span::raw("")
    };
    let controls: &[&str] = if login_url.is_some() {
        &["Complete web sign-in in your browser   q Quit"]
    } else if state.draft.is_some() {
        &["Enter Send   Alt+Enter New line   Esc Cancel"]
    } else if online {
        &[
            "↑↓ Scroll   Tab Select   f Like   b Bookmark   c Reply   q Quit",
            "Shift+Tab Previous   F Unlike   B Unbookmark   r Refresh   l Web login",
        ]
    } else {
        &["↑↓ Scroll   PgUp/PgDn Page   q Quit"]
    };
    let mut lines = vec![Line::from(status)];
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

pub(super) fn rows(post: &Value, width: usize, time: TimeStyle) -> Vec<Line<'static>> {
    let author = &post["author"];
    let handle = one_line(text(author, "screenName"));
    let timestamp = one_line(&format_time(text(post, "createdAt"), time));
    let verified = if author["verified"] == true {
        " ✓"
    } else {
        ""
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("@{handle}{verified}"),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("   {timestamp}"),
            Style::default().fg(Color::DarkGray),
        ),
    ])];

    let body = terminal(text(post, "text")).replace('\t', "    ");
    for line in body.lines() {
        if line.trim().is_empty() {
            lines.push(Line::default());
        } else {
            lines.extend(
                textwrap::wrap(line, width.max(1))
                    .into_iter()
                    .map(|row| Line::raw(row.into_owned())),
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
        let summary = format!("↪ @{}: {}", one_line(quote_author), one_line(quote_text));
        lines.extend(
            textwrap::wrap(&summary, width.max(1))
                .into_iter()
                .map(|line| Line::styled(line.into_owned(), Style::default().fg(Color::Gray))),
        );
    }
    let metrics = &post["metrics"];
    let metrics_text = format!(
        "♥ {}{}   ↻ {}   ↩ {}{}",
        metrics["likes"].as_i64().unwrap_or_default(),
        if post["liked"] == true { " Liked" } else { "" },
        metrics["retweets"].as_i64().unwrap_or_default(),
        metrics["replies"].as_i64().unwrap_or_default(),
        if post["bookmarked"] == true {
            "   ◆ Bookmarked"
        } else {
            ""
        },
    );
    lines.push(Line::styled(metrics_text, Style::default().fg(Color::Gray)));
    lines.push(Line::default());
    lines
}

fn one_line(value: &str) -> String {
    terminal(value).replace(['\n', '\t'], " ")
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    use serde_json::json;

    use super::{State, TimeStyle, render};
    use crate::browser::state::{Action, Load};

    #[test]
    fn selected_post_and_reply_target_are_visible_in_the_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(80, 14)).unwrap();
        let mut state = State::new(TimeStyle::Relative);
        state.complete(Load::Initial(None), Ok((vec![
            json!({"id":"1", "text":"First post", "author":{"screenName":"one"}}),
            json!({"id":"2", "text":"Second post", "author":{"screenName":"two"}, "liked":true, "bookmarked":true}),
        ], None)));
        let mut viewport = super::Viewport::default();
        terminal
            .draw(|frame| {
                viewport = render(frame, "For You", &mut state, true, None);
            })
            .unwrap();
        state.act(Action::NextPost, viewport, true);
        terminal
            .draw(|frame| {
                render(frame, "For You", &mut state, true, None);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer.cell((2, 2)).unwrap().bg, Color::Reset);
        assert_eq!(buffer.cell((2, 6)).unwrap().bg, Color::DarkGray);
        let content = terminal.backend().to_string();
        assert!(content.contains("Liked"));
        assert!(content.contains("Bookmarked"));

        state.open_reply();
        state.draft.as_mut().unwrap().text = "你好".into();
        terminal
            .draw(|frame| {
                render(frame, "For You", &mut state, true, None);
            })
            .unwrap();
        let content = terminal.backend().to_string();
        assert!(content.contains("Reply to @two"));
        assert!(content.contains("4/280"));
        assert!(content.contains("Enter Send"));
    }
}
