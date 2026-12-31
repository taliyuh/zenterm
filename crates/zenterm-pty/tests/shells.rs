//! Runs the real shells with the shell integration and checks what the
//! terminal makes of them. Shells that aren't installed are skipped.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use zenterm_config::{AppearanceConfig, PasteConfig, SecurityConfig, ThemePalette};
use zenterm_pty::{apply_shell_integration, PtyHandle, PtyOutput, PtySpawnConfig};
use zenterm_vt::{Modifiers, TermKey, TerminalSession, VtEvent};

fn find(shell: &str) -> Option<PathBuf> {
    let dirs = std::env::var("PATH").unwrap_or_default();
    let found = dirs.split(':').map(|d| Path::new(d).join(shell)).find(|p| p.is_file());
    if found.is_none() {
        eprintln!("{shell} is not installed: skipped");
    }
    found
}

struct Shell {
    pty: PtyHandle,
    term: TerminalSession,
    events: Vec<VtEvent>,
    log: Vec<u8>,
    _home: tempfile::TempDir,
}

impl Shell {
    /// Starts a shell whose home has the given files, and waits for its prompt.
    fn start(shell: &str, cols: u16, files: &[(&str, &str)]) -> Option<Self> {
        let program = find(shell)?;
        let home = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = home.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut cfg = PtySpawnConfig {
            program,
            args: Vec::new(),
            cwd: Some(home.path().to_path_buf()),
            cols,
            rows: 16,
            env: Default::default(),
            env_remove: ["ZDOTDIR", "PROMPT_COMMAND", "PS1", "ENV"].map(String::from).to_vec(),
        };
        apply_shell_integration(&mut cfg);
        let dir = home.path().to_string_lossy().into_owned();
        cfg.env.insert("HOME".into(), dir.clone());
        cfg.env.insert("XDG_CONFIG_HOME".into(), format!("{dir}/.config"));
        cfg.env.insert("XDG_DATA_HOME".into(), format!("{dir}/.local"));
        cfg.env.insert("LC_ALL".into(), "C.UTF-8".into());
        let pty = PtyHandle::spawn(cfg, || {}).unwrap();
        let mut term = TerminalSession::new(cols, 16, 500, SecurityConfig::default(), PasteConfig::default());
        let _ = term.set_theme(&ThemePalette::dark(&AppearanceConfig::default()));
        let mut sh = Self { pty, term, events: Vec::new(), log: Vec::new(), _home: home };
        sh.wait_for("a prompt", |sh| sh.term.has_prompt_mark());
        sh.settle();
        Some(sh)
    }

    fn pump(&mut self) -> bool {
        let mut any = false;
        while let Ok(PtyOutput::Data(bytes)) = self.pty.try_recv() {
            any = true;
            self.log.extend_from_slice(&bytes);
            for ev in self.term.feed(&bytes) {
                if let VtEvent::PtyWrite(reply) = &ev {
                    self.pty.write_all(reply.as_bytes()).unwrap();
                }
                self.events.push(ev);
            }
        }
        any
    }

