use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions, Permissions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ENTRIES: usize = 10_000;
/// How far past `MAX_ENTRIES` the list may grow before the oldest are dropped.
const ENTRIES_SLACK: usize = 500;
/// The history file is shortened when it has more lines than this.
const MAX_LOG_LINES: usize = 30_000;
const MAX_CMD_BYTES: usize = 4096;
/// Folders remembered per command.
const MAX_DIRS: usize = 8;
/// Following commands remembered per command.
const MAX_NEXT: usize = 8;

pub type SharedHistory = Rc<RefCell<HistoryStore>>;

/// Where a prompt is and what ran there before; ranks the commands.
#[derive(Debug, Clone, Copy, Default)]
pub struct HistoryContext<'a> {
    pub cwd: Option<&'a str>,
    /// Top folder of the git repository `cwd` is in.
    pub repo: Option<&'a str>,
    /// The command that ran before in the same pane.
    pub prev: Option<&'a str>,
}

#[derive(Debug, Clone)]
struct DirUse {
    dir: u32,
    last_seq: u32,
}

#[derive(Debug, Clone)]
struct NextUse {
    entry: u32,
    count: u32,
}

#[derive(Debug, Clone)]
struct HistoryEntry {
    command: Rc<str>,
    timestamp: u64,
    count: u32,
    /// Order of last use: a higher number ran later.
    seq: u32,
    last_exit_code: Option<i32>,
    ok_runs: u16,
    failed_runs: u16,
    /// Has no line breaks or other control characters, so it can be typed out
    /// at the prompt as it is.
    ghostable: bool,
    dirs: Vec<DirUse>,
    next: Vec<NextUse>,
}

#[derive(Debug, Clone)]
pub struct HistorySearchHit {
    pub command: Rc<str>,
    pub cwd: Option<Rc<str>>,
    pub last_exit_code: Option<i32>,
    pub timestamp: u64,
    pub match_indices: Vec<u32>,
}

/// How a remembered folder relates to the prompt's folder.
#[derive(Debug, Clone, Copy, Default)]
struct DirRelation {
    bonus: i64,
    /// The prompt's folder or one below it.
    inside: bool,
}

pub struct HistoryStore {
    entries: Vec<HistoryEntry>,
    /// The first 8 bytes of every command, so that a prefix scan rarely has to
    /// look at the command itself.
    heads: Vec<u64>,
    /// Commands that run others (`a && b`, `sudo a`).
    compound: Vec<u32>,
    index: HashMap<Rc<str>, u32>,
    dirs: Vec<Rc<str>>,
    dir_ids: HashMap<Rc<str>, u32>,
    next_seq: u32,
    state_path: PathBuf,
    home: Option<String>,
    loaded: bool,
    readonly: bool,
    import_shell_histories: bool,
    matcher: Matcher,
    utf32_buf: Vec<char>,
    dir_relations: Vec<DirRelation>,
}

impl HistoryStore {
    pub fn new(readonly: bool) -> Self {
        Self::with_options(default_history_path(), readonly, true)
    }

    pub fn with_options(state_path: PathBuf, readonly: bool, import_shell_histories: bool) -> Self {
        Self {
            entries: Vec::new(),
            heads: Vec::new(),
            compound: Vec::new(),
            index: HashMap::new(),
            dirs: Vec::new(),
            dir_ids: HashMap::new(),
            next_seq: 0,
            state_path,
            home: home_dir().map(|h| h.to_string_lossy().into_owned()),
            loaded: false,
            readonly,
            import_shell_histories,
            matcher: Matcher::new(NucleoConfig::DEFAULT),
            utf32_buf: Vec::with_capacity(256),
            dir_relations: Vec::new(),
        }
    }

    pub fn ensure_loaded(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;

        if self.import_shell_histories {
            if let Some(home) = home_dir() {
                self.load_bash_history(&home.join(".bash_history"));
                self.load_zsh_history(&home.join(".zsh_history"));
                self.load_fish_history(&home.join(".local/share/fish/fish_history"));
            }
        }
        let path = self.state_path.clone();
        self.load_log(&path);
        self.compact();
    }

    /// Adds a finished command. `session` tells panes apart in the history
    /// file. Returns the stored command, to pass as `HistoryContext::prev` for
    /// the pane's next prompt.
    pub fn record(
        &mut self,
        command: &str,
        cwd: Option<&Path>,
        exit_code: Option<i32>,
        session: u32,
        prev: Option<&str>,
    ) -> Option<Rc<str>> {
        self.record_at(command, cwd, exit_code, session, prev, unix_now_secs())
    }

    fn record_at(
        &mut self,
        command: &str,
        cwd: Option<&Path>,
        exit_code: Option<i32>,
        session: u32,
        prev: Option<&str>,
        now: u64,
    ) -> Option<Rc<str>> {
        self.ensure_loaded();
        if !is_valid_command(command) {
            return None;
        }
        let cwd = cwd.map(|p| p.to_string_lossy());
        let idx = self.touch(command, now);
        self.entries[idx as usize].count = self.entries[idx as usize].count.saturating_add(1);
        self.note_run(idx, cwd.as_deref(), exit_code);
        if let Some(prev) = prev.and_then(|p| self.index.get(p).copied()) {
            self.note_next(prev, idx);
        }
        let stored = Rc::clone(&self.entries[idx as usize].command);
        if self.entries.len() > MAX_ENTRIES + ENTRIES_SLACK {
            self.compact();
        }
        if !self.readonly {
            let _ = append_log(&self.state_path, now, exit_code, session, cwd.as_deref(), command);
        }
        Some(stored)
    }

