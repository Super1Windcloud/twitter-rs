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
};

use super::state::State;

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
    let [header, content, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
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
                .take(viewport.height - visible.len()),
        );
        if visible.len() == viewport.height {
            break;
        }
    }
    frame.render_widget(Paragraph::new(visible), area);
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
    let controls = if login_url.is_some() {
        "Complete web sign-in in your browser   q Quit"
    } else if online {
        "l Web login   ↑↓ Scroll   PgUp/PgDn Page   r Refresh   q Quit"
    } else {
        "↑↓ Scroll   PgUp/PgDn Page   q Quit"
    };
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(status),
            Line::from(Span::styled(controls, muted)),
        ]),
        area,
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
        "♥ {}   ↻ {}   ↩ {}",
        metrics["likes"].as_i64().unwrap_or_default(),
        metrics["retweets"].as_i64().unwrap_or_default(),
        metrics["replies"].as_i64().unwrap_or_default(),
    );
    lines.push(Line::styled(
        metrics_text,
        Style::default().fg(Color::DarkGray),
    ));
    lines.push(Line::default());
    lines
}

fn one_line(value: &str) -> String {
    terminal(value).replace(['\n', '\t'], " ")
}
