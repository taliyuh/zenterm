use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_ENTRIES: usize = 10_000;
const MAX_CMD_BYTES: usize = 4096;

pub type SharedHistory = Rc<RefCell<HistoryStore>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    pub command: String,
    pub last_cwd: Option<String>,
    pub last_exit_code: Option<i32>,
    pub timestamp: u64,
    pub count: u32,
}

#[derive(Debug, Clone)]
pub struct HistorySearchHit {
    pub command: String,
    pub last_cwd: Option<String>,
    pub last_exit_code: Option<i32>,
    pub timestamp: u64,
    pub match_indices: Vec<u32>,
}

pub struct HistoryStore {
    entries: Vec<HistoryEntry>,
    index_by_hash: HashMap<u64, usize>,
    state_path: PathBuf,
    loaded: bool,
    readonly: bool,
    import_shell_histories: bool,
    matcher: Matcher,
    utf32_buf: Vec<char>,
}

impl HistoryStore {
    pub fn new(readonly: bool) -> Self {
        Self::with_options(default_history_path(), readonly, true)
    }

    pub fn with_options(state_path: PathBuf, readonly: bool, import_shell_histories: bool) -> Self {
        Self {
            entries: Vec::new(),
            index_by_hash: HashMap::new(),
            state_path,
            loaded: false,
            readonly,
            import_shell_histories,
            matcher: Matcher::new(NucleoConfig::DEFAULT),
            utf32_buf: Vec::with_capacity(256),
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
        let tsv_path = self.state_path.clone();
        self.load_zenterm_tsv(&tsv_path);
        self.compact_if_needed();
    }

    pub fn record(&mut self, command: &str, cwd: Option<&Path>, exit_code: Option<i32>) {
        self.ensure_loaded();
        if !is_valid_command(command) {
            return;
        }
        let now = unix_now_secs();
        let cwd_str = cwd.map(|p| p.to_string_lossy().into_owned());
        self.upsert(command, cwd_str.clone(), exit_code, now, true);
        self.compact_if_needed();

        if !self.readonly {
            let _ = append_tsv_record(&self.state_path, now, exit_code, cwd_str.as_deref(), command);
        }
    }

    pub fn suggest_inline(&mut self, prefix: &str, cwd: Option<&str>) -> Option<String> {
        if prefix.is_empty() || prefix.starts_with(char::is_whitespace) {
            return None;
        }
        self.ensure_loaded();
        let now = unix_now_secs();
        let mut best_score = i64::MIN;
        let mut best_idx: Option<usize> = None;

        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.command.len() <= prefix.len()
                || entry.command.contains('\n')
                || !entry.command.starts_with(prefix)
            {
                continue;
            }
            let score = score_entry(entry, idx, cwd, now);
            if score > best_score {
                best_score = score;
                best_idx = Some(idx);
            }
        }

        best_idx.map(|i| self.entries[i].command[prefix.len()..].to_string())
    }

    pub fn search_fuzzy(
        &mut self,
        query: &str,
        cwd: Option<&str>,
        cwd_only: bool,
        limit: usize,
    ) -> Vec<HistorySearchHit> {
        self.ensure_loaded();
        let now = unix_now_secs();
        let trimmed = query.trim();

        let mut scored: Vec<(i64, usize, Vec<u32>)> = Vec::new();
        if trimmed.is_empty() {
            for (idx, entry) in self.entries.iter().enumerate() {
                if cwd_only && !cwd_matches_exact_or_child(entry.last_cwd.as_deref(), cwd) {
                    continue;
                }
                let s = score_entry(entry, idx, cwd, now);
                scored.push((s, idx, Vec::new()));
            }
        } else {
            let pat = Pattern::parse(trimmed, CaseMatching::Ignore, Normalization::Smart);
            for (idx, entry) in self.entries.iter().enumerate() {
                if cwd_only && !cwd_matches_exact_or_child(entry.last_cwd.as_deref(), cwd) {
                    continue;
                }
                self.utf32_buf.clear();
                let mut indices = Vec::new();
                let hay = Utf32Str::new(&entry.command, &mut self.utf32_buf);
                if let Some(fuzzy) = pat.indices(hay, &mut self.matcher, &mut indices) {
                    let prefix_bonus = if entry.command.starts_with(trimmed) {
                        400
                    } else {
                        0
                    };
                    let ctx = score_entry(entry, idx, cwd, now) / 4;
                    let total = (fuzzy as i64) * 8 + prefix_bonus + ctx;
                    scored.push((total, idx, indices));
                }
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        scored.truncate(limit);

        scored
            .into_iter()
            .map(|(_, idx, match_indices)| {
                let e = &self.entries[idx];
                HistorySearchHit {
                    command: e.command.clone(),
                    last_cwd: e.last_cwd.clone(),
                    last_exit_code: e.last_exit_code,
                    timestamp: e.timestamp,
                    match_indices,
                }
            })
            .collect()
    }

    fn upsert(
        &mut self,
        command: &str,
        cwd: Option<String>,
        exit_code: Option<i32>,
        timestamp: u64,
        move_to_back: bool,
    ) {
        let h = hash_cmd(command);
        let existing_idx = self
            .index_by_hash
            .get(&h)
            .copied()
            .filter(|&i| self.entries.get(i).is_some_and(|e| e.command == command))
            .or_else(|| self.entries.iter().position(|e| e.command == command));

        if let Some(idx) = existing_idx {
            let entry = &mut self.entries[idx];
            if cwd.is_some() {
                entry.last_cwd = cwd;
            }
            if exit_code.is_some() {
                entry.last_exit_code = exit_code;
            }
            if timestamp >= entry.timestamp {
                entry.timestamp = timestamp;
            }
            entry.count = entry.count.saturating_add(1);
            if move_to_back && idx + 1 < self.entries.len() {
                let moved = self.entries.remove(idx);
                self.entries.push(moved);
                self.rebuild_index_from(idx);
            }
        } else {
            let idx = self.entries.len();
            self.entries.push(HistoryEntry {
                command: command.to_string(),
                last_cwd: cwd,
                last_exit_code: exit_code,
                timestamp,
                count: 1,
            });
            self.index_by_hash.insert(h, idx);
        }
    }

    fn rebuild_index_from(&mut self, start: usize) {
        if start == 0 {
            self.index_by_hash.clear();
        }
        for i in start..self.entries.len() {
            let h = hash_cmd(&self.entries[i].command);
            self.index_by_hash.insert(h, i);
        }
    }

    fn compact_if_needed(&mut self) {
        if self.entries.len() <= MAX_ENTRIES {
            return;
        }
        let drop_count = self.entries.len() - MAX_ENTRIES;
        self.entries.drain(0..drop_count);
        self.rebuild_index_from(0);
    }

    fn load_bash_history(&mut self, path: &Path) {
        let Ok(file) = File::open(path) else { return };
        let reader = BufReader::new(file);
        let mut pending_ts: Option<u64> = None;
        for line in reader.lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix('#') {
                if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                    pending_ts = rest.parse::<u64>().ok();
                    continue;
                }
            }
            let ts = pending_ts.take().unwrap_or(0);
            if is_valid_command(&line) {
                self.upsert(&line, None, None, ts, false);
            }
        }
    }

