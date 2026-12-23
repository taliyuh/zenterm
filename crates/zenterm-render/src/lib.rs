pub mod atlas;
pub mod box_drawing;
pub mod font;
pub mod gl_renderer;

pub use atlas::*;
pub use box_drawing::*;
pub use font::*;
pub use gl_renderer::*;

#[cfg(test)]
mod tests {
    use super::*;
    use zenterm_config::{AppearanceConfig, FontConfig, PasteConfig, SecurityConfig, ThemePalette};
    use zenterm_vt::TerminalSession;

    #[test]
    fn font_engine_loads_fira_code_and_shapes_ligatures() {
        let mut engine = FontEngine::new(FontConfig::default(), 1.25, true);
        assert!(engine.sample_font_count() >= 1);
        let m = engine.metrics();
        assert!(m.cell_width >= 6 && m.cell_width <= 40);
        assert!(m.cell_height >= 12 && m.cell_height <= 60);

        let mut sess = TerminalSession::new(40, 4, 100, SecurityConfig::default(), PasteConfig::default());
        sess.feed(b"fn -> != === \xe2\x94\x80\xe2\x94\x82 \xf0\x9f\x9a\x80");
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        let snap = sess.snapshot(&theme, None, None);

        let glyphs = engine.shape_and_prepare_row(&snap, 0);
        assert!(!glyphs.is_empty(), "expected shaped glyphs");
        assert!(engine.mono_atlas.dirty);
    }

    #[test]
    fn font_engine_shapes_starship_chevron() {
        let mut engine = FontEngine::new(FontConfig::default(), 1.0, false);
        let mut sess = TerminalSession::new(40, 4, 100, SecurityConfig::default(), PasteConfig::default());
        sess.feed("~/zen_terminal\r\n\x1b[1;34m❯\x1b[0m ".as_bytes());
        let theme = ThemePalette::light(&AppearanceConfig::default());
        let snap = sess.snapshot(&theme, None, None);

        let glyphs = engine.shape_and_prepare_row(&snap, 1);
        assert!(
            glyphs.iter().any(|g| g.col == 0 && g.entry.width > 0 && g.entry.height > 0),
            "expected shaped glyph for '❯' at row 1 col 0"
        );
    }

    #[test]
    fn labels_take_as_many_columns_as_the_terminal_gives_them() {
        // é is written as e and a combining accent.
        let text = "a\u{4F60}\u{597D}e\u{301}b";
        assert_eq!(text_cols(text), 7);
        assert_eq!(clip_to_cols(text, 2), "a");
        assert_eq!(clip_to_cols(text, 3), "a\u{4F60}");
        assert_eq!(clip_to_cols(text, 6), "a\u{4F60}\u{597D}e\u{301}");
        assert_eq!(clip_to_cols(text, 80), text);
        assert_eq!(clip_to_cols(text, 0), "");

        let mut engine = FontEngine::new(FontConfig::default(), 1.0, false);
        let mut glyphs = Vec::new();
        engine.shape_label_into("a\u{4F60}b c", 0, 5, false, &mut glyphs);
        let col_of = |i: usize| glyphs.iter().find(|g| g.cell_idx == i).map(|g| g.col);
        assert_eq!((col_of(0), col_of(2), col_of(4)), (Some(5), Some(8), Some(10)));
    }

    #[test]
    fn procedural_box_drawing_fills_exact_cell() {
        let bmp = rasterize_procedural('█', 10, 20).unwrap();
        assert_eq!(bmp.len(), 200);
        assert!(bmp.iter().all(|&v| v == 255));

        let line = rasterize_procedural('─', 10, 20).unwrap();
        assert_eq!(line[10 * 10], 255);
        assert_eq!(line[0], 0);
    }
}