    /// The text to show after `typed`: the rest of the best matching command,
    /// or else the rest of a word that followed the same words before.
    pub fn suggest_inline(&mut self, typed: &str, ctx: HistoryContext) -> Option<String> {
        self.suggest_at(typed, ctx, unix_now_secs())
    }

    fn suggest_at(&mut self, typed: &str, ctx: HistoryContext, now: u64) -> Option<String> {
        if typed.is_empty() || typed.starts_with(char::is_whitespace) {
            return None;
        }
        self.ensure_loaded();
        self.relate_dirs(ctx);
        if let Some(rest) = self.complete_command(typed, ctx, now) {
            return Some(rest.to_string());
        }
        // Past `&&`, `|` or `;` a new command starts.
        let part = last_command_part(typed)?;
        if part.len() < typed.len() {
            if let Some(rest) = self.complete_command(part, ctx, now) {
                return Some(rest.to_string());
            }
        }
        self.complete_word(part, now).map(str::to_string)
    }

    fn complete_command(&self, typed: &str, ctx: HistoryContext, now: u64) -> Option<&str> {
        if typed.is_empty() {
            return None;
        }
        let matches = |e: &HistoryEntry| {
            e.command.len() > typed.len()
                && e.ghostable
                && !e.is_broken()
                && e.command.starts_with(typed)
        };
        // Of equal scores, the one used last wins.
        let mut best: Option<(i64, u32, usize)> = None;
        for idx in self.scan_prefix(typed) {
            let e = &self.entries[idx];
            if matches(e) {
                best = best.max(Some((self.score(e, now), e.seq, idx)));
            }
        }
        best?;
        for (idx, bonus) in self.next_bonuses(ctx.prev) {
            let e = &self.entries[idx];
            if matches(e) {
                best = best.max(Some((self.score(e, now) + bonus, e.seq, idx)));
            }
        }
        best.map(|(_, _, idx)| &self.entries[idx].command[typed.len()..])
    }

    /// Completes the last word of a command that was never typed this way
    /// before, from words that followed the word before it, or else (after two
    /// letters) from any word given to the same program.
    fn complete_word(&self, typed: &str, now: u64) -> Option<&str> {
        let mut words: Vec<&str> = Words::new(typed).collect();
        let in_word = typed.ends_with(*words.last()?);
        let begun = if in_word { words.pop()? } else { "" };
        if words.first() == Some(&"sudo") {
            words.remove(0);
        }
        let (program, before) = (*words.first()?, *words.last()?);

        let mut after_same: Option<(i64, u32, &str)> = None;
        let mut anywhere: Option<(i64, u32, &str)> = None;
        let mut look_at = |idx: usize| {
            let e = &self.entries[idx];
            if !e.ghostable || e.is_broken() {
                return;
            }
            let mut score = None;
            let mut cur_program: Option<&str> = None;
            let mut prev = "";
            for w in Words::new(&e.command) {
                if is_operator(w) {
                    cur_program = None;
                    continue;
                }
                let Some(p) = cur_program else {
                    if w != "sudo" {
                        cur_program = Some(w);
                        prev = w;
                    }
                    continue;
                };
                let same_before = prev == before;
                prev = w;
                if p != program
                    || w.len() <= begun.len()
                    || !w.starts_with(begun)
                    || (!same_before && begun.len() < 2)
                    || (begun.is_empty() && w.contains(['"', '\'']))
                    || words.contains(&w)
                {
                    continue;
                }
                let s = *score.get_or_insert_with(|| self.score(e, now));
                let best = if same_before { &mut after_same } else { &mut anywhere };
                *best = (*best).max(Some((s, e.seq, w)));
            }
        };
        for idx in self.scan_prefix(program) {
            look_at(idx);
        }
        for &idx in &self.compound {
            look_at(idx as usize);
        }
        after_same.or(anywhere).map(|(_, _, w)| &w[begun.len()..])
    }

    pub fn search_fuzzy(
        &mut self,
        query: &str,
        ctx: HistoryContext,
        cwd_only: bool,
        limit: usize,
    ) -> Vec<HistorySearchHit> {
        self.ensure_loaded();
        self.relate_dirs(ctx);
        let now = unix_now_secs();
        let query = query.trim();
        let pattern = (!query.is_empty())
            .then(|| Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart));
        let next: Vec<(usize, i64)> = self.next_bonuses(ctx.prev).collect();

