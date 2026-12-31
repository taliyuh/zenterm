use crate::firewall::SecurityAndExtensionFilter;
use crate::images::{ImageStore, DEFAULT_IMAGE_BUDGET_BYTES};
use crate::keys::{self, KeyModes};
use crate::prompt_move::LineMove;
use crate::links::{find_urls, has_scheme, is_url_char, link_uri};
use crate::types::{
    CellFlags, CellSnapshot, CursorShape, CursorSnapshot, HyperlinkTable, KeyAction, KeyInput, LinkHit, Modifiers,
    MouseAction, MouseButton, MouseMode, PasteFlag, PasteSafetyReport, PromptMark, PromptRedraw, QuickSelectKind,
    QuickSelectMatch, RenderSnapshot, RowAnnotation, SearchMatch, SearchQuery, SemanticZoneTracker,
    TermControl, TermKey, VtEvent,
    CELL_META_DEFAULT_BG, CELL_META_HAS_HYPERLINK, CELL_META_HAS_ZEROWIDTH,
    CELL_META_SEARCH_CURRENT, CELL_META_SEARCH_MATCH, CELL_META_SELECTED,
};
use alacritty_terminal::event::{Event as AlacEvent, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape as AlacCursorShape, CursorStyle, Handler, NamedColor, Processor,
    Rgb, StandardCharset,
};
use regex::{Regex, RegexBuilder};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// URI scheme of the invisible OSC 8 marker zenterm puts on a prompt to anchor
/// its "took Ns" note. Being a hyperlink, the marker travels with the text
/// through scrolling, scrollback rotation, reflow and clears. Never shown,
/// hovered or opened as a link.
const MARK_SCHEME: &str = "zenterm-mark:";
const MARK_ID_PREFIX: &str = "zt";
const MAX_ANNOTATIONS: usize = 1024;

/// How far (in cells) a link or path is followed onto rows above and below.
const MAX_WRAPPED_TOKEN: usize = 4096;

/// How long an app may keep a half-drawn frame off the screen.
const SYNC_TIMEOUT: Duration = Duration::from_millis(150);

/// How many cells a full-screen program may leave free at the right edge of a
/// row it filled with an address.
const FILLED_ROW_MARGIN: usize = 2;

/// What else than web addresses gets a label in quick select.
static QUICK_SELECT_RES: LazyLock<Vec<(QuickSelectKind, Regex)>> = LazyLock::new(|| {
    [
        (
            QuickSelectKind::Uuid,
            r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
        ),
        (QuickSelectKind::IpAddr, r"\b(?:\d{1,3}\.){3}\d{1,3}(?::\d{1,5})?\b"),
        (QuickSelectKind::Path, r"(?:~|/|\./|\.\./)[A-Za-z0-9._/\-~]+"),
        (QuickSelectKind::GitSha, r"\b[0-9a-f]{7,40}\b"),
    ]
    .into_iter()
    .filter_map(|(k, p)| Regex::new(p).ok().map(|r| (k, r)))
    .collect()
});
use zenterm_config::{PasteConfig, PasteGuardMode, SecurityConfig, ThemePalette};

#[derive(Debug, Clone, Copy)]
struct TermDimensions {
    cols: usize,
    rows: usize,
}

impl Dimensions for TermDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Something the terminal library reported, in the order it happened.
enum Bridged {
    Event(VtEvent),
    ColorQuery(usize, Arc<dyn Fn(Rgb) -> String + Sync + Send>),
    PixelSizeQuery(Arc<dyn Fn(WindowSize) -> String + Sync + Send>),
}

#[derive(Clone, Default)]
pub(crate) struct EventBridge {
    pending: Arc<Mutex<Vec<Bridged>>>,
}

impl EventBridge {
    fn push(&self, event: Bridged) {
        self.pending.lock().expect("vt event bridge poisoned").push(event);
    }

    fn reply(&self, text: String) {
        self.push(Bridged::Event(VtEvent::PtyWrite(text)));
    }

    fn drain(&self) -> Vec<Bridged> {
        std::mem::take(&mut *self.pending.lock().expect("vt event bridge poisoned"))
    }
}

impl EventListener for EventBridge {
    fn send_event(&self, event: AlacEvent) {
        self.push(match event {
            AlacEvent::Bell => Bridged::Event(VtEvent::Bell),
            AlacEvent::PtyWrite(s) => Bridged::Event(VtEvent::PtyWrite(s)),
            AlacEvent::Wakeup => Bridged::Event(VtEvent::Wakeup),
            AlacEvent::Title(t) => Bridged::Event(VtEvent::TitleChanged(Some(t).filter(|t| !t.is_empty()))),
            AlacEvent::ResetTitle => Bridged::Event(VtEvent::TitleChanged(None)),
            AlacEvent::ColorRequest(index, format) => Bridged::ColorQuery(index, format),
            AlacEvent::TextAreaSizeRequest(format) => Bridged::PixelSizeQuery(format),
            _ => return,
        });
    }
}

/// A place in the text that survives a change of width: how many lines of
/// output (as printed, before wrapping) it is above the cursor's, and how many
/// cells into that line.
type TextPosition = (i32, usize);

pub struct TerminalSession {
    pub(crate) term: Term<EventBridge>,
    processor: Processor,
    vte_tracker: VteTracker,
    events: EventBridge,
    firewall: SecurityAndExtensionFilter,
    firewall_scratch: Vec<u8>,
    events_buf: Vec<(usize, VtEvent)>,
    pub zones: SemanticZoneTracker,
    pub hyperlinks: HyperlinkTable,
    pub images: ImageStore,
    paste_cfg: PasteConfig,
    dirty: bool,
    /// Commands running at least this long get a duration note (0 = off).
    duration_threshold: Duration,
    command_started: Option<Instant>,
    /// The cursor the shell uses, from before the running command changed it.
    shells_cursor: Option<CursorStyle>,
    /// Note waiting for the next prompt to be printed.
    pending_note: Option<u32>,
    note_marker_open: bool,
    next_note_id: u32,
    notes: HashMap<u32, (String, bool)>,
    input_start: Option<(i32, usize)>,
    at_prompt: bool,
    prompt_redraw: PromptRedraw,
    last_executed_command: Option<String>,
    /// The command as the shell itself spelled it, when it does.
    announced_command: Option<String>,
    /// Where the text being edited starts: after the last continuation prompt.
    pub(crate) edit_start: Option<(i32, usize)>,
    /// Continuation prompts inside the current input: line and columns.
    continuations: Vec<(i32, usize, usize)>,
    term_config: TermConfig,
    theme: Option<ThemePalette>,
    cell_px: (u16, u16),
    /// Last character written by the fast path, which the parser hasn't seen.
    last_bulk: Option<u8>,
    /// First cell of the top screen row, to tell how far output scrolled.
    scroll_anchor: usize,
    /// Prompt marks and images while an app covers the main screen.
    parked: Option<Vec<TextPosition>>,
    resized_while_parked: bool,
    sync_started: Option<Instant>,
    /// A redraw was due while a frame was being drawn.
    frame_missed: bool,
    held_frame: Option<Box<RenderSnapshot>>,
    color_scheme_updates: bool,
    modify_other_keys: u8,
    pub(crate) line_move: Option<LineMove>,
    /// The shell itself moves between lines on Ctrl+Up / Ctrl+Down (fish).
    pub(crate) shell_moves_lines: bool,
}

impl TerminalSession {
    pub fn new(
        cols: u16,
        rows: u16,
        scrollback_lines: usize,
        security_cfg: SecurityConfig,
        paste_cfg: PasteConfig,
    ) -> Self {
        let dims = TermDimensions {
            cols: cols.max(2) as usize,
            rows: rows.max(2) as usize,
        };
        let mut tcfg = TermConfig::default();
        tcfg.scrolling_history = scrollback_lines;
        tcfg.osc52 = alacritty_terminal::term::Osc52::Disabled;
        tcfg.kitty_keyboard = true;

        let events = EventBridge::default();
        let term = Term::new(tcfg.clone(), &dims, events.clone());
        let mut session = Self {
            term,
            processor: Processor::new(),
            vte_tracker: VteTracker::new(),
            events,
            firewall: SecurityAndExtensionFilter::new(security_cfg),
            firewall_scratch: Vec::new(),
            events_buf: Vec::new(),
            zones: SemanticZoneTracker::default(),
            hyperlinks: HyperlinkTable::default(),
            images: ImageStore::new(DEFAULT_IMAGE_BUDGET_BYTES),
            paste_cfg,
            dirty: true,
            duration_threshold: Duration::from_secs(3),
            command_started: None,
            shells_cursor: None,
            pending_note: None,
            note_marker_open: false,
            next_note_id: 1,
            notes: HashMap::new(),
            input_start: None,
            at_prompt: false,
            prompt_redraw: PromptRedraw::All,
            last_executed_command: None,
            announced_command: None,
            edit_start: None,
            continuations: Vec::new(),
            term_config: tcfg,
            theme: None,
            cell_px: (0, 0),
            last_bulk: None,
            scroll_anchor: 0,
            parked: None,
            resized_while_parked: false,
            sync_started: None,
            frame_missed: false,
            held_frame: None,
            color_scheme_updates: false,
            modify_other_keys: 0,
            line_move: None,
            shell_moves_lines: false,
        };
        session.scroll_anchor = session.row_address(0);
        session
    }

    /// Tells the session the colours in use, which apps may ask for. Returns
    /// what to send to an app that wants to hear about light/dark changes.
    #[must_use]
    pub fn set_theme(&mut self, theme: &ThemePalette) -> Option<String> {
        let was_dark = self.theme.as_ref().map(|t| t.is_dark);
        self.theme = Some(theme.clone());
        self.dirty = true;
        (self.color_scheme_updates && was_dark.is_some_and(|d| d != theme.is_dark))
            .then(|| color_scheme_report(theme.is_dark))
    }

    /// The cursor to show until an app picks its own.
    pub fn set_default_cursor(&mut self, shape: CursorShape, blinking: bool) {
        let shape = match shape {
            CursorShape::Block => AlacCursorShape::Block,
            CursorShape::Underline => AlacCursorShape::Underline,
            CursorShape::Beam => AlacCursorShape::Beam,
            CursorShape::HollowBlock => AlacCursorShape::HollowBlock,
            CursorShape::Hidden => AlacCursorShape::Hidden,
        };
        let style = CursorStyle { shape, blinking };
        if self.term_config.default_cursor_style != style {
            self.term_config.default_cursor_style = style;
            self.term.set_options(self.term_config.clone());
            // Setting options repeats the title, which hasn't changed.
            self.events.drain();
            self.dirty = true;
        }
    }

    pub fn cursor_blinks(&self) -> bool {
        self.term.cursor_style().blinking
    }

    /// Size of a cell in pixels, for apps that draw images.
    pub fn set_cell_size(&mut self, width: u16, height: u16) {
        self.cell_px = (width, height);
        self.images.set_cell_size(width, height);
    }

    /// Whether an app is in the middle of drawing a frame. The screen should
    /// keep showing what it shows until that is over (or takes too long).
    pub fn is_frame_incomplete(&self) -> bool {
        self.sync_started.is_some_and(|t| t.elapsed() < SYNC_TIMEOUT)
    }

    /// For a redraw that is due while a frame is incomplete: the last whole frame
    /// if there is a newer one than on screen, else how long to wait at most.
    pub fn take_held_frame(&mut self) -> Result<RenderSnapshot, Duration> {
        if let Some(frame) = self.held_frame.take() {
            return Ok(*frame);
        }
        self.frame_missed = true;
        let elapsed = self.sync_started.map_or(SYNC_TIMEOUT, |t| t.elapsed());
        Err(SYNC_TIMEOUT.saturating_sub(elapsed) + Duration::from_millis(1))
    }

