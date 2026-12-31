//! Moving the cursor a line up or down inside the command typed at a prompt.
//!
//! No shell does this well for text that wraps, so the terminal works out how
//! far away the wanted cell is and presses Left or Right that many times. What
//! the screen shows is not always what was typed (a tab, blanks at the end of a
//! line, a prompt on the right), so once the shell has drawn the result the rest
//! of the way, if any, is worked out again.

use crate::session::{is_spacer, TerminalSession};
use crate::types::{Modifiers, TermKey};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use std::time::{Duration, Instant};

/// Presses in a row keep heading for the same column, also past shorter lines.
const SAME_COLUMN_FOR: Duration = Duration::from_millis(1500);
const MAX_STEPS: u8 = 6;
/// A blank stretch this wide sets a right-hand prompt apart from typed text.
const RIGHT_PROMPT_GAP: usize = 3;

/// A row and a column of the screen; the column is one past the last cell when
/// the cursor waits there to wrap.
type Cursor = (i32, usize);

#[derive(Debug, Clone, Copy)]
pub(crate) struct LineMove {
    goal_col: usize,
    target: Cursor,
    /// Where the cursor was when keys were last sent.
    left_from: Cursor,
    steps: u8,
    arrived: bool,
    since: Instant,
}

impl TerminalSession {
    /// Moves the cursor a line up (-1) or down (1) in the command being typed.
    /// Returns the keys to send to the shell, possibly none, or `None` when not
    /// at a prompt: then the key belongs to the app.
    pub fn move_prompt_line(&mut self, direction: i32) -> Option<Vec<u8>> {
        let start = self.editable_start()?;
        let now = self.input_cursor();
        let last_move = self.line_move.filter(|m| {
            m.since.elapsed() < SAME_COLUMN_FOR && (!m.arrived || m.target == now)
        });
        // Pressed again before the shell has caught up: go on from where the
        // cursor will be.
        let from = last_move.map_or(now, |m| m.target);
        let goal_col = last_move.map_or(now.1, |m| m.goal_col);

        let end = self.input_end(start, now);
        let row = from.0 + direction.signum();
        let target = if row < start.0 {
            start
        } else if row > end.0 {
            end
        } else {
            self.clamp_to_text((row, goal_col), start, end)
        };
        // At either end the column asked for is still the one to come back to.
        self.line_move = Some(LineMove {
            goal_col,
            target,
            left_from: now,
            steps: 0,
            arrived: false,
            since: Instant::now(),
        });
        Some(self.keys_towards_target(now).unwrap_or_default())
    }

    /// Call when the shell has been quiet for a moment after a move: the keys
    /// for the rest of the way, or `None` when the cursor is where it should be.
    pub fn finish_prompt_line_move(&mut self) -> Option<Vec<u8>> {
        let m = self.line_move.filter(|m| !m.arrived)?;
        let now = self.input_cursor();
        let stuck = m.steps > 0 && now == m.left_from;
        if self.editable_start().is_none() || m.steps >= MAX_STEPS || stuck {
            self.line_move = Some(LineMove { arrived: true, target: now, ..m });
            return None;
        }
        self.keys_towards_target(now)
    }

    /// Forgets the move in progress: another key was pressed.
    pub fn cancel_prompt_line_move(&mut self) {
        self.line_move = None;
    }

    /// Keys that delete everything typed at the prompt, whatever the shell and
    /// wherever the cursor is.
    pub fn keys_to_clear_input(&self) -> Vec<u8> {
        let (Some(start), true) = (self.editable_start(), self.has_prompt_input()) else {
            return Vec::new();
        };
        let now = self.input_cursor();
        let end = self.input_end(start, now);
        let (to_end, _) = self.keys_between(now, end, start);
        let (_, newlines) = self.keys_between(start, end, start);
        let right = self.encode_key(TermKey::Right, Modifiers::default()).unwrap_or_default();
        let mut keys = right.repeat(to_end);
        // Ctrl+E, Ctrl+U: to the end of the line, then delete it. In zsh and fish
        // that is only one line of several.
        keys.extend_from_slice(b"\x05\x15");
        keys.extend(b"\x7f\x05\x15".repeat(newlines));
        keys
    }

    fn keys_towards_target(&mut self, now: Cursor) -> Option<Vec<u8>> {
        let mut m = self.line_move?;
        let start = self.editable_start()?;
        let at_target = now == m.target
            // An empty line of fish input has only its indentation to stand on.
            || (self.shell_moves_lines && now.0 == m.target.0 && self.is_blank_row(now.0));
        if at_target {
            m.arrived = true;
            m.target = now;
            self.line_move = Some(m);
            return None;
        }
        let forward = m.target > now;
        let (a, b) = if forward { (now, m.target) } else { (m.target, now) };
        let (keys, newlines) = self.keys_between(a, b, start);
        m.left_from = now;
        m.steps += 1;
        self.line_move = Some(m);
        let none = Modifiers::default();
        if self.shell_moves_lines && newlines > 0 {
            // fish indents the lines it shows; only it knows by how much.
            let key = if forward { TermKey::Down } else { TermKey::Up };
            return self.encode_key(key, Modifiers { ctrl: true, ..none });
        }
        let key = if forward { TermKey::Right } else { TermKey::Left };
        Some(self.encode_key(key, none)?.repeat(keys))
    }