    fn load_zsh_history(&mut self, path: &Path) {
        let Ok(bytes) = fs::read(path) else { return };
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix(": ") {
                if let Some((meta, cmd)) = rest.split_once(';') {
                    let ts = meta
                        .split(':')
                        .next()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .unwrap_or(0);
                    if is_valid_command(cmd) {
                        self.upsert(cmd, None, None, ts, false);
                    }
                    continue;
                }
            }
            if is_valid_command(line) {
                self.upsert(line, None, None, 0, false);
            }
        }
    }

    fn load_fish_history(&mut self, path: &Path) {
        let Ok(file) = File::open(path) else { return };
        let reader = BufReader::new(file);
        let mut pending_cmd: Option<String> = None;
        let mut pending_ts: u64 = 0;

        for line in reader.lines().map_while(Result::ok) {
            if let Some(raw_cmd) = line.strip_prefix("- cmd: ") {
                if let Some(prev) = pending_cmd.take() {
                    if is_valid_command(&prev) {
                        self.upsert(&prev, None, None, pending_ts, false);
                    }
                }
                pending_cmd = Some(unescape_fish(raw_cmd));
                pending_ts = 0;
            } else if let Some(when_str) = line.trim_start().strip_prefix("when: ") {
                pending_ts = when_str.trim().parse::<u64>().unwrap_or(0);
            }
        }
        if let Some(prev) = pending_cmd {
            if is_valid_command(&prev) {
                self.upsert(&prev, None, None, pending_ts, false);
            }
        }
    }

    fn load_zenterm_tsv(&mut self, path: &Path) {
        let Ok(file) = File::open(path) else { return };
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(Result::ok) {
            let mut parts = line.splitn(4, '\t');
            let Some(ts_s) = parts.next() else { continue };
            let Some(ec_s) = parts.next() else { continue };
            let Some(cwd_s) = parts.next() else { continue };
            let Some(cmd_s) = parts.next() else { continue };

            let ts = ts_s.parse::<u64>().unwrap_or(0);
            let exit_code = if ec_s.is_empty() {
                None
            } else {
                ec_s.parse::<i32>().ok()
            };
            let cwd = if cwd_s.is_empty() {
                None
            } else {
                Some(unescape_tsv(cwd_s))
            };
            let cmd = unescape_tsv(cmd_s);
            if is_valid_command(&cmd) {
                self.upsert(&cmd, cwd, exit_code, ts, true);
            }
        }
    }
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

fn score_entry(entry: &HistoryEntry, idx: usize, cwd: Option<&str>, now: u64) -> i64 {
    let mut score: i64 = (idx.min(20_000) as i64) / 20;

    if let (Some(ecwd), Some(cur)) = (entry.last_cwd.as_deref(), cwd) {
        if ecwd == cur {
            score += 420;
        } else if cwd_is_related(ecwd, cur) {
            score += 180;
        }
    }

    match entry.last_exit_code {
        Some(0) => score += 160,
        Some(_) => score -= 220,
        None => {}
    }

    if entry.timestamp > 0 {
        let age_hours = now.saturating_sub(entry.timestamp) / 3600;
        let recency = 360i64 - ((age_hours as f64 + 1.0).log2() * 34.0) as i64;
        score += recency.max(0);
    }

    score += ((entry.count.min(64) as f64).ln_1p() * 40.0) as i64;
    score
}