    fn on_control(&mut self, control: TermControl) {
        match control {
            TermControl::SyncBegin => {
                // An app drawing frames back to back would never leave a gap to
                // redraw in: keep the finished frame for the redraw that is due.
                if self.frame_missed && self.dirty && self.sync_started.is_none() {
                    if let Some(theme) = &self.theme {
                        self.held_frame = Some(Box::new(self.snapshot(theme, None, None)));
                    }
                }
                self.frame_missed = false;
                self.sync_started = Some(Instant::now());
            }
            TermControl::SyncEnd => {
                self.sync_started = None;
                self.dirty = true;
            }
            TermControl::AltScreenEnter => {
                if !self.is_alt_screen() {
                    self.parked = Some(self.text_positions());
                    self.resized_while_parked = false;
                }
            }
            TermControl::AltScreenLeave => self.unpark(),
            TermControl::ColorSchemeUpdates(on) => self.color_scheme_updates = on,
            TermControl::QueryColorScheme => {
                let dark = self.theme.as_ref().is_none_or(|t| t.is_dark);
                self.events.reply(color_scheme_report(dark));
            }
            TermControl::QueryVersion => {
                self.events.reply(format!("\x1bP>|zenterm({})\x1b\\", env!("CARGO_PKG_VERSION")));
            }
            TermControl::ModifyOtherKeys(level) => self.modify_other_keys = level.min(2),
            TermControl::QueryModifyOtherKeys => {
                self.events.reply(format!("\x1b[>4;{}m", self.modify_other_keys));
            }
            TermControl::QueryMode(mode) => {
                let on = match mode {
                    2026 => self.sync_started.is_some(),
                    _ => self.color_scheme_updates,
                };
                self.events.reply(format!("\x1b[?{mode};{}$y", if on { 1 } else { 2 }));
            }
            TermControl::QueryCellSize => {
                let (w, h) = self.cell_px;
                if w > 0 && h > 0 {
                    self.events.reply(format!("\x1b[6;{h};{w}t"));
                }
            }
            TermControl::ShellMovesLines(on) => self.shell_moves_lines = on,
            TermControl::FullReset => {
                self.sync_started = None;
                self.color_scheme_updates = false;
                self.modify_other_keys = 0;
                self.parked = None;
                self.zones.zones.clear();
                self.images.clear();
                self.forget_input();
                self.at_prompt = false;
                self.note_marker_open = false;
                self.scroll_anchor = self.row_address(0);
                self.dirty = true;
            }
        }
    }

