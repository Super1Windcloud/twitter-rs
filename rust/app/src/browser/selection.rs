use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::{Buffer, CellWidth},
    layout::{Position, Rect},
    style::{Color, Style},
};

use super::view::{Click, Rendered};

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    Drag(Position, Position),
    Word(Position),
}

#[derive(Default)]
pub(super) struct TextSelection {
    anchor: Option<Position>,
    last_click: Option<(Position, Instant)>,
    selection: Option<Selection>,
}

impl TextSelection {
    pub(super) fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        frame: &Rendered,
        now: Instant,
    ) -> bool {
        let position = Position::new(mouse.column, mouse.row);
        let previous = self.selection;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection = None;
                let on_text = frame.text_area.contains(position)
                    && matches!(
                        frame.target(position.x, position.y),
                        None | Some(Click::Post { action: None, .. })
                    );
                self.anchor = on_text.then_some(position);
                if !on_text {
                    self.last_click = None;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(anchor) = self.anchor {
                    self.last_click = None;
                    self.selection =
                        Some(Selection::Drag(anchor, clamp(position, frame.text_area)));
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(anchor) = self.anchor.take() {
                    if matches!(self.selection, Some(Selection::Drag(..))) {
                        self.selection =
                            Some(Selection::Drag(anchor, clamp(position, frame.text_area)));
                    } else if anchor == position {
                        if self.last_click.is_some_and(|(last, time)| {
                            last == position && now.duration_since(time) <= DOUBLE_CLICK
                        }) {
                            self.selection = Some(Selection::Word(position));
                            self.last_click = None;
                        } else {
                            self.last_click = Some((position, now));
                        }
                    } else {
                        self.last_click = None;
                    }
                }
            }
            _ => {}
        }
        self.selection != previous
    }

    pub(super) fn paint(&self, buffer: &mut Buffer, area: Rect) -> Option<String> {
        let (start, end) = match self.selection? {
            Selection::Drag(anchor, end) if (anchor.y, anchor.x) <= (end.y, end.x) => (anchor, end),
            Selection::Drag(anchor, end) => (end, anchor),
            Selection::Word(position) => word_at(buffer, area, position)?,
        };
        if !area.contains(start) || !area.contains(end) {
            return None;
        }
        let mut selected = String::new();
        let highlight = Style::new().fg(Color::Black).bg(Color::LightCyan);
        for row in start.y..=end.y {
            let left = if row == start.y { start.x } else { area.left() };
            let right = if row == end.y {
                end.x
            } else {
                area.right() - 1
            };
            let mut cells = row_cells(buffer, area, row)
                .filter(|&(first, last, _)| last >= left && first <= right)
                .peekable();
            if let Some(&(first, _, _)) = cells.peek() {
                let mut last = first;
                let line: String = cells
                    .map(|(_, end, symbol)| {
                        last = end;
                        symbol
                    })
                    .collect();
                if row != start.y {
                    selected.push('\n');
                }
                selected.push_str(line.trim_end_matches(' '));
                buffer.set_style(Rect::new(first, row, last - first + 1, 1), highlight);
            }
        }
        (!selected.trim().is_empty()).then_some(selected)
    }
}

fn clamp(position: Position, area: Rect) -> Position {
    let column = if position.y < area.top() {
        area.left()
    } else if position.y >= area.bottom() {
        area.right() - 1
    } else {
        position.x.clamp(area.left(), area.right() - 1)
    };
    Position::new(column, position.y.clamp(area.top(), area.bottom() - 1))
}

// Walk rendered graphemes so either column of a wide character selects the whole character.
fn row_cells(buffer: &Buffer, area: Rect, row: u16) -> impl Iterator<Item = (u16, u16, &str)> {
    let mut next = area.left();
    (area.left()..area.right()).filter_map(move |column| {
        if column < next {
            return None;
        }
        let cell = buffer.cell((column, row))?;
        next = column.saturating_add(cell.cell_width().max(1));
        Some((column, next.min(area.right()) - 1, cell.symbol()))
    })
}

fn word_at(buffer: &Buffer, area: Rect, position: Position) -> Option<(Position, Position)> {
    let is_word = |symbol: &str| {
        symbol
            .chars()
            .next()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_')
    };
    let mut cells = row_cells(buffer, area, position.y);
    let mut word_start = None;
    while let Some((first, last, symbol)) = cells.next() {
        if is_word(symbol) {
            word_start.get_or_insert(first);
        } else {
            word_start = None;
        }
        if last < position.x {
            continue;
        }
        if symbol.trim().is_empty() {
            return None;
        }
        let (start, end) = if let Some(start) = word_start {
            let end = cells
                .take_while(|&(_, _, symbol)| is_word(symbol))
                .last()
                .map_or(last, |(_, end, _)| end);
            (start, end)
        } else {
            (first, last)
        };
        return Some((
            Position::new(start, position.y),
            Position::new(end, position.y),
        ));
    }
    None
}

#[cfg(target_os = "macos")]
pub(super) fn copy_to_clipboard(text: &str) -> std::io::Result<()> {
    use std::{
        io,
        io::Write as _,
        process::{Command, Stdio},
    };

    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().map_or_else(
        || Err(io::Error::other("pbcopy input is unavailable")),
        |mut stdin| stdin.write_all(text.as_bytes()),
    );
    let status = child.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("pbcopy failed with {status}")))
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn copy_to_clipboard(text: &str) -> std::io::Result<()> {
    crossterm::execute!(
        std::io::stdout(),
        crossterm::clipboard::CopyToClipboard::to_clipboard_from(text)
    )
}