    /// Where the text that can be edited starts, when there is any on screen.
    fn editable_start(&self) -> Option<Cursor> {
        if !self.is_at_prompt() || self.is_alt_screen() {
            return None;
        }
        let start = self.edit_start?;
        // Input taller than the screen: its first visible row will do.
        Some(if start.0 < 0 { (0, 0) } else { start })
    }

    fn input_cursor(&self) -> Cursor {
        let c = &self.term.grid().cursor;
        (c.point.line.0, c.point.column.0 + usize::from(c.input_needs_wrap))
    }

    fn prompt_row(&self, line: i32) -> &[Cell] {
        &self.term.grid()[Line(line)][..Column(self.term.columns())]
    }

    fn is_blank_row(&self, line: i32) -> bool {
        self.prompt_row(line).iter().all(is_blank)
    }

    /// Whether the text of a row goes on in the next one without a newline. Not
    /// every shell leaves the wrapping to the terminal, so a full row counts too,
    /// unless what fills it is a prompt at the right edge.
    fn prompt_row_wraps(&self, line: i32, start: Cursor) -> bool {
        let row = self.prompt_row(line);
        let last = &row[row.len() - 1];
        last.flags.contains(Flags::WRAPLINE)
            || (!is_blank(last) && (line != start.0 || self.right_prompt_gap(line, start.1).is_none()))
    }

    /// Where typed text ends in a row that also has a prompt at its right edge.
    fn right_prompt_gap(&self, line: i32, col: usize) -> Option<usize> {
        let row = self.prompt_row(line);
        let mut blanks = 0;
        for (i, cell) in row.iter().enumerate().skip(col) {
            blanks = if is_blank(cell) { blanks + 1 } else { 0 };
            if blanks == RIGHT_PROMPT_GAP {
                return Some(i + 1 - blanks);
            }
        }
        None
    }

    /// One past the last cell of typed text in a row, looking from `col`.
    fn text_end(&self, line: i32, col: usize, start: Cursor) -> usize {
        let row = self.prompt_row(line);
        let end = row.len() - row.iter().rev().take_while(|c| is_blank(c)).count();
        // Only the first row can have a prompt at its right edge.
        if line == start.0 && end + 2 >= row.len() && !row[row.len() - 1].flags.contains(Flags::WRAPLINE) {
            if let Some(gap) = self.right_prompt_gap(line, col) {
                return gap;
            }
        }
        end.max(col)
    }

    /// The end of the typed text: what a shell suggests in grey after the
    /// cursor doesn't count.
    fn input_end(&self, start: Cursor, cursor: Cursor) -> Cursor {
        let bottom = self.term.screen_lines() as i32 - 1;
        let mut end = cursor;
        for line in cursor.0..=bottom {
            let from = if line == cursor.0 { cursor.1 } else { 0 };
            let to = self.text_end(line, from, start);
            let row = self.prompt_row(line);
            if let Some(i) = row[from.min(to)..to].iter().rposition(|c| !is_blank(c) && !is_suggestion(c)) {
                end = (line, from + i + 1);
            }
        }
        end
    }

    fn clamp_to_text(&self, (line, col): Cursor, start: Cursor, end: Cursor) -> Cursor {
        let cols = self.term.columns();
        let low = if line == start.0 {
            start.1
        } else if self.shell_moves_lines && !self.prompt_row_wraps(line - 1, start) {
            let row = self.prompt_row(line);
            row.iter().position(|c| !is_blank(c)).unwrap_or(0)
        } else {
            0
        };
        let high = if line == end.0 {
            end.1
        } else if self.prompt_row_wraps(line, start) {
            cols - 1
        } else {
            self.text_end(line, low, start)
        };
        let mut col = col.min(high).max(low);
        // Not between the halves of a wide character.
        let row = self.prompt_row(line);
        if col > 0 && col < cols && row[col].flags.contains(Flags::WIDE_CHAR_SPACER) {
            col -= 1;
        }
        (line, col)
    }

    /// How many key presses apart two places in the text are, and how many
    /// newlines are among them.
    fn keys_between(&self, a: Cursor, b: Cursor, start: Cursor) -> (usize, usize) {
        let cols = self.term.columns();
        let (mut keys, mut newlines) = (0, 0);
        for line in a.0..=b.0 {
            let from = if line == a.0 {
                a.1
            } else if line == start.0 {
                start.1
            } else {
                0
            };
            let wraps = self.prompt_row_wraps(line, start);
            let to = if line == b.0 {
                b.1
            } else if wraps {
                cols
            } else {
                self.text_end(line, from, start)
            };
            let row = self.prompt_row(line);
            keys += row[from.min(cols)..to.clamp(from.min(cols), cols)].iter().filter(|c| !is_spacer(c)).count();
            if line < b.0 && !wraps {
                newlines += 1;
            }
        }
        (keys + newlines, newlines)
    }
}

fn is_blank(cell: &Cell) -> bool {
    cell.c == ' ' && !is_spacer(cell)
}

/// Whether text is in the faint grey shells use for what they suggest.
fn is_suggestion(cell: &Cell) -> bool {
    cell.flags.contains(Flags::DIM)
        || match cell.fg {
            Color::Named(NamedColor::BrightBlack) | Color::Indexed(8 | 238..=248) => true,
            Color::Spec(Rgb { r, g, b }) => {
                let (lo, hi) = (r.min(g).min(b), r.max(g).max(b));
                hi - lo < 12 && (0x40..=0xA0).contains(&hi)
            }
            _ => false,
        }
}