        let mut scored: Vec<(i64, u32, u32)> = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if cwd_only && !entry.dirs.iter().any(|d| self.dir_relations[d.dir as usize].inside) {
                continue;
            }
            let fuzzy = match &pattern {
                Some(p) => {
                    let hay = Utf32Str::new(&entry.command, &mut self.utf32_buf);
                    match p.score(hay, &mut self.matcher) {
                        Some(s) => Some(i64::from(s)),
                        None => continue,
                    }
                }
                None => None,
            };
            let bonus = next.iter().find(|n| n.0 == idx).map_or(0, |n| n.1);
            let context = self.score(entry, now) + bonus;
            let total = match fuzzy {
                Some(f) if entry.command.starts_with(query) => f * 8 + 400 + context / 4,
                Some(f) => f * 8 + context / 4,
                None => context,
            };
            scored.push((total, entry.seq, idx as u32));
        }

        // Only the rows that are shown need sorting and match positions.
        if scored.len() > limit {
            scored.select_nth_unstable_by_key(limit, |s| Reverse(*s));
            scored.truncate(limit);
        }
        scored.sort_unstable_by_key(|s| Reverse(*s));
        scored
            .into_iter()
            .map(|(_, _, idx)| {
                let e = &self.entries[idx as usize];
                let mut match_indices = Vec::new();
                if let Some(p) = &pattern {
                    let hay = Utf32Str::new(&e.command, &mut self.utf32_buf);
                    p.indices(hay, &mut self.matcher, &mut match_indices);
                }
                let dir = e
                    .dirs
                    .iter()
                    .filter(|d| !cwd_only || self.dir_relations[d.dir as usize].inside)
                    .max_by_key(|d| d.last_seq);
                HistorySearchHit {
                    command: Rc::clone(&e.command),
                    cwd: dir.map(|d| Rc::clone(&self.dirs[d.dir as usize])),
                    last_exit_code: e.last_exit_code,
                    timestamp: e.timestamp,
                    match_indices,
                }
            })
            .collect()
    }

    /// Entries whose first bytes match `prefix` (compares at most 8 bytes).
    fn scan_prefix(&self, prefix: &str) -> impl Iterator<Item = usize> + '_ {
        let want = head_of(prefix);
        let mask = match prefix.len() {
            0 => 0,
            n if n < 8 => u64::MAX << (8 * (8 - n)),
            _ => u64::MAX,
        };
        self.heads
            .iter()
            .enumerate()
            .filter(move |(_, &h)| h & mask == want)
            .map(|(i, _)| i)
    }

    /// Commands that ran right after `prev` before, with their score bonus.
    fn next_bonuses(&self, prev: Option<&str>) -> impl Iterator<Item = (usize, i64)> + '_ {
        let next = prev
            .and_then(|p| self.index.get(p))
            .map_or(&[][..], |&i| &self.entries[i as usize].next);
        let total: i64 = next.iter().map(|n| i64::from(n.count)).sum();
        next.iter().map(move |n| {
            let share = 600 * (2 * i64::from(n.count) + 1) / (2 * (total + 1));
            (n.entry as usize, 150 + share)
        })
    }

    fn score(&self, entry: &HistoryEntry, now: u64) -> i64 {
        let used_before = i64::from(self.next_seq - entry.seq);
        let mut score = (500 - used_before / 20).max(0);

        score += entry
            .dirs
            .iter()
            .map(|d| self.dir_relations[d.dir as usize].bonus)
            .max()
            .unwrap_or(0);

        let (ok, failed) = (i64::from(entry.ok_runs), i64::from(entry.failed_runs));
        if ok + failed > 0 {
            // One failure is likely a mistake; a command that keeps failing and
            // is run again (tests, say) is meant.
            score += (160 * ok - 220 * failed / failed.clamp(1, 4)) / (ok + failed);
        }

        if entry.timestamp > 0 {
            let age_hours = now.saturating_sub(entry.timestamp) / 3600;
            let recency = 360 - ((age_hours as f32 + 1.0).log2() * 34.0) as i64;
            score += recency.max(0);
        }

        score + ((entry.count.min(64) as f32).ln_1p() * 40.0) as i64
    }

    fn relate_dirs(&mut self, ctx: HistoryContext) {
        self.dir_relations.clear();
        let Some(cwd) = ctx.cwd.map(trim_dir) else {
            self.dir_relations.resize(self.dirs.len(), DirRelation::default());
            return;
        };
        // Everything is below these, so being near them says nothing.
        let home = self.home.as_deref().map(trim_dir);
        let too_wide = |d: &str| d.is_empty() || Some(d) == home;
        let repo = ctx.repo.map(trim_dir).filter(|r| !too_wide(r));
        self.dir_relations.extend(self.dirs.iter().map(|dir| {
            let dir = trim_dir(dir);
            let below = is_below(dir, cwd);
            let bonus = if dir == cwd {
                420
            } else if repo.is_some_and(|r| dir == r || is_below(dir, r)) {
                260
            } else if (below && !too_wide(cwd)) || (is_below(cwd, dir) && !too_wide(dir)) {
                180
            } else {
                0
            };
            DirRelation { bonus, inside: dir == cwd || below }
        }));
    }

    /// Finds or adds `command` and makes it the most recently used one.
    fn touch(&mut self, command: &str, timestamp: u64) -> u32 {
        let seq = self.next_seq;
        self.next_seq += 1;
        if let Some(&idx) = self.index.get(command) {
            let e = &mut self.entries[idx as usize];
            e.seq = seq;
            e.timestamp = e.timestamp.max(timestamp);
            return idx;
        }
        let idx = self.entries.len() as u32;
        let command: Rc<str> = Rc::from(command);
        self.heads.push(head_of(&command));
        if is_compound(&command) {
            self.compound.push(idx);
        }
        self.index.insert(Rc::clone(&command), idx);
        self.entries.push(HistoryEntry {
            ghostable: !command.chars().any(char::is_control),
            command,
            timestamp,
            count: 0,
            seq,
            last_exit_code: None,
            ok_runs: 0,
            failed_runs: 0,
            dirs: Vec::new(),
            next: Vec::new(),
        });
        idx
    }

    fn note_run(&mut self, idx: u32, cwd: Option<&str>, exit_code: Option<i32>) {
        let dir = cwd.map(|c| self.dir_id(c));
        let e = &mut self.entries[idx as usize];
        if let Some(dir) = dir {
            let last_seq = e.seq;
            if let Some(d) = e.dirs.iter_mut().find(|d| d.dir == dir) {
                d.last_seq = last_seq;
            } else if e.dirs.len() < MAX_DIRS {
                // Most commands need one: don't make room for four.
                e.dirs.reserve_exact(1);
                e.dirs.push(DirUse { dir, last_seq });
            } else if let Some(oldest) = e.dirs.iter_mut().min_by_key(|d| d.last_seq) {
                *oldest = DirUse { dir, last_seq };
            }
        }
        let Some(code) = exit_code else { return };
        e.last_exit_code = Some(code);
        match code {
            0 => e.ok_runs += 1,
            // Stopped by the user or by a closed pipe or terminal (128 + SIGHUP,
            // SIGINT, SIGPIPE, SIGTERM): says nothing about the command.
            129 | 130 | 141 | 143 => {}
            _ => e.failed_runs += 1,
        }
        // Halving keeps the share and lets later runs count for more.
        if e.ok_runs + e.failed_runs >= 64 {
            e.ok_runs /= 2;
            e.failed_runs /= 2;
        }
    }

    fn note_next(&mut self, prev: u32, idx: u32) {
        let next = &mut self.entries[prev as usize].next;
        if let Some(n) = next.iter_mut().find(|n| n.entry == idx) {
            n.count += 1;
        } else if next.len() < MAX_NEXT {
            next.reserve_exact(1);
            next.push(NextUse { entry: idx, count: 1 });
        } else if let Some(rarest) = next.iter_mut().min_by_key(|n| n.count) {
            *rarest = NextUse { entry: idx, count: 1 };
        }
    }

    fn dir_id(&mut self, dir: &str) -> u32 {
        if let Some(&id) = self.dir_ids.get(dir) {
            return id;
        }
        let id = self.dirs.len() as u32;
        let dir: Rc<str> = Rc::from(dir);
        self.dirs.push(Rc::clone(&dir));
        self.dir_ids.insert(dir, id);
        id
    }

    /// Orders the entries by last use and drops the oldest above `MAX_ENTRIES`.
    fn compact(&mut self) {
        let old = std::mem::take(&mut self.entries);
        let mut order: Vec<u32> = (0..old.len() as u32).collect();
        order.sort_unstable_by_key(|&i| old[i as usize].seq);
        order.drain(..old.len().saturating_sub(MAX_ENTRIES));
        let mut moved_to = vec![u32::MAX; old.len()];
        for (new, &i) in order.iter().enumerate() {
            moved_to[i as usize] = new as u32;
        }

        let mut old: Vec<Option<HistoryEntry>> = old.into_iter().map(Some).collect();
        self.entries.reserve_exact(order.len());
        self.entries.extend(order.iter().filter_map(|&i| old[i as usize].take()));
        self.index.retain(|_, i| {
            *i = moved_to[*i as usize];
            *i != u32::MAX
        });
        self.heads.clear();
        self.compound.clear();
        for (i, e) in self.entries.iter_mut().enumerate() {
            e.next.retain_mut(|n| {
                n.entry = moved_to[n.entry as usize];
                n.entry != u32::MAX
            });
            self.heads.push(head_of(&e.command));
            if is_compound(&e.command) {
                self.compound.push(i as u32);
            }
        }
        // Keep `seq` a distance in different commands, not in runs.
        for (i, e) in self.entries.iter_mut().enumerate() {
            let shift = e.seq - i as u32;
            e.seq = i as u32;
            for d in &mut e.dirs {
                d.last_seq = d.last_seq.saturating_sub(shift);
            }
        }
        self.next_seq = self.entries.len() as u32;
    }

    /// Adds commands from a shell's own history, oldest first.
    fn import<'a>(&mut self, commands: impl Iterator<Item = (u64, &'a str)>) {
        let mut prev = None;
        for (timestamp, command) in commands {
            if !is_valid_command(command) {
                continue;
            }
            let idx = self.touch(command, timestamp);
            self.entries[idx as usize].count += 1;
            if let Some(prev) = prev.replace(idx) {
                self.note_next(prev, idx);
            }
        }
    }

    fn load_bash_history(&mut self, path: &Path) {
        let Some(text) = read_lossy(path) else { return };
        let mut pending_ts = None;
        self.import(text.lines().filter_map(|line| {
            if let Some(digits) = line.strip_prefix('#') {
                if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
                    pending_ts = digits.parse::<u64>().ok();
                    return None;
                }
            }
            Some((pending_ts.take().unwrap_or(0), line))
        }));
    }

    fn load_zsh_history(&mut self, path: &Path) {
        let Some(text) = read_lossy(path) else { return };
        self.import(text.lines().map(|line| {
            let extended = line.strip_prefix(": ").and_then(|rest| rest.split_once(';'));
            let Some((meta, command)) = extended else { return (0, line) };
            let ts = meta.split(':').next().and_then(|s| s.trim().parse().ok());
            (ts.unwrap_or(0), command)
        }));
    }

    fn load_fish_history(&mut self, path: &Path) {
        let Some(text) = read_lossy(path) else { return };
        let mut commands: Vec<(u64, String)> = Vec::new();
        for line in text.lines() {
            if let Some(raw) = line.strip_prefix("- cmd: ") {
                commands.push((0, unescape_fish(raw)));
            } else if let Some(when) = line.trim_start().strip_prefix("when: ") {
                if let Some(last) = commands.last_mut() {
                    last.0 = when.trim().parse().unwrap_or(0);
                }
            }
        }
        self.import(commands.iter().map(|(ts, c)| (*ts, c.as_str())));
    }

    fn load_log(&mut self, path: &Path) {
        let size = fs::metadata(path).map_or(0, |m| m.len());
        let Some(text) = read_lossy(path) else { return };
        if !self.readonly {
            keep_private(path);
        }
        // The shell usually saved these runs in its own history as well, so
        // take the larger count of the two, not the sum.
        let mut runs = vec![0u32; self.entries.len()];
        let mut last_in_session: HashMap<&str, u32> = HashMap::new();
        let mut lines = 0;
        for line in text.lines() {
            lines += 1;
            let Some(rec) = LogRecord::parse(line) else { continue };
            let command = unescape_tsv(rec.command);
            if !is_valid_command(&command) {
                continue;
            }
            let idx = self.touch(&command, rec.timestamp);
            runs.resize(self.entries.len(), 0);
            runs[idx as usize] += 1;
            let cwd = (!rec.cwd.is_empty()).then(|| unescape_tsv(rec.cwd));
            self.note_run(idx, cwd.as_deref(), rec.exit_code);
            if let Some(prev) = last_in_session.insert(rec.session, idx) {
                self.note_next(prev, idx);
            }
        }
        for (e, n) in self.entries.iter_mut().zip(runs) {
            e.count = e.count.max(n);
        }
        if lines > MAX_LOG_LINES && !self.readonly {
            let _ = shorten_log(path, &text, size);
        }
    }
}