    fn wait_for(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            self.pump();
            std::thread::sleep(Duration::from_millis(2));
            assert!(Instant::now() < deadline, "no {what}:\n{}\n{}", self.screen(), self.log.escape_ascii());
        }
    }

    /// Waits until the shell has been quiet for a while.
    fn settle(&mut self) {
        self.quiet_for(120);
    }

    fn quiet_for(&mut self, ms: u64) {
        let mut last = Instant::now();
        while last.elapsed() < Duration::from_millis(ms) {
            if self.pump() {
                last = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.pty.write_all(bytes).unwrap();
        self.settle();
    }

    fn paste(&mut self, text: &str) {
        let bytes = self.term.format_paste_for_pty(text);
        self.send(&bytes);
    }

    fn key(&mut self, key: TermKey) {
        let bytes = self.term.encode_key(key, Modifiers::default()).unwrap();
        self.send(&bytes);
    }

    /// Ctrl+Up / Ctrl+Down, the way the app does it.
    fn line(&mut self, direction: i32) {
        let mut keys = Some(self.term.move_prompt_line(direction).expect("at a prompt"));
        while let Some(k) = keys {
            self.pty.write_all(&k).unwrap();
            self.quiet_for(60);
            keys = self.term.finish_prompt_line_move();
        }
    }

    fn cursor(&self) -> (usize, usize) {
        let snap = self.term.snapshot(&ThemePalette::dark(&AppearanceConfig::default()), None, None);
        (snap.cursor.row, snap.cursor.col)
    }

    fn screen(&self) -> String {
        self.term.copy_all_scrollback()
    }

    /// Types a mark at the cursor and returns the text around it.
    fn text_at_cursor(&mut self) -> String {
        self.send(b"@");
        let screen = self.screen();
        self.send(b"\x7f");
        let line = screen.lines().rfind(|l| l.contains('@')).unwrap_or_default();
        line.trim_start().to_string()
    }

    fn run(&mut self, command: &str) -> String {
        self.events.clear();
        self.paste(command);
        self.pty.write_all(b"\r").unwrap();
        let done = |sh: &Self| {
            sh.events.iter().any(|e| matches!(e, VtEvent::PromptMark(m) if matches!(m, zenterm_vt::PromptMark::CommandFinished { .. })))
                && sh.term.has_prompt_mark()
        };
        self.wait_for("end of the command", done);
        self.settle();
        self.term.last_output_text().map(|t| t.0).unwrap_or_default()
    }
}

const PLAIN: &[(&str, &str)] = &[
    (".bashrc", "PS1='$ '\nHISTFILE=\n"),
    (".zshrc", "PS1='$ '\n"),
    (".config/fish/config.fish", "function fish_prompt\n  echo -n '$ '\nend\nset -g fish_greeting\n"),
];

const SHELLS: [&str; 3] = ["bash", "zsh", "fish"];

#[test]
fn marks_commands_and_their_output() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        let finished_early = sh.events.iter().filter(|e| matches!(e, VtEvent::PromptMark(zenterm_vt::PromptMark::CommandFinished { .. })));
        assert_eq!(finished_early.count(), 0, "{shell}: nothing ran yet");
        assert_eq!(sh.run("echo one; echo two"), "echo one; echo two\none\ntwo", "{shell}");
        assert_eq!(sh.term.take_last_executed_command().as_deref(), Some("echo one; echo two"), "{shell}");
        sh.run("false");
        assert_eq!(sh.term.active_prompt_lines().iter().rev().nth(1).unwrap().1, Some(1), "{shell}");
        assert_eq!(sh.term.active_prompt_lines().len(), 3, "{shell}: one mark per prompt");
        // An odd directory name reaches the terminal unharmed.
        let odd = "a b%20\u{e9}\u{4e2d}#x";
        sh.run(&format!("mkdir '{odd}'; cd '{odd}'"));
        let cwd = sh.events.iter().rev().find_map(|e| match e {
            VtEvent::CwdChanged(p) => Some(p.clone()),
            _ => None,
        });
        assert!(cwd.is_some(), "{shell}: {}", sh.log.escape_ascii());
        assert_eq!(cwd.unwrap().file_name().unwrap().to_str(), Some(odd), "{shell}");
    }
}

#[test]
fn multi_line_commands_are_recorded_as_typed() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        let lines: &[&str] = if shell == "fish" {
            &["for i in 1 2", "echo $i", "end"]
        } else {
            &["for i in 1 2; do", "echo $i", "done"]
        };
        for line in lines {
            sh.send(line.as_bytes());
            sh.send(b"\r");
        }
        sh.wait_for("the output", |sh| sh.screen().contains("\n2"));
        let got = sh.term.take_last_executed_command().unwrap();
        let got: Vec<&str> = got.lines().map(str::trim).collect();
        assert_eq!(got, lines, "{shell}");
    }
}

