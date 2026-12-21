use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub appearance: AppearanceConfig,
    pub font: FontConfig,
    pub tabs: TabsConfig,
    pub panes: PanesConfig,
    pub terminal: TerminalConfig,
    pub paste: PasteConfig,
    pub security: SecurityConfig,
    pub keybindings: KeybindingsConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ColorScheme {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentMode {
    #[default]
    Zen,
    System,
    #[serde(untagged)]
    Custom(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrameTint {
    #[default]
    None,
    Accent,
    Warm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ContextTint {
    Off,
    #[default]
    Subtle,
    Strong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LightCanvas {
    #[default]
    Soft,
    Crisp,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MinimumContrast {
    pub dark: f32,
    pub light: f32,
}

impl Default for MinimumContrast {
    fn default() -> Self {
        Self {
            dark: 1.0,
            light: 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub color_scheme: ColorScheme,
    pub accent: AccentMode,
    pub density: Density,
    pub frame_tint: FrameTint,
    pub context_tint: ContextTint,
    pub chrome_opacity: f32,
    pub frosted_overlays: bool,
    pub light_canvas: LightCanvas,
    pub minimum_contrast: MinimumContrast,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            color_scheme: ColorScheme::System,
            accent: AccentMode::Zen,
            density: Density::Comfortable,
            frame_tint: FrameTint::None,
            context_tint: ContextTint::Subtle,
            chrome_opacity: 1.0,
            frosted_overlays: false,
            light_canvas: LightCanvas::Soft,
            minimum_contrast: MinimumContrast::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontConfig {
    pub family: String,
    pub fallback: Vec<String>,
    pub size: f32,
    pub weight_dark: u16,
    pub weight_light: u16,
    pub line_height: f32,
    pub ligatures: bool,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: "Fira Code".to_string(),
            fallback: vec![
                "JetBrainsMono Nerd Font Mono".to_string(),
                "JetBrainsMono Nerd Font".to_string(),
                "Noto Color Emoji".to_string(),
                "Noto Sans Symbols2".to_string(),
            ],
            size: 14.0,
            weight_dark: 450,
            weight_light: 500,
            line_height: 1.15,
            ligatures: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BranchDisplay {
    #[default]
    Auto,
    Always,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabsConfig {
    pub min_width: u32,
    pub max_width: u32,
    pub branch: BranchDisplay,
    pub spinner_delay_ms: u64,
    pub done_after_s: u64,
    pub quiet_after_min: u64,
    pub restore_session: bool,
}

impl Default for TabsConfig {
    fn default() -> Self {
        Self {
            min_width: 144,
            max_width: 224,
            branch: BranchDisplay::Auto,
            spinner_delay_ms: 1000,
            done_after_s: 10,
            quiet_after_min: 5,
            restore_session: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanesConfig {
    pub inactive_dim: f32,
}

impl Default for PanesConfig {
    fn default() -> Self {
        Self { inactive_dim: 0.35 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyleConfig {
    #[default]
    Bar,
    Block,
    Underline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    pub scrollback_lines: usize,
    pub cursor_style: CursorStyleConfig,
    pub cursor_blink: bool,
    pub visual_bell: bool,
    pub auto_shell_integration: bool,
    pub padding_x: u16,
    pub padding_y: u16,
    pub initial_cols: u16,
    pub initial_rows: u16,
    /// Show how long a command took, next to the following prompt, when it
    /// ran at least this many seconds (needs shell integration). 0 = off.
    pub command_duration_threshold_secs: u64,
    /// Show dimmed inline command suggestions from history at the prompt.
    pub inline_suggestions: bool,
    /// Key that, held while dragging inside a terminal, moves the pane
    /// instead of selecting text. The handle at the top of a pane in a
    /// split tab always works.
    pub pane_drag_modifier: PaneDragModifier,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaneDragModifier {
    #[default]
    Alt,
    CtrlShift,
    Super,
    /// Only the pane handle moves panes.
    Off,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            scrollback_lines: 10_000,
            cursor_style: CursorStyleConfig::Bar,
            cursor_blink: true,
            visual_bell: true,
            auto_shell_integration: true,
            padding_x: 14,
            padding_y: 10,
            initial_cols: 120,
            initial_rows: 32,
            command_duration_threshold_secs: 3,
            inline_suggestions: true,
            pane_drag_modifier: PaneDragModifier::Alt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PasteGuardMode {
    Off,
    #[default]
    Smart,
    Always,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PasteConfig {
    pub guard: PasteGuardMode,
    pub max_unconfirmed_bytes: usize,
}

impl Default for PasteConfig {
    fn default() -> Self {
        Self {
            guard: PasteGuardMode::Smart,
            max_unconfirmed_bytes: 65_536,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Osc52Policy {
    Deny,
    #[default]
    WriteOnly,
    Allow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub osc52: Osc52Policy,
    pub block_window_queries: bool,
    pub sanitize_titles: bool,
    pub allowed_url_schemes: Vec<String>,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            osc52: Osc52Policy::WriteOnly,
            block_window_queries: true,
            sanitize_titles: true,
            allowed_url_schemes: vec![
                "http".to_string(),
                "https".to_string(),
                "file".to_string(),
                "mailto".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    pub bindings: BTreeMap<String, String>,
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        let defaults = [
            ("Ctrl+Shift+T", "new_tab"),
            ("Ctrl+Shift+N", "new_window"),
            ("Ctrl+Shift+W", "close_pane_or_tab"),
            ("Ctrl+Shift+C", "copy"),
            ("Ctrl+Shift+V", "paste"),
            ("Ctrl+Shift+A", "copy_all_scrollback"),
            ("Ctrl+Shift+Y", "copy_last_output"),
            ("Ctrl+Shift+E", "split_horizontal"),
            ("Ctrl+Shift+O", "split_vertical"),
            ("Ctrl+Shift+Z", "toggle_zoom"),
            ("Ctrl+Shift+D", "container_picker"),
            ("Ctrl+Shift+P", "command_palette"),
            ("Ctrl+Shift+F", "find"),
            ("Ctrl+Shift+Space", "quick_select"),
            ("Ctrl+Shift+Up", "scroll_to_prev_prompt"),
            ("Ctrl+Shift+Down", "scroll_to_next_prompt"),
            ("Ctrl+PageUp", "prev_tab"),
            ("Ctrl+PageDown", "next_tab"),
            ("Alt+Left", "focus_pane_left"),
            ("Alt+Right", "focus_pane_right"),
            ("Alt+Up", "focus_pane_up"),
            ("Alt+Down", "focus_pane_down"),
            ("Ctrl+Alt+Left", "resize_pane_left"),
            ("Ctrl+Alt+Right", "resize_pane_right"),
            ("Ctrl+Alt+Up", "resize_pane_up"),
            ("Ctrl+Alt+Down", "resize_pane_down"),
            ("Ctrl+1", "activate_tab_1"),
            ("Ctrl+2", "activate_tab_2"),
            ("Ctrl+3", "activate_tab_3"),
            ("Ctrl+4", "activate_tab_4"),
            ("Ctrl+5", "activate_tab_5"),
            ("Ctrl+6", "activate_tab_6"),
            ("Ctrl+7", "activate_tab_7"),
            ("Ctrl+8", "activate_tab_8"),
            ("Ctrl+9", "activate_tab_9"),
            ("Ctrl+Equal", "increase_font_size"),
            ("Ctrl+Minus", "decrease_font_size"),
            ("Ctrl+0", "reset_font_size"),
        ];
        for (k, v) in defaults {
            bindings.insert(k.to_string(), v.to_string());
        }
        Self { bindings }
    }
}