impl HistoryEntry {
    /// Never worked, and last time the program wasn't found or couldn't run:
    /// most likely a typo.
    fn is_broken(&self) -> bool {
        self.ok_runs == 0 && matches!(self.last_exit_code, Some(126 | 127))
    }
}

/// Splits a command at unquoted whitespace, keeping quotes. `&&`, `||`, `|` and
/// `;` are words of their own.
struct Words<'a> {
    rest: &'a str,
}

impl<'a> Words<'a> {
    fn new(command: &'a str) -> Self {
        Self { rest: command }
    }
}

impl<'a> Iterator for Words<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let s = self.rest.trim_start();
        let bytes = s.as_bytes();
        let operator_len = |i: usize| match (bytes[i], bytes.get(i + 1)) {
            (b'&', Some(b'&')) | (b'|', Some(b'|')) => 2,
            (b'|' | b';', _) => 1,
            _ => 0,
        };
        let mut quote = 0u8;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                } else if b == b'\\' && quote == b'"' {
                    i += 1;
                }
            } else {
                match b {
                    b'"' | b'\'' => quote = b,
                    b'\\' => i += 1,
                    b' ' | b'\t' | b'\n' => break,
                    b'&' | b'|' | b';' if operator_len(i) > 0 => {
                        if i == 0 {
                            i = operator_len(0);
                        }
                        break;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        // An escape at the end, or before a wider character, ends inside it.
        let mut end = i.min(s.len());
        while !s.is_char_boundary(end) {
            end += 1;
        }
        let (word, rest) = s.split_at(end);
        self.rest = rest;
        (!word.is_empty()).then_some(word)
    }
}

fn is_operator(word: &str) -> bool {
    matches!(word, "&&" | "||" | "|" | ";")
}

fn is_compound(command: &str) -> bool {
    command.starts_with("sudo ") || command.contains("&&") || command.contains(['|', ';'])
}

/// The part of `typed` after the last operator; `None` inside open quotes.
fn last_command_part(typed: &str) -> Option<&str> {
    let mut words = Words::new(typed);
    let mut start = typed;
    let mut last = "";
    while let Some(w) = words.next() {
        last = w;
        if is_operator(w) {
            start = words.rest;
        }
    }
    let mut quote = None;
    let mut chars = last.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            (None | Some('"'), '\\') => {
                chars.next()?;
            }
            _ => {}
        }
    }
    quote.is_none().then(|| start.trim_start())
}