#[test]
fn ctrl_up_and_down_move_between_lines_of_a_multi_line_command() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        sh.paste("echo first\necho second line\n\necho x");
        assert_eq!(sh.text_at_cursor(), "echo x@", "{shell}");
        sh.line(-1);
        assert_eq!(sh.text_at_cursor(), "@", "{shell}: empty line\n{}", sh.screen());
        sh.term.cancel_prompt_line_move();
        sh.line(-1);
        sh.line(1);
        sh.line(1);
        sh.term.cancel_prompt_line_move();
        // From the end of the last line, past the empty one, keeping the column.
        sh.send(b"\x05");
        for _ in 0..2 {
            sh.line(-1);
        }
        assert_eq!(sh.text_at_cursor(), "echo s@econd line", "{shell}\n{}", sh.screen());
        sh.line(-1);
        // The prompt is two cells wide; fish lines the other lines up with it.
        let first = if shell == "fish" { "$ echo f@irst" } else { "$ echo@ first" };
        assert_eq!(sh.text_at_cursor(), first, "{shell}\n{}", sh.screen());
        sh.line(-1);
        assert_eq!(sh.text_at_cursor(), "$ @echo first", "{shell}: start of the command");
        for _ in 0..5 {
            sh.line(1);
        }
        assert_eq!(sh.text_at_cursor(), "echo x@", "{shell}: end of the command");
        // Nothing was changed or run on the way.
        assert!(sh.term.has_prompt_input(), "{shell}");
        assert_eq!(sh.term.active_prompt_lines().len(), 1, "{shell}");
    }
}

#[test]
fn ctrl_up_and_down_move_between_rows_of_a_wrapped_command() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 30, PLAIN) else { continue };
        sh.paste("echo aaaa bbbb cccc dddd eeee ffff gggg \u{4e2d}\u{6587}\u{4e2d}\u{6587} hhhh iiii jjjj kkkk llll mmmm");
        let end = sh.cursor();
        assert!(end.0 >= 2, "{shell}: wraps");
        for up in 1..=end.0 {
            sh.line(-1);
            let (row, col) = sh.cursor();
            assert_eq!(row, end.0 - up, "{shell}\n{}", sh.screen());
            assert!(col.abs_diff(end.1) <= 1, "{shell}: column {col}, was {}", end.1);
        }
        sh.line(1);
        assert_eq!(sh.cursor().0, 1, "{shell}");
    }
}

#[test]
fn quick_presses_of_ctrl_up_add_up() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        sh.paste("echo one\necho two\necho three\necho four");
        let end = sh.cursor();
        // No waiting for the shell in between.
        for _ in 0..3 {
            let keys = sh.term.move_prompt_line(-1).unwrap();
            sh.pty.write_all(&keys).unwrap();
        }
        sh.settle();
        while let Some(keys) = sh.term.finish_prompt_line_move() {
            sh.pty.write_all(&keys).unwrap();
            sh.settle();
        }
        assert_eq!(sh.cursor().0, end.0 - 3, "{shell}\n{}", sh.screen());
        let first = if shell == "fish" { "$ echo one@" } else { "$ echo on@e" };
        assert_eq!(sh.text_at_cursor(), first, "{shell}");
    }
}

#[test]
fn ctrl_up_copes_with_tabs_trailing_blanks_and_right_prompts() {
    let files: &[(&str, &str)] = &[
        (".bashrc", "PS1='$ '\n"),
        (".zshrc", "PS1='$ '\nRPS1='[right]'\n"),
        (
            ".config/fish/config.fish",
            "function fish_prompt\n  echo -n '$ '\nend\nfunction fish_right_prompt\n  echo -n '[right]'\nend\nset -g fish_greeting\n",
        ),
    ];
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, files) else { continue };
        sh.paste("echo a    \necho bb   \necho dddddd");
        sh.line(-1);
        let row = sh.cursor().0;
        sh.line(-1);
        assert_eq!(sh.cursor().0, row - 1, "{shell}\n{}", sh.screen());
        let at = sh.text_at_cursor();
        assert!(at.starts_with("$ echo a") && !at.contains("right]@"), "{shell}: {at}");
        sh.line(1);
        sh.line(1);
        let at = sh.text_at_cursor();
        assert!(at.starts_with("echo ddd"), "{shell}: {at}\n{}", sh.screen());
    }
}

#[test]
fn continuation_prompts_are_left_alone() {
    for shell in ["bash", "zsh"] {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        sh.send(b"for i in 1 2; do\r");
        sh.send(b"echo $i");
        let row = sh.cursor().0;
        // The line above has been handed in already: up goes to the start of this one.
        sh.line(-1);
        assert_eq!(sh.cursor().0, row, "{shell}\n{}", sh.screen());
        assert!(sh.text_at_cursor().contains("> @echo $i"), "{shell}\n{}", sh.screen());
        sh.line(1);
        assert!(sh.text_at_cursor().contains("echo $i@"), "{shell}");
    }
}

