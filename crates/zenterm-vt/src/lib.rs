pub mod firewall;
pub mod images;
mod keys;
pub mod links;
mod prompt_move;
pub mod session;
pub mod types;

pub use firewall::*;
pub use images::*;
pub use links::link_uri;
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
            b"\x1b[?2026h", b"\x1b[?2026l", b"\x1b[?1049;2004h", b"\x1b[?25;2026l", b"\x1b[>4;2m", b"\x1b[>1u",
            b"\x1b[<u", b"\x1b[!p", b"\x1bc", b"\x1bP", b"\x1b_G", b"\x1bX", b"\x1b[?996n", b"\x1b[16t",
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
        // Reading the title back is blocked; the size is no secret.
        assert_eq!(out, b"\x1b[18tok");
        let blocked_count = events
            .iter()
            .filter(|e| matches!(e, VtEvent::SecurityBlocked(_)))
            .count();
        assert_eq!(blocked_count, 2);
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
        assert!(all_events.iter().any(|e| matches!(e, VtEvent::PromptMark(PromptMark::PromptStart(_)))));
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
    fn ctrl_enter_adds_a_line_instead_of_submitting() {
        let mut s = make_session();
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let enter = |s: &TerminalSession, mods| s.encode_key(TermKey::Enter, mods).unwrap();
        assert_eq!(enter(&s, ctrl), b"\n");

        // A shell prompt: LF would run the command, a pasted line break doesn't.
        s.feed(b"\x1b[?2004h");
        assert_eq!(enter(&s, ctrl), b"\x1b[200~\r\x1b[201~");
        assert_eq!(enter(&s, Modifiers::default()), b"\r");
        assert_eq!(enter(&s, Modifiers { alt: true, ..ctrl }), b"\x1b\r");

        // A full-screen program, e.g. Claude Code or vim.
        s.feed(b"\x1b[?1049h");
        assert_eq!(enter(&s, ctrl), b"\n");
        assert_eq!(enter(&s, Modifiers::default()), b"\r");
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
    fn search_handles_case_utf8_wide_multi_and_regex() {
        let mut s = make_session();
        s.feed("中foo BAR foo\r\nfoo_bar baz\r\n".as_bytes());

        // Case-insensitive literal across wide CJK + multiple matches on one line
        let q = SearchQuery { pattern: "FOO".into(), case_sensitive: false, regex: false, whole_word: false };
        let m = s.search(&q).unwrap();
        let coords: Vec<(i32, usize, usize)> = m.iter().map(|x| (x.line, x.start_col, x.end_col)).collect();
        assert_eq!(coords, vec![(0, 2, 4), (0, 10, 12), (1, 0, 2)]);

        // Case-sensitive literal
        let q_cs = SearchQuery { pattern: "BAR".into(), case_sensitive: true, regex: false, whole_word: false };
        let m_cs = s.search(&q_cs).unwrap();
        assert_eq!(m_cs.len(), 1);
        assert_eq!((m_cs[0].line, m_cs[0].start_col, m_cs[0].end_col), (0, 6, 8));

        // Whole-word + regex (`中` is `\w`, so only standalone `foo` at col 10..=12 matches)
        let q_ww = SearchQuery { pattern: "foo".into(), case_sensitive: false, regex: false, whole_word: true };
        let m_ww = s.search(&q_ww).unwrap();
        assert_eq!(m_ww.len(), 1);
        assert_eq!((m_ww[0].line, m_ww[0].start_col, m_ww[0].end_col), (0, 10, 12));

        let q_re = SearchQuery { pattern: r"ba[rz]".into(), case_sensitive: false, regex: true, whole_word: false };
        let m_re = s.search(&q_re).unwrap();
        assert_eq!(m_re.len(), 3); // BAR, bar, baz
    }

    fn find(s: &TerminalSession, pattern: &str, case_sensitive: bool, regex: bool, whole_word: bool) -> Vec<((i32, usize), (i32, usize))> {
        let q = SearchQuery { pattern: pattern.into(), case_sensitive, regex, whole_word };
        let found = s.search(&q).unwrap();
        found.iter().map(|m| ((m.line, m.start_col), (m.end_line, m.end_col))).collect()
    }

    fn narrow_session(cols: u16, rows: u16, text: &str) -> TerminalSession {
        let mut s = TerminalSession::new(cols, rows, 1000, SecurityConfig::default(), PasteConfig::default());
        s.feed(text.as_bytes());
        s
    }

    #[test]
    fn search_finds_words_wrapped_across_rows() {
        // Rows: "say hello ", "world, żół", "w and done"
        let s = narrow_session(10, 6, "say hello world, żółw and done");
        let split = vec![((0, 4), (1, 4))];
        assert_eq!(find(&s, "HELLO World", false, false, false), split);
        assert_eq!(find(&s, "hello world", true, false, false), split);
        assert_eq!(find(&s, r"hel+o\s\w+", false, true, false), split);
        assert_eq!(find(&s, "żółw", true, false, false), vec![((1, 7), (2, 0))]);
        assert_eq!(find(&s, "ŻÓŁW", false, false, true), vec![((1, 7), (2, 0))]);
        // The word goes on in the next row, so this is not a whole word.
        assert_eq!(find(&s, "żół", true, false, true), vec![]);

        // One word over three rows.
        let s = narrow_session(4, 6, "ab0123456789 z");
        assert_eq!(find(&s, "0123456789", false, false, false), vec![((0, 2), (2, 3))]);
        assert_eq!(find(&s, r"\d+", false, true, false), vec![((0, 2), (2, 3))]);
        assert_eq!(find(&s, "x*", false, true, false), vec![]);

        // A wide character that doesn't fit leaves an empty cell at the row's end.
        let s = narrow_session(10, 6, "abcdefghi中d");
        assert_eq!(find(&s, "i中d", true, false, false), vec![((0, 8), (1, 2))]);

        // A full row that ends in a real line break is not joined with the next one.
        let s = narrow_session(10, 6, "0123456789\r\nabc");
        assert_eq!(find(&s, "9a", false, false, false), vec![]);
        assert_eq!(find(&s, "9a", false, true, false), vec![]);
    }

    #[test]
    fn search_finds_the_same_at_any_width() {
        let words = ["error", "żółw", "中文", "a", "err", "or", "zen_terminal", "x  y"];
        let mut text = String::new();
        for i in 0..300usize {
            text.push_str(words[(i * i + i / 7) % words.len()]);
            text.push_str(if i % 23 == 22 { "\r\n" } else { [" ", "", "/"][i % 3] });
        }
        let wide = narrow_session(500, 40, &text);
        for cols in [2, 3, 7, 10, 31, 80] {
            let s = narrow_session(cols, 40, &text);
            for (p, case, re, word) in [
                ("error", false, false, false),
                ("x  y", true, false, false),
                ("żółw", true, false, false),
                ("ŻÓŁW", false, false, false),
                ("文", true, false, false),
                ("error", false, false, true),
                (r"err\w+", false, true, false),
            ] {
                let found = find(&s, p, case, re, word);
                assert!(!found.is_empty(), "{p} at {cols}");
                assert_eq!(found.len(), find(&wide, p, case, re, word).len(), "{p} at {cols}");
                assert!(found.windows(2).all(|w| w[0].1 < w[1].0), "{p} at {cols}: in order, not overlapping");
            }
        }
    }

    #[test]
    fn snapshot_highlights_every_row_of_a_wrapped_match() {
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        let mut s = narrow_session(4, 3, "ab0123456789 z\r\n9");
        let q = SearchQuery { pattern: r"\d+".into(), case_sensitive: true, regex: true, whole_word: false };
        let matches = s.search(&q).unwrap();
        let lit = |s: &TerminalSession| -> Vec<(u16, u16, bool)> {
            let snap = s.snapshot(&theme, Some(&matches), Some(0));
            snap.cells.iter().filter(|c| c.search_match()).map(|c| (c.row, c.col, c.search_current())).collect()
        };
        let row = |r: u16, from: u16| (from..4).map(move |c| (r, c, true));
        // Only the match's last row is on screen; it started in the scrollback.
        assert_eq!(lit(&s), row(0, 0).chain([(2, 0, false)]).collect::<Vec<_>>());
        s.scroll_to_offset(s.history_size());
        assert_eq!(lit(&s), row(0, 2).chain(row(1, 0)).chain(row(2, 0)).collect::<Vec<_>>());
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
        let hl: Vec<(u16, u16, bool)> = snap
            .cells
            .iter()
            .filter(|c| c.search_match())
            .map(|c| (c.row, c.col, c.search_current()))
            .collect();
        assert_eq!(hl, vec![(0, 4, false), (0, 5, false), (0, 6, false), (1, 6, true), (1, 7, true), (1, 8, true)]);
    }

    fn run_timed_command(s: &mut TerminalSession, prompt: &str, sleep_ms: u64, exit: i32) {
        s.feed(b"\x1b]133;C\x07output\r\n");
        std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
        s.feed(format!("\x1b]133;D;{exit}\x07\x1b]133;A\x07{prompt}\r\n$ ").as_bytes());
    }

    fn row_text(snap: &RenderSnapshot, row: usize) -> String {
        snap.cells.iter().filter(|c| c.row as usize == row).map(|c| c.c).collect::<String>()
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
        assert!(snap.hyperlinks.is_empty());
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

    fn sized_session(cols: u16, rows: u16) -> TerminalSession {
        TerminalSession::new(cols, rows, 1000, SecurityConfig::default(), PasteConfig::default())
    }

    #[test]
    fn hovering_any_part_of_a_wrapped_url_finds_all_of_it() {
        let url = "https://example.com/a/long/path?q=1&r=2";
        let line = format!("go to ({url}) now \u{4F60}\u{597D} https://b.example/x");
        for cols in 5..70u16 {
            let mut s = sized_session(cols, 24);
            s.feed(line.as_bytes());
            let mut found = Vec::new();
            for row in 0..24 {
                for col in 0..cols as usize {
                    found.extend(s.hyperlink_at(col, row));
                }
            }
            assert_eq!(found.iter().filter(|u| *u == url).count(), url.len(), "{cols} columns");
            assert_eq!(found.iter().filter(|u| *u == "https://b.example/x").count(), 19, "{cols} columns");
            assert_eq!(found.len(), url.len() + 19, "{cols} columns");
        }
    }

    #[test]
    fn rows_that_end_with_a_newline_are_not_joined() {
        let mut s = sized_session(20, 5);
        s.feed(b"https://example.com/\r\nnext\r\n");
        assert_eq!(s.hyperlink_at(3, 0).as_deref(), Some("https://example.com/"));
        assert_eq!(s.hyperlink_at(1, 1), None);
        assert_eq!(s.find_quick_select_matches()[0].text, "https://example.com/");
    }

    fn hit(uri: &str, cells: &[(usize, usize, usize)]) -> Option<LinkHit> {
        Some(LinkHit { uri: uri.to_string(), cells: cells.to_vec() })
    }

    #[test]
    fn a_link_knows_its_cells() {
        let mut s = sized_session(20, 5);
        s.feed(b"at https://example.com/abc. localhost:80");
        let url = hit("https://example.com/abc", &[(0, 3, 19), (1, 0, 5)]);
        assert_eq!(s.link_at(3, 0), url);
        assert_eq!(s.link_at(5, 1), url);
        assert_eq!(s.link_at(6, 1), None, "the full stop");
        assert_eq!(s.link_at(8, 1), hit("http://localhost:80", &[(1, 8, 19)]));

        let mut s = sized_session(20, 5);
        s.feed(b"\x1b]8;;https://example.com/x\x1b\\text\x1b]8;;\x1b\\");
        assert_eq!(s.link_at(1, 0), hit("https://example.com/x", &[]));
    }

    #[test]
    fn follows_an_address_a_full_screen_program_broke() {
        let screen = |rows: &[&str]| {
            let mut s = sized_session(24, 8);
            s.feed(b"\x1b[?1049h\x1b[H");
            s.feed(rows.join("\r\n").as_bytes());
            s
        };
        // The way Claude Code shows a message, one cell free at the right.
        let s = screen(&["> https://example.com/a", "  bcdefghijklmnopqrstuv", "  wxyz ok", "  more"]);
        let whole = "https://example.com/abcdefghijklmnopqrstuvwxyz";
        let cells = [(0, 2, 22), (1, 2, 22), (2, 2, 5)];
        for (col, row) in [(2, 0), (22, 0), (2, 1), (22, 1), (2, 2), (5, 2)] {
            assert_eq!(s.link_at(col, row), hit(whole, &cells), "{col}, {row}");
        }
        assert_eq!(s.link_at(0, 1), None);
        assert_eq!(s.link_at(7, 2), None);
        let qs = s.find_quick_select_matches();
        assert_eq!(qs.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), [whole]);
        assert_eq!((qs[0].row, qs[0].start_col, qs[0].end_row, qs[0].end_col), (0, 2, 2, 5));

        // Not the same address: too short, another column, an address of its own.
        for (rows, first) in [
            (["  https://example.com", "  next"], "https://example.com"),
            (["  https://example.com/a", "next"], "https://example.com/a"),
            (["  https://example.com/a", "  https://b.example/x"], "https://example.com/a"),
        ] {
            assert_eq!(screen(&rows).hyperlink_at(4, 0).as_deref(), Some(first), "{rows:?}");
        }
        // Text that fills its row is no address, nor is what follows it.
        let s = screen(&["  /usr/share/doc/abcdefg", "  usr/lib"]);
        assert_eq!(s.link_at(4, 1), None);
        assert_eq!(s.find_quick_select_matches()[0].text, "/usr/share/doc/abcdefg");
    }

    #[test]
    fn quick_select_finds_the_same_at_any_width() {
        let text = "see https://example.com/docs/page?x=1 at /usr/local/share/zenterm/themes and \
                    commit 7f3a2c1d9e on 192.168.100.200:8080 \u{4F60}\u{597D} ./src/main.rs";
        let texts = |cols| {
            let mut s = sized_session(cols, 40);
            s.feed(text.as_bytes());
            s.find_quick_select_matches().into_iter().map(|m| (m.kind, m.text)).collect::<Vec<_>>()
        };
        let wide = texts(200);
        assert_eq!(wide.len(), 5);
        for cols in 5..150 {
            assert_eq!(texts(cols), wide, "{cols} columns");
        }
    }

    #[test]
    fn quick_select_places_wrapped_matches_on_the_screen() {
        let place = |s: &TerminalSession| {
            let m = s.find_quick_select_matches();
            assert_eq!(m.len(), 1);
            assert_eq!(m[0].text, "https://example.com/abcdef");
            ((m[0].row, m[0].start_col), (m[0].end_row, m[0].end_col))
        };
        let mut s = sized_session(10, 4);
        s.feed(b"see https://example.com/abcdef ok");
        assert_eq!(place(&s), ((0, 4), (2, 9)));
        // The first row has scrolled off the top.
        s.feed(b"\r\n");
        assert_eq!(place(&s), ((0, 0), (1, 9)));
        // Only the first row is left at the bottom.
        let mut s = sized_session(10, 4);
        s.feed(b"\r\n\r\n\r\nsee https://example.com/abcdef ok");
        s.scroll_to_offset(3);
        assert_eq!(place(&s), ((3, 4), (3, 9)));
    }

    #[test]
    fn regex_dollar_matches_right_after_the_text() {
        let mut s = sized_session(20, 6);
        s.feed(b"build ok\r\nok then\r\nthis one wraps and is ok\r\n");
        let q = |p: &str| SearchQuery { pattern: p.into(), case_sensitive: true, regex: true, whole_word: false };
        let at = |p: &str| {
            s.search(&q(p)).unwrap().iter().map(|m| (m.line, m.start_col, m.end_line, m.end_col)).collect::<Vec<_>>()
        };
        assert_eq!(at("ok$"), [(0, 6, 0, 7), (3, 2, 3, 3)]);
        assert_eq!(at("^ok"), [(1, 0, 1, 1)]);
        assert_eq!(at("then.*"), [(1, 3, 1, 6)]);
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
        store.handle_kitty_chunk(format!("a=T,f=32,s=16,v=32;{huge_b64}").as_bytes(), 0, 0, false);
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
        assert!(inv_cell.flags.inverse());
        assert!(!inv_cell.default_bg());
        assert_eq!(inv_cell.bg, [theme.fg.r, theme.fg.g, theme.fg.b]);
        assert_eq!(inv_cell.fg, [theme.bg.r, theme.bg.g, theme.bg.b]);

        let norm_cell = snap
            .cells
            .iter()
            .find(|c| c.row == 0 && c.col == 7)
            .expect("normal cell 'o'");
        assert_eq!(norm_cell.c, 'o');
        assert!(!norm_cell.flags.inverse());
        assert!(norm_cell.default_bg());
    }

    #[test]
    fn the_cursor_is_past_both_cells_of_a_wide_character() {
        let mut s = sized_session(20, 4);
        s.feed("\x1b]133;B\x07out \u{4F60}".as_bytes());
        assert_eq!(s.current_prompt_input(), Some((0, 6, "out \u{4F60}".to_string())));
    }

    #[test]
    fn knows_when_something_is_typed_at_the_prompt() {
        let mut s = sized_session(20, 4);
        s.feed(b"\x1b]133;A\x07$ ");
        assert!(!s.has_prompt_input());
        s.feed(b"\x1b]133;B\x07");
        assert!(!s.has_prompt_input());
        s.feed(b" ");
        assert!(s.has_prompt_input());
        s.feed(b"ls\x1b[3D");
        assert!(s.has_prompt_input(), "cursor back at the start");
        s.feed(b"\x1b[3Cx and a long line that wraps");
        assert!(s.has_prompt_input());
        s.feed(b"\r\n\x1b]133;C\x07out");
        assert!(!s.has_prompt_input(), "a command is running");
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

    /// Feeds the pieces in chunks of odd sizes and says how the result differs
    /// from the terminal library fed the plain way.
    fn difference_from_reference(pieces: &[&[u8]], selection: usize, mut seed: u64) -> Option<String> {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line, Point, Side};
        use alacritty_terminal::selection::{Selection, SelectionType};
        use alacritty_terminal::term::{Config as TermConfig, Osc52, Term};
        use alacritty_terminal::vte::ansi::Processor;

        #[derive(Clone, Copy)]
        struct Dims(usize, usize);
        impl Dimensions for Dims {
            fn total_lines(&self) -> usize { self.1 }
            fn screen_lines(&self) -> usize { self.1 }
            fn columns(&self) -> usize { self.0 }
        }

        let stream = pieces.concat();
        let mut sess = TerminalSession::new(40, 12, 30, SecurityConfig::default(), PasteConfig::default());
        let (sanitized, _) = SecurityAndExtensionFilter::new(SecurityConfig::default()).process(&stream);
        let mut tcfg = TermConfig::default();
        tcfg.scrolling_history = 30;
        tcfg.osc52 = Osc52::Disabled;
        let mut ref_term = Term::new(tcfg, &Dims(40, 12), VoidListener);
        let mut ref_proc: Processor = Processor::new();

        // A selection made before the output (every click leaves one, even
        // if it is empty) must not change how the output is parsed.
        if selection % 2 == 1 {
            sess.start_simple_selection(3, 2);
            let mut sel = Selection::new(SelectionType::Simple, Point::new(Line(2), Column(3)), Side::Left);
            if selection % 4 == 3 {
                sess.update_selection(9, 6);
                sel.update(Point::new(Line(6), Column(9)), Side::Right);
            }
            ref_term.selection = Some(sel);
        }
        ref_proc.advance(&mut ref_term, &sanitized);

        // Includes 1-byte chunks and split UTF-8 and escape sequences.
        let mut off = 0;
        while off < stream.len() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let end = (off + 1 + (seed as usize % 29)).min(stream.len());
            sess.feed(&stream[off..end]);
            off = end;
        }

        let (g1, g2) = (sess.debug_grid(), ref_term.grid());
        let state = |g: &alacritty_terminal::grid::Grid<_>, sel: Option<String>| {
            format!("history {}, cursor {:?}, wrap {}, selected {sel:?}", g.history_size(), g.cursor.point, g.cursor.input_needs_wrap)
        };
        let (s1, s2) = (state(g1, sess.selected_text()), state(g2, ref_term.selection_to_string()));
        if s1 != s2 {
            return Some(format!("{s1} / {s2}"));
        }
        for l in -(g1.history_size() as i32)..g1.screen_lines() as i32 {
            for c in 0..g1.columns() {
                let (c1, c2) = (&g1[Line(l)][Column(c)], &g2[Line(l)][Column(c)]);
                if c1 != c2 {
                    return Some(format!("cell ({l}, {c}): {c1:?} / {c2:?}"));
                }
            }
        }
        None
    }

    #[test]
    fn fast_vt_path_matches_reference_alacritty_term() {
        let pieces: &[&[u8]] = &[
            b"hello world ",
            b"0123456789abcdef",
            b"\r\n",
            b"\r",
            b"\n",
            b"\t",
            b"\x08",
            b"\x1b[31m",
            b"\x1b[1;38;2;10;20;30m",
            b"\x1b[0m",
            b"\x1b[2K",
            b"\x1b[5G",
            b"\x1b[4h",
            b"\x1b[4l",
            b"\x1b(0lqqk\x1b(B",
            "\u{4E2D}\u{6587}".as_bytes(),
            "\u{1F680} ".as_bytes(),
            b"e\xcc\x81",
            b"\x1b]8;id=1;https://example.com\x07link\x1b]8;;\x07",
            b"end_of_line_wrap_padding_1234567890",
            b"\x1b[7b",
            b"=\x1b[60b",
            b"\x1b[b",
            b"\x1b[3;9r",
            b"\x1b[r",
            b"\x1b[4;7H",
            b"\x1bM",
            b"\x1b[2L",
            b"\x1b[3M",
            b"\x1b[2S",
            b"\x1b[T",
            b"\x1b[J",
            b"\x1b[2J",
            b"\x1b[?1049h",
            b"\x1b[?1049l",
            b"\x1b[?7l",
            b"\x1b[?7h",
            b"\x1b7",
            b"\x1b8",
            b"\x1b[4:3m\x1b[58:2::255:0:0mcurly\x1b[59m",
            b"\x1b[12X",
            b"\x1b[5P",
            b"\x1b[6@",
            b"\x1b[?6h",
            b"\x1b[?6l",
            b"\x1b[!p",
            b"\x1bc",
            b"\x1b(0",
            b"\x0e",
            b"\x0f",
            b"\x1b)0",
            b"\x7f",
            b"\xff",
            b"\x00",
        ];

        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        for case in 0..3000 {
            let mut chosen: Vec<&[u8]> = Vec::new();
            for _ in 0..60 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                chosen.push(pieces[(seed % pieces.len() as u64) as usize]);
            }
            if difference_from_reference(&chosen, case, seed).is_none() {
                continue;
            }
            // Drop every piece the difference doesn't need.
            let mut i = 0;
            while i < chosen.len() {
                let mut fewer = chosen.clone();
                fewer.remove(i);
                if difference_from_reference(&fewer, case, seed).is_some() {
                    chosen = fewer;
                } else {
                    i += 1;
                }
            }
            let diff = difference_from_reference(&chosen, case, seed).unwrap();
            panic!("case {case}: {}\n{diff}", chosen.concat().escape_ascii());
        }
    }

    /// Runs one command the way a shell with OSC 133 integration prints it.
    fn shell_command(s: &mut TerminalSession, cmd: &str, output: &str) {
        s.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{cmd}\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07").as_bytes());
    }

    #[test]
    fn copies_and_selects_command_output_across_scrollback() {
        let mut s = make_session();
        let long: String = (0..60).map(|i| format!("row {i}\r\n")).collect();
        shell_command(&mut s, "seq", &long);
        shell_command(&mut s, "cd /tmp", "");
        shell_command(&mut s, "printf no-newline", "tail");
        s.feed(b"\x1b]133;A\x07$ ");

        // Newest output first, even without a trailing newline, together with
        // the command that printed it (but not the prompt).
        let (text, lines) = s.last_output_text().unwrap();
        assert_eq!((text.as_str(), lines), ("printf no-newline\ntail", 2));

        // The 60-line output is longer than the screen: select it from its prompt
        // line after scrolling up to it.
        s.scroll_display(10_000);
        let (text, _) = (0..24)
            .find_map(|row| {
                s.select_output_at(row)?;
                s.selected_text().filter(|t| t.starts_with("seq\nrow 0"))
            })
            .map(|t| (t.clone(), t.lines().count()))
            .expect("seq output selectable");
        assert_eq!(text.lines().count(), 61);
        assert!(text.ends_with("row 59"), "{text:?}");
    }

    #[test]
    fn shift_click_extends_selection_past_the_viewport() {
        let mut s = make_session();
        for i in 0..100 {
            s.feed(format!("line {i}\r\n").as_bytes());
        }
        // Anchor near the bottom, scroll up, extend from there.
        s.start_simple_selection(0, 20);
        s.scroll_display(50);
        s.extend_selection(0, 0);
        let text = s.selected_text().unwrap();
        let first = text.lines().next().unwrap();
        let last = text.lines().last().unwrap();
        assert!(first.starts_with("line "), "{first}");
        assert!(text.lines().count() > 50, "{}", text.lines().count());
        // Extending again moves only the far end.
        s.scroll_display(-50);
        s.extend_selection(5, 22);
        let text2 = s.selected_text().unwrap();
        assert!(text2.lines().count() < text.lines().count(), "{last}");
    }

    #[test]
    fn dragging_selects_both_end_cells_in_every_direction() {
        let mut s = make_session();
        s.feed(b"first\r\nUnlocking\r\nActivating\r\n");
        let mut drag = |from: (usize, usize), to: (usize, usize)| {
            s.start_simple_selection(from.0, from.1);
            s.update_selection(to.0, to.1);
            s.selected_text().unwrap_or_default()
        };
        // Up and left, to the very first character of a line.
        assert_eq!(drag((3, 2), (0, 1)), "Unlocking\nActi");
        assert_eq!(drag((4, 1), (0, 1)), "Unloc");
        // Down and right: the same cells.
        assert_eq!(drag((0, 1), (3, 2)), "Unlocking\nActi");
        assert_eq!(drag((0, 1), (4, 1)), "Unloc");
        assert_eq!(drag((0, 1), (0, 1)), "U");

        // Dragging past the start and back keeps the first cell selected.
        s.start_simple_selection(4, 1);
        s.update_selection(0, 1);
        s.update_selection(6, 1);
        assert_eq!(s.selected_text().unwrap(), "cki");
        // Shift+click works the same way.
        s.extend_selection(0, 1);
        assert_eq!(s.selected_text().unwrap(), "Unloc");
    }

    #[test]
    fn both_halves_of_a_wide_character_are_highlighted() {
        let mut s = make_session();
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        s.feed("a\u{4E2D}b".as_bytes());
        // From `b` to the right half, and from `a` to the left half.
        for (from, to) in [(3, 2), (0, 1)] {
            s.start_simple_selection(from, 0);
            s.update_selection(to, 0);
            let snap = s.snapshot(&theme, None, None);
            for col in [1, 2] {
                let cell = snap.cells.iter().find(|c| c.row == 0 && c.col == col).unwrap();
                assert!(cell.selected(), "col {col}, drag {from} -> {to}");
            }
        }
    }

    fn replies(s: &mut TerminalSession, bytes: &[u8]) -> String {
        let events = s.feed(bytes);
        let reply = events.into_iter().filter_map(|e| match e {
            VtEvent::PtyWrite(t) => Some(t),
            _ => None,
        });
        reply.collect::<String>().replace('\x1b', "^")
    }

    fn screen(s: &TerminalSession) -> Vec<String> {
        let snap = s.snapshot(&ThemePalette::dark(&AppearanceConfig::default()), None, None);
        (0..snap.rows).map(|r| row_text(&snap, r).trim_end().to_string()).collect()
    }

    #[test]
    fn repeats_the_last_character_after_fast_text() {
        let mut s = sized_session(30, 3);
        s.feed(b"abc\x1b[4bd\r\n-");
        s.feed(b"\x1b[");
        s.feed(b"9b|");
        assert_eq!(screen(&s)[..2], ["abcccccd", "----------|"]);
    }

    #[test]
    fn answers_what_apps_ask_at_startup() {
        let mut s = make_session();
        let dark = ThemePalette::dark(&AppearanceConfig::default());
        assert_eq!(s.set_theme(&dark), None);
        s.set_cell_size(9, 18);
        let bg = format!("^]11;rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}\x07", dark.bg.r, dark.bg.g, dark.bg.b);
        // In the order they were asked: apps take the last reply as the end.
        let got = replies(&mut s, b"\x1b]11;?\x07\x1b[>0q\x1b[?996n\x1b[?2026$p\x1b[?2031$p\x1b[?u\x1b[c");
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(got, format!("{bg}^P>|zenterm({version})^\\^[?997;1n^[?2026;2$y^[?2031;2$y^[?0u^[?6c"));
        assert_eq!(replies(&mut s, b"\x1b[14t\x1b[16t\x1b[18t\x1b[21t"), "^[4;432;720t^[6;18;9t^[8;24;80t");
        // A colour the app set itself.
        assert_eq!(replies(&mut s, b"\x1b]10;#112233\x07\x1b]10;?\x1b\\"), "^]10;rgb:1111/2222/3333^\\");
        assert_eq!(replies(&mut s, b"\x1b[>4;2m\x1b[?4m\x1b[>4m\x1b[?4m"), "^[>4;2m^[>4;0m");

        let light = ThemePalette::light(&AppearanceConfig::default());
        assert_eq!(s.set_theme(&light), None, "nobody asked");
        s.feed(b"\x1b[?2031h");
        assert_eq!(s.set_theme(&light), None, "no change");
        assert_eq!(s.set_theme(&dark).as_deref(), Some("\x1b[?997;1n"));
    }

    #[test]
    fn half_drawn_frames_are_held_back() {
        let mut s = sized_session(20, 3);
        let _ = s.set_theme(&ThemePalette::dark(&AppearanceConfig::default()));
        s.feed(b"one");
        assert!(!s.is_frame_incomplete());
        s.feed(b"\x1b[?2026h\r\x1b[Ktw");
        assert!(s.is_frame_incomplete());
        assert!(s.take_held_frame().is_err(), "nothing newer to show");
        // The next frame starts before the redraw came: the finished one is kept.
        s.feed(b"o\x1b[?2026l\x1b[?2026h\r\x1b[Kthr");
        let held = s.take_held_frame().unwrap();
        assert_eq!(row_text(&held, 0).trim_end(), "two");
        assert!(s.take_held_frame().is_err());
        s.feed(b"ee\x1b[?2026l");
        assert!(!s.is_frame_incomplete());
        assert_eq!(screen(&s)[0], "three");
        // An app that never finishes is not waited for.
        s.feed(b"\x1b[?2026h");
        std::thread::sleep(std::time::Duration::from_millis(170));
        assert!(!s.is_frame_incomplete());
    }

    #[test]
    fn titles_and_bells_are_reported_once() {
        let mut s = make_session();
        let ev = s.feed(b"\x07\x1b]0;vim\x07\x1b[22;0t\x1b]2;other\x07\x1b[23;0t");
        let titles: Vec<_> = ev.iter().filter_map(|e| match e {
            VtEvent::TitleChanged(t) => t.as_deref(),
            _ => None,
        }).collect();
        assert_eq!(titles, ["vim", "other", "vim"]);
        assert_eq!(ev.iter().filter(|e| **e == VtEvent::Bell).count(), 1);
    }

    #[test]
    fn notifications() {
        let note = |bytes: &[u8]| make_session().feed(bytes).into_iter().find_map(|e| match e {
            VtEvent::Notification { title, body } => Some((title.unwrap_or_default(), body)),
            _ => None,
        });
        let is = |t: &str, b: &str| Some((t.to_string(), b.to_string()));
        assert_eq!(note(b"\x1b]9;Build done\x07"), is("", "Build done"));
        assert_eq!(note(b"\x1b]777;notify;Claude;Needs you\x1b\\"), is("Claude", "Needs you"));
        assert_eq!(note(b"\x1b]99;i=1;Hello\x1b\\"), is("", "Hello"));
        assert_eq!(note(b"\x1b]9;4;1;50\x07"), None);
        assert_eq!(note(b"\x1b]9;9;C:/x\x07"), None);
    }

    /// The text each prompt mark points at.
    fn marked(s: &TerminalSession) -> Vec<String> {
        use alacritty_terminal::index::{Column, Line};
        let grid = s.debug_grid();
        s.active_prompt_lines()
            .iter()
            .map(|(l, _)| (0..s.cols()).map(|c| grid[Line(*l)][Column(c)].c).collect::<String>().trim_end().to_string())
            .collect()
    }

    #[test]
    fn prompt_marks_stay_put_when_the_scrollback_is_full() {
        let mut s = TerminalSession::new(20, 5, 50, SecurityConfig::default(), PasteConfig::default());
        for i in 0..200 {
            s.feed(format!("\x1b]133;A\x07p{i}$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\nmore\r\n\x1b]133;D;0\x07").as_bytes());
        }
        let got = marked(&s);
        let want: Vec<String> = (200 - got.len()..200).map(|i| format!("p{i}$ cmd")).collect();
        assert_eq!(got, want);
        assert!(got.len() >= 17, "{}", got.len());
        // Far more output than the scrollback holds, in one go.
        let flood: String = (0..5000).map(|i| format!("l{i}\n\r")).collect();
        s.feed(b"\x1b]133;A\x07last$ \x1b]133;B\x07");
        s.feed(flood.as_bytes());
        assert_eq!(marked(&s), Vec::<String>::new());
        s.feed(b"\x1b]133;A\x07next$ \x1b]133;B\x07typed");
        s.feed(b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(marked(&s), ["next$ typed"]);
    }

    #[test]
    fn prompt_marks_follow_a_change_of_width() {
        let mut s = sized_session(40, 6);
        for i in 0..12 {
            s.feed(format!("\x1b]133;A\x07p{i}$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07{}\r\n\x1b]133;D;0\x07", "x".repeat(70)).as_bytes());
        }
        s.feed(b"\x1b]133;A;redraw=0\x07now$ \x1b]133;B\x07typed text");
        let want: Vec<String> = (0..12).map(|i| format!("p{i}$ cmd")).chain(["now$ typed text".into()]).collect();
        for (cols, rows) in [(20, 6), (33, 9), (100, 4), (40, 6), (16, 30), (40, 6)] {
            s.resize(cols, rows);
            assert_eq!(marked(&s), want, "{cols}x{rows}");
            assert_eq!(s.current_prompt_input().unwrap().2, "typed text", "{cols}x{rows}");
        }
        // The same when the window changes while an app covers the screen.
        s.feed(b"\r\n\x1b]133;C\x07\x1b[?1049h\x1b[Happ");
        s.resize(23, 8);
        s.feed(b"more\x1b[?1049l\x1b]133;D;0\x07");
        assert_eq!(marked(&s)[..12], want[..12]);
        let (text, _) = s.output_text_at(0).unwrap();
        assert!(text.contains(&"x".repeat(70)), "{text}");
    }

    #[test]
    fn clearing_the_screen_forgets_its_prompts() {
        let mut s = sized_session(20, 5);
        for i in 0..6 {
            shell_command(&mut s, &format!("c{i}"), "out\r\n");
        }
        s.feed(b"\x1b[H\x1b[2J\x1b[3J\x1b]133;A\x07$ ");
        assert_eq!(marked(&s), ["$"]);
        // Ctrl+L: the shell clears the screen and draws its prompt again.
        shell_command(&mut s, "x", "out\r\n");
        s.feed(b"\x1b]133;A\x07$ \x1b[H\x1b[J\x1b]133;A\x07$ ");
        assert_eq!(marked(&s), ["$"]);
    }

    #[test]
    fn a_killed_app_leaves_no_modes_behind() {
        let mut s = make_session();
        s.feed(b"\x1b]133;C\x07\x1b[?1000;1002;1003;1006;1004h\x1b[>5u\x1b[>1u\x1b[>4;2m\x1b[?25l\x1b[?2026h\x1b[?2004h");
        assert_eq!(s.mouse_mode(), MouseMode::Motion);
        assert!(s.focus_report(true).is_some());
        s.feed(b"\x1b]133;D;137\x07");
        assert_eq!(s.mouse_mode(), MouseMode::Off);
        assert_eq!(s.focus_report(true), None);
        assert!(!s.is_frame_incomplete());
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        assert_eq!(s.encode_key(TermKey::Char('c'), ctrl).unwrap(), b"\x03");
        assert!(s.snapshot(&ThemePalette::dark(&AppearanceConfig::default()), None, None).cursor.visible);
        assert!(s.bracketed_paste_enabled(), "the shell's own");
    }

    #[test]
    fn stacking_keyboard_modes_forever_is_harmless() {
        let mut s = make_session();
        s.feed(&b"\x1b[>1u".repeat(10_000));
        s.feed(&b"\x1b[<u".repeat(10_000));
        assert_eq!(replies(&mut s, b"\x1b[>3u\x1b[?u"), "^[?3u");
    }

    #[test]
    fn continuation_prompts_are_not_part_of_the_command() {
        let mut s = sized_session(30, 8);
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07for i in 1 2; do\r\n");
        for line in ["echo $i", "done"] {
            s.feed(format!("\x1b]133;A;k=s\x07> \x1b]133;B;k=s\x07{line}").as_bytes());
            if line != "done" {
                s.feed(b"\r\n");
            }
        }
        assert_eq!(s.current_prompt_input().unwrap().2, "for i in 1 2; do\necho $i\ndone");
        s.feed(b"\r\n\x1b]133;C\x07");
        assert_eq!(s.take_last_executed_command().unwrap(), "for i in 1 2; do\necho $i\ndone");
        assert_eq!(s.active_prompt_lines().len(), 1);
    }

    #[test]
    fn the_shell_can_spell_the_command_itself() {
        let mut s = make_session();
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07    x\r\n\x1b]133;C;cmdline_url=if%20true%0A%20%20echo%20%25%0Aend\x07");
        assert_eq!(s.take_last_executed_command().unwrap(), "if true\n  echo %\nend");
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07 x\r\n\x1b]133;C;cmdline_url=%20secret\x07");
        assert_eq!(s.take_last_executed_command(), None);
    }

    #[test]
    fn the_shell_reports_its_directory_under_this_hosts_name() {
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        let cwd = |host: &str| {
            let ev = make_session().feed(format!("\x1b]7;file://{host}/a%20b/%C3%A9\x07").as_bytes());
            ev.into_iter().find_map(|e| if let VtEvent::CwdChanged(p) = e { Some(p) } else { None })
        };
        for local in [host.trim(), "localhost", ""] {
            assert_eq!(cwd(local), Some(PathBuf::from("/a b/\u{e9}")), "{local:?}");
        }
        assert_eq!(cwd("some-server"), None);
    }

    #[test]
    fn strings_cut_short_do_not_swallow_the_output_after_them() {
        for start in ["\x1bPq#0", "\x1b_Gf=32;AAAA", "\x1b]0;title", "\x1b^note", "\x1bXnote"] {
            let mut s = make_session();
            s.feed(format!("{start}\x1b[1mhello").as_bytes());
            assert_eq!(screen(&s)[0], "hello", "{start:?}");
        }
    }

    #[test]
    fn soft_reset_keeps_the_cursor_and_the_text() {
        let mut s = sized_session(20, 5);
        s.feed(b"ab\x1b[2;4r\x1b[?25l\x1b[?1h\x1b[31;1m\x1b[2;3H\x1b[!px");
        assert_eq!(screen(&s)[..2], ["ab", "  x"]);
        assert_eq!(s.encode_key(TermKey::Up, Modifiers::default()).unwrap(), b"\x1b[A");
        assert!(s.snapshot(&ThemePalette::dark(&AppearanceConfig::default()), None, None).cursor.visible);
    }

    #[test]
    fn pictures_reply_move_the_cursor_and_leave_with_their_app() {
        let mut s = sized_session(40, 10);
        s.set_cell_size(10, 20);
        let px = |w: usize, h: usize| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, vec![9u8; w * h * 4]);
        assert_eq!(replies(&mut s, format!("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=32;{}\x1b\\\x1b[c", px(1, 1)).as_bytes()), "^_Gi=31;OK^\\^[?6c");
        assert_eq!(s.images.image_count(), 0, "a question places nothing");
        assert_eq!(replies(&mut s, b"\x1b_Gi=31,s=1,v=1,a=q,t=f;L3RtcC94\x1b\\"), "^_Gi=31;EINVAL:only direct transmission is supported^\\");
        s.feed(format!("\x1b_Ga=T,f=32,s=30,v=40;{}\x1b\\after", px(30, 40)).as_bytes());
        assert_eq!(screen(&s)[1], "   after");
        s.feed(format!("\x1b[?1049h\x1b_Ga=T,f=32,s=30,v=40;{}\x1b\\", px(30, 40)).as_bytes());
        let theme = ThemePalette::dark(&AppearanceConfig::default());
        assert_eq!(s.snapshot(&theme, None, None).images.len(), 1);
        s.feed(b"\x1b[?1049l");
        assert_eq!(s.snapshot(&theme, None, None).images.len(), 1);
        assert_eq!(s.images.placement_count(), 1);
    }

    #[test]
    fn a_shell_redrawing_its_prompt_after_a_resize_keeps_the_output_above() {
        for (mark, cols) in [("A", 40), ("A", 13), ("A;redraw=last", 40), ("A;redraw=last", 13)] {
            let mut s = TerminalSession::new(20, 10, 100, SecurityConfig::default(), PasteConfig::default());
            s.feed(format!("one\r\ntwo\r\n\x1b]133;{mark}\x07$ \x1b]133;B\x07").as_bytes());
            let typed = "echo ".to_string() + &"long ".repeat(9);
            s.feed(typed.as_bytes());
            s.resize(cols, 10);
            // 52 characters took three rows of 20: the shell goes up two and starts over.
            s.feed(format!("\r\x1b[2A\x1b[J$ {typed}").as_bytes());
            s.select_all();
            let text = s.selected_text().unwrap();
            assert_eq!(text.trim_end(), format!("one\ntwo\n$ {}", typed.trim_end()), "{mark} {cols}");
        }
    }

    #[test]
    fn a_prompt_nobody_will_redraw_is_left_alone() {
        let mut s = TerminalSession::new(20, 10, 100, SecurityConfig::default(), PasteConfig::default());
        s.feed(b"\x1b]133;A;redraw=0\x07$ \x1b]133;B\x07some command");
        s.resize(30, 10);
        s.select_all();
        assert_eq!(s.selected_text().unwrap().trim_end(), "$ some command");
        // A change of height moves nothing about: no need to touch the prompt.
        s.feed(b"\r\n\x1b]133;A\x07$ \x1b]133;B\x07ls");
        s.resize(30, 12);
        s.select_all();
        assert!(s.selected_text().unwrap().trim_end().ends_with("$ ls"));
    }

    fn snap(s: &TerminalSession, dark: bool) -> RenderSnapshot {
        let look = AppearanceConfig::default();
        s.snapshot(&if dark { ThemePalette::dark(&look) } else { ThemePalette::light(&look) }, None, None)
    }

    #[test]
    fn palette_text_stays_readable_on_every_palette_background() {
        let lum = |c: [u8; 3]| {
            let l = c.map(|v| {
                let v = f32::from(v) / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            });
            0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2] + 0.05
        };
        for dark in [true, false] {
            for (fg, bg) in (0..16).flat_map(|f| (0..16).map(move |b| (f, b))).filter(|(f, b)| f != b) {
                let mut s = narrow_session(4, 2, "");
                s.feed(format!("\x1b[38;5;{fg};48;5;{bg}mX\u{2588}").as_bytes());
                let snap = snap(&s, dark);
                let (x, block) = (&snap.cells[0], &snap.cells[1]);
                let ratio = lum(x.fg).max(lum(x.bg)) / lum(x.fg).min(lum(x.bg));
                assert!(ratio >= 2.95 || x.fg == x.bg, "{fg} on {bg}, dark {dark}: {ratio}");
                // Shapes keep the colour the app chose.
                let mut plain = narrow_session(4, 2, "");
                plain.feed(format!("\x1b[38;5;{fg}m\u{2588}").as_bytes());
                assert_eq!(block.fg, self::snap(&plain, dark).cells[0].fg, "{fg} on {bg}");
            }
        }
    }

    #[test]
    fn pale_text_is_readable_on_the_light_background() {
        let mut s = narrow_session(4, 2, "\x1b[38;5;252mX\x1b[38;5;240mX\x1b[38;2;208;208;208mX\u{2502}");
        let fg = |s: &mut TerminalSession, dark| [0, 1, 2].map(|i| snap(s, dark).cells[i].fg);
        assert_eq!(fg(&mut s, true), [[208; 3], [88; 3], [208; 3]]);
        let [pale, grey, exact] = fg(&mut s, false);
        assert!(pale[0] < 160, "{pale:?}");
        assert_eq!((grey, exact), ([88; 3], [208; 3]));
    }

    #[test]
    fn exact_colours_are_not_touched() {
        let s = narrow_session(4, 2, "\x1b[38;2;30;30;30;48;2;40;40;40mX");
        assert_eq!((snap(&s, true).cells[0].fg, snap(&s, true).cells[0].bg), ([30; 3], [40; 3]));
    }

    #[test]
    fn tabs_draw_nothing() {
        let s = narrow_session(20, 2, "a\tb");
        let text: String = snap(&s, true).cells[..9].iter().map(|c| c.c).collect();
        assert_eq!(text, "a       b");
    }

    #[test]
    fn copied_text_has_a_tab_or_its_blanks_but_not_both() {
        let mut s = narrow_session(40, 3, "a\tb\r\n\tx  y\tz\r\n1234567\t8");
        let text = "a\tb\n\tx  y\tz\n1234567\t8";
        assert_eq!(s.copy_all_scrollback(), text);
        s.select_all();
        assert_eq!(s.selected_text().unwrap().trim_end(), text);
    }

    #[test]
    fn underlines_keep_their_style_and_colour() {
        let s = narrow_session(10, 2, "\x1b[4:3;58:2::255:0:0ma\x1b[4:1;59mb\x1b[4:0mc");
        let snap = snap(&s, true);
        let style = |i: usize| snap.cells[i].flags.underline_style();
        assert_eq!([style(0), style(1), style(2)], [Some(UnderlineStyle::Curly), Some(UnderlineStyle::Single), None]);
        assert_eq!([snap.underline_color(0), snap.underline_color(1)], [Some([255, 0, 0]), None]);
    }

    #[test]
    fn the_margin_takes_the_colour_of_a_full_screen_app_only() {
        let mut s = narrow_session(10, 5, "");
        s.feed(b"\x1b[48;2;1;2;3m\x1b[2J");
        assert_eq!(snap(&s, true).edge_bg, None);
        s.feed(b"\x1b[?1049h\x1b[2J");
        assert_eq!(snap(&s, true).edge_bg, Some([1, 2, 3]));
        // A title bar of another colour across the top: no single colour fits.
        s.feed(b"\x1b[H\x1b[48;2;200;200;200m\x1b[K");
        assert_eq!(snap(&s, true).edge_bg, None);
    }

    #[test]
    fn the_shell_gets_its_cursor_back_after_an_app() {
        let mut s = narrow_session(20, 5, "");
        s.set_default_cursor(CursorShape::Beam, false);
        let shape = |s: &TerminalSession| snap(s, true).cursor.shape;
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07vim\r\n\x1b]133;C\x07\x1b[2 q");
        assert_eq!(shape(&s), CursorShape::Block);
        s.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        assert_eq!(shape(&s), CursorShape::Beam);
    }

    #[test]
    fn a_paste_preview_is_short_and_shows_control_characters() {
        let s = narrow_session(20, 5, "");
        let report = s.inspect_paste(&format!("a\x1b[31m\n{}", "x".repeat(5000)));
        assert_eq!(report.preview_lines[0], "a\u{241B}[31m");
        assert_eq!(report.preview_lines[1].chars().count(), 161);
    }
}