/// The first 8 bytes, zero-padded, so that they compare like the text.
fn head_of(command: &str) -> u64 {
    let mut head = [0u8; 8];
    let n = command.len().min(8);
    head[..n].copy_from_slice(&command.as_bytes()[..n]);
    u64::from_be_bytes(head)
}

fn trim_dir(dir: &str) -> &str {
    dir.trim_end_matches('/')
}

/// Whether `dir` is somewhere below `parent` (both without a trailing slash).
fn is_below(dir: &str, parent: &str) -> bool {
    dir.strip_prefix(parent).is_some_and(|rest| rest.starts_with('/'))
}

/// One line of the history file: `time \t exit code@session \t folder \t
/// command`. Lines from older versions have no `@session`.
struct LogRecord<'a> {
    timestamp: u64,
    exit_code: Option<i32>,
    session: &'a str,
    cwd: &'a str,
    command: &'a str,
}

impl<'a> LogRecord<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let mut parts = line.splitn(4, '\t');
        let timestamp = parts.next()?.parse().unwrap_or(0);
        let status = parts.next()?;
        let (exit_code, session) = status.split_once('@').unwrap_or((status, ""));
        Some(Self {
            timestamp,
            exit_code: exit_code.parse().ok(),
            session,
            cwd: parts.next()?,
            command: parts.next()?,
        })
    }
}

fn read_lossy(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// Commands can contain secrets: only the user may read them.
fn keep_private(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        if meta.permissions().mode() & 0o077 != 0 {
            let _ = fs::set_permissions(path, Permissions::from_mode(0o600));
        }
    }
}

/// Rewrites the history file with its newest lines and the last run of every
/// older command. `size` is the file's length when `text` was read from it.
fn shorten_log(path: &Path, text: &str, size: u64) -> std::io::Result<()> {
    // Replace the file itself, not a link to it.
    let path = &fs::canonicalize(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let newest = lines.len().saturating_sub(MAX_ENTRIES);
    let mut seen = HashSet::new();
    let mut kept: Vec<&str> = Vec::new();
    for (i, line) in lines.iter().enumerate().rev() {
        let Some(rec) = LogRecord::parse(line) else { continue };
        let last_run = seen.len() < MAX_ENTRIES && seen.insert(rec.command);
        if i >= newest || last_run {
            kept.push(line);
        }
    }
    kept.reverse();
    let mut out = kept.join("\n");
    out.push('\n');

    let tmp = path.with_extension("tsv.tmp");
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(out.as_bytes())?;
    // Leave it for the next start if another zenterm just added a command.
    if fs::metadata(path)?.len() != size {
        return fs::remove_file(&tmp);
    }
    fs::rename(&tmp, path)
}

/// Returns the leading segment of a ghost suggestion suffix covering up to one word
/// (for Ctrl+Right / Alt+F word-by-word acceptance).
pub fn first_word_suffix(suffix: &str) -> &str {
    let mut chars = suffix.char_indices().peekable();
    let mut saw_non_ws = false;
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_whitespace() {
            if saw_non_ws {
                return &suffix[..idx];
            }
        } else {
            saw_non_ws = true;
        }
        chars.next();
    }
    suffix
}

