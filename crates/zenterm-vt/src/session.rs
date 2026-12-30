use crate::firewall::SecurityAndExtensionFilter;
use crate::images::{ImageStore, DEFAULT_IMAGE_BUDGET_BYTES};
use crate::links::{find_urls, has_scheme, is_url_char, link_uri};
use crate::types::{
    CellFlags, CellSnapshot, CursorShape, CursorSnapshot, HyperlinkTable, LinkHit, Modifiers,
    PasteFlag, PasteSafetyReport, PromptMark, QuickSelectKind, QuickSelectMatch, RenderSnapshot,
    RowAnnotation, SearchMatch, SearchQuery, SemanticZoneTracker, TermKey, VtEvent,
    CELL_META_DEFAULT_BG, CELL_META_HAS_HYPERLINK, CELL_META_HAS_ZEROWIDTH,
    CELL_META_SEARCH_CURRENT, CELL_META_SEARCH_MATCH, CELL_META_SELECTED,
};
use alacritty_terminal::event::{Event as AlacEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape as AlacCursorShape, NamedColor, Processor, Rgb, StandardCharset,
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

#[derive(Clone, Default)]
struct EventBridge {
    pending: Arc<Mutex<Vec<VtEvent>>>,
}

impl EventBridge {
    fn drain(&self) -> Vec<VtEvent> {
        let mut g = self.pending.lock().expect("vt event bridge poisoned");
        std::mem::take(&mut *g)
    }
}

impl EventListener for EventBridge {
    fn send_event(&self, event: AlacEvent) {
        let mapped = match event {
            AlacEvent::Bell => Some(VtEvent::Bell),
            AlacEvent::PtyWrite(s) => Some(VtEvent::PtyWrite(s)),
            AlacEvent::Wakeup => Some(VtEvent::Wakeup),
            AlacEvent::Title(t) => Some(VtEvent::TitleChanged(Some(t))),
            AlacEvent::ResetTitle => Some(VtEvent::TitleChanged(None)),
            _ => None,
        };
        if let Some(ev) = mapped {
            self.pending
                .lock()
                .expect("vt event bridge poisoned")
                .push(ev);
        }
    }
}

pub struct TerminalSession {
    term: Term<EventBridge>,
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
    /// Note waiting for the next prompt to be printed.
    pending_note: Option<u32>,
    note_marker_open: bool,
    next_note_id: u32,
    notes: HashMap<u32, (String, bool)>,
    input_start: Option<(i32, usize)>,
    at_prompt: bool,
    last_executed_command: Option<String>,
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

        let events = EventBridge::default();
        let term = Term::new(tcfg, &dims, events.clone());
        Self {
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
            pending_note: None,
            note_marker_open: false,
            next_note_id: 1,
            notes: HashMap::new(),
            input_start: None,
            at_prompt: false,
            last_executed_command: None,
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
            PromptMark::CommandExecuted => {
                self.close_note_marker();
                if let Some(cmd) = self.extract_executed_command() {
                    self.last_executed_command = Some(cmd);
                }
                self.at_prompt = false;
                self.input_start = None;
                self.command_started = Some(Instant::now());
            }
            PromptMark::CommandFinished { exit_code } => {
                self.at_prompt = false;
                self.input_start = None;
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
            PromptMark::PromptStart => {
                self.at_prompt = false;
                self.input_start = None;
                // Several integrations may each mark the same prompt (e.g.
                // WezTerm's plus ours): only a new note replaces the marker.
                if let Some(id) = self.pending_note.take() {
                    self.close_note_marker();
                    let open = format!("\x1b]8;id={MARK_ID_PREFIX}{id};{MARK_SCHEME}{id}\x07");
                    self.processor.advance(&mut self.term, open.as_bytes());
                    self.note_marker_open = true;
                }
            }
            PromptMark::CommandInputStart => {
                let pt = self.term.grid().cursor.point;
                self.input_start = Some((pt.line.0, pt.column.0));
                self.at_prompt = true;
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
                    VtEvent::HyperlinkStart { id, uri } => {
                        self.hyperlinks.record(id.clone(), uri.clone());
                    }
                    VtEvent::KittyGraphicsChunk(payload) => {
                        let pt = self.term.grid().cursor.point;
                        self.images.handle_kitty_chunk(payload, pt.line.0, pt.column.0);
                        self.dirty = true;
                    }
                    VtEvent::SixelPayload(payload) => {
                        let pt = self.term.grid().cursor.point;
                        self.images.handle_sixel(payload, pt.line.0, pt.column.0);
                        self.dirty = true;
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

        let mut bridge_events = self.events.drain();
        if !bridge_events.is_empty() {
            out_events.append(&mut bridge_events);
        }
        out_events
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

    fn advance_raw(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let prev_history = self.term.grid().history_size() as i32;
        self.advance_term_fast(bytes);
        let new_history = self.term.grid().history_size() as i32;
        let delta = new_history - prev_history;
        if delta > 0 {
            let min_line = self.term.topmost_line().0;
            self.zones.shift_lines(delta, min_line);
            self.images.shift_lines(delta, min_line);
            if let Some((ref mut line, _)) = self.input_start {
                *line -= delta;
                if *line < min_line {
                    self.input_start = None;
                }
            }
        }
        self.dirty = true;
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
        self.term.resize(dims);
        self.input_start = None;
        self.dirty = true;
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
        self.zones.zones.clear();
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
            for c_idx in 0..cols {
                let cell = &row[Column(c_idx)];
                if c_idx + 1 == cols && cell.flags.contains(Flags::WRAPLINE) {
                    wrapped = true;
                }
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
        out.annotations.clear();

        let mut edge_bg: Option<[u8; 3]> = None;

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
            if alt_screen && !default_bg && (row == 0 || col == 0 || row + 1 == rows || col + 1 == cols) {
                edge_bg.get_or_insert(bg);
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
                c: cell.c,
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
            shape: cursor_shape,
            visible: cursor_visible,
        };
        out.display_offset = display_offset;
        out.history_size = history_size;
        out.alt_screen = alt_screen;
        out.edge_bg = edge_bg;
        out.images = self.images.visible_images(display_offset, rows);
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

        let preview_lines: Vec<String> = lines.iter().take(8).map(|s| (*s).to_string()).collect();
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
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);
        let mod_param = 1
            + u8::from(mods.shift)
            + (u8::from(mods.alt) * 2)
            + (u8::from(mods.ctrl) * 4);

        let seq = match key {
            TermKey::Char(ch) => {
                if mods.ctrl && ch.is_ascii() {
                    let lower = ch.to_ascii_lowercase();
                    let ctrl_byte = match lower {
                        '@' | ' ' => Some(0x00),
                        'a'..='z' => Some((lower as u8) - b'a' + 1),
                        '[' => Some(0x1B),
                        '\\' => Some(0x1C),
                        ']' => Some(0x1D),
                        '^' => Some(0x1E),
                        '_' => Some(0x1F),
                        '?' => Some(0x7F),
                        _ => None,
                    };
                    if let Some(b) = ctrl_byte {
                        let mut v = Vec::new();
                        if mods.alt {
                            v.push(0x1B);
                        }
                        v.push(b);
                        return Some(v);
                    }
                }
                let mut v = Vec::new();
                if mods.alt {
                    v.push(0x1B);
                }
                let mut buf = [0u8; 4];
                v.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                return Some(v);
            }
            TermKey::Enter => {
                if mods.alt {
                    b"\x1b\r".to_vec()
                } else if mods.ctrl {
                    self.newline_without_submit()
                } else {
                    b"\r".to_vec()
                }
            }
            TermKey::Tab => {
                if mods.shift {
                    b"\x1b[Z".to_vec()
                } else {
                    b"\t".to_vec()
                }
            }
            TermKey::BackTab => b"\x1b[Z".to_vec(),
            TermKey::Backspace => {
                if mods.alt {
                    b"\x1b\x7f".to_vec()
                } else if mods.ctrl {
                    b"\x08".to_vec()
                } else {
                    b"\x7f".to_vec()
                }
            }
            TermKey::Escape => b"\x1b".to_vec(),
            TermKey::Up => csi_cursor_key(b'A', mod_param, app_cursor),
            TermKey::Down => csi_cursor_key(b'B', mod_param, app_cursor),
            TermKey::Right => csi_cursor_key(b'C', mod_param, app_cursor),
            TermKey::Left => csi_cursor_key(b'D', mod_param, app_cursor),
            TermKey::Home => csi_cursor_key(b'H', mod_param, app_cursor),
            TermKey::End => csi_cursor_key(b'F', mod_param, app_cursor),
            TermKey::Insert => csi_tilde_key(2, mod_param),
            TermKey::Delete => csi_tilde_key(3, mod_param),
            TermKey::PageUp => csi_tilde_key(5, mod_param),
            TermKey::PageDown => csi_tilde_key(6, mod_param),
            TermKey::F(n) => match n {
                1 => csi_ss3_or_mod(b'P', mod_param),
                2 => csi_ss3_or_mod(b'Q', mod_param),
                3 => csi_ss3_or_mod(b'R', mod_param),
                4 => csi_ss3_or_mod(b'S', mod_param),
                5 => csi_tilde_key(15, mod_param),
                6 => csi_tilde_key(17, mod_param),
                7 => csi_tilde_key(18, mod_param),
                8 => csi_tilde_key(19, mod_param),
                9 => csi_tilde_key(20, mod_param),
                10 => csi_tilde_key(21, mod_param),
                11 => csi_tilde_key(23, mod_param),
                12 => csi_tilde_key(24, mod_param),
                _ => return None,
            },
        };
        Some(seq)
    }

    /// Ctrl+Enter: a new line in what is being typed, without sending it.
    /// Shells run the command on a bare LF too, but keep a pasted line break as
    /// text. Full-screen programs get LF (Ctrl+J), as a paste means other things
    /// there, e.g. in vim's normal mode.
    fn newline_without_submit(&self) -> Vec<u8> {
        if self.bracketed_paste_enabled() && !self.is_alt_screen() {
            self.format_paste_for_pty("\n")
        } else {
            b"\n".to_vec()
        }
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

fn csi_cursor_key(final_byte: u8, mod_param: u8, app_cursor: bool) -> Vec<u8> {
    if mod_param == 1 {
        if app_cursor {
            vec![0x1B, b'O', final_byte]
        } else {
            vec![0x1B, b'[', final_byte]
        }
    } else {
        format!("\x1b[1;{mod_param}{}", final_byte as char).into_bytes()
    }
}

fn csi_ss3_or_mod(final_byte: u8, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        vec![0x1B, b'O', final_byte]
    } else {
        format!("\x1b[1;{mod_param}{}", final_byte as char).into_bytes()
    }
}

fn csi_tilde_key(code: u8, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        format!("\x1b[{code}~").into_bytes()
    } else {
        format!("\x1b[{code};{mod_param}~").into_bytes()
    }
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
fn is_spacer(cell: &Cell) -> bool {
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