    /// Undoes what an app that crashed or was killed left behind, so that the
    /// mouse and keys don't type garbage at the prompt.
    fn reset_leftover_modes(&mut self) {
        self.sync_started = None;
        self.modify_other_keys = 0;
        self.color_scheme_updates = false;
        let mode = *self.term.mode();
        if self.is_alt_screen() {
            return;
        }
        let mut reset = String::new();
        if mode.intersects(TermMode::MOUSE_MODE) {
            reset += "\x1b[?1000;1002;1003l";
        }
        if mode.contains(TermMode::FOCUS_IN_OUT) {
            reset += "\x1b[?1004l";
        }
        if mode.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL) {
            reset += "\x1b[<65535u\x1b[=0u";
            self.firewall.forget_keyboard_modes();
        }
        if mode.contains(TermMode::APP_CURSOR) {
            reset += "\x1b[?1l";
        }
        if mode.contains(TermMode::APP_KEYPAD) {
            reset += "\x1b>";
        }
        if !mode.contains(TermMode::SHOW_CURSOR) {
            reset += "\x1b[?25h";
        }
        // Editors leave their own cursor shape.
        let style = self.term.cursor_style();
        if let Some(shells) = self.shells_cursor.take().filter(|s| *s != style) {
            let number = match shells.shape {
                _ if shells == self.term_config.default_cursor_style => 0,
                AlacCursorShape::Underline => 4,
                AlacCursorShape::Beam => 6,
                _ => 2,
            };
            let blinks = u8::from(shells.blinking && number > 0);
            reset += &format!("\x1b[{} q", number - blinks);
        }
        if !reset.is_empty() {
            self.processor.advance(&mut self.term, reset.as_bytes());
        }
    }

    fn forget_input(&mut self) {
        self.input_start = None;
        self.edit_start = None;
        self.continuations.clear();
        self.line_move = None;
    }

    pub(crate) fn is_at_prompt(&self) -> bool {
        self.at_prompt
    }

    /// Whether a shell is waiting for a command and said where it is typed.
    pub fn has_prompt_mark(&self) -> bool {
        self.at_prompt && self.input_start.is_some()
    }

    /// Where a grid row's cells are in memory. Rows keep their memory when they
    /// scroll, which tells how far they went.
    fn row_address(&self, line: i32) -> usize {
        std::ptr::from_ref(&self.term.grid()[Line(line)][Column(0)]) as usize
    }

    /// Every remembered place in the output, as (line, column).
    fn for_each_position(&mut self, mut f: impl FnMut(&mut i32, &mut usize)) {
        for z in &mut self.zones.zones {
            f(&mut z.prompt_line, &mut 0);
            if let Some(l) = &mut z.command_line {
                f(l, &mut z.command_col);
            }
            if let Some(l) = &mut z.output_start_line {
                f(l, &mut 0);
            }
            if let Some(l) = &mut z.finished_line {
                f(l, &mut 0);
            }
            if let Some((l, c)) = &mut z.output_end {
                f(l, c);
            }
        }
        for (l, c) in [&mut self.input_start, &mut self.edit_start].into_iter().flatten() {
            f(l, c);
        }
        for (l, from, _) in &mut self.continuations {
            f(l, from);
        }
        self.images.for_each_anchor(|l| f(l, &mut 0));
    }

    /// First row of every line of output, bottom to top, split at the cursor's
    /// line: (that line and those above it, those below it).
    fn line_starts(&self) -> (Vec<i32>, Vec<i32>) {
        let grid = self.term.grid();
        let last = self.term.last_column();
        let (top, bottom) = self.topmost_and_bottommost();
        let starts = |line: i32| line == top || !grid[Line(line - 1)][last].flags.contains(Flags::WRAPLINE);
        let cursor = grid.cursor.point.line.0;
        let above: Vec<i32> = (top..=cursor).rev().filter(|&l| starts(l)).collect();
        let below = (cursor + 1..=bottom).filter(|&l| starts(l)).collect();
        (above, below)
    }

    fn text_positions(&mut self) -> Vec<TextPosition> {
        let (above, below) = self.line_starts();
        let cols = self.term.columns();
        let mut out = Vec::new();
        self.for_each_position(|&mut line, &mut col| {
            // `above` runs downwards in line numbers.
            let up = above.partition_point(|&start| start > line);
            let (n, start) = if below.first().is_some_and(|&b| line >= b) {
                let down = below.partition_point(|&start| start <= line);
                (-(down as i32), below[down - 1])
            } else {
                (up as i32, above.get(up).copied().unwrap_or(line))
            };
            out.push((n, (line - start).max(0) as usize * cols + col));
        });
        out
    }

    fn restore_text_positions(&mut self, positions: &[TextPosition]) {
        let (above, below) = self.line_starts();
        let cols = self.term.columns();
        let mut next = positions.iter();
        self.for_each_position(|line, col| {
            let Some(&(n, offset)) = next.next() else { return };
            let start = if n >= 0 {
                above.get(n as usize)
            } else {
                below.get((-n - 1) as usize)
            };
            // A line that no longer exists goes out of range and is dropped.
            *line = start.map_or(i32::MIN / 2, |s| s + (offset / cols) as i32);
            *col = offset % cols;
        });
        self.prune_positions();
    }

    /// Forgets places that have left the scrollback.
    fn prune_positions(&mut self) {
        let top = self.term.topmost_line().0;
        self.zones.shift_lines(0, top);
        self.images.shift_lines(0, top);
        if self.input_start.is_some_and(|(l, _)| l < top) {
            self.input_start = None;
        }
        if self.edit_start.is_some_and(|(l, _)| l < top) {
            self.edit_start = None;
        }
        self.continuations.retain(|c| c.0 >= top);
    }

    /// The main screen is back after a full-screen app.
    fn unpark(&mut self) {
        if self.is_alt_screen() {
            return;
        }
        self.images.leave_alt_screen();
        if let Some(positions) = self.parked.take() {
            if self.resized_while_parked {
                self.restore_text_positions(&positions);
                self.scroll_anchor = self.row_address(0);
            }
        }
    }

    /// Minimum command run time that gets a "took Ns" note; zero disables.
    pub fn set_command_duration_threshold(&mut self, threshold: Duration) {
        self.duration_threshold = threshold;
    }

    /// Tracks OSC 133 marks to time commands, track prompt input boundaries,
    /// and anchor a duration note to the prompt that follows a long-running one.
    fn on_prompt_mark(&mut self, mark: PromptMark) {
        match mark {
            // fish marks it too, next to our own integration.
            PromptMark::CommandExecuted if !self.at_prompt && self.command_started.is_some() => {
                self.announced_command = None;
            }
            PromptMark::CommandExecuted => {
                self.close_note_marker();
                let cmd = match self.announced_command.take() {
                    Some(cmd) => {
                        let cmd = cmd.trim_end().to_string();
                        Some(cmd).filter(|c| !c.is_empty() && !c.starts_with(char::is_whitespace))
                    }
                    None => self.extract_executed_command(),
                };
                if cmd.is_some() {
                    self.last_executed_command = cmd;
                }
                self.at_prompt = false;
                self.forget_input();
                self.command_started = Some(Instant::now());
                self.shells_cursor = Some(self.term.cursor_style());
            }
            PromptMark::CommandFinished { exit_code } => {
                self.at_prompt = false;
                self.forget_input();
                self.reset_leftover_modes();
                let Some(started) = self.command_started.take() else {
                    return;
                };
                let took = started.elapsed();
                if self.duration_threshold.is_zero() || took < self.duration_threshold {
                    return;
                }
                let failed = exit_code.is_some_and(|c| c != 0);
                let mut text = format!("took {}", format_duration(took));
                if let Some(code) = exit_code.filter(|&c| c != 0) {
                    text.push_str(&format!(" \u{b7} exit {code}"));
                }
                let id = self.next_note_id;
                self.next_note_id = self.next_note_id.wrapping_add(1).max(1);
                if self.notes.len() >= MAX_ANNOTATIONS {
                    if let Some(&oldest) = self.notes.keys().min() {
                        self.notes.remove(&oldest);
                    }
                }
                self.notes.insert(id, (text, failed));
                self.pending_note = Some(id);
            }
            PromptMark::PromptStart(redraw) => {
                self.at_prompt = false;
                self.prompt_redraw = redraw;
                self.forget_input();
                // Several integrations may each mark the same prompt (e.g.
                // WezTerm's plus ours): only a new note replaces the marker.
                if let Some(id) = self.pending_note.take() {
                    self.open_note_marker(id);
                }
            }
            PromptMark::CommandInputStart => {
                let pt = self.term.grid().cursor.point;
                self.input_start = Some((pt.line.0, pt.column.0));
                self.edit_start = self.input_start;
                self.continuations.clear();
                self.at_prompt = true;
            }
            PromptMark::ContinuationStart => {
                let pt = self.term.grid().cursor.point;
                self.continuations.retain(|c| c.0 < pt.line.0);
                self.continuations.push((pt.line.0, pt.column.0, pt.column.0));
            }
            PromptMark::ContinuationEnd => {
                let pt = self.term.grid().cursor.point;
                if let Some(last) = self.continuations.last_mut().filter(|c| c.0 == pt.line.0) {
                    last.2 = pt.column.0;
                }
                self.edit_start = Some((pt.line.0, pt.column.0));
            }
        }
    }

    /// Whether grid line `line` carries the note marker with this OSC 8 id.
    fn line_has_mark(&self, line: Line, id: &str) -> bool {
        if line < self.term.topmost_line() {
            return false;
        }
        let row = &self.term.grid()[line];
        (0..self.term.columns()).any(|c| {
            row[Column(c)]
                .hyperlink()
                .is_some_and(|h| h.id() == id && h.uri().starts_with(MARK_SCHEME))
        })
    }

    fn open_note_marker(&mut self, id: u32) {
        self.close_note_marker();
        let open = format!("\x1b]8;id={MARK_ID_PREFIX}{id};{MARK_SCHEME}{id}\x07");
        self.processor.advance(&mut self.term, open.as_bytes());
        self.note_marker_open = true;
    }

    fn close_note_marker(&mut self) {
        if self.note_marker_open {
            self.processor.advance(&mut self.term, b"\x1b]8;;\x07");
            self.note_marker_open = false;
        }
    }

    pub fn update_configs(&mut self, security_cfg: SecurityConfig, paste_cfg: PasteConfig) {
        self.firewall.update_security(security_cfg);
        self.paste_cfg = paste_cfg;
    }

    #[cfg(test)]
    pub(crate) fn debug_grid(&self) -> &alacritty_terminal::grid::Grid<Cell> {
        self.term.grid()
    }

    pub fn set_focused(&mut self, focused: bool) {
        if self.term.is_focused != focused {
            self.term.is_focused = focused;
            self.dirty = true;
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<VtEvent> {
        let mut positioned = std::mem::take(&mut self.events_buf);
        let mut scratch = std::mem::take(&mut self.firewall_scratch);
        let mut out_events = Vec::new();
        {
            let sanitized = self
                .firewall
                .process_with_offsets_into(bytes, &mut scratch, &mut positioned);
            let mut cursor_pos = 0usize;

            for (offset, ev) in positioned.drain(..) {
                if offset > cursor_pos {
                    self.advance_and_shift_zones(&sanitized[cursor_pos..offset]);
                    cursor_pos = offset;
                }
                match &ev {
                    VtEvent::PromptMark(mark) => {
                        let cursor = self.term.grid().cursor.point;
                        self.zones.on_mark(cursor.line.0, *mark);
                        if matches!(mark, PromptMark::CommandInputStart) {
                            if let Some(z) = self.zones.zones.last_mut() {
                                z.command_col = cursor.column.0;
                            }
                        }
                        if matches!(mark, PromptMark::CommandFinished { .. }) && cursor.column.0 > 0 {
                            // Output without a trailing newline: its last line is
                            // the one the cursor sits on.
                            if let Some(z) = self.zones.zones.last_mut() {
                                z.output_end = Some((cursor.line.0, cursor.column.0));
                            }
                        }
                        self.on_prompt_mark(*mark);
                    }
                    VtEvent::Control(control) => {
                        self.on_control(*control);
                        continue;
                    }
                    VtEvent::CommandLine(cmd) => {
                        self.announced_command = Some(cmd.clone());
                        continue;
                    }
                    // The terminal reports these itself, also when they come from
                    // a restored title or an app's reset.
                    VtEvent::Bell | VtEvent::TitleChanged(_) => continue,
                    VtEvent::HyperlinkStart { id, uri } => {
                        self.hyperlinks.record(id.clone(), uri.clone());
                    }
                    VtEvent::KittyGraphicsChunk(payload) => {
                        let pt = self.term.grid().cursor.point;
                        let alt = self.is_alt_screen();
                        let result = self.images.handle_kitty_chunk(payload, pt.line.0, pt.column.0, alt);
                        if let Some(reply) = result.reply {
                            self.events.reply(reply);
                        }
                        if let Some((cols, rows)) = result.advance {
                            self.advance_and_shift_zones(&b"\n".repeat(rows.saturating_sub(1)));
                            let col = (pt.column.0 + cols).min(self.term.columns() - 1);
                            self.advance_and_shift_zones(format!("\x1b[{}G", col + 1).as_bytes());
                        }
                        self.dirty = true;
                        continue;
                    }
                    VtEvent::SixelPayload(payload) => {
                        let pt = self.term.grid().cursor.point;
                        let alt = self.is_alt_screen();
                        if let Some(rows) = self.images.handle_sixel(payload, pt.line.0, pt.column.0, alt) {
                            // The text goes on below the picture, not over it.
                            self.advance_and_shift_zones(&b"\n".repeat(rows.saturating_sub(1)));
                        }
                        self.dirty = true;
                        continue;
                    }
                    _ => {}
                }
                out_events.push(ev);
            }

            if cursor_pos < sanitized.len() {
                self.advance_and_shift_zones(&sanitized[cursor_pos..]);
            }
        }
        self.firewall_scratch = scratch;
        self.events_buf = positioned;

        for event in self.events.drain() {
            out_events.extend(match event {
                Bridged::Event(ev) => Some(ev),
                Bridged::ColorQuery(index, format) => {
                    self.color_for_query(index).map(|c| VtEvent::PtyWrite(format(c)))
                }
                Bridged::PixelSizeQuery(format) => (self.cell_px.0 > 0).then(|| {
                    VtEvent::PtyWrite(format(WindowSize {
                        num_lines: self.term.screen_lines() as u16,
                        num_cols: self.term.columns() as u16,
                        cell_width: self.cell_px.0,
                        cell_height: self.cell_px.1,
                    }))
                }),
            });
        }
        out_events
    }

    /// The colour an app asked for: one it set itself, or the theme's.
    fn color_for_query(&self, index: usize) -> Option<Rgb> {
        if index < alacritty_terminal::term::color::COUNT {
            if let Some(rgb) = self.term.colors()[index] {
                return Some(rgb);
            }
        }
        let theme = self.theme.as_ref()?;
        let [r, g, b] = match index {
            0..=255 => indexed_256_color(index as u8, theme),
            _ if index == NamedColor::Foreground as usize => rgb_arr(theme.fg),
            _ if index == NamedColor::Background as usize => rgb_arr(theme.bg),
            _ if index == NamedColor::Cursor as usize => rgb_arr(theme.cursor),
            _ => return None,
        };
        Some(Rgb { r, g, b })
    }

    fn advance_and_shift_zones(&mut self, mut bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // Limit a duration-note marker to the first prompt line that prints
        // something: close it at the first CR/LF reached with the cursor past
        // column 0. Leading blank lines (e.g. a prompt's own newline) don't count.
        while self.note_marker_open {
            let Some(pos) = memchr::memchr2(b'\r', b'\n', bytes) else {
                break;
            };
            self.advance_raw(&bytes[..pos]);
            if self.term.grid().cursor.point.column.0 > 0 {
                self.close_note_marker();
            }
            self.advance_raw(&bytes[pos..pos + 1]);
            bytes = &bytes[pos + 1..];
        }
        self.advance_raw(bytes);
    }

    fn advance_raw(&mut self, mut bytes: &[u8]) {
        // A row scrolled so far that its memory is used again can't be followed:
        // take output that long in pieces.
        let most_lines = self.term_config.scrolling_history.max(self.term.screen_lines());
        while bytes.len() > most_lines {
            let Some(end) = memchr::memchr_iter(b'\n', bytes).nth(most_lines - 1) else {
                break;
            };
            self.advance_tracked(&bytes[..=end]);
            bytes = &bytes[end + 1..];
        }
        self.advance_tracked(bytes);
    }

    fn advance_tracked(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let had_history = self.term.grid().history_size();
        let was_alt = self.is_alt_screen();
        self.advance_term_fast(bytes);
        self.dirty = true;
        if self.is_alt_screen() {
            return;
        }
        let history = self.term.grid().history_size();
        // (After a full-screen app the main screen's history is as it was, and
        // what `had_history` counted is something else.)
        let grown = if was_alt { 0 } else { history.saturating_sub(had_history) };
        let anchor = self.scroll_anchor;
        let at_anchor = |lines: usize| self.row_address(-(lines as i32)) == anchor;
        let scrolled = if at_anchor(grown) {
            grown
        } else {
            (0..=history).find(|&n| at_anchor(n)).unwrap_or(grown)
        };
        if scrolled > 0 {
            let (delta, top) = (scrolled as i32, self.term.topmost_line().0);
            self.zones.shift_lines(delta, top);
            self.images.shift_lines(delta, top);
            for (line, _) in [&mut self.input_start, &mut self.edit_start].into_iter().flatten() {
                *line -= delta;
            }
            for c in &mut self.continuations {
                c.0 -= delta;
            }
            self.prune_positions();
        } else if !was_alt && history < had_history {
            self.prune_positions();
        }
        self.scroll_anchor = self.row_address(0);
    }

    fn advance_term_fast(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            if self.vte_tracker.is_ground() {
                if bytes[i] == b'\r' {
                    let grid = self.term.grid_mut();
                    grid.cursor.point.column = Column(0);
                    grid.cursor.input_needs_wrap = false;
                    i += 1;
                    continue;
                }

                let run = ascii_printable_run_len(&bytes[i..]);
                if run >= 1 && self.can_bulk_ascii() {
                    let cols = self.term.columns();
                    let col = self.term.grid().cursor.point.column.0;
                    let avail = cols.saturating_sub(col + 1);
                    let n = run.min(avail);
                    if n >= 1 {
                        let grid = self.term.grid_mut();
                        let line = grid.cursor.point.line;
                        let fg = grid.cursor.template.fg;
                        let bg = grid.cursor.template.bg;
                        let flags = grid.cursor.template.flags;
                        let slice = &mut grid[line][Column(col)..Column(col + n)];
                        if !slice.iter().any(|c| {
                            c.flags.intersects(
                                Flags::WIDE_CHAR
                                    | Flags::WIDE_CHAR_SPACER
                                    | Flags::LEADING_WIDE_CHAR_SPACER,
                            )
                        }) {
                            for (idx, cell) in slice.iter_mut().enumerate() {
                                cell.c = bytes[i + idx] as char;
                                cell.fg = fg;
                                cell.bg = bg;
                                cell.flags = flags;
                                if cell.extra.is_some() {
                                    cell.extra = None;
                                }
                            }
                            grid.cursor.point.column.0 += n;
                            i += n;
                            self.last_bulk = Some(bytes[i - 1]);
                            continue;
                        }
                    }
                }

                // Fast-path complete CSI sequences in ground without calling vte_tracker byte-by-byte.
                if bytes[i] == 0x1B && i + 2 < bytes.len() && bytes[i + 1] == b'[' {
                    let mut j = i + 2;
                    while j < bytes.len() && (0x20..=0x3F).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j < bytes.len() && (0x40..=0x7E).contains(&bytes[j]) {
                        // "Repeat the last character": the parser doesn't know
                        // what the fast path wrote.
                        if let (b'b', Some(last)) = (bytes[j], self.last_bulk) {
                            let count = std::str::from_utf8(&bytes[i + 2..j]).unwrap_or("0");
                            let count = if count.is_empty() { Ok(1) } else { count.parse::<u16>() };
                            for _ in 0..count.map_or(0, |n| n.max(1)) {
                                self.term.input(last as char);
                            }
                            i = j + 1;
                            continue;
                        }
                        self.processor.advance(&mut self.term, &bytes[i..=j]);
                        i = j + 1;
                        continue;
                    }
                }

                // Feed non-bulk byte(s) up to the next CR or bulk-eligible ASCII run.
                let start = i;
                while i < bytes.len() {
                    if self.vte_tracker.is_ground() {
                        if i > start && bytes[i] == b'\r' {
                            break;
                        }
                        if i > start && ascii_printable_run_len(&bytes[i..]) >= 4 {
                            break;
                        }
                        if i > start && bytes[i] == 0x1B && i + 2 < bytes.len() && bytes[i + 1] == b'[' {
                            break;
                        }
                        if bytes[i] >= 0x20 {
                            self.last_bulk = None;
                        }
                    }
                    self.vte_tracker.advance_byte(bytes[i]);
                    i += 1;
                }
                self.processor.advance(&mut self.term, &bytes[start..i]);
            } else {
                let start = i;
                while i < bytes.len() && !self.vte_tracker.is_ground() {
                    self.vte_tracker.advance_byte(bytes[i]);
                    i += 1;
                }
                self.processor.advance(&mut self.term, &bytes[start..i]);
            }
        }
    }

    #[inline]
    fn can_bulk_ascii(&self) -> bool {
        // A selection doesn't matter here: printing never changes it (only
        // scrolling and clearing do), and every click leaves one behind.
        if self.term.mode().contains(TermMode::INSERT) {
            return false;
        }
        let cursor = &self.term.grid().cursor;
        if cursor.input_needs_wrap || cursor.template.extra.is_some() {
            return false;
        }
        let cs = &cursor.charsets;
        cs[CharsetIndex::G0] == StandardCharset::Ascii
            && cs[CharsetIndex::G1] == StandardCharset::Ascii
            && cs[CharsetIndex::G2] == StandardCharset::Ascii
            && cs[CharsetIndex::G3] == StandardCharset::Ascii
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let dims = TermDimensions {
            cols: cols.max(2) as usize,
            rows: rows.max(2) as usize,
        };
        let note = if dims.cols == self.term.columns() { None } else { self.clear_prompt_to_redraw() };
        let positions = if self.is_alt_screen() {
            // The main screen is out of reach; its marks are sorted out later.
            self.resized_while_parked = true;
            None
        } else {
            Some(self.text_positions())
        };
        self.term.resize(dims);
        if let Some(positions) = positions {
            self.restore_text_positions(&positions);
            self.scroll_anchor = self.row_address(0);
        }
        if let Some(id) = note {
            self.open_note_marker(id);
        }
        self.held_frame = None;
        self.dirty = true;
    }

    /// Blanks the prompt before the width changes. The shell is about to draw it
    /// again, starting as many rows above the cursor as it had used at the old
    /// width. Were those rows re-wrapped, it would start in the wrong one and
    /// wipe out output above the prompt, or leave parts of the old one behind.
    /// Returns the note that was shown next to the prompt.
    fn clear_prompt_to_redraw(&mut self) -> Option<u32> {
        if !self.at_prompt || self.is_alt_screen() {
            return None;
        }
        let first = match self.prompt_redraw {
            PromptRedraw::Nothing => return None,
            PromptRedraw::All => self.zones.zones.last()?.prompt_line,
            PromptRedraw::LastLine => self.edit_start?.0,
        };
        let (top, last_col) = (self.term.topmost_line().0, self.term.last_column());
        let cursor = self.term.grid().cursor.point.line.0;
        if !(top..=cursor).contains(&first) {
            return None;
        }
        let mut start = first;
        while start > top && self.term.grid()[Line(start - 1)][last_col].flags.contains(Flags::WRAPLINE) {
            start -= 1;
        }
        let row = &self.term.grid()[Line(start)];
        let note = (0..self.term.columns()).find_map(|c| {
            let link = row[Column(c)].hyperlink()?;
            link.uri().strip_prefix(MARK_SCHEME)?.parse().ok()
        });
        let columns = self.term.columns();
        let grid = self.term.grid_mut();
        for line in start..grid.screen_lines() as i32 {
            for col in 0..columns {
                grid[Line(line)][Column(col)] = Cell::default();
            }
        }
        // Shells return to the first column before anything else.
        grid.cursor.point.column = Column(0);
        grid.cursor.input_needs_wrap = false;
        note
    }

    pub fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn take_last_executed_command(&mut self) -> Option<String> {
        self.last_executed_command.take()
    }

    /// Returns `(viewport_row, cursor_col, typed_input)` when actively at a shell
    /// prompt on the live screen with the cursor at the end of typed input.
    pub fn current_prompt_input(&self) -> Option<(usize, usize, String)> {
        if !self.at_prompt || self.is_alt_screen() || self.term.grid().display_offset() != 0 {
            return None;
        }
        let (start_line, start_col) = self.input_start?;
        let grid = self.term.grid();
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        let cur = grid.cursor.point;
        let cur_line = cur.line.0;
        let cur_col = cur.column.0;

        if cur_line < 0 || (cur_line as usize) >= rows {
            return None;
        }
        if start_line < self.term.topmost_line().0 {
            return None;
        }
        if (cur_line, cur_col) <= (start_line, start_col) {
            return None;
        }

        // Cursor must sit at the end of the typed line (no non-space text after it).
        let cur_row = &grid[Line(cur_line)];
        for c in cur_col..cols {
            let cell = &cur_row[Column(c)];
            if cell.c != ' '
                && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                && !cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            {
                return None;
            }
        }
        if cols > 0
            && cur_row[Column(cols - 1)].flags.contains(Flags::WRAPLINE)
            && ((cur_line + 1) as usize) < rows
        {
            let next_row = &grid[Line(cur_line + 1)];
            if (0..cols).any(|c| next_row[Column(c)].c != ' ') {
                return None;
            }
        }

        let mut typed = String::new();
        for l in start_line..=cur_line {
            let row = &grid[Line(l)];
            let c0 = if l == start_line { start_col.min(cols) } else { 0 };
            let c1 = if l == cur_line { cur_col.min(cols) } else { cols };
            let mut seg = String::new();
            for c in c0..c1 {
                let cell = &row[Column(c)];
                if self.in_continuation_prompt(l, c) {
                    continue;
                }
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                seg.push(cell.c);
            }
            let wrapped = cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            if l < cur_line && !wrapped {
                typed.push_str(seg.trim_end_matches(' '));
                typed.push('\n');
            } else {
                typed.push_str(&seg);
            }
        }

        if typed.is_empty() || typed.starts_with(char::is_whitespace) {
            return None;
        }
        Some((cur_line as usize, cur_col, typed))
    }

    fn in_continuation_prompt(&self, line: i32, col: usize) -> bool {
        self.continuations.iter().any(|&(l, from, to)| l == line && (from..to).contains(&col))
    }

    /// Whether anything is typed at the prompt, wherever the cursor is in it.
    pub fn has_prompt_input(&self) -> bool {
        let Some(start) = self.input_start.filter(|_| self.at_prompt && !self.is_alt_screen()) else {
            return false;
        };
        let grid = self.term.grid();
        if (grid.cursor.point.line.0, grid.cursor.point.column.0) != start {
            return true;
        }
        let row = &grid[Line(start.0)];
        (start.1..self.term.columns()).any(|c| row[Column(c)].c != ' ')
    }

    fn extract_executed_command(&self) -> Option<String> {
        let (start_line, start_col) = self.input_start?;
        if self.is_alt_screen() || start_line < self.term.topmost_line().0 {
            return None;
        }
        let grid = self.term.grid();
        let cols = self.term.columns();
        let bottom = self.term.bottommost_line().0;
        let cur_line = grid.cursor.point.line.0;
        let mut end_line = cur_line.max(start_line).min(bottom);

        while end_line + 1 <= bottom
            && cols > 0
            && grid[Line(end_line)][Column(cols - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            end_line += 1;
        }

        let mut cmd = String::new();
        for l in start_line..=end_line {
            let row = &grid[Line(l)];
            let c0 = if l == start_line { start_col.min(cols) } else { 0 };
            let mut seg = String::with_capacity(cols.saturating_sub(c0));
            for c in c0..cols {
                let cell = &row[Column(c)];
                if self.in_continuation_prompt(l, c) {
                    continue;
                }
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                seg.push(cell.c);
            }
            let wrapped = cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            if l < end_line && wrapped {
                cmd.push_str(&seg);
            } else {
                cmd.push_str(seg.trim_end_matches(' '));
                if l < end_line {
                    cmd.push('\n');
                }
            }
        }
        let trimmed = cmd.trim_end();
        if trimmed.is_empty() || trimmed.starts_with(char::is_whitespace) {
            return None;
        }
        Some(trimmed.to_string())
    }

    /// Number of scrollback lines currently held (cheap; no snapshot needed).
    pub fn history_size(&self) -> usize {
        self.term.grid().history_size()
    }

    /// Lines scrolled back from the bottom (0 = live view).
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    pub fn cols(&self) -> usize {
        self.term.columns()
    }

    pub fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    pub fn scroll_display(&mut self, delta_lines: i32) {
        if delta_lines != 0 {
            self.term.scroll_display(Scroll::Delta(delta_lines));
            self.dirty = true;
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.term.grid().display_offset() != 0 {
            self.term.scroll_display(Scroll::Bottom);
            self.dirty = true;
        }
    }

    pub fn scroll_to_offset(&mut self, target_offset: usize) {
        let cur = self.term.grid().display_offset() as i32;
        let delta = target_offset as i32 - cur;
        self.scroll_display(delta);
    }

    pub fn scroll_to_prompt(&mut self, direction: i32) -> bool {
        if self.zones.zones.is_empty() || direction == 0 {
            return false;
        }
        let current_top = -(self.term.grid().display_offset() as i32);
        let target_line = if direction < 0 {
            self.zones
                .zones
                .iter()
                .rev()
                .map(|z| z.prompt_line)
                .find(|&line| line < current_top)
        } else {
            self.zones
                .zones
                .iter()
                .map(|z| z.prompt_line)
                .find(|&line| line > current_top)
        };

        if let Some(line) = target_line {
            let max_history = self.term.grid().history_size() as i32;
            let desired_offset = (-line).clamp(0, max_history) as usize;
            self.scroll_to_offset(desired_offset);
            true
        } else if direction > 0 && self.term.grid().display_offset() > 0 {
            self.scroll_to_bottom();
            true
        } else {
            false
        }
    }

    pub fn start_simple_selection(&mut self, col: usize, row: usize) {
        self.start_selection(col, row, SelectionType::Simple);
    }

    pub fn start_selection(&mut self, col: usize, row: usize, kind: SelectionType) {
        let point = self.viewport_to_grid_point(col, row);
        self.term.selection = Some(Selection::new(kind, point, Side::Left));
        self.dirty = true;
    }

    /// Moves the dragged end of the selection to the cell. The cell the drag
    /// started on and the one under the pointer are both selected, whichever
    /// direction the drag goes.
    pub fn update_selection(&mut self, col: usize, row: usize) {
        let point = self.viewport_to_grid_point(col, row);
        if let Some(sel) = &mut self.term.selection {
            sel.update(point, Side::Right);
            sel.include_all();
            self.dirty = true;
        }
    }

    /// Moves the far end of the current selection to the cell (Shift+click),
    /// or starts a new selection there when nothing is selected. The other end
    /// stays where it was, even if it has scrolled out of view.
    pub fn extend_selection(&mut self, col: usize, row: usize) {
        if self.term.selection.is_some() {
            self.update_selection(col, row);
        } else {
            self.start_simple_selection(col, row);
        }
    }

    pub fn has_selection(&self) -> bool {
        self.term.selection.as_ref().is_some_and(|s| !s.is_empty())
    }

    /// First line and last cell (inclusive) of the output of the command in
    /// zone `idx`, with trailing blank lines dropped. `None` when it printed
    /// nothing or its output has scrolled out of the scrollback.
    fn zone_output_bounds(&self, idx: usize) -> Option<(i32, Point)> {
        let zones = &self.zones.zones;
        let z = zones.get(idx)?;
        let start = z.output_start_line?.max(self.term.topmost_line().0);
        let next_prompt = zones.get(idx + 1).map(|n| n.prompt_line);
        let last_col = self.term.last_column();
        // Output that stops mid-line (no trailing newline, or still running).
        let partial = match (z.output_end, z.finished_line.or(next_prompt)) {
            (Some(end), _) => Some(end),
            (None, Some(_)) => None,
            (None, None) => {
                let c = self.term.grid().cursor.point;
                Some((c.line.0, c.column.0))
            }
        };
        if let Some((line, col)) = partial.filter(|&(_, col)| col > 0) {
            return (line >= start).then(|| (start, Point::new(Line(line), Column(col - 1))));
        }
        let mut end_excl = match partial {
            Some((line, _)) => line,
            None => z.finished_line.or(next_prompt)?,
        };
        if let Some(np) = next_prompt {
            end_excl = end_excl.min(np);
        }
        let mut end = end_excl.min(self.term.bottommost_line().0 + 1) - 1;
        let grid = self.term.grid();
        while end >= start
            && grid[Line(end)]
                .into_iter()
                .all(|c| c.c == ' ' || c.c == '\0' || c.flags.contains(Flags::WIDE_CHAR_SPACER))
        {
            end -= 1;
        }
        (end >= start).then(|| (start, Point::new(Line(end), last_col)))
    }

    /// Bounds of a command together with its output: from where the typed
    /// command starts (after the prompt) to the output's last cell. Falls back
    /// to the output alone when the shell did not mark the command (OSC
    /// 133;B) or the command has scrolled out of the scrollback.
    fn zone_block_bounds(&self, idx: usize) -> Option<(Point, Point)> {
        let (out_start, end) = self.zone_output_bounds(idx)?;
        let z = &self.zones.zones[idx];
        let start = match z.command_line {
            Some(l) if l < out_start && l >= self.term.topmost_line().0 => {
                Point::new(Line(l), Column(z.command_col.min(self.term.last_column().0)))
            }
            _ => Point::new(Line(out_start), Column(0)),
        };
        Some((start, end))
    }

    /// Index of the prompt block (prompt, command and its output) that holds
    /// the viewport row.
    fn zone_at_row(&self, row: usize) -> Option<usize> {
        let line = self.viewport_to_grid_point(0, row).line.0;
        self.zones
            .zones
            .partition_point(|z| z.prompt_line <= line)
            .checked_sub(1)
    }

    fn select_range(&mut self, start: Point, end: Point) {
        let mut sel = Selection::new(SelectionType::Simple, start, Side::Left);
        sel.update(end, Side::Right);
        self.term.selection = Some(sel);
        self.dirty = true;
    }

    /// Selects a command and its output, for the prompt block that holds the viewport row
    /// (clicking its prompt line counts too). Returns the number of lines, or
    /// `None` when there is no shell-integration output there.
    pub fn select_output_at(&mut self, row: usize) -> Option<usize> {
        let (start, end) = self.zone_at_row(row).and_then(|i| self.zone_block_bounds(i))?;
        self.select_range(start, end);
        Some((end.line.0 - start.line.0 + 1) as usize)
    }

    fn zone_output_text(&self, idx: usize) -> Option<(String, usize)> {
        let (start, end) = self.zone_block_bounds(idx)?;
        let text = self.term.bounds_to_string(start, end);
        Some((text.trim_end_matches('\n').to_string(), (end.line.0 - start.line.0 + 1) as usize))
    }

    /// Line count of a command and its output, for the prompt block that holds the
    /// viewport row, without copying its text.
    pub fn output_lines_at(&self, row: usize) -> Option<usize> {
        let (start, end) = self.zone_block_bounds(self.zone_at_row(row)?)?;
        Some((end.line.0 - start.line.0 + 1) as usize)
    }

    pub fn has_last_output(&self) -> bool {
        self.last_output_zone().is_some()
    }

    /// Text and line count of a command and its output, for the prompt block that holds
    /// the viewport row.
    pub fn output_text_at(&self, row: usize) -> Option<(String, usize)> {
        self.zone_output_text(self.zone_at_row(row)?)
    }

    /// Newest zone whose output is still in scrollback (the running command's
    /// output so far, if it has printed any).
    fn last_output_zone(&self) -> Option<usize> {
        // Only the newest few blocks are worth looking at: an empty output is
        // common (`cd`), but hundreds of them in a row are not.
        let n = self.zones.zones.len();
        (n.saturating_sub(64)..n).rev().find(|&i| self.zone_output_bounds(i).is_some())
    }

    /// Text and line count of the most recent command and its output.
    pub fn last_output_text(&self) -> Option<(String, usize)> {
        self.zone_output_text(self.last_output_zone()?)
    }

    /// Selects the most recent command and its output and scrolls so its first line
    /// is in view. Returns its line count.
    pub fn select_last_output(&mut self) -> Option<usize> {
        let (start, end) = self.zone_block_bounds(self.last_output_zone()?)?;
        self.select_range(start, end);
        let start = start.line.0;
        let top = -(self.term.grid().display_offset() as i32);
        let bottom = top + self.term.screen_lines() as i32 - 1;
        if start < top || start > bottom {
            let max_history = self.term.grid().history_size() as i32;
            self.scroll_to_offset((-start).clamp(0, max_history) as usize);
        }
        Some((end.line.0 - start + 1) as usize)
    }

    pub fn clear_selection(&mut self) {
        if self.term.selection.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn select_all(&mut self) {
        let topmost = self.term.topmost_line();
        let bottommost = self.term.bottommost_line();
        let last_col = self.term.last_column();
        let mut sel = Selection::new(SelectionType::Simple, Point::new(topmost, Column(0)), Side::Left);
        sel.update(Point::new(bottommost, last_col), Side::Right);
        self.term.selection = Some(sel);
        self.dirty = true;
    }

    pub fn selected_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    pub fn clear_scrollback(&mut self) {
        self.term.grid_mut().clear_history();
        self.prune_positions();
        self.dirty = true;
    }

    pub fn copy_all_scrollback(&self) -> String {
        let grid = self.term.grid();
        let topmost = self.term.topmost_line().0;
        let bottommost = self.term.bottommost_line().0;
        let cols = self.term.columns();
        let mut lines_out = Vec::new();
        let mut current = String::new();

        for l in topmost..=bottommost {
            let row = &grid[Line(l)];
            let mut line_str = String::with_capacity(cols);
            let mut wrapped = false;
            // A tab already stands for the blanks up to the next stop.
            let mut after_tab = false;
            for c_idx in 0..cols {
                let cell = &row[Column(c_idx)];
                if c_idx + 1 == cols && cell.flags.contains(Flags::WRAPLINE) {
                    wrapped = true;
                }
                after_tab &= cell.c == ' ' && c_idx % 8 != 0;
                if after_tab {
                    continue;
                }
                after_tab = cell.c == '\t';
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                line_str.push(cell.c);
                if let Some(zw) = cell.zerowidth() {
                    for &zc in zw {
                        line_str.push(zc);
                    }
                }
            }
            if wrapped {
                current.push_str(&line_str);
            } else {
                let trimmed = line_str.trim_end_matches(' ');
                current.push_str(trimmed);
                lines_out.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            lines_out.push(current.trim_end_matches(' ').to_string());
        }
        while lines_out.last().is_some_and(|s| s.is_empty()) {
            lines_out.pop();
        }
        lines_out.join("\n")
    }

    pub fn snapshot(
        &self,
        theme: &ThemePalette,
        active_search: Option<&[SearchMatch]>,
        current_match_idx: Option<usize>,
    ) -> RenderSnapshot {
        let mut snap = RenderSnapshot::default();
        self.snapshot_into(&mut snap, theme, active_search, current_match_idx);
        snap
    }

    pub fn snapshot_into(
        &self,
        out: &mut RenderSnapshot,
        theme: &ThemePalette,
        active_search: Option<&[SearchMatch]>,
        current_match_idx: Option<usize>,
    ) {
        let content = self.term.renderable_content();
        let cols = self.term.columns();
        let rows = self.term.screen_lines();
        let display_offset = content.display_offset;
        let alt_screen = content.mode.contains(TermMode::ALT_SCREEN);
        let history_size = self.term.grid().history_size();

        out.cells.clear();
        out.cells.reserve(cols * rows);
        out.zerowidth_data.clear();
        out.zerowidth_spans.clear();
        out.hyperlinks.clear();
        out.hyperlink_cells.clear();
        out.underline_colors.clear();
        out.annotations.clear();

        let mut contrast = ContrastFixer::new(theme.minimum_contrast);
        // Many programs pick pale shades for a dark background without asking.
        let light = luminance([theme.bg.r, theme.bg.g, theme.bg.b]) > 0.5;

        // Search matches are produced in line order; look up each viewport
        // line's matches once instead of scanning all matches per cell.
        let mut cur_line = i32::MIN;
        let mut line_matches: (usize, usize) = (0, 0);
        let mut last_note_row = usize::MAX;
        let mut shown_notes: Vec<u32> = Vec::new();

        for indexed in content.display_iter {
            let pt = indexed.point;
            let row = (pt.line.0 + display_offset as i32) as usize;
            let col = pt.column.0;
            if row >= rows || col >= cols {
                continue;
            }
            let cell = indexed.cell;
            let (mut fg, mut bg, mut default_bg) = resolve_cell_colors(cell, theme, content.colors);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
                default_bg = bg == [theme.bg.r, theme.bg.g, theme.bg.b];
            }
            if cell.flags.contains(Flags::HIDDEN) {
                fg = bg;
            }
            // A tab leaves itself in the cell it started from.
            let c = if cell.c.is_control() { ' ' } else { cell.c };
            let pale = light && matches!(cell.fg, Color::Indexed(16..));
            if c != ' ' && (!default_bg || pale || contrast.always) && is_text(c) {
                fg = contrast.fix(fg, bg, !matches!((cell.fg, cell.bg), (Color::Spec(_), _) | (_, Color::Spec(_))));
            }

            // A wide character is highlighted whole, whichever half is selected.
            let selected = content.selection.is_some_and(|sel| {
                sel.contains(pt)
                    || (cell.flags.contains(Flags::WIDE_CHAR) && sel.contains(Point::new(pt.line, pt.column + 1)))
                    || (cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                        && col > 0
                        && sel.contains(Point::new(pt.line, pt.column - 1)))
            });

            let mut is_match = false;
            let mut is_current = false;
            if let Some(matches) = active_search {
                if pt.line.0 != cur_line {
                    cur_line = pt.line.0;
                    let lo = matches.partition_point(|m| m.end_line < cur_line);
                    let hi = lo + matches[lo..].partition_point(|m| m.line <= cur_line);
                    line_matches = (lo, hi);
                }
                for idx in line_matches.0..line_matches.1 {
                    let m = &matches[idx];
                    if (m.line, m.start_col) <= (cur_line, col) && (cur_line, col) <= (m.end_line, m.end_col) {
                        is_match = true;
                        if current_match_idx == Some(idx) {
                            is_current = true;
                        }
                        break;
                    }
                }
            }

            let cell_idx = out.cells.len() as u32;
            let mut meta = 0u8;
            if default_bg {
                meta |= CELL_META_DEFAULT_BG;
            }
            if selected {
                meta |= CELL_META_SELECTED;
            }
            if is_match {
                meta |= CELL_META_SEARCH_MATCH;
            }
            if is_current {
                meta |= CELL_META_SEARCH_CURRENT;
            }

            if let Some(zw) = cell.zerowidth() {
                if !zw.is_empty() {
                    let start = out.zerowidth_data.len() as u32;
                    let len = zw.len().min(u16::MAX as usize) as u16;
                    out.zerowidth_data.extend_from_slice(&zw[..len as usize]);
                    out.zerowidth_spans.push((cell_idx, start, len));
                    meta |= CELL_META_HAS_ZEROWIDTH;
                }
            }

            if let Some(h) = cell.hyperlink() {
                if h.uri().starts_with(MARK_SCHEME) {
                    if row != last_note_row && !alt_screen {
                        last_note_row = row;
                        let id = h
                            .id()
                            .strip_prefix(MARK_ID_PREFIX)
                            .and_then(|id| id.parse::<u32>().ok());
                        // A multi-line prompt carries the marker on every
                        // line; the note belongs on the first one only.
                        let first_line = id.is_some_and(|id| {
                            !shown_notes.contains(&id) && !self.line_has_mark(pt.line - 1, h.id())
                        });
                        if let (true, Some(id)) = (first_line, id) {
                            if let Some((text, failed)) = self.notes.get(&id) {
                                out.annotations.push(RowAnnotation { row, text: text.clone(), failed: *failed });
                            }
                        }
                        if let Some(id) = id {
                            shown_notes.push(id);
                        }
                    }
                } else {
                    let uri = h.uri();
                    let h_idx = if let Some(pos) = out.hyperlinks.iter().position(|s| s == uri) {
                        pos
                    } else {
                        let pos = out.hyperlinks.len();
                        out.hyperlinks.push(uri.to_string());
                        pos
                    };
                    if let Ok(h_u16) = u16::try_from(h_idx) {
                        out.hyperlink_cells.push((cell_idx, h_u16));
                        meta |= CELL_META_HAS_HYPERLINK;
                    }
                }
            }

            if let Some(color) = cell.underline_color() {
                out.underline_colors.push((cell_idx, resolve_color(color, theme, content.colors, true)));
            }

            let mut fbits = 0u16;
            let cf = cell.flags;
            if cf.contains(Flags::BOLD) { fbits |= CellFlags::BOLD; }
            if cf.contains(Flags::ITALIC) { fbits |= CellFlags::ITALIC; }
            if cf.contains(Flags::UNDERLINE) { fbits |= CellFlags::UNDERLINE; }
            if cf.contains(Flags::DOUBLE_UNDERLINE) { fbits |= CellFlags::DOUBLE_UNDERLINE; }
            if cf.contains(Flags::UNDERCURL) { fbits |= CellFlags::UNDERCURL; }
            if cf.contains(Flags::DOTTED_UNDERLINE) { fbits |= CellFlags::DOTTED_UNDERLINE; }
            if cf.contains(Flags::DASHED_UNDERLINE) { fbits |= CellFlags::DASHED_UNDERLINE; }
            if cf.contains(Flags::STRIKEOUT) { fbits |= CellFlags::STRIKEOUT; }
            if cf.contains(Flags::DIM) { fbits |= CellFlags::DIM; }
            if cf.contains(Flags::INVERSE) { fbits |= CellFlags::INVERSE; }
            if cf.contains(Flags::HIDDEN) { fbits |= CellFlags::HIDDEN; }
            if cf.contains(Flags::WIDE_CHAR) { fbits |= CellFlags::WIDE_CHAR; }
            if cf.contains(Flags::WIDE_CHAR_SPACER) { fbits |= CellFlags::WIDE_CHAR_SPACER; }

            out.cells.push(CellSnapshot {
                c,
                col: col as u16,
                row: row as u16,
                flags: CellFlags(fbits),
                fg,
                bg,
                meta,
            });
        }

        let cursor_vp_line = content.cursor.point.line.0 + display_offset as i32;
        let cursor_visible = cursor_vp_line >= 0
            && (cursor_vp_line as usize) < rows
            && content.cursor.shape != AlacCursorShape::Hidden;

        let cursor_shape = match content.cursor.shape {
            AlacCursorShape::Block => CursorShape::Block,
            AlacCursorShape::Underline => CursorShape::Underline,
            AlacCursorShape::Beam => CursorShape::Beam,
            AlacCursorShape::HollowBlock => CursorShape::HollowBlock,
            AlacCursorShape::Hidden => CursorShape::Hidden,
        };

        out.cols = cols;
        out.rows = rows;
        out.cursor = CursorSnapshot {
            col: content.cursor.point.column.0,
            row: cursor_vp_line.max(0) as usize,
            color: content.colors[NamedColor::Cursor].map(|Rgb { r, g, b }| [r, g, b]),
            shape: cursor_shape,
            visible: cursor_visible,
        };
        out.display_offset = display_offset;
        out.history_size = history_size;
        out.alt_screen = alt_screen;
        out.edge_bg = if alt_screen { common_edge_bg(&out.cells, cols, rows) } else { None };
        out.images = self.images.visible_images(display_offset, rows, alt_screen);
    }

    /// Finds every match in the scrollback and on the screen, in order. Rows the
    /// terminal wrapped are searched as the one line they were printed as, so a
    /// match can start on one row and end on a later one.
    pub fn search(&self, query: &SearchQuery) -> Result<Vec<SearchMatch>, regex::Error> {
        if query.pattern.is_empty() {
            return Ok(Vec::new());
        }

        let cols = self.term.columns();
        // The blanks after a line's text aren't part of it: `$` must match right
        // after the text. Plain text with a space may still end in one.
        let trim_spaces = query.regex || !query.pattern.contains(' ');
        let mut matches = Vec::new();

        // Fast literal path using SIMD memchr::memmem. It keeps one byte per cell,
        // so a byte offset is a cell position.
        if !query.regex && !query.whole_word && query.pattern.is_ascii() {
            let lowercase = !query.case_sensitive;
            let mut needle = query.pattern.clone().into_bytes();
            if lowercase {
                needle.make_ascii_lowercase();
            }
            let finder = memchr::memmem::Finder::new(&needle);
            let mut bytes: Vec<u8> = Vec::with_capacity(cols);
            self.for_each_wrapped_line(trim_spaces, |first, rows| {
                bytes.clear();
                for cell in rows.iter().copied().flatten() {
                    // Non-ASCII / spacer sentinel keeps 1-to-1 column indexing and never matches ASCII.
                    bytes.push(if is_spacer(cell) || !cell.c.is_ascii() {
                        0xFF
                    } else if lowercase {
                        (cell.c as u8).to_ascii_lowercase()
                    } else {
                        cell.c as u8
                    });
                }
                for start in finder.find_iter(&bytes) {
                    let end = start + needle.len() - 1;
                    matches.push(SearchMatch {
                        line: first + (start / cols) as i32,
                        start_col: start % cols,
                        end_line: first + (end / cols) as i32,
                        end_col: end % cols,
                    });
                }
            });
            return Ok(matches);
        }

        let mut pat = if query.regex {
            query.pattern.clone()
        } else {
            regex::escape(&query.pattern)
        };
        if query.whole_word {
            pat = format!(r"\b(?:{pat})\b");
        }
        let re = RegexBuilder::new(&pat)
            .case_insensitive(!query.case_sensitive)
            .build()?;

        let mut text = String::with_capacity(cols * 2);
        // Where each row starts in `text`, and the column of every byte of one of them.
        let mut row_starts: Vec<usize> = Vec::new();
        let mut byte_to_col: Vec<usize> = Vec::new();
        self.for_each_wrapped_line(trim_spaces, |first, rows| {
            text.clear();
            row_starts.clear();
            let mut one_byte_per_cell = true;
            for row in rows {
                row_starts.push(text.len());
                for cell in *row {
                    if is_spacer(cell) {
                        one_byte_per_cell = false;
                        continue;
                    }
                    one_byte_per_cell &= cell.c.is_ascii();
                    text.push(cell.c);
                }
            }
            let mut mapped_row = None;
            let mut cell_at = |byte: usize| {
                let row = row_starts.partition_point(|&start| start <= byte) - 1;
                let offset = byte - row_starts[row];
                if one_byte_per_cell {
                    return (first + row as i32, offset);
                }
                if mapped_row != Some(row) {
                    fill_byte_to_col(rows[row], &mut byte_to_col);
                    mapped_row = Some(row);
                }
                (first + row as i32, byte_to_col[offset])
            };
            // A pattern such as `x*` also matches nothing at all, which can't be shown.
            for m in re.find_iter(&text).filter(|m| !m.is_empty()) {
                let (line, start_col) = cell_at(m.start());
                let (end_line, end_col) = cell_at(m.end() - 1);
                matches.push(SearchMatch { line, start_col, end_line, end_col });
            }
        });
        Ok(matches)
    }

    /// Calls `f` with the first line number and the rows of each line of output,
    /// oldest first. Rows the terminal wrapped belong to the same line.
    fn for_each_wrapped_line(&self, trim_spaces: bool, mut f: impl FnMut(i32, &[&[Cell]])) {
        let grid = self.term.grid();
        let cols = self.term.columns();
        let bottom = self.term.bottommost_line().0;
        let mut rows: Vec<&[Cell]> = Vec::new();
        let mut first = self.term.topmost_line().0;
        for l in first..=bottom {
            let mut row = &grid[Line(l)][..Column(cols)];
            let wrapped = l < bottom && row.last().is_some_and(|c| c.flags.contains(Flags::WRAPLINE));
            if trim_spaces && !wrapped {
                let blank = row.iter().rev().take_while(|c| c.c == ' ' && !is_spacer(c)).count();
                row = &row[..row.len() - blank];
            }
            rows.push(row);
            if !wrapped {
                f(first, &rows);
                rows.clear();
                first = l + 1;
            }
        }
    }

    /// Everything worth copying on the screen. A match on a wrapped line may
    /// start above the screen or end below it: `text` is all of it, the
    /// position only what shows.
    pub fn find_quick_select_matches(&self) -> Vec<QuickSelectMatch> {
        let grid = self.term.grid();
        let cols = self.term.columns();
        let top = -(grid.display_offset() as i32);
        let bottom = top + self.term.screen_lines() as i32 - 1;
        let reach = (MAX_WRAPPED_TOKEN / cols + 1) as i32;
        let goes_on = |line: i32| self.wraps(Line(line)) || self.broken_url(Line(line)).is_some();

        let highest = (top - reach).max(self.term.topmost_line().0);
        let mut line = top;
        while line > highest && goes_on(line - 1) {
            line -= 1;
        }
        let lowest = (bottom + reach).min(self.term.bottommost_line().0);

        let mut raw_matches = Vec::new();
        let mut text = String::with_capacity(cols * 2);
        // The cell of every byte of `text`, counted from the line's first cell.
        let mut byte_to_cell: Vec<usize> = Vec::with_capacity(cols * 2);
        let mut taken: Vec<bool> = Vec::new();
        while line <= bottom {
            let first = line;
            text.clear();
            byte_to_cell.clear();
            let mut from = 0;
            loop {
                let row_start = (line - first) as usize * cols;
                let broken = self.broken_url(Line(line)).filter(|_| line < lowest);
                let to = broken.map_or(cols, |(last, _)| last.0 + 1);
                for (col, cell) in grid[Line(line)][..Column(to)].iter().enumerate().skip(from) {
                    if !is_spacer(cell) {
                        text.push(cell.c);
                        byte_to_cell.resize(text.len(), row_start + col);
                    }
                }
                from = broken.map_or(0, |(_, first)| first.0);
                line += 1;
                if line > lowest || !(broken.is_some() || self.wraps(Line(line - 1))) {
                    break;
                }
            }

            taken.clear();
            taken.resize(text.len(), false);
            let shown_from = (top - first).max(0) as usize * cols;
            let shown_to = (bottom - first + 1) as usize * cols - 1;
            let urls = find_urls(&text).into_iter().map(|m| (QuickSelectKind::Url, m));
            let others = QUICK_SELECT_RES
                .iter()
                .flat_map(|(kind, re)| re.find_iter(&text).map(|m| (*kind, m.range())));
            for (kind, m) in urls.chain(others) {
                if m.is_empty() || taken[m.clone()].contains(&true) {
                    continue;
                }
                taken[m.clone()].fill(true);
                let (start, end) = (byte_to_cell[m.start], byte_to_cell[m.end - 1]);
                if end < shown_from || start > shown_to {
                    continue;
                }
                let place = |cell: usize| {
                    ((first - top + (cell / cols) as i32) as usize, cell % cols)
                };
                let (row, start_col) = place(start.max(shown_from));
                let (end_row, end_col) = place(end.min(shown_to));
                raw_matches.push((row, start_col, end_row, end_col, text[m].to_string(), kind));
            }
        }

        let labels = generate_hint_labels(raw_matches.len());
        raw_matches
            .into_iter()
            .zip(labels)
            .map(|((row, start_col, end_row, end_col, text, kind), label)| QuickSelectMatch {
                row,
                start_col,
                end_row,
                end_col,
                text,
                label,
                kind,
            })
            .collect()
    }

    pub fn bracketed_paste_enabled(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    pub fn inspect_paste(&self, text: &str) -> PasteSafetyReport {
        let mut flags = Vec::new();
        let mut dangerous = false;

        let mut ctl_labels = Vec::new();
        for ch in text.chars() {
            if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
                dangerous = true;
                let lbl = if ch == '\x1b' {
                    "ESC".to_string()
                } else if (ch as u32) < 32 {
                    format!("^{}", ((ch as u8) + b'@') as char)
                } else {
                    format!("U+{:04X}", ch as u32)
                };
                if !ctl_labels.contains(&lbl) {
                    ctl_labels.push(lbl);
                }
            }
        }
        if !ctl_labels.is_empty() {
            flags.push(PasteFlag::ControlChars(ctl_labels));
        }

        if text.contains("\x1b[201~") {
            dangerous = true;
            flags.push(PasteFlag::BracketedPasteEscape);
        }

        let lines: Vec<&str> = text.lines().collect();
        let line_count = lines.len().max(1);
        let is_multiline = text.contains('\n') || text.contains('\r');
        if is_multiline && !self.bracketed_paste_enabled() {
            flags.push(PasteFlag::UnbracketedMultiline { line_count });
        }

        if text.len() > self.paste_cfg.max_unconfirmed_bytes {
            flags.push(PasteFlag::Oversized { bytes: text.len() });
        }

        if text.ends_with('\n') || text.ends_with('\r') {
            flags.push(PasteFlag::TrailingNewline);
        }

        let requires_confirmation = match self.paste_cfg.guard {
            PasteGuardMode::Off => false,
            PasteGuardMode::Always => !text.is_empty(),
            PasteGuardMode::Smart => {
                dangerous
                    || (is_multiline && !self.bracketed_paste_enabled())
                    || text.len() > self.paste_cfg.max_unconfirmed_bytes
            }
        };

        let preview_lines: Vec<String> = lines.iter().take(8).map(|l| preview_line(l)).collect();
        let remaining_lines = lines.len().saturating_sub(8);

        PasteSafetyReport {
            requires_confirmation,
            dangerous,
            line_count,
            byte_len: text.len(),
            flags,
            preview_lines,
            remaining_lines,
        }
    }

    pub fn sanitize_paste(
        text: &str,
        strip_controls: bool,
        join_lines: bool,
        strip_trailing_newline: bool,
    ) -> String {
        let mut out = if strip_controls {
            text.replace("\x1b[201~", "")
                .chars()
                .filter(|&c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
                .collect::<String>()
        } else {
            text.to_string()
        };

        if strip_trailing_newline {
            while out.ends_with('\n') || out.ends_with('\r') {
                out.pop();
            }
        }

        if join_lines {
            out = out
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
        }

        out
    }

    pub fn format_paste_for_pty(&self, text: &str) -> Vec<u8> {
        let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.bracketed_paste_enabled() {
            let safe_inner = normalized.replace("\x1b[201~", "");
            let mut out = Vec::with_capacity(safe_inner.len() + 12);
            out.extend_from_slice(b"\x1b[200~");
            out.extend_from_slice(safe_inner.as_bytes());
            out.extend_from_slice(b"\x1b[201~");
            out
        } else {
            normalized.into_bytes()
        }
    }

    pub fn encode_key(&self, key: TermKey, mods: Modifiers) -> Option<Vec<u8>> {
        self.encode_key_input(&KeyInput::new(key, mods))
    }

    /// The bytes the running app expects for a key, or `None` if it gets nothing.
    pub fn encode_key_input(&self, input: &KeyInput) -> Option<Vec<u8>> {
        let modes = KeyModes { term: *self.term.mode(), modify_other_keys: self.modify_other_keys };
        // fish asks for the kitty protocol, but runs the command on Ctrl+Enter.
        if keys::is_new_line(input) && self.has_prompt_mark() {
            return (input.action != KeyAction::Release).then(|| keys::new_line(modes).to_vec());
        }
        keys::encode(input, modes)
    }

    /// Whether the app wants to know when keys are let go.
    pub fn wants_key_releases(&self) -> bool {
        self.term.mode().contains(TermMode::REPORT_EVENT_TYPES)
    }

    /// Whether the app wants every key, also those that only type text.
    pub fn wants_all_keys(&self) -> bool {
        self.term.mode().contains(TermMode::REPORT_ALL_KEYS_AS_ESC)
    }

    pub fn mouse_mode(&self) -> MouseMode {
        keys::mouse_mode(*self.term.mode())
    }

    /// The bytes that report a mouse event at a cell of the screen, or `None`
    /// if the app doesn't want to know.
    pub fn encode_mouse(
        &self,
        button: MouseButton,
        action: MouseAction,
        col: usize,
        row: usize,
        mods: Modifiers,
    ) -> Option<Vec<u8>> {
        keys::encode_mouse(*self.term.mode(), button, action, col, row, mods)
    }

    /// Whether the mouse wheel should press the arrow keys: a full-screen app
    /// that doesn't handle the mouse, such as `less` or `man`.
    pub fn wheel_sends_arrows(&self) -> bool {
        let wanted = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        self.term.mode().contains(wanted) && self.mouse_mode() == MouseMode::Off
    }

    /// The report for an app that wants to know whether it has the focus.
    pub fn focus_report(&self, focused: bool) -> Option<&'static [u8]> {
        self.term
            .mode()
            .contains(TermMode::FOCUS_IN_OUT)
            .then_some(if focused { b"\x1b[I" } else { b"\x1b[O" })
    }

    pub fn word_at(&self, col: usize, row: usize) -> Option<(usize, usize)> {
        let grid = self.term.grid();
        let display_offset = grid.display_offset() as i32;
        let line = Line(row as i32 - display_offset);
        let cols = self.term.columns();
        if col >= cols {
            return None;
        }
        let is_word_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~' | ':');
        let center = grid[line][Column(col)].c;
        if !is_word_char(center) {
            return Some((col, col));
        }
        let mut start = col;
        while start > 0 && is_word_char(grid[line][Column(start - 1)].c) {
            start -= 1;
        }
        let mut end = col;
        while end + 1 < cols && is_word_char(grid[line][Column(end + 1)].c) {
            end += 1;
        }
        Some((start, end))
    }

    pub fn select_word(&mut self, col: usize, row: usize) {
        let point = self.viewport_to_grid_point(col, row);
        self.term.selection = Some(Selection::new(SelectionType::Semantic, point, Side::Left));
        self.dirty = true;
    }

    pub fn select_line(&mut self, col: usize, row: usize) {
        let point = self.viewport_to_grid_point(col, row);
        self.term.selection = Some(Selection::new(SelectionType::Lines, point, Side::Left));
        self.dirty = true;
    }

    pub fn hyperlink_at(&self, col: usize, row: usize) -> Option<String> {
        self.link_at(col, row).map(|link| link.uri)
    }

    pub fn link_at(&self, col: usize, row: usize) -> Option<LinkHit> {
        let point = self.viewport_to_grid_point(col, row);
        let cols = self.term.columns();
        if col >= cols {
            return None;
        }
        let cell = &self.term.grid()[point];
        if let Some(h) = cell.hyperlink() {
            if !h.uri().starts_with(MARK_SCHEME) {
                return Some(LinkHit { uri: h.uri().to_string(), cells: Vec::new() });
            }
        }
        self.plain_url_at(point)
    }

    /// The web address in the text at `point`, also when it goes on on other
    /// rows. This runs on every pointer move, so it reads no further than the
    /// address.
    fn plain_url_at(&self, point: Point) -> Option<LinkHit> {
        let grid = self.term.grid();
        if !in_url(&grid[point]) {
            return None;
        }
        let mut start = point;
        for _ in 0..MAX_WRAPPED_TOKEN {
            match self.cell_before(start).filter(|&p| in_url(&grid[p])) {
                Some(before) => start = before,
                None => break,
            }
        }

        let mut text = String::new();
        // The cell of every byte of `text`.
        let mut byte_to_cell = Vec::new();
        let mut target = 0;
        let mut at = Some(start);
        for _ in 0..2 * MAX_WRAPPED_TOKEN {
            let Some(p) = at.filter(|&p| in_url(&grid[p])) else {
                break;
            };
            if !is_spacer(&grid[p]) {
                if p <= point {
                    target = text.len();
                }
                text.push(grid[p].c);
                byte_to_cell.resize(text.len(), p);
            }
            at = self.cell_after(p);
        }

        let url = find_urls(&text).into_iter().find(|m| m.contains(&target))?;
        let top = -(grid.display_offset() as i32);
        let mut cells: Vec<(usize, usize, usize)> = Vec::new();
        for p in &byte_to_cell[url.clone()] {
            let Ok(row) = usize::try_from(p.line.0 - top) else {
                continue;
            };
            match cells.last_mut() {
                Some((r, _, last)) if *r == row => *last = p.column.0,
                _ => cells.push((row, p.column.0, p.column.0)),
            }
        }
        Some(LinkHit { uri: link_uri(&text[url]), cells })
    }

    fn wraps(&self, line: Line) -> bool {
        let last = Column(self.term.columns() - 1);
        self.term.grid()[line][last].flags.contains(Flags::WRAPLINE)
    }

    /// The cell before `p` in the same text, if there is one.
    fn cell_before(&self, p: Point) -> Option<Point> {
        let above = (p.line > self.term.topmost_line()).then(|| p.line - 1);
        if p.column.0 > 0 {
            let before = Point::new(p.line, p.column - 1);
            if !is_blank(&self.term.grid()[before]) {
                return Some(before);
            }
        } else if let Some(line) = above.filter(|&l| self.wraps(l)) {
            return Some(Point::new(line, Column(self.term.columns() - 1)));
        }
        let (last, first) = self.broken_url(above?)?;
        (first == p.column).then(|| Point::new(p.line - 1, last))
    }

    /// The cell after `p` in the same text, if there is one.
    fn cell_after(&self, p: Point) -> Option<Point> {
        if p.column.0 + 1 < self.term.columns() {
            let after = Point::new(p.line, p.column + 1);
            if !is_blank(&self.term.grid()[after]) {
                return Some(after);
            }
        } else if p.line < self.term.bottommost_line() && self.wraps(p.line) {
            return Some(Point::new(p.line + 1, Column(0)));
        }
        let (last, first) = self.broken_url(p.line)?;
        (last == p.column).then(|| Point::new(p.line + 1, first))
    }

    /// Where an address goes on when a full-screen program, such as Claude
    /// Code, broke it itself: its last cell on `line` and its first on the next
    /// row. Nothing marks such rows as one line, so this asks for an address
    /// that fills its row, with the next row starting right below its start.
    fn broken_url(&self, line: Line) -> Option<(Column, Column)> {
        if !self.is_alt_screen() {
            return None;
        }
        let (first, last) = self.filled_row(line)?;
        let (mut start, mut end) = (line, last);
        while !self.row_text(start, first, end).contains("://") {
            if start <= self.term.topmost_line() {
                return None;
            }
            start -= 1;
            end = self.filled_row(start).filter(|row| row.0 == first)?.1;
        }
        Some((last, first))
    }

    /// The unbroken text at the end of `line`, if it reaches the right edge and
    /// the text of the next row starts in the same column.
    fn filled_row(&self, line: Line) -> Option<(Column, Column)> {
        if line >= self.term.bottommost_line() || self.wraps(line) {
            return None;
        }
        let cols = self.term.columns();
        let row = &self.term.grid()[line];
        let edge = cols.saturating_sub(FILLED_ROW_MARGIN + 1);
        let last = (edge..cols).rev().find(|&c| !is_blank(&row[Column(c)]))?;
        let first = (0..=last).rev().take_while(|&c| in_url(&row[Column(c)])).last()?;

        let below = line + 1i32;
        let next = &self.term.grid()[below];
        let starts = (0..cols).find(|&c| !is_blank(&next[Column(c)]))?;
        let own_address = has_scheme(&self.row_text(below, Column(starts), Column((starts + 7).min(cols - 1))));
        (starts == first && in_url(&next[Column(starts)]) && !own_address).then_some((Column(first), Column(last)))
    }

    fn row_text(&self, line: Line, first: Column, last: Column) -> String {
        self.term.grid()[line][first..last + 1].iter().map(|cell| cell.c).collect()
    }

    fn viewport_to_grid_point(&self, col: usize, row: usize) -> Point {
        let cols = self.term.columns().saturating_sub(1);
        let rows = self.term.screen_lines().saturating_sub(1);
        let c = Column(col.min(cols));
        let r = row.min(rows);
        let display_offset = self.term.grid().display_offset();
        alacritty_terminal::term::viewport_to_point(display_offset, Point::new(r, c))
    }

    pub fn active_prompt_lines(&self) -> Vec<(i32, Option<i32>)> {
        self.zones
            .zones
            .iter()
            .map(|z| (z.prompt_line, z.exit_code))
            .collect()
    }

    pub fn topmost_and_bottommost(&self) -> (i32, i32) {
        (
            self.term.topmost_line().0,
            self.term.bottommost_line().0,
        )
    }
}

fn color_scheme_report(dark: bool) -> String {
    format!("\x1b[?997;{}n", if dark { 1 } else { 2 })
}

/// The background around the edge of a full-screen app, if nearly all of the edge
/// has the same. The margin of the pane then takes it too.
fn common_edge_bg(cells: &[CellSnapshot], cols: usize, rows: usize) -> Option<[u8; 3]> {
    if cols < 2 || rows < 2 || cells.len() != cols * rows {
        return None;
    }
    let row = |r: usize| cells[r * cols..(r + 1) * cols].iter();
    let sides = (1..rows - 1).flat_map(|r| [&cells[r * cols], &cells[(r + 1) * cols - 1]]);
    let bg = cells[(rows / 2) * cols].bg;
    let (mut same, mut all) = (0, 0);
    for cell in row(0).chain(row(rows - 1)).chain(sides) {
        all += 1;
        same += usize::from(cell.bg == bg);
    }
    (same * 10 >= all * 9).then_some(bg)
}

/// Letters and signs, as opposed to shapes that apps draw in colours close to
/// their background on purpose.
fn is_text(c: char) -> bool {
    !matches!(c as u32, 0x2500..=0x259F | 0x2800..=0x28FF | 0xE000..=0xF8FF | 0x1FB00..=0x1FBFF)
}

/// Keeps text readable. The palette's colours are made for its own background;
/// two of them together, as in white on blue, can be nearly the same shade.
struct ContrastFixer {
    /// What the user asked for, in all cells.
    minimum: f32,
    always: bool,
    last: Option<(([u8; 3], [u8; 3], bool), [u8; 3])>,
}

impl ContrastFixer {
    const FOR_PALETTE: f32 = 3.0;

    fn new(minimum: f32) -> Self {
        Self { minimum, always: minimum > 1.0, last: None }
    }

    #[inline]
    fn fix(&mut self, fg: [u8; 3], bg: [u8; 3], from_palette: bool) -> [u8; 3] {
        let asked = (fg, bg, from_palette);
        match self.last {
            Some((last, fixed)) if last == asked => fixed,
            _ => {
                let minimum = if from_palette { self.minimum.max(Self::FOR_PALETTE) } else { self.minimum };
                let fixed = with_contrast(fg, bg, minimum);
                self.last = Some((asked, fixed));
                fixed
            }
        }
    }
}

fn luminance(rgb: [u8; 3]) -> f32 {
    let [r, g, b] = rgb.map(|v| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// `fg`, moved towards white or black no further than needed.
fn with_contrast(fg: [u8; 3], bg: [u8; 3], minimum: f32) -> [u8; 3] {
    // Text in exactly the colour behind it is hidden on purpose.
    if fg == bg || contrast_ratio(fg, bg) >= minimum {
        return fg;
    }
    let (white, black) = ([255; 3], [0; 3]);
    let towards = if contrast_ratio(white, bg) >= contrast_ratio(black, bg) { white } else { black };
    let mixed = |t: f32| {
        let mut out = fg;
        for (o, to) in out.iter_mut().zip(towards) {
            *o = (f32::from(*o) + (f32::from(to) - f32::from(*o)) * t).round() as u8;
        }
        out
    };
    (1..=8).map(|i| mixed(i as f32 / 8.0)).find(|&c| contrast_ratio(c, bg) >= minimum).unwrap_or(towards)
}

fn resolve_cell_colors(
    cell: &Cell,
    theme: &ThemePalette,
    term_colors: &alacritty_terminal::term::color::Colors,
) -> ([u8; 3], [u8; 3], bool) {
    let fg = resolve_color(cell.fg, theme, term_colors, true);
    let default_bg = matches!(cell.bg, Color::Named(NamedColor::Background));
    let bg = resolve_color(cell.bg, theme, term_colors, false);
    (fg, bg, default_bg)
}

fn resolve_color(
    color: Color,
    theme: &ThemePalette,
    term_colors: &alacritty_terminal::term::color::Colors,
    is_fg: bool,
) -> [u8; 3] {
    match color {
        Color::Spec(Rgb { r, g, b }) => [r, g, b],
        Color::Indexed(idx) => {
            if let Some(Rgb { r, g, b }) = term_colors[idx as usize] {
                return [r, g, b];
            }
            indexed_256_color(idx, theme)
        }
        Color::Named(named) => {
            if let Some(Rgb { r, g, b }) = term_colors[named] {
                return [r, g, b];
            }
            match named {
                NamedColor::Foreground | NamedColor::BrightForeground => {
                    [theme.fg.r, theme.fg.g, theme.fg.b]
                }
                NamedColor::Background => [theme.bg.r, theme.bg.g, theme.bg.b],
                NamedColor::Cursor => [theme.cursor.r, theme.cursor.g, theme.cursor.b],
                NamedColor::Black => rgb_arr(theme.ansi.colors[0]),
                NamedColor::Red => rgb_arr(theme.ansi.colors[1]),
                NamedColor::Green => rgb_arr(theme.ansi.colors[2]),
                NamedColor::Yellow => rgb_arr(theme.ansi.colors[3]),
                NamedColor::Blue => rgb_arr(theme.ansi.colors[4]),
                NamedColor::Magenta => rgb_arr(theme.ansi.colors[5]),
                NamedColor::Cyan => rgb_arr(theme.ansi.colors[6]),
                NamedColor::White => rgb_arr(theme.ansi.colors[7]),
                NamedColor::BrightBlack => rgb_arr(theme.ansi.colors[8]),
                NamedColor::BrightRed => rgb_arr(theme.ansi.colors[9]),
                NamedColor::BrightGreen => rgb_arr(theme.ansi.colors[10]),
                NamedColor::BrightYellow => rgb_arr(theme.ansi.colors[11]),
                NamedColor::BrightBlue => rgb_arr(theme.ansi.colors[12]),
                NamedColor::BrightMagenta => rgb_arr(theme.ansi.colors[13]),
                NamedColor::BrightCyan => rgb_arr(theme.ansi.colors[14]),
                NamedColor::BrightWhite => rgb_arr(theme.ansi.colors[15]),
                NamedColor::DimBlack => dim_arr(theme.ansi.colors[0]),
                NamedColor::DimRed => dim_arr(theme.ansi.colors[1]),
                NamedColor::DimGreen => dim_arr(theme.ansi.colors[2]),
                NamedColor::DimYellow => dim_arr(theme.ansi.colors[3]),
                NamedColor::DimBlue => dim_arr(theme.ansi.colors[4]),
                NamedColor::DimMagenta => dim_arr(theme.ansi.colors[5]),
                NamedColor::DimCyan => dim_arr(theme.ansi.colors[6]),
                NamedColor::DimWhite | NamedColor::DimForeground => {
                    if is_fg {
                        dim_arr(theme.fg)
                    } else {
                        rgb_arr(theme.bg)
                    }
                }
            }
        }
    }
}

/// "4.2s", "42s", "3m 07s", "1h 05m".
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else if secs < 60.0 {
        format!("{}s", secs as u64)
    } else if secs < 3600.0 {
        let s = secs as u64;
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        let m = secs as u64 / 60;
        format!("{}h {:02}m", m / 60, m % 60)
    }
}

fn rgb_arr(c: zenterm_config::RgbColor) -> [u8; 3] {
    [c.r, c.g, c.b]
}

fn dim_arr(c: zenterm_config::RgbColor) -> [u8; 3] {
    [
        (c.r as f32 * 0.68) as u8,
        (c.g as f32 * 0.68) as u8,
        (c.b as f32 * 0.68) as u8,
    ]
}

fn indexed_256_color(idx: u8, theme: &ThemePalette) -> [u8; 3] {
    if idx < 16 {
        return rgb_arr(theme.ansi.colors[idx as usize]);
    }
    if idx < 232 {
        let i = idx - 16;
        let r = i / 36;
        let g = (i / 6) % 6;
        let b = i % 6;
        let step = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        return [step(r), step(g), step(b)];
    }
    let gray = 8 + (idx - 232) * 10;
    [gray, gray, gray]
}

fn generate_hint_labels(count: usize) -> Vec<String> {
    const ALPHABET: &[u8] = b"asdfghjklqwertyuiopzxcvbnm";
    if count == 0 {
        return Vec::new();
    }
    let mut labels = Vec::with_capacity(count);
    if count <= ALPHABET.len() {
        for &c in &ALPHABET[..count] {
            labels.push((c as char).to_string());
        }
        return labels;
    }
    for &c1 in ALPHABET {
        for &c2 in ALPHABET {
            labels.push(format!("{}{}", c1 as char, c2 as char));
            if labels.len() >= count {
                return labels;
            }
        }
    }
    labels
}

#[inline]
fn in_url(cell: &Cell) -> bool {
    is_spacer(cell) || is_url_char(cell.c)
}

#[inline]
fn is_blank(cell: &Cell) -> bool {
    !is_spacer(cell) && matches!(cell.c, ' ' | '\0')
}

#[inline]
pub(crate) fn is_spacer(cell: &Cell) -> bool {
    cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

fn fill_byte_to_col(row: &[Cell], out: &mut Vec<usize>) {
    out.clear();
    for (c_idx, cell) in row.iter().enumerate() {
        if is_spacer(cell) {
            continue;
        }
        let len = cell.c.len_utf8();
        out.resize(out.len() + len, c_idx);
    }
}

#[inline]
fn has_zero_byte(x: u64) -> bool {
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080 != 0
}

#[inline]
fn ascii_printable_run_len(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
        let low_or_high = (w & 0x8080_8080_8080_8080)
            | (w.wrapping_sub(0x2020_2020_2020_2020) & !w & 0x8080_8080_8080_8080);
        if low_or_high == 0 && !has_zero_byte(w ^ 0x7F7F_7F7F_7F7F_7F7F) {
            i += 8;
        } else {
            break;
        }
    }
    while i < bytes.len() && (0x20..0x7F).contains(&bytes[i]) {
        i += 1;
    }
    i
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VteState {
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    StringUntilEsc,
}

#[derive(Debug)]
struct VteTracker {
    state: VteState,
    partial_utf8: [u8; 4],
    partial_len: usize,
}

impl VteTracker {
    fn new() -> Self {
        Self {
            state: VteState::Ground,
            partial_utf8: [0; 4],
            partial_len: 0,
        }
    }

    #[inline]
    fn is_ground(&self) -> bool {
        self.state == VteState::Ground && self.partial_len == 0
    }

    #[inline]
    fn advance_byte(&mut self, b: u8) {
        if self.state == VteState::Ground && self.partial_len > 0 {
            let old = self.partial_len;
            self.partial_utf8[old] = b;
            self.partial_len += 1;
            match std::str::from_utf8(&self.partial_utf8[..self.partial_len]) {
                Ok(_) => {
                    self.partial_len = 0;
                    return;
                }
                Err(err) => {
                    if err.valid_up_to() > 0 || err.error_len().is_some() {
                        self.partial_len = 0;
                    } else {
                        return;
                    }
                }
            }
        }

        match self.state {
            VteState::Ground => {
                if b == 0x1B {
                    self.state = VteState::Escape;
                } else if b >= 0xC2 {
                    self.partial_utf8[0] = b;
                    self.partial_len = 1;
                }
            }
            VteState::Escape => match b {
                0x1B => {}
                0x18 | 0x1A => self.state = VteState::Ground,
                0x20..=0x2F => self.state = VteState::EscapeIntermediate,
                0x5B => self.state = VteState::Csi,
                0x5D => self.state = VteState::Osc,
                0x50 | 0x58 | 0x5E | 0x5F => self.state = VteState::StringUntilEsc,
                0x30..=0x7E => self.state = VteState::Ground,
                _ => {}
            },
            VteState::EscapeIntermediate => match b {
                0x1B => self.state = VteState::Escape,
                0x18 | 0x1A | 0x30..=0x7E => self.state = VteState::Ground,
                _ => {}
            },
            VteState::Csi => match b {
                0x1B => self.state = VteState::Escape,
                0x18 | 0x1A | 0x40..=0x7E => self.state = VteState::Ground,
                _ => {}
            },
            VteState::Osc => match b {
                0x1B => self.state = VteState::Escape,
                0x07 | 0x18 | 0x1A => self.state = VteState::Ground,
                _ => {}
            },
            VteState::StringUntilEsc => match b {
                0x1B => self.state = VteState::Escape,
                0x18 | 0x1A => self.state = VteState::Ground,
                _ => {}
            },
        }
    }
}

/// One line of a paste as the confirmation shows it: of limited length, with control characters
/// made visible.
fn preview_line(line: &str) -> String {
    const LONGEST: usize = 160;
    let visible = |c: char| match c {
        '\t' => ' ',
        '\0'..='\x1f' => char::from_u32(0x2400 + c as u32).unwrap_or(' '),
        '\x7f' => '\u{2421}',
        c => c,
    };
    let mut out: String = line.chars().take(LONGEST).map(visible).collect();
    if line.chars().nth(LONGEST).is_some() {
        out.push('\u{2026}');
    }
    out
}