pub fn format_relative_age(timestamp: u64) -> String {
    if timestamp == 0 {
        return String::new();
    }
    let now = unix_now_secs();
    let age = now.saturating_sub(timestamp);
    if age < 60 {
        "now".to_string()
    } else if age < 3600 {
        format!("{}m", age / 60)
    } else if age < 86_400 {
        format!("{}h", age / 3600)
    } else {
        format!("{}d", age / 86_400)
    }
}

/// Tells the panes of all windows and runs apart in the history file.
pub fn new_session_id(pane_id: u64) -> u32 {
    let mut h = DefaultHasher::new();
    (std::process::id(), pane_id, SystemTime::now()).hash(&mut h);
    h.finish() as u32
}

fn is_valid_command(cmd: &str) -> bool {
    !cmd.is_empty()
        && cmd.len() <= MAX_CMD_BYTES
        && !cmd.starts_with(char::is_whitespace)
        && cmd.chars().any(|c| !c.is_whitespace())
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

pub fn default_history_path() -> PathBuf {
    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        let trimmed = state_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("zenterm").join("history.tsv");
        }
    }
    if let Some(base) = dirs::state_dir().or_else(dirs::data_local_dir) {
        return base.join("zenterm").join("history.tsv");
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".local")
        .join("state")
        .join("zenterm")
        .join("history.tsv")
}

fn append_log(
    path: &Path,
    ts: u64,
    exit_code: Option<i32>,
    session: u32,
    cwd: Option<&str>,
    cmd: &str,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let ec = exit_code.map(|c| c.to_string()).unwrap_or_default();
    let cwd = cwd.map(escape_tsv).unwrap_or_default();
    let line = format!("{ts}\t{ec}@{session:x}\t{cwd}\t{}\n", escape_tsv(cmd));
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?
        .write_all(line.as_bytes())
}

