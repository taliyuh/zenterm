use crate::schema::{AppearanceConfig, ContextTint, LightCanvas};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let hex = hex.strip_prefix('#').unwrap_or(hex);
        if hex.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    pub fn to_f32_array(self) -> [f32; 3] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
        ]
    }

    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        Self {
            r: (self.r as f32 * inv + other.r as f32 * t).round() as u8,
            g: (self.g as f32 * inv + other.g as f32 * t).round() as u8,
            b: (self.b as f32 * inv + other.b as f32 * t).round() as u8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

impl RgbaColor {
    pub const fn new(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn from_rgb(rgb: RgbColor, a: f32) -> Self {
        Self {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
            a,
        }
    }

    pub fn to_f32_array(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a.clamp(0.0, 1.0),
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SemanticColors {
    pub dot: RgbColor,
    pub text: RgbColor,
    pub bg: RgbaColor,
    pub border: RgbaColor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnsiPalette {
    /// Colours 0..15
    pub colors: [RgbColor; 16],
}

impl AnsiPalette {
    pub fn dark() -> Self {
        Self {
            colors: [
                RgbColor::new(0x3A, 0x3A, 0x3C), // 0 black
                RgbColor::new(0xFF, 0x69, 0x61), // 1 red
                RgbColor::new(0x63, 0xD0, 0x7A), // 2 green
                RgbColor::new(0xF2, 0xC5, 0x5C), // 3 yellow
                RgbColor::new(0x40, 0x9C, 0xFF), // 4 blue
                RgbColor::new(0xC7, 0x7D, 0xFF), // 5 magenta
                RgbColor::new(0x56, 0xC2, 0xD6), // 6 cyan
                RgbColor::new(0xC7, 0xC7, 0xCC), // 7 white
                RgbColor::new(0x7A, 0x7A, 0x7F), // 8 bright black
                RgbColor::new(0xFF, 0x8A, 0x80), // 9 bright red
                RgbColor::new(0x8B, 0xE0, 0x9F), // 10 bright green
                RgbColor::new(0xFF, 0xD8, 0x66), // 11 bright yellow
                RgbColor::new(0x6C, 0xB4, 0xFF), // 12 bright blue
                RgbColor::new(0xDD, 0xA0, 0xFF), // 13 bright magenta
                RgbColor::new(0x7F, 0xDC, 0xEB), // 14 bright cyan
                RgbColor::new(0xF2, 0xF2, 0xF7), // 15 bright white
            ],
        }
    }

    pub fn light() -> Self {
        Self {
            colors: [
                RgbColor::new(0x1D, 0x1D, 0x1F), // 0 black
                RgbColor::new(0xC5, 0x22, 0x1F), // 1 red
                RgbColor::new(0x1A, 0x7F, 0x37), // 2 green
                RgbColor::new(0x8A, 0x5A, 0x00), // 3 yellow
                RgbColor::new(0x00, 0x58, 0xD0), // 4 blue
                RgbColor::new(0x8E, 0x3F, 0xBF), // 5 magenta
                RgbColor::new(0x0E, 0x7C, 0x86), // 6 cyan
                RgbColor::new(0x6E, 0x6E, 0x73), // 7 white
                RgbColor::new(0x8E, 0x8E, 0x93), // 8 bright black
                RgbColor::new(0xE0, 0x38, 0x2D), // 9 bright red
                RgbColor::new(0x24, 0x8A, 0x3D), // 10 bright green
                RgbColor::new(0xA8, 0x6E, 0x00), // 11 bright yellow
                RgbColor::new(0x1F, 0x6F, 0xE5), // 12 bright blue
                RgbColor::new(0xA5, 0x50, 0xD9), // 13 bright magenta
                RgbColor::new(0x13, 0x8A, 0x96), // 14 bright cyan
                RgbColor::new(0xAE, 0xAE, 0xB2), // 15 bright white
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub shell: RgbColor,
    pub canvas: RgbColor,
    pub canvas_dim: RgbColor,
    pub elevated: RgbColor,
    pub elevated_inset: RgbColor,
    pub fg: RgbColor,
    pub bg: RgbColor,
    pub accent: RgbColor,
    pub accent_text: RgbColor,
    pub accent_subtle: RgbaColor,
    pub cursor: RgbColor,
    pub cursor_text: RgbColor,
    pub selection_bg: RgbaColor,
    pub selection_bg_inactive: RgbaColor,
    pub search_match: RgbaColor,
    pub search_current_bg: RgbColor,
    pub search_current_fg: RgbColor,
    pub link_underline: RgbColor,
    pub scroll_thumb_idle: RgbaColor,
    pub scroll_thumb_hover: RgbaColor,
    pub scroll_thumb_drag: RgbaColor,
    pub scroll_mark_prompt: RgbaColor,
    pub scroll_mark_match: RgbColor,
    pub dim_fg_mix: f32,
    pub dim_bg_mix: f32,
    pub minimum_contrast: f32,
    pub container: SemanticColors,
    pub ssh: SemanticColors,
    pub root: SemanticColors,
    pub success: SemanticColors,
    pub error: SemanticColors,
    pub warning: SemanticColors,
    pub ansi: AnsiPalette,
}

impl ThemePalette {
    pub fn dark(appearance: &AppearanceConfig) -> Self {
        Self {
            is_dark: true,
            shell: RgbColor::new(0x16, 0x16, 0x18),
            canvas: RgbColor::new(0x1E, 0x1E, 0x1E),
            canvas_dim: RgbColor::new(0x1B, 0x1B, 0x1C),
            elevated: RgbColor::new(0x2A, 0x2A, 0x2D),
            elevated_inset: RgbColor::new(0x1E, 0x1E, 0x20),
            fg: RgbColor::new(0xDE, 0xDE, 0xE0),
            bg: RgbColor::new(0x1E, 0x1E, 0x1E),
            accent: RgbColor::new(0x0A, 0x84, 0xFF),
            accent_text: RgbColor::new(0x4D, 0xA3, 0xFF),
            accent_subtle: RgbaColor::new(0x0A, 0x84, 0xFF, 0.18),
            cursor: RgbColor::new(0x0A, 0x84, 0xFF),
            cursor_text: RgbColor::new(0xFF, 0xFF, 0xFF),
            selection_bg: RgbaColor::new(0x40, 0x9C, 0xFF, 0.30),
            selection_bg_inactive: RgbaColor::new(0xFF, 0xFF, 0xFF, 0.10),
            search_match: RgbaColor::new(0xFF, 0xD4, 0x26, 0.26),
            search_current_bg: RgbColor::new(0xFF, 0xD4, 0x26),
            search_current_fg: RgbColor::new(0x1D, 0x1D, 0x1F),
            link_underline: RgbColor::new(0x4D, 0xA3, 0xFF),
            scroll_thumb_idle: RgbaColor::new(0xFF, 0xFF, 0xFF, 0.26),
            scroll_thumb_hover: RgbaColor::new(0xFF, 0xFF, 0xFF, 0.42),
            scroll_thumb_drag: RgbaColor::new(0xFF, 0xFF, 0xFF, 0.55),
            scroll_mark_prompt: RgbaColor::new(0xFF, 0xFF, 0xFF, 0.30),
            scroll_mark_match: RgbColor::new(0xFF, 0xD4, 0x26),
            dim_fg_mix: 0.38,
            dim_bg_mix: 0.35,
            minimum_contrast: appearance.minimum_contrast.dark,
            container: SemanticColors {
                dot: RgbColor::new(0xFF, 0x9F, 0x0A),
                text: RgbColor::new(0xFF, 0xB3, 0x40),
                bg: RgbaColor::new(0xFF, 0x9F, 0x0A, 0.16),
                border: RgbaColor::new(0xFF, 0x9F, 0x0A, 0.28),
            },
            ssh: SemanticColors {
                dot: RgbColor::new(0xBF, 0x5A, 0xF2),
                text: RgbColor::new(0xDA, 0x8F, 0xFF),
                bg: RgbaColor::new(0xBF, 0x5A, 0xF2, 0.16),
                border: RgbaColor::new(0xBF, 0x5A, 0xF2, 0.28),
            },
            root: SemanticColors {
                dot: RgbColor::new(0xFF, 0x37, 0x5F),
                text: RgbColor::new(0xFF, 0x64, 0x82),
                bg: RgbaColor::new(0xFF, 0x37, 0x5F, 0.16),
                border: RgbaColor::new(0xFF, 0x37, 0x5F, 0.30),
            },
            success: SemanticColors {
                dot: RgbColor::new(0x30, 0xD1, 0x58),
                text: RgbColor::new(0x63, 0xD0, 0x7A),
                bg: RgbaColor::new(0x30, 0xD1, 0x58, 0.16),
                border: RgbaColor::new(0x30, 0xD1, 0x58, 0.28),
            },
            error: SemanticColors {
                dot: RgbColor::new(0xFF, 0x45, 0x3A),
                text: RgbColor::new(0xFF, 0x69, 0x61),
                bg: RgbaColor::new(0xFF, 0x45, 0x3A, 0.16),
                border: RgbaColor::new(0xFF, 0x45, 0x3A, 0.28),
            },
            warning: SemanticColors {
                dot: RgbColor::new(0xFF, 0xD6, 0x0A),
                text: RgbColor::new(0xFF, 0xD4, 0x26),
                bg: RgbaColor::new(0xFF, 0xD6, 0x0A, 0.14),
                border: RgbaColor::new(0xFF, 0xD6, 0x0A, 0.28),
            },
            ansi: AnsiPalette::dark(),
        }
    }

    pub fn light(appearance: &AppearanceConfig) -> Self {
        let canvas = match appearance.light_canvas {
            LightCanvas::Soft => RgbColor::new(0xFC, 0xFC, 0xFC),
            LightCanvas::Crisp => RgbColor::new(0xFF, 0xFF, 0xFF),
        };
        Self {
            is_dark: false,
            shell: RgbColor::new(0xEC, 0xEC, 0xEE),
            canvas,
            canvas_dim: RgbColor::new(0xF7, 0xF7, 0xF8),
            elevated: RgbColor::new(0xFF, 0xFF, 0xFF),
            elevated_inset: RgbColor::new(0xF5, 0xF5, 0xF7),
            fg: RgbColor::new(0x1D, 0x1D, 0x1F),
            bg: canvas,
            accent: RgbColor::new(0x00, 0x7A, 0xFF),
            accent_text: RgbColor::new(0x00, 0x62, 0xCC),
            accent_subtle: RgbaColor::new(0x00, 0x7A, 0xFF, 0.12),
            cursor: RgbColor::new(0x00, 0x7A, 0xFF),
            cursor_text: RgbColor::new(0xFF, 0xFF, 0xFF),
            selection_bg: RgbaColor::new(0x00, 0x7A, 0xFF, 0.18),
            selection_bg_inactive: RgbaColor::new(0x00, 0x00, 0x00, 0.07),
            search_match: RgbaColor::new(0xFF, 0xCC, 0x00, 0.32),
            search_current_bg: RgbColor::new(0xFF, 0xCC, 0x00),
            search_current_fg: RgbColor::new(0x1D, 0x1D, 0x1F),
            link_underline: RgbColor::new(0x00, 0x62, 0xCC),
            scroll_thumb_idle: RgbaColor::new(0x00, 0x00, 0x00, 0.24),
            scroll_thumb_hover: RgbaColor::new(0x00, 0x00, 0x00, 0.40),
            scroll_thumb_drag: RgbaColor::new(0x00, 0x00, 0x00, 0.52),
            scroll_mark_prompt: RgbaColor::new(0x00, 0x00, 0x00, 0.28),
            scroll_mark_match: RgbColor::new(0xE0, 0xA8, 0x00),
            dim_fg_mix: 0.32,
            dim_bg_mix: 0.35,
            minimum_contrast: appearance.minimum_contrast.light,
            container: SemanticColors {
                dot: RgbColor::new(0xFF, 0x95, 0x00),
                text: RgbColor::new(0xC9, 0x34, 0x00),
                bg: RgbaColor::new(0xFF, 0x95, 0x00, 0.14),
                border: RgbaColor::new(0xC9, 0x34, 0x00, 0.22),
            },
            ssh: SemanticColors {
                dot: RgbColor::new(0xAF, 0x52, 0xDE),
                text: RgbColor::new(0x89, 0x44, 0xAB),
                bg: RgbaColor::new(0xAF, 0x52, 0xDE, 0.12),
                border: RgbaColor::new(0x89, 0x44, 0xAB, 0.22),
            },
            root: SemanticColors {
                dot: RgbColor::new(0xFF, 0x2D, 0x55),
                text: RgbColor::new(0xD3, 0x0F, 0x45),
                bg: RgbaColor::new(0xFF, 0x2D, 0x55, 0.12),
                border: RgbaColor::new(0xD3, 0x0F, 0x45, 0.24),
            },
            success: SemanticColors {
                dot: RgbColor::new(0x34, 0xC7, 0x59),
                text: RgbColor::new(0x1E, 0x7B, 0x34),
                bg: RgbaColor::new(0x34, 0xC7, 0x59, 0.14),
                border: RgbaColor::new(0x34, 0xC7, 0x59, 0.24),
            },
            error: SemanticColors {
                dot: RgbColor::new(0xFF, 0x3B, 0x30),
                text: RgbColor::new(0xD7, 0x00, 0x15),
                bg: RgbaColor::new(0xFF, 0x3B, 0x30, 0.12),
                border: RgbaColor::new(0xFF, 0x3B, 0x30, 0.24),
            },
            warning: SemanticColors {
                dot: RgbColor::new(0xFF, 0xCC, 0x00),
                text: RgbColor::new(0xA0, 0x5A, 0x00),
                bg: RgbaColor::new(0xFF, 0xCC, 0x00, 0.16),
                border: RgbaColor::new(0xA0, 0x5A, 0x00, 0.24),
            },
            ansi: AnsiPalette::light(),
        }
    }

    pub fn for_mode(is_dark: bool, appearance: &AppearanceConfig) -> Self {
        if is_dark {
            Self::dark(appearance)
        } else {
            Self::light(appearance)
        }
    }

    pub fn context_tinted_shell(&self, tint_mode: ContextTint, hue: Option<RgbColor>) -> RgbColor {
        let Some(hue) = hue else {
            return self.shell;
        };
        let strength = match tint_mode {
            ContextTint::Off => return self.shell,
            ContextTint::Subtle => 0.04,
            ContextTint::Strong => 0.07,
        };
        self.shell.mix(hue, strength)
    }
}