#[test]
fn ctrl_enter_adds_a_line_without_running_the_command() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        sh.send(b"echo one");
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let bytes = sh.term.encode_key(TermKey::Enter, ctrl).unwrap();
        sh.send(&bytes);
        sh.send(b"echo two");
        assert!(!sh.screen().contains("\none\n"), "{shell} ran it\n{}", sh.screen());
        assert_eq!(sh.text_at_cursor(), "echo two@", "{shell}\n{}", sh.screen());
        sh.line(-1);
        let at = sh.text_at_cursor();
        assert!(at.starts_with("$ echo") && at.replace('@', "") == "$ echo one", "{shell}: {at}\n{}", sh.screen());
        sh.key(TermKey::Enter);
        assert!(sh.screen().contains("\none\ntwo\n"), "{shell}\n{}", sh.screen());
    }
}

#[test]
fn a_command_from_history_can_be_edited_line_by_line() {
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, PLAIN) else { continue };
        sh.run("echo one\necho two\necho three");
        sh.key(TermKey::Up);
        if shell == "bash" {
            // bash keeps each line of a paste as a command of its own, or all as one.
            continue;
        }
        assert_eq!(sh.text_at_cursor(), "echo three@", "{shell}\n{}", sh.screen());
        sh.line(-1);
        assert_eq!(sh.text_at_cursor(), "echo two@", "{shell}\n{}", sh.screen());
    }
}

#[test]
fn a_suggestion_is_not_accepted_by_moving_down() {
    let Some(mut sh) = Shell::start("fish", 24, PLAIN) else { return };
    sh.run("echo aaaa bbbb cccc dddd eeee ffff gggg");
    sh.send(b"echo aa");
    assert!(sh.screen().contains("gggg\n$ echo aaaa bbbb"), "a suggestion shows\n{}", sh.screen());
    sh.line(1);
    sh.line(1);
    sh.send(b"\r");
    sh.settle();
    assert!(sh.screen().contains("\naa\n"), "{}", sh.screen());
}

#[test]
fn a_users_own_setup_still_loads() {
    let theme = "precmd_functions+=(theme); theme() { PS1='theme> ' }";
    let files: &[(&str, &str)] = &[
        (".bash_profile", "export FROM_PROFILE=1\nif [ -f ~/.bashrc ]; then . ~/.bashrc; fi\n"),
        (".bashrc", "COUNT=$((COUNT + 1))\nPS1='$ '\nPROMPT_COMMAND='PS1=\"theme> \"'\n"),
        (".zshenv", "export FROM_PROFILE=1\n"),
        (".zshrc", &format!("COUNT=$((COUNT + 1))\n{theme}\n")),
        (
            ".config/fish/config.fish",
            "set -gx FROM_PROFILE 1\nset -g COUNT (math 0$COUNT + 1)\nset -g fish_greeting\nfunction fish_prompt\n echo -n 'theme> '\nend\n",
        ),
    ];
    for shell in SHELLS {
        let Some(mut sh) = Shell::start(shell, 60, files) else { continue };
        assert!(sh.screen().contains("theme>"), "{shell}\n{}", sh.screen());
        let out = sh.run("echo \"$FROM_PROFILE-$COUNT-[$ZDOTDIR]\"");
        assert!(out.ends_with("\n1-1-[]"), "{shell}: {out}");
        sh.send(b"typed");
        assert_eq!(sh.term.current_prompt_input().unwrap().2, "typed", "{shell}");
    }
    // Files kept somewhere else.
    if find("zsh").is_some() {
        let Some(mut sh) = Shell::start("zsh", 60, &[
            (".zshenv", "export ZDOTDIR=$HOME/.config/zsh\n"),
            (".config/zsh/.zshrc", "PS1='moved> '\n"),
        ]) else { return };
        assert!(sh.screen().contains("moved>"), "{}", sh.screen());
        assert!(sh.run("echo hi").ends_with("\nhi"));
    }
}