fn escape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unescape_fish(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{tempdir, TempDir};

    const NOW: u64 = 1_800_000_000;

    fn store() -> (TempDir, HistoryStore) {
        let dir = tempdir().unwrap();
        let mut s = HistoryStore::with_options(dir.path().join("history.tsv"), false, false);
        s.home = Some("/home/u".into());
        (dir, s)
    }

    fn reopen(dir: &TempDir) -> HistoryStore {
        let mut s = HistoryStore::with_options(dir.path().join("history.tsv"), false, false);
        s.home = Some("/home/u".into());
        s.ensure_loaded();
        s
    }

    fn run(s: &mut HistoryStore, command: &str, cwd: &str, exit: i32) {
        s.record_at(command, Some(Path::new(cwd)), Some(exit), 1, None, NOW);
    }

    fn at(cwd: &str) -> HistoryContext<'_> {
        HistoryContext { cwd: Some(cwd), ..Default::default() }
    }

    fn suggest(s: &mut HistoryStore, typed: &str, ctx: HistoryContext) -> Option<String> {
        s.suggest_at(typed, ctx, NOW)
    }

    fn found(s: &mut HistoryStore, query: &str, ctx: HistoryContext, cwd_only: bool) -> Vec<String> {
        s.search_fuzzy(query, ctx, cwd_only, 10).iter().map(|h| h.command.to_string()).collect()
    }

    #[test]
    fn parses_bash_zsh_fish_and_persists_the_log() {
        let (dir, mut s) = store();
        let bash = dir.path().join("bash_hist");
        fs::write(&bash, b"#1700000100\ngit status\n secret\ncaf\xff\necho hi\n").unwrap();
        let zsh = dir.path().join("zsh_hist");
        fs::write(&zsh, ": 1700000200:0;cargo test\nls -la\n").unwrap();
        let fish = dir.path().join("fish_hist");
        fs::write(&fish, "- cmd: docker ps\n  when: 1700000300\n").unwrap();
        s.ensure_loaded();
        s.load_bash_history(&bash);
        s.load_zsh_history(&zsh);
        s.load_fish_history(&fish);

        let none = HistoryContext::default();
        assert_eq!(suggest(&mut s, "git ", none).as_deref(), Some("status"));
        assert_eq!(suggest(&mut s, " sec", none), None);
        assert_eq!(suggest(&mut s, "echo ", none).as_deref(), Some("hi"));
        assert_eq!(suggest(&mut s, "cargo ", none).as_deref(), Some("test"));
        assert_eq!(suggest(&mut s, "docker ", none).as_deref(), Some("ps"));

        run(&mut s, "printf a\\b\techo", "/tmp/my\tproj", 0);
        let hits = reopen(&dir).search_fuzzy("printf", none, false, 10);
        assert_eq!(&*hits[0].command, "printf a\\b\techo");
        assert_eq!(hits[0].cwd.as_deref(), Some("/tmp/my\tproj"));
        assert_eq!(hits[0].last_exit_code, Some(0));
        // A tab would start a completion when typed out.
        assert_eq!(suggest(&mut reopen(&dir), "printf", none), None);
    }

    #[test]
    fn prefers_matching_cwd_and_exit_zero_and_word_accept() {
        let (_dir, mut s) = store();
        run(&mut s, "cargo test --release", "/other", 0);
        run(&mut s, "cargo broken-flag", "/repo", 2);
        run(&mut s, "cargo check --workspace", "/repo", 0);

        let sug = suggest(&mut s, "cargo ", at("/repo")).unwrap();
        assert_eq!(sug, "check --workspace");
        assert_eq!(first_word_suffix(&sug), "check");
        assert_eq!(first_word_suffix(" --flag rest"), " --flag");
        assert_eq!(found(&mut s, "chk", at("/repo"), true), ["cargo check --workspace"]);
    }

    #[test]
    fn of_equal_matches_the_last_used_wins() {
        let (_dir, mut s) = store();
        for c in ["git commit", "git checkout", "git cherry"] {
            run(&mut s, c, "/r", 0);
            run(&mut s, c, "/r", 0);
        }
        assert_eq!(suggest(&mut s, "git c", at("/r")).as_deref(), Some("herry"));
        for c in ["git cherry", "git checkout", "git commit"] {
            run(&mut s, c, "/r", 0);
        }
        assert_eq!(suggest(&mut s, "git c", at("/r")).as_deref(), Some("ommit"));
        assert_eq!(found(&mut s, "", at("/r"), false), ["git commit", "git checkout", "git cherry"]);
    }

    #[test]
    fn remembers_every_folder_and_the_repository() {
        let (dir, mut s) = store();
        run(&mut s, "make a", "/work/one", 0);
        run(&mut s, "make a", "/work/two", 0);
        run(&mut s, "make b", "/work/three/sub", 0);
        for mut s in [reopen(&dir), s] {
            assert_eq!(suggest(&mut s, "make ", at("/work/one")).as_deref(), Some("a"));
            let repo = HistoryContext { repo: Some("/work/three"), ..at("/work/three/other") };
            assert_eq!(suggest(&mut s, "make ", repo).as_deref(), Some("b"));
        }
    }

    #[test]
    fn this_dir_leaves_out_folders_above_it() {
        let (_dir, mut s) = store();
        run(&mut s, "in-home", "/home/u", 0);
        run(&mut s, "in-proj", "/home/u/proj", 0);
        run(&mut s, "in-sub", "/home/u/proj/sub", 0);
        run(&mut s, "in-lookalike", "/home/u/project", 0);
        run(&mut s, "in-proj", "/home/u", 0);
        let mut hits = found(&mut s, "", at("/home/u/proj"), true);
        hits.sort();
        assert_eq!(hits, ["in-proj", "in-sub"]);
        // The row names the folder that matched, not the one used last.
        let hits = s.search_fuzzy("in-proj", at("/home/u/proj"), true, 10);
        assert_eq!(hits[0].cwd.as_deref(), Some("/home/u/proj"));
    }

    #[test]
    fn judges_a_command_by_all_its_exit_codes() {
        let (dir, mut s) = store();
        run(&mut s, "gti status", "/r", 127);
        run(&mut s, "serve --port 1", "/r", 0);
        run(&mut s, "serve --port 2", "/r", 130);
        for _ in 0..9 {
            run(&mut s, "build all", "/r", 0);
        }
        run(&mut s, "build all", "/r", 1);
        run(&mut s, "build one", "/r", 0);
        for mut s in [reopen(&dir), s] {
            // Never worked: found by a search, but not suggested.
            assert_eq!(suggest(&mut s, "gti", at("/r")), None);
            assert_eq!(found(&mut s, "gti", at("/r"), false), ["gti status"]);
            // One failure doesn't outweigh nine runs that worked.
            assert_eq!(suggest(&mut s, "build ", at("/r")).as_deref(), Some("all"));
            let e = |c: &str| &s.entries[s.index[c] as usize];
            assert_eq!((e("serve --port 2").ok_runs, e("serve --port 2").failed_runs), (0, 0));
        }
    }

    #[test]
    fn the_previous_command_picks_what_follows_it() {
        let (dir, mut s) = store();
        for (session, a, b) in [(1, "git add -A", "git commit"), (2, "git fetch", "git rebase")] {
            // Two panes at once: each command follows the one in its own pane.
            for _ in 0..2 {
                let prev = s.record_at(a, None, Some(0), session, None, NOW);
                s.record_at("git log", None, Some(0), 9, None, NOW);
                s.record_at(b, None, Some(0), session, prev.as_deref(), NOW);
            }
        }
        for mut s in [reopen(&dir), s] {
            let after = |prev| HistoryContext { prev: Some(prev), ..Default::default() };
            assert_eq!(suggest(&mut s, "git ", after("git add -A")).as_deref(), Some("commit"));
            assert_eq!(suggest(&mut s, "git ", after("git fetch")).as_deref(), Some("rebase"));
            assert_eq!(found(&mut s, "", after("git add -A"), false)[0], "git commit");
        }
    }

    #[test]
    fn completes_words_of_commands_never_typed_before() {
        let (_dir, mut s) = store();
        for c in [
            "docker logs -f web",
            "docker exec -it database bash",
            "sudo systemctl restart nginx",
            "cd /srv && cargo test --workspace",
            "git commit -m \"fix it\"",
            "tar cf a.tar src",
        ] {
            run(&mut s, c, "/r", 0);
        }
        let mut sug = |typed: &str| suggest(&mut s, typed, at("/r"));
        assert_eq!(sug("docker logs -f --tail 5 dat").as_deref(), Some("abase"));
        assert_eq!(sug("docker --debug exec ").as_deref(), Some("-it"));
        assert_eq!(sug("systemctl restart ").as_deref(), Some("nginx"));
        assert_eq!(sug("make && docker logs").as_deref(), Some(" -f web"));
        assert_eq!(sug("cargo +nightly test --w").as_deref(), Some("orkspace"));
        // Not from one letter, another program, a quoted text or inside quotes,
        // and not a word that is already there.
        assert_eq!(sug("docker stop d"), None);
        assert_eq!(sug("podman stop dat"), None);
        assert_eq!(sug("git commit --amend -m "), None);
        assert_eq!(sug("docker run \"dat"), None);
        assert_eq!(sug("docker cp database dat"), None);
        assert_eq!(sug("doc -x"), None);
    }

    #[test]
    fn splits_words_at_quotes_and_operators() {
        let words = |s| Words::new(s).collect::<Vec<_>>();
        assert_eq!(words("  a 'b c'd  \"e \\\" f\" "), ["a", "'b c'd", "\"e \\\" f\""]);
        assert_eq!(words("a&&b||c;d|e 2>&1 &"), ["a", "&&", "b", "||", "c", ";", "d", "|", "e", "2>&1", "&"]);
        assert_eq!(words("find \\; x\\ y \\"), ["find", "\\;", "x\\ y", "\\"]);
        assert_eq!(words("\\é \\"), ["\\é", "\\"]);
        assert_eq!(last_command_part("a; b 'c'"), Some("b 'c'"));
        assert_eq!(last_command_part("a && "), Some(""));
        assert_eq!(last_command_part("echo 'a; b"), None);
        assert_eq!(last_command_part("echo it\\'s"), Some("echo it\\'s"));
    }

    #[test]
    fn the_same_run_in_both_histories_counts_once() {
        let (dir, mut s) = store();
        let bash = dir.path().join("bash_hist");
        fs::write(&bash, "ls\nls\nls\npwd\n").unwrap();
        fs::write(dir.path().join("history.tsv"), "1700000000\t0\t/r\tls\n1700000000\t0@1\t/r\tmake\n1700000000\t@1\t/r\tmake\n").unwrap();
        s.loaded = true;
        s.load_bash_history(&bash);
        let path = s.state_path.clone();
        s.load_log(&path);
        let counts: Vec<_> = s.entries.iter().map(|e| (&*e.command, e.count)).collect();
        assert_eq!(counts, [("ls", 3), ("pwd", 1), ("make", 2)]);
    }

    #[test]
    fn drops_the_oldest_and_keeps_links_between_the_rest() {
        let (_dir, mut s) = store();
        s.readonly = true;
        run(&mut s, "first", "/r", 0);
        run(&mut s, "early", "/r", 0);
        for i in 0..MAX_ENTRIES + ENTRIES_SLACK - 10 {
            run(&mut s, &format!("filler {i}"), "/r", 0);
        }
        let prev = s.record_at("early", None, Some(0), 1, None, NOW);
        s.record_at("later && more", None, Some(0), 1, prev.as_deref(), NOW);
        for i in 0..20 {
            run(&mut s, &format!("last {i}"), "/r", 0);
        }
        assert!(s.entries.len() <= MAX_ENTRIES + ENTRIES_SLACK);
        assert!(!s.index.contains_key("first") && s.index.contains_key("early"));
        assert_eq!((s.index.len(), s.heads.len()), (s.entries.len(), s.entries.len()));
        for (command, &i) in &s.index {
            assert_eq!(command, &s.entries[i as usize].command);
        }
        let ctx = HistoryContext { prev: Some("early"), ..Default::default() };
        assert_eq!(found(&mut s, "", ctx, false)[0], "later && more");
        assert_eq!(suggest(&mut s, "x; more", ctx), None);
        assert_eq!(s.compound.iter().map(|&i| &*s.entries[i as usize].command).collect::<Vec<_>>(), ["later && more"]);
    }

    #[test]
    fn keeps_the_history_file_short_and_private() {
        let (dir, _) = store();
        let path = dir.path().join("history.tsv");
        let mut text = b"1\t0@1\t/r\told but unique\n2\t0@1\t/r\tcaf\xff\n".to_vec();
        for i in 0..MAX_LOG_LINES {
            text.extend(format!("{i}\t0@1\t/r\trepeated {}\n", i % 7).bytes());
        }
        // Reached through a link, as with a dotfiles folder.
        let real = dir.path().join("real.tsv");
        fs::write(&real, &text).unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o664)).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();

        let mut readonly = HistoryStore::with_options(path.clone(), true, false);
        readonly.ensure_loaded();
        assert_eq!(fs::read(&path).unwrap(), text);

        let mut s = reopen(&dir);
        run(&mut s, "new", "/r", 0);
        let lines = fs::read_to_string(&path).unwrap();
        assert_eq!(lines.lines().count(), MAX_ENTRIES + 3);
        assert!(lines.starts_with("1\t0@1\t/r\told but unique\n"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(found(&mut reopen(&dir), "old", at("/r"), false), ["old but unique"]);
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    /// Loose limits, for unoptimized builds on a busy machine: they catch a
    /// step that grows with the square of the history.
    #[test]
    fn stays_fast_with_a_full_history() {
        let (dir, _) = store();
        let mut text = String::new();
        for i in 0..MAX_LOG_LINES {
            let n = i * 7919 % MAX_ENTRIES;
            text.push_str(&format!("{i}\t0@{}\t/repo/{}\tcargo run --bin tool_{n} --arg value\n", i % 5, n % 50));
        }
        fs::write(dir.path().join("history.tsv"), text).unwrap();
        let t = std::time::Instant::now();
        let mut s = reopen(&dir);
        assert!(t.elapsed().as_millis() < 2000, "load: {:?}", t.elapsed());
        assert_eq!(s.entries.len(), MAX_ENTRIES);
        for typed in ["c", "cargo run --bin tool_999", "cargo test --bin tool_9"] {
            let t = std::time::Instant::now();
            assert!(suggest(&mut s, typed, at("/repo/1")).is_some());
            assert!(t.elapsed().as_millis() < 100, "{typed}: {:?}", t.elapsed());
        }
    }
}
