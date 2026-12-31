use std::collections::HashMap;
use std::path::PathBuf;

/// What a shell draws again when the terminal's width changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptRedraw {
    /// The prompt and all that is typed.
    #[default]
    All,
    /// Only the last line of the prompt and what is typed after it, as bash does.
    LastLine,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMark {
    PromptStart(PromptRedraw),
    CommandInputStart,
    /// A continuation prompt (`PS2`) is about to be printed.
    ContinuationStart,
    /// The continuation prompt ended: what follows is typed text again.
    ContinuationEnd,
    CommandExecuted,
    CommandFinished { exit_code: Option<i32> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressState {
    Hidden,
    Normal(u8),
    Error(u8),
    Indeterminate,
    Paused(u8),
}

/// Requests that zenterm answers itself because the terminal library doesn't.
/// They never leave the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermControl {
    /// The app starts drawing a frame: show nothing of it until `SyncEnd`.
    SyncBegin,
    SyncEnd,
    AltScreenEnter,
    AltScreenLeave,
    /// The app wants to hear when the theme changes between light and dark.
    ColorSchemeUpdates(bool),
    QueryColorScheme,
    QueryVersion,
    ModifyOtherKeys(u8),
    QueryModifyOtherKeys,
    QueryMode(u16),
    /// Size of one cell in pixels.
    QueryCellSize,
    /// The shell itself moves between lines on Ctrl+Up / Ctrl+Down.
    ShellMovesLines(bool),
    FullReset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VtEvent {
    TitleChanged(Option<String>),
    CwdChanged(PathBuf),
    PromptMark(PromptMark),
    Progress(ProgressState),
    HyperlinkStart {
        id: Option<String>,
        uri: String,
    },
    HyperlinkEnd,
    ClipboardWrite(String),
    SecurityBlocked(String),
    Bell,
    PtyWrite(String),
    Wakeup,
    KittyGraphicsChunk(Vec<u8>),
    SixelPayload(Vec<u8>),
    /// The exact command the shell is about to run.
    CommandLine(String),
    /// A desktop notification (OSC 9, OSC 777, OSC 99).
    Notification { title: Option<String>, body: String },
    Control(TermControl),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellFlags(pub u16);

impl CellFlags {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const UNDERLINE: u16 = 1 << 2;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 3;
    pub const UNDERCURL: u16 = 1 << 4;
    pub const DOTTED_UNDERLINE: u16 = 1 << 5;
    pub const DASHED_UNDERLINE: u16 = 1 << 6;
    pub const STRIKEOUT: u16 = 1 << 7;
    pub const DIM: u16 = 1 << 8;
    pub const INVERSE: u16 = 1 << 9;
    pub const HIDDEN: u16 = 1 << 10;
    pub const WIDE_CHAR: u16 = 1 << 11;
    pub const WIDE_CHAR_SPACER: u16 = 1 << 12;

    const ANY_UNDERLINE: u16 = Self::UNDERLINE
        | Self::DOUBLE_UNDERLINE
        | Self::UNDERCURL
        | Self::DOTTED_UNDERLINE
        | Self::DASHED_UNDERLINE;

    #[inline] pub fn bold(self) -> bool { self.0 & Self::BOLD != 0 }
    #[inline] pub fn italic(self) -> bool { self.0 & Self::ITALIC != 0 }
    #[inline] pub fn underline(self) -> bool { self.0 & Self::UNDERLINE != 0 }
    #[inline] pub fn double_underline(self) -> bool { self.0 & Self::DOUBLE_UNDERLINE != 0 }
    #[inline] pub fn undercurl(self) -> bool { self.0 & Self::UNDERCURL != 0 }
    #[inline] pub fn dotted_underline(self) -> bool { self.0 & Self::DOTTED_UNDERLINE != 0 }
    #[inline] pub fn dashed_underline(self) -> bool { self.0 & Self::DASHED_UNDERLINE != 0 }
    #[inline] pub fn any_underline(self) -> bool { self.0 & Self::ANY_UNDERLINE != 0 }
    #[inline] pub fn strikeout(self) -> bool { self.0 & Self::STRIKEOUT != 0 }
    #[inline] pub fn dim(self) -> bool { self.0 & Self::DIM != 0 }
    #[inline] pub fn inverse(self) -> bool { self.0 & Self::INVERSE != 0 }
    #[inline] pub fn hidden(self) -> bool { self.0 & Self::HIDDEN != 0 }
    #[inline] pub fn wide_char(self) -> bool { self.0 & Self::WIDE_CHAR != 0 }
    #[inline] pub fn wide_char_spacer(self) -> bool { self.0 & Self::WIDE_CHAR_SPACER != 0 }
}

pub const CELL_META_DEFAULT_BG: u8 = 1 << 0;
pub const CELL_META_SELECTED: u8 = 1 << 1;
pub const CELL_META_SEARCH_MATCH: u8 = 1 << 2;
pub const CELL_META_SEARCH_CURRENT: u8 = 1 << 3;
pub const CELL_META_HAS_ZEROWIDTH: u8 = 1 << 4;
pub const CELL_META_HAS_HYPERLINK: u8 = 1 << 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSnapshot {
    pub c: char,
    pub col: u16,
    pub row: u16,
    pub flags: CellFlags,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub meta: u8,
}

const _: () = assert!(std::mem::size_of::<CellSnapshot>() <= 20);

impl CellSnapshot {
    #[inline] pub fn default_bg(&self) -> bool { self.meta & CELL_META_DEFAULT_BG != 0 }
    #[inline] pub fn selected(&self) -> bool { self.meta & CELL_META_SELECTED != 0 }
    #[inline] pub fn search_match(&self) -> bool { self.meta & CELL_META_SEARCH_MATCH != 0 }
    #[inline] pub fn search_current(&self) -> bool { self.meta & CELL_META_SEARCH_CURRENT != 0 }
    #[inline] pub fn has_zerowidth(&self) -> bool { self.meta & CELL_META_HAS_ZEROWIDTH != 0 }
    #[inline] pub fn has_hyperlink(&self) -> bool { self.meta & CELL_META_HAS_HYPERLINK != 0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnderlineStyle {
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl CellFlags {
    #[inline]
    pub fn underline_style(self) -> Option<UnderlineStyle> {
        if !self.any_underline() {
            None
        } else if self.undercurl() {
            Some(UnderlineStyle::Curly)
        } else if self.double_underline() {
            Some(UnderlineStyle::Double)
        } else if self.dotted_underline() {
            Some(UnderlineStyle::Dotted)
        } else if self.dashed_underline() {
            Some(UnderlineStyle::Dashed)
        } else {
            Some(UnderlineStyle::Single)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub col: usize,
    pub row: usize,
    /// Set when an app picked its own cursor colour.
    pub color: Option<[u8; 3]>,
    pub shape: CursorShape,
    pub visible: bool,
}

impl Default for CursorSnapshot {
    fn default() -> Self {
        Self {
            col: 0,
            row: 0,
            color: None,
            shape: CursorShape::Block,
            visible: false,
        }
    }
}

/// A note drawn right-aligned on a viewport row (e.g. "took 12.4s").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowAnnotation {
    pub row: usize,
    pub text: String,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RenderSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<CellSnapshot>,
    pub zerowidth_data: Vec<char>,
    /// Sorted by `cell_idx`: `(cell_idx, start_in_data, len)`.
    pub zerowidth_spans: Vec<(u32, u32, u16)>,
    pub hyperlinks: Vec<String>,
    /// Sorted by `cell_idx`: `(cell_idx, hyperlink_idx)`.
    pub hyperlink_cells: Vec<(u32, u16)>,
    /// Sorted by `cell_idx`: underlines with a colour of their own.
    pub underline_colors: Vec<(u32, [u8; 3])>,
    pub cursor: CursorSnapshot,
    pub display_offset: usize,
    pub history_size: usize,
    pub alt_screen: bool,
    pub edge_bg: Option<[u8; 3]>,
    pub images: Vec<crate::images::VisibleImage>,
    pub annotations: Vec<RowAnnotation>,
}

impl RenderSnapshot {
    #[inline]
    pub fn underline_color(&self, cell_idx: usize) -> Option<[u8; 3]> {
        let at = self.underline_colors.binary_search_by_key(&(cell_idx as u32), |&(idx, _)| idx);
        at.ok().map(|at| self.underline_colors[at].1)
    }

    #[inline]
    pub fn zerowidth_for(&self, cell_idx: usize) -> &[char] {
        let key = cell_idx as u32;
        if let Ok(pos) = self.zerowidth_spans.binary_search_by_key(&key, |&(idx, _, _)| idx) {
            let (_, start, len) = self.zerowidth_spans[pos];
            let s = start as usize;
            let e = s + len as usize;
            if e <= self.zerowidth_data.len() {
                return &self.zerowidth_data[s..e];
            }
        }
        &[]
    }

    #[inline]
    pub fn hyperlink_for(&self, cell_idx: usize) -> Option<&str> {
        let key = cell_idx as u32;
        if let Ok(pos) = self.hyperlink_cells.binary_search_by_key(&key, |&(idx, _)| idx) {
            let (_, h_idx) = self.hyperlink_cells[pos];
            return self.hyperlinks.get(h_idx as usize).map(String::as_str);
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub pattern: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub whole_word: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Absolute line index (0 = topmost history line, or negative/positive consistent with grid).
    /// Here we store `grid_line: i32` matching `alacritty_terminal::index::Line`.
    pub line: i32,
    pub start_col: usize,
    /// Below `line` when the match continues on a wrapped row.
    pub end_line: i32,
    pub end_col: usize,
}

/// A link under the pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkHit {
    pub uri: String,
    /// The cells of an address found in the text, as `(row, first column, last
    /// column)`. Empty for a link the program marked as one (OSC 8): its cells
    /// carry the address themselves.
    pub cells: Vec<(usize, usize, usize)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickSelectKind {
    Url,
    Path,
    GitSha,
    IpAddr,
    Uuid,
    ContainerId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSelectMatch {
    pub row: usize,
    pub start_col: usize,
    /// Below `row` when the match continues on a wrapped row.
    pub end_row: usize,
    pub end_col: usize,
    pub text: String,
    pub label: String,
    pub kind: QuickSelectKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasteFlag {
    ControlChars(Vec<String>),
    BracketedPasteEscape,
    UnbracketedMultiline { line_count: usize },
    Oversized { bytes: usize },
    TrailingNewline,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteSafetyReport {
    pub requires_confirmation: bool,
    pub dangerous: bool,
    pub line_count: usize,
    pub byte_len: usize,
    pub flags: Vec<PasteFlag>,
    pub preview_lines: Vec<String>,
    pub remaining_lines: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps_lock: bool,
    pub num_lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermKey {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
    /// A key on the numeric keypad that types this character.
    Keypad(char),
    KeypadEnter,
    /// A key with no classic encoding (modifiers, media keys, Menu, ...), by its
    /// code in the kitty keyboard protocol. Sent only to apps that ask for all keys.
    Special(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyAction {
    #[default]
    Press,
    Repeat,
    Release,
}

/// A key press as the keyboard reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInput {
    pub key: TermKey,
    pub mods: Modifiers,
    pub action: KeyAction,
    /// What the same key types without Shift.
    pub unshifted: Option<char>,
    /// What the same key types in the first (usually Latin) keyboard layout,
    /// so shortcuts work in any layout.
    pub base_layout: Option<char>,
}

impl KeyInput {
    pub fn new(key: TermKey, mods: Modifiers) -> Self {
        Self { key, mods, action: KeyAction::Press, unshifted: None, base_layout: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    Back,
    Forward,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Which mouse events the running app asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MouseMode {
    Off,
    Clicks,
    Drags,
    Motion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyperlinkEntry {
    pub id: Option<String>,
    pub uri: String,
}

#[derive(Debug, Default)]
pub struct HyperlinkTable {
    entries: HashMap<String, HyperlinkEntry>,
}

const MAX_HYPERLINK_ENTRIES: usize = 2048;

impl HyperlinkTable {
    pub fn record(&mut self, id: Option<String>, uri: String) {
        if self.entries.len() >= MAX_HYPERLINK_ENTRIES {
            self.entries.clear();
        }
        let key = id.clone().unwrap_or_else(|| uri.clone());
        self.entries.insert(key, HyperlinkEntry { id, uri });
    }

    pub fn is_spoofed_display_text(display_text: &str, target_uri: &str) -> bool {
        let trimmed = display_text.trim();
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            return false;
        }
        let Ok(shown) = url::Url::parse(trimmed) else {
            return false;
        };
        let Ok(target) = url::Url::parse(target_uri) else {
            return true;
        };
        shown.host_str() != target.host_str()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticZone {
    pub prompt_line: i32,
    pub command_line: Option<i32>,
    /// Column where the typed command starts on `command_line` (OSC 133;B).
    pub command_col: usize,
    pub output_start_line: Option<i32>,
    pub finished_line: Option<i32>,
    /// Where the output stopped when it did not end with a newline: the
    /// cursor (line, column) at OSC 133;D. The next prompt may share that line.
    pub output_end: Option<(i32, usize)>,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Default)]
pub struct SemanticZoneTracker {
    pub zones: Vec<SemanticZone>,
}

impl SemanticZoneTracker {
    pub fn shift_lines(&mut self, delta: i32, min_line: i32) {
        for z in self.zones.iter_mut().filter(|_| delta != 0) {
            z.prompt_line -= delta;
            if let Some(l) = &mut z.command_line {
                *l -= delta;
            }
            if let Some(l) = &mut z.output_start_line {
                *l -= delta;
            }
            if let Some(l) = &mut z.finished_line {
                *l -= delta;
            }
            if let Some((l, _)) = &mut z.output_end {
                *l -= delta;
            }
        }
        self.zones.retain(|z| z.prompt_line >= min_line);
    }

    pub fn on_mark(&mut self, abs_line: i32, mark: PromptMark) {
        match mark {
            PromptMark::PromptStart(_) => {
                // Blocks at or below a new prompt are gone: the screen was
                // cleared, or the shell is drawing the same prompt again.
                let kept = self.zones.partition_point(|z| z.prompt_line < abs_line);
                self.zones.truncate(kept);
                self.zones.push(SemanticZone {
                    prompt_line: abs_line,
                    command_line: None,
                    command_col: 0,
                    output_start_line: None,
                    finished_line: None,
                    output_end: None,
                    exit_code: None,
                });
                if self.zones.len() > 2000 {
                    self.zones.drain(0..500);
                }
            }
            PromptMark::CommandInputStart => {
                if let Some(last) = self.zones.last_mut() {
                    last.command_line = Some(abs_line);
                }
            }
            PromptMark::ContinuationStart | PromptMark::ContinuationEnd => {}
            PromptMark::CommandExecuted => {
                if let Some(last) = self.zones.last_mut() {
                    last.output_start_line = Some(abs_line);
                }
            }
            PromptMark::CommandFinished { exit_code } => {
                if let Some(last) = self.zones.last_mut() {
                    last.finished_line = Some(abs_line);
                    last.exit_code = exit_code;
                }
            }
        }
    }
}