fn cwd_matches_exact_or_child(entry_cwd: Option<&str>, cur_cwd: Option<&str>) -> bool {
    match (entry_cwd, cur_cwd) {
        (Some(e), Some(c)) => e == c || cwd_is_related(e, c),
        _ => false,
    }
}

fn cwd_is_related(a: &str, b: &str) -> bool {
    let a = a.trim_end_matches('/');
    let b = b.trim_end_matches('/');
    if a.is_empty() || b.is_empty() {
        return false;
    }
    (a.len() > b.len() && a.starts_with(b) && a.as_bytes()[b.len()] == b'/')
        || (b.len() > a.len() && b.starts_with(a) && b.as_bytes()[a.len()] == b'/')
}

fn is_valid_command(cmd: &str) -> bool {
    !cmd.is_empty()
        && cmd.len() <= MAX_CMD_BYTES
        && !cmd.starts_with(char::is_whitespace)
        && cmd.chars().any(|c| !c.is_whitespace())
}

fn hash_cmd(cmd: &str) -> u64 {
    let mut h = DefaultHasher::new();
    cmd.hash(&mut h);
    h.finish()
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

fn append_tsv_record(
    path: &Path,
    ts: u64,
    exit_code: Option<i32>,
    cwd: Option<&str>,
    cmd: &str,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    let ec_str = exit_code.map(|c| c.to_string()).unwrap_or_default();
    let cwd_esc = cwd.map(escape_tsv).unwrap_or_default();
    let cmd_esc = escape_tsv(cmd);
    writeln!(f, "{ts}\t{ec_str}\t{cwd_esc}\t{cmd_esc}")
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
    use tempfile::tempdir;

    #[test]
    fn parses_bash_zsh_fish_and_persists_tsv() {
        let dir = tempdir().unwrap();
        let bash = dir.path().join("bash_hist");
        fs::write(&bash, "#1700000100\ngit status\n secret\necho hi\n").unwrap();

        let zsh = dir.path().join("zsh_hist");
        fs::write(&zsh, ": 1700000200:0;cargo test\nls -la\n").unwrap();

        let fish = dir.path().join("fish_hist");
        fs::write(&fish, "- cmd: docker ps\n  when: 1700000300\n").unwrap();

        let tsv = dir.path().join("history.tsv");
        let mut store = HistoryStore::with_options(tsv.clone(), false, false);
        store.ensure_loaded();
        store.load_bash_history(&bash);
        store.load_zsh_history(&zsh);
        store.load_fish_history(&fish);

        assert!(store.suggest_inline("git ", None).as_deref() == Some("status"));
        assert!(store.suggest_inline(" sec", None).is_none());
        assert!(store.suggest_inline("cargo ", None).as_deref() == Some("test"));
        assert!(store.suggest_inline("docker ", None).as_deref() == Some("ps"));

        store.record("cargo build --release\techo", Some(Path::new("/tmp/proj")), Some(0));
        let mut reloaded = HistoryStore::with_options(tsv, false, false);
        assert_eq!(
            reloaded.suggest_inline("cargo b", Some("/tmp/proj")).as_deref(),
            Some("uild --release\techo")
        );
    }

    #[test]
    fn prefers_matching_cwd_and_exit_zero_and_word_accept() {
        let dir = tempdir().unwrap();
        let tsv = dir.path().join("history.tsv");
        let mut store = HistoryStore::with_options(tsv, false, false);

        store.record("cargo test --release", Some(Path::new("/other")), Some(0));
        store.record("cargo broken-flag", Some(Path::new("/repo")), Some(2));
        store.record("cargo check --workspace", Some(Path::new("/repo")), Some(0));

        let sug = store.suggest_inline("cargo ", Some("/repo")).unwrap();
        assert_eq!(sug, "check --workspace");
        assert_eq!(first_word_suffix(&sug), "check");
        assert_eq!(first_word_suffix(" --flag rest"), " --flag");

        let hits = store.search_fuzzy("chk", Some("/repo"), true, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].command, "cargo check --workspace");
    }

    #[test]
    fn suggests_fast_at_10k_entries() {
        let dir = tempdir().unwrap();
        let tsv = dir.path().join("history.tsv");
        let mut store = HistoryStore::with_options(tsv, true, false);
        store.ensure_loaded();
        for i in 0..10_000usize {
            let cmd = format!("cargo run --bin tool_{i} --arg value");
            store.upsert(&cmd, Some("/repo".to_string()), Some(0), 1_700_000_000, false);
        }
        let t0 = std::time::Instant::now();
        let s = store.suggest_inline("cargo run --bin tool_999", Some("/repo"));
        let elapsed = t0.elapsed();
        assert!(s.is_some());
        assert!(elapsed.as_millis() < 25, "too slow: {elapsed:?}");
    }
}
