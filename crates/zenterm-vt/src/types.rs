use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMark {
    PromptStart,
    CommandInputStart,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellFlags {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub double_underline: bool,
    pub undercurl: bool,
    pub dotted_underline: bool,
    pub dashed_underline: bool,
    pub strikeout: bool,
    pub dim: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub wide_char: bool,
    pub wide_char_spacer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellSnapshot {
    pub col: usize,
    pub row: usize,
    pub c: char,
    pub zerowidth: Vec<char>,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub default_bg: bool,
    pub flags: CellFlags,
    pub selected: bool,
    pub search_match: bool,
    pub search_current: bool,
    pub hyperlink_uri: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub col: usize,
    pub row: usize,
    pub shape: CursorShape,
    pub visible: bool,
}

/// A note drawn right-aligned on a viewport row (e.g. "took 12.4s").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowAnnotation {
    pub row: usize,
    pub text: String,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<CellSnapshot>,
    pub cursor: CursorSnapshot,
    pub display_offset: usize,
    pub history_size: usize,
    pub alt_screen: bool,
    pub edge_bg: Option<[u8; 3]>,
    pub images: Vec<crate::images::VisibleImage>,
    pub annotations: Vec<RowAnnotation>,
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
    pub end_col: usize,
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

impl HyperlinkTable {
    pub fn record(&mut self, id: Option<String>, uri: String) {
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
    pub output_start_line: Option<i32>,
    pub finished_line: Option<i32>,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Default)]
pub struct SemanticZoneTracker {
    pub zones: Vec<SemanticZone>,
}

impl SemanticZoneTracker {
    pub fn shift_lines(&mut self, delta: i32, min_line: i32) {
        if delta == 0 {
            return;
        }
        for z in &mut self.zones {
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
        }
        self.zones.retain(|z| z.prompt_line >= min_line);
    }

    pub fn on_mark(&mut self, abs_line: i32, mark: PromptMark) {
        match mark {
            PromptMark::PromptStart => {
                self.zones.push(SemanticZone {
                    prompt_line: abs_line,
                    command_line: None,
                    output_start_line: None,
                    finished_line: None,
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
