pub mod firewall;
pub mod images;
pub mod session;
pub mod types;

pub use firewall::*;
pub use images::*;
pub use session::*;
pub use types::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use zenterm_config::{AppearanceConfig, Config, PasteConfig, SecurityConfig, ThemePalette};

    fn make_session() -> TerminalSession {
        TerminalSession::new(80, 24, 1000, SecurityConfig::default(), PasteConfig::default())
    }

    #[test]
    fn firewall_blocks_osc52_read_and_allows_bounded_write() {
        let mut fw = SecurityAndExtensionFilter::new(SecurityConfig::default());
        let (out, events) = fw.process(b"\x1b]52;c;?\x07hello");
        assert_eq!(out, b"hello");
        assert!(events
            .iter()
            .any(|e| matches!(e, VtEvent::SecurityBlocked(m) if m.contains("OSC 52"))));

        let (_out2, events2) = fw.process(b"\x1b]52;c;aGVsbG8=\x07");
        assert!(events2
            .iter()
            .any(|e| matches!(e, VtEvent::ClipboardWrite(s) if s == "hello")));
    }

    #[test]
    fn firewall_fast_path_matches_bytewise_processing() {
        let pieces: &[&[u8]] = &[
            b"hello ", b"\r\n", b"\t", b"\x1b[31m", b"\x1b[0m", b"\x07", b"\x1b]2;title\x07",
            "\u{276F}".as_bytes(), "\u{1F680}".as_bytes(), "\u{9C}".as_bytes(), b"\x9b", b"\x9d",
            b"\xc3", b"\x80", b"\x1b]8;;https://x.y\x1b\\", b"\x1b[21t", b"\x7f", b"\x00", b"\x1b",
            "\u{0441}\u{043B}".as_bytes(), b"\x1b]133;A\x07", b"\x1bP$qm\x1b\\",
        ];
        let mut seed = 0x2545F4914F6CDD1Du64;
        for _ in 0..300 {
            let mut stream = Vec::new();
            for _ in 0..40 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                stream.extend_from_slice(pieces[(seed % pieces.len() as u64) as usize]);
            }
            let mut whole = SecurityAndExtensionFilter::new(SecurityConfig::default());
            let (out_a, ev_a) = whole.process(&stream);
            let mut bytewise = SecurityAndExtensionFilter::new(SecurityConfig::default());
            let mut out_b = Vec::new();
            let mut ev_b = Vec::new();
            for &b in &stream {
                let (o, e) = bytewise.process(&[b]);
                out_b.extend(o);
                ev_b.extend(e);
            }
            assert_eq!(out_a, out_b, "stream {stream:?}");
            assert_eq!(ev_a, ev_b, "stream {stream:?}");
        }
    }

    #[test]
    fn firewall_blocks_xtwinops_and_decrqss() {
        let mut fw = SecurityAndExtensionFilter::new(SecurityConfig::default());
        let (out, events) = fw.process(b"\x1b[21t\x1b[18t\x1bP$qm\x1b\\ok");
        assert_eq!(out, b"ok");
        let blocked_count = events
            .iter()
            .filter(|e| matches!(e, VtEvent::SecurityBlocked(_)))
            .count();
        assert_eq!(blocked_count, 3);
    }

    #[test]
    fn firewall_sanitizes_title_bidi_and_parses_extensions_across_1_byte_chunks() {
        let mut fw = SecurityAndExtensionFilter::new(SecurityConfig::default());
        let stream = b"\x1b]2;hi\xe2\x80\xaeevil\x07\x1b]7;file://localhost/tmp/my%20dir\x07\x1b]133;A\x07\x1b]133;D;42\x07\x1b]9;4;1;75\x07";
        let mut all_out = Vec::new();
        let mut all_events = Vec::new();
        for &b in stream {
            let (mut o, mut ev) = fw.process(&[b]);
            all_out.append(&mut o);
            all_events.append(&mut ev);
        }

        assert!(all_events.iter().any(|e| matches!(e, VtEvent::TitleChanged(Some(t)) if t == "hievil")));
        assert!(all_events.iter().any(|e| matches!(e, VtEvent::CwdChanged(p) if p == &PathBuf::from("/tmp/my dir"))));
        assert!(all_events.iter().any(|e| matches!(e, VtEvent::PromptMark(PromptMark::PromptStart))));
        assert!(all_events.iter().any(|e| matches!(e, VtEvent::PromptMark(PromptMark::CommandFinished { exit_code: Some(42) }))));
        assert!(all_events.iter().any(|e| matches!(e, VtEvent::Progress(ProgressState::Normal(75)))));
    }

    #[test]
    fn firewall_blocks_disallowed_osc8_scheme() {
        let mut fw = SecurityAndExtensionFilter::new(SecurityConfig::default());
        let (out, events) = fw.process(b"\x1b]8;;javascript:alert(1)\x07click\x1b]8;;\x07");
        assert_eq!(out, b"click\x1b]8;;\x07");
        assert!(events
            .iter()
            .any(|e| matches!(e, VtEvent::SecurityBlocked(m) if m.contains("OSC 8"))));
    }

    #[test]
    fn session_renders_sgr_scrollback_and_prompt_jump() {
        let mut s = make_session();
        let cfg = Config::default();
        let theme = ThemePalette::dark(&AppearanceConfig::default());

        for i in 0..40 {
            let line = format!("\x1b]133;A\x07prompt-{i}\r\n\x1b[32mline-{i}\x1b[0m\r\n");
            s.feed(line.as_bytes());
        }

        let snap = s.snapshot(&theme, None, None);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert!(snap.history_size > 0);

        let all_text = s.copy_all_scrollback();
        assert!(all_text.contains("prompt-0"));
        assert!(all_text.contains("line-39"));

        assert!(s.scroll_to_prompt(-1));
        assert!(s.snapshot(&theme, None, None).display_offset > 0);
        let _ = cfg;
    }

    #[test]
    fn paste_safety_flags_breakout_and_unbracketed_multiline() {
        let mut s = make_session();
        let rep = s.inspect_paste("echo 1\n\x1b[201~rm -rf /");
        assert!(rep.requires_confirmation);
        assert!(rep.dangerous);
        assert!(rep.flags.iter().any(|f| matches!(f, PasteFlag::BracketedPasteEscape)));

        // Enable bracketed paste in VT stream
        s.feed(b"\x1b[?2004h");
        assert!(s.bracketed_paste_enabled());
        let safe_multi = s.inspect_paste("line1\nline2");
        assert!(!safe_multi.requires_confirmation);
    }

    #[test]
    fn search_and_quick_select_report_exact_columns() {
        let mut s = make_session();
        s.feed("ab error ✓ x 7f3a2c1\r\n".as_bytes());
        let q = SearchQuery { pattern: "error".into(), case_sensitive: false, regex: false, whole_word: false };
        let m = s.search(&q).unwrap();
        let m = m.iter().find(|m| m.line == 0).expect("match on line 0");
        assert_eq!((m.start_col, m.end_col), (3, 7));
        let after_utf8 = SearchQuery { pattern: "x".into(), case_sensitive: true, regex: false, whole_word: false };
        let m = s.search(&after_utf8).unwrap();
        assert_eq!((m[0].start_col, m[0].end_col), (11, 11));
        let qs = s.find_quick_select_matches();
        let sha = qs.iter().find(|m| m.kind == QuickSelectKind::GitSha).unwrap();
        assert_eq!((sha.start_col, sha.end_col), (13, 19));
    }

    #[test]
    fn snapshot_marks_search_highlights_on_exact_cells() {
        let mut s = make_session();
        s.feed(b"one two\r\nthree two\r\n");
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        let q = SearchQuery { pattern: "two".into(), case_sensitive: true, regex: false, whole_word: false };
        let matches = s.search(&q).unwrap();
        assert_eq!(matches.len(), 2);
        let snap = s.snapshot(&theme, Some(&matches), Some(1));
        let hl: Vec<(usize, usize, bool)> = snap
            .cells
            .iter()
            .filter(|c| c.search_match)
            .map(|c| (c.row, c.col, c.search_current))
            .collect();
        assert_eq!(hl, vec![(0, 4, false), (0, 5, false), (0, 6, false), (1, 6, true), (1, 7, true), (1, 8, true)]);
    }

    fn run_timed_command(s: &mut TerminalSession, prompt: &str, sleep_ms: u64, exit: i32) {
        s.feed(b"\x1b]133;C\x07output\r\n");
        std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
        s.feed(format!("\x1b]133;D;{exit}\x07\x1b]133;A\x07{prompt}\r\n$ ").as_bytes());
    }

    fn row_text(snap: &RenderSnapshot, row: usize) -> String {
        snap.cells.iter().filter(|c| c.row == row).map(|c| c.c).collect::<String>()
    }

    #[test]
    fn long_command_gets_duration_note_on_next_prompt() {
        let mut s = TerminalSession::new(80, 24, 50, SecurityConfig::default(), PasteConfig::default());
        s.set_command_duration_threshold(std::time::Duration::from_millis(20));
        let theme = ThemePalette::dark(&AppearanceConfig::default());

        run_timed_command(&mut s, "fast-prompt", 0, 0);
        run_timed_command(&mut s, "slow-prompt", 40, 2);
        let snap = s.snapshot(&theme, None, None);
        assert_eq!(snap.annotations.len(), 1, "{:?}", snap.annotations);
        let note = &snap.annotations[0];
        assert!(row_text(&snap, note.row).starts_with("slow-prompt"));
        assert!(note.text.starts_with("took ") && note.text.ends_with("exit 2"), "{}", note.text);
        assert!(note.failed);
        // The anchor is invisible: not a hoverable/clickable link.
        assert!(snap.cells.iter().all(|c| c.hyperlink_uri.is_none()));
        assert_eq!(s.hyperlink_at(0, note.row), None);

        // Push far more lines than the 50-line scrollback holds: the note must
        // stay on its prompt while it is visible, then go away with it.
        for i in 0..20 {
            s.feed(format!("filler {i}\r\n").as_bytes());
        }
        let snap = s.snapshot(&theme, None, None);
        let note = &snap.annotations[0];
        assert!(row_text(&snap, note.row).starts_with("slow-prompt"));
        for i in 0..200 {
            s.feed(format!("filler {i}\r\n").as_bytes());
        }
        s.scroll_display(10_000);
        let snap = s.snapshot(&theme, None, None);
        for a in &snap.annotations {
            assert!(row_text(&snap, a.row).starts_with("slow-prompt"));
        }
    }

    #[test]
    fn duration_note_lands_on_path_line_of_two_line_prompt() {
        let mut s = make_session();
        s.set_command_duration_threshold(std::time::Duration::from_millis(10));
        s.feed(b"\x1b]133;C\x07building\r\n");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Starship-style: blank line, bold path line, then the prompt char.
        s.feed("\x1b]133;D;0\x07\x1b]133;A\x07\r\n\x1b[1;36m~/zen_terminal\x1b[0m\r\n\x1b[1;32m\u{276F}\x1b[0m ".as_bytes());
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        let snap = s.snapshot(&theme, None, None);
        assert_eq!(snap.annotations.len(), 1, "{:?}", snap.annotations);
        assert!(row_text(&snap, snap.annotations[0].row).starts_with("~/zen_terminal"));
        assert!(!snap.annotations[0].failed);
        // Typing the next command doesn't move or duplicate it.
        s.feed(b"echo hi");
        assert_eq!(s.snapshot(&theme, None, None).annotations.len(), 1);
    }

    #[test]
    fn duration_note_disabled_with_zero_threshold() {
        let mut s = make_session();
        s.set_command_duration_threshold(std::time::Duration::ZERO);
        run_timed_command(&mut s, "p", 5, 0);
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        assert!(s.snapshot(&theme, None, None).annotations.is_empty());
    }

    #[test]
    fn formats_durations() {
        use std::time::Duration;
        assert_eq!(format_duration(Duration::from_millis(4210)), "4.2s");
        assert_eq!(format_duration(Duration::from_secs(42)), "42s");
        assert_eq!(format_duration(Duration::from_secs(187)), "3m 07s");
        assert_eq!(format_duration(Duration::from_secs(3900)), "1h 05m");
    }

    #[test]
    fn quick_select_finds_urls_and_shas() {
        let mut s = make_session();
        s.feed(b"see https://example.com/docs and commit 7f3a2c1\r\n");
        let matches = s.find_quick_select_matches();
        assert!(matches.iter().any(|m| m.kind == QuickSelectKind::Url && m.text == "https://example.com/docs"));
        assert!(matches.iter().any(|m| m.kind == QuickSelectKind::GitSha && m.text == "7f3a2c1"));
    }

    #[test]
    fn kitty_graphics_rgba_chunked_and_png_and_budget() {
        use base64::Engine;

        let mut s = make_session();
        let theme = ThemePalette::dark(&AppearanceConfig::default());

        // 2x2 RGBA red image split across two chunks (m=1 then m=0)
        let rgba: Vec<u8> = [255, 0, 0, 255].repeat(4);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&rgba);
        let mid = b64.len() / 2;
        let c1 = format!("\x1b_Ga=T,f=32,s=2,v=2,i=7,m=1;{}\x1b\\", &b64[..mid]);
        let c2 = format!("\x1b_Gm=0;{}\x1b\\", &b64[mid..]);
        s.feed(c1.as_bytes());
        assert_eq!(s.images.image_count(), 0);
        s.feed(c2.as_bytes());
        assert_eq!(s.images.image_count(), 1);

        let snap = s.snapshot(&theme, None, None);
        assert_eq!(snap.images.len(), 1);
        assert_eq!(snap.images[0].width_px, 2);
        assert_eq!(snap.images[0].height_px, 2);
        assert_eq!(&snap.images[0].rgba[..4], &[255, 0, 0, 255]);

        // PNG image via f=100
        let mut png_bytes = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png_bytes, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[0, 255, 0, 255]).unwrap();
        }
        let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
        s.feed(format!("\x1b_Ga=T,f=100,i=8;{png_b64}\x1b\\").as_bytes());
        assert_eq!(s.images.image_count(), 2);

        // Enforce 64 MiB cap: huge image exceeding budget is rejected cleanly
        let mut store = ImageStore::new(1024);
        let huge = vec![0u8; 2048];
        let huge_b64 = base64::engine::general_purpose::STANDARD.encode(&huge);
        store.handle_kitty_chunk(format!("a=T,f=32,s=16,v=32;{huge_b64}").as_bytes(), 0, 0);
        assert_eq!(store.image_count(), 0);
        assert_eq!(store.total_bytes, 0);
    }

    #[test]
    fn sixel_decodes_red_band() {
        let mut s = make_session();
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        s.feed(b"\x1bPq#0;2;100;0;0#0!4~\x1b\\");
        let snap = s.snapshot(&theme, None, None);
        assert_eq!(snap.images.len(), 1);
        assert_eq!(snap.images[0].width_px, 4);
        assert_eq!(snap.images[0].height_px, 6);
        assert_eq!(&snap.images[0].rgba[..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn firewall_preserves_utf8_with_c1_continuation_bytes() {
        let prompt = "\x1b[1;34m❯\x1b[0m ";
        let mut fw = SecurityAndExtensionFilter::new(SecurityConfig::default());
        let (out, _events) = fw.process(prompt.as_bytes());
        assert_eq!(out, prompt.as_bytes());

        let mut s = make_session();
        s.feed(prompt.as_bytes());
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        let snap = s.snapshot(&theme, None, None);
        assert_eq!(snap.cells[0].c, '❯');

        // Also test 1-byte chunked OSC 2 title containing UTF-8 bytes 0x9C ('✓') and 0x9F ('🚀')
        let osc = "\x1b]2;build ✓ 🚀\x07".as_bytes();
        let mut osc_events = Vec::new();
        for &b in osc {
            let (_, mut ev) = fw.process(&[b]);
            osc_events.append(&mut ev);
        }
        assert!(osc_events
            .iter()
            .any(|e| matches!(e, VtEvent::TitleChanged(Some(t)) if t == "build ✓ 🚀")));
    }

    #[test]
    fn inverse_video_clears_default_bg_for_bracketed_paste_highlight() {
        let mut s = make_session();
        s.feed(b"\x1b[7mpasted\x1b[27m ok");
        let theme = ThemePalette::light(&AppearanceConfig::default());
        let snap = s.snapshot(&theme, None, None);

        let inv_cell = snap
            .cells
            .iter()
            .find(|c| c.row == 0 && c.col == 0)
            .expect("inverted cell 'p'");
        assert_eq!(inv_cell.c, 'p');
        assert!(inv_cell.flags.inverse);
        assert!(!inv_cell.default_bg);
        assert_eq!(inv_cell.bg, [theme.fg.r, theme.fg.g, theme.fg.b]);
        assert_eq!(inv_cell.fg, [theme.bg.r, theme.bg.g, theme.bg.b]);

        let norm_cell = snap
            .cells
            .iter()
            .find(|c| c.row == 0 && c.col == 7)
            .expect("normal cell 'o'");
        assert_eq!(norm_cell.c, 'o');
        assert!(!norm_cell.flags.inverse);
        assert!(norm_cell.default_bg);
    }

    #[test]
    fn prompt_input_tracking_and_executed_command_capture() {
        let mut s = make_session();
        s.feed(b"\x1b]133;A\x07~/repo $ \x1b]133;B\x07cargo t");
        assert_eq!(s.current_prompt_input(), Some((0, 16, "cargo t".to_string())));

        // Moving cursor back onto existing text must suppress ghost suggestion
        s.feed(b"\x1b[D");
        assert_eq!(s.current_prompt_input(), None);

        // Moving back to end resumes tracking
        s.feed(b"\x1b[Cest");
        assert_eq!(
            s.current_prompt_input(),
            Some((0, 19, "cargo test".to_string()))
        );

        // Executing command via 133;C captures typed text and clears live prompt input
        s.feed(b"\x1b]133;C\x07\r\nok\r\n");
        assert_eq!(s.current_prompt_input(), None);
        assert_eq!(
            s.take_last_executed_command(),
            Some("cargo test".to_string())
        );

        // Leading-space command is ignored (`ignorespace` privacy)
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07 secret-cmd");
        assert_eq!(s.current_prompt_input(), None);
        s.feed(b"\x1b]133;C\x07");
        assert_eq!(s.take_last_executed_command(), None);

        // Alt screen disables prompt input tracking
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\x1b[?1049h");
        assert_eq!(s.current_prompt_input(), None);
    }
}
