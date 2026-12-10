use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::{Buffer, CellWidth},
    layout::{Position, Rect},
    style::{Color, Style},
};

use super::view::{Click, Rendered};

#[derive(Default)]
pub(super) struct TextSelection {
    anchor: Option<Position>,
    selection: Option<(Position, Position)>,
}

impl TextSelection {
    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent, frame: &Rendered) -> bool {
        let position = Position::new(mouse.column, mouse.row);
        let previous = self.selection;
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.selection = None;
                let on_text = frame.text_area.contains(position)
                    && position.x >= frame.text_left(position.y)
                    && matches!(
                        frame.target(position.x, position.y),
                        None | Some(Click::Post { action: None, .. })
                    );
                self.anchor = on_text.then_some(position);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(anchor) = self.anchor {
                    let end = clamp(position, frame.text_area);
                    self.selection = (end != anchor).then_some((anchor, end));
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(anchor) = self.anchor.take()
                    && self.selection.is_some()
                {
                    let end = clamp(position, frame.text_area);
                    self.selection = (end != anchor).then_some((anchor, end));
                }
            }
            _ => {}
        }
        self.selection != previous
    }

    pub(super) fn paint(&self, buffer: &mut Buffer, frame: &Rendered) -> Option<String> {
        let area = frame.text_area;
        let (mut start, mut end) = self.selection?;
        if (start.y, start.x) > (end.y, end.x) {
            std::mem::swap(&mut start, &mut end);
        }
        if !area.contains(start) || !area.contains(end) {
            return None;
        }
        let mut selected = String::new();
        let highlight = Style::new().fg(Color::Black).bg(Color::LightCyan);
        for row in start.y..=end.y {
            let text_left = frame.text_left(row);
            let row_area = Rect::new(text_left, row, area.right() - text_left, 1);
            let left = if row == start.y { start.x } else { text_left };
            let right = if row == end.y {
                end.x
            } else {
                area.right() - 1
            };
            let mut cells = row_cells(buffer, row_area, row)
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
