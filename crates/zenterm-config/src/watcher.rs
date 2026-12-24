use crate::schema::Config;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use toml_edit::DocumentMut;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigErrorInfo {
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Error)]
pub enum ConfigIoError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse TOML at line {line:?}: {message}")]
    Parse { line: Option<usize>, message: String },
    #[error("watcher error: {0}")]
    Notify(#[from] notify::Error),
}

pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("zenterm")
        .join("config.toml")
}

pub fn parse_config_str(input: &str) -> Result<Config, ConfigErrorInfo> {
    toml::from_str::<Config>(input).map_err(|err| {
        let line = err.span().map(|span| {
            input[..span.start.min(input.len())]
                .bytes()
                .filter(|&b| b == b'\n')
                .count()
                + 1
        });
        ConfigErrorInfo {
            line,
            message: err.message().to_string(),
        }
    })
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

pub struct ConfigManager {
    path: PathBuf,
    current: Config,
    last_error: Option<ConfigErrorInfo>,
    last_written_hash: Option<u64>,
}

impl ConfigManager {
    pub fn load_or_default(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        if !path.exists() {
            return Self {
                path,
                current: Config::default(),
                last_error: None,
                last_written_hash: None,
            };
        }
        let mut mgr = Self {
            path,
            current: Config::default(),
            last_error: None,
            last_written_hash: None,
        };
        let _ = mgr.reload();
        mgr
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn config(&self) -> &Config {
        &self.current
    }

    pub fn last_error(&self) -> Option<&ConfigErrorInfo> {
        self.last_error.as_ref()
    }

    /// Reloads from disk. Returns `Ok(true)` if the config changed, `Ok(false)` if unchanged or
    /// skipped as a self-write, or `Err` (while preserving `self.current`) on parse/IO errors.
    pub fn reload(&mut self) -> Result<bool, ConfigErrorInfo> {
        let contents = match fs::read_to_string(&self.path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.last_error = None;
                return Ok(false);
            }
            Err(e) => {
                let err = ConfigErrorInfo {
                    line: None,
                    message: e.to_string(),
                };
                self.last_error = Some(err.clone());
                return Err(err);
            }
        };

        let h = hash_bytes(contents.as_bytes());
        if self.last_written_hash == Some(h) {
            self.last_written_hash = None;
            return Ok(false);
        }

        match parse_config_str(&contents) {
            Ok(parsed) => {
                self.last_error = None;
                let changed = parsed != self.current;
                self.current = parsed;
                Ok(changed)
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                Err(err)
            }
        }
    }

    /// Updates a specific dotted key (e.g. `["font", "size"]`) while preserving comments
    /// and user formatting via `toml_edit`.
    pub fn set_toml_value(
        &mut self,
        path_segments: &[&str],
        value: toml_edit::Item,
    ) -> Result<(), ConfigIoError> {
        let existing = match fs::read_to_string(&self.path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => default_template_toml(),
            Err(e) => return Err(ConfigIoError::Io(e)),
        };

        let mut doc = existing.parse::<DocumentMut>().map_err(|e| ConfigIoError::Parse {
            line: e.span().map(|s| {
                existing[..s.start.min(existing.len())]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count()
                    + 1
            }),
            message: e.message().to_string(),
        })?;

        if path_segments.is_empty() {
            return Ok(());
        }

        let mut table = doc.as_table_mut();
        for seg in &path_segments[..path_segments.len() - 1] {
            if !table.contains_key(seg) {
                table[*seg] = toml_edit::table();
            }
            table = table[*seg].as_table_mut().ok_or_else(|| ConfigIoError::Parse {
                line: None,
                message: format!("expected table at `{seg}`"),
            })?;
        }
        let leaf = path_segments[path_segments.len() - 1];
        table[leaf] = value;

        let serialized = doc.to_string();
        let parsed = parse_config_str(&serialized).map_err(|e| ConfigIoError::Parse {
            line: e.line,
            message: e.message,
        })?;

        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.last_written_hash = Some(hash_bytes(serialized.as_bytes()));
        fs::write(&self.path, &serialized)?;
        self.current = parsed;
        self.last_error = None;
        Ok(())
    }

    pub fn ensure_default_file(&mut self) -> Result<(), ConfigIoError> {
        if self.path.exists() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = default_template_toml();
        self.last_written_hash = Some(hash_bytes(content.as_bytes()));
        fs::write(&self.path, content)?;
        Ok(())
    }
}

pub fn default_template_toml() -> String {
    r##"# zenterm configuration (live-reloaded)

[appearance]
color_scheme = "system"      # system | dark | light
accent = "zen"               # zen | system | "#hex"
density = "comfortable"      # comfortable | compact
frame_tint = "none"          # none | accent | warm
context_tint = "subtle"      # off | subtle | strong
chrome_opacity = 1.0         # chrome only; terminal canvas stays opaque
frosted_overlays = false
light_canvas = "soft"        # soft (#FCFCFC) | crisp (#FFFFFF)

[appearance.minimum_contrast]
dark = 1.0
light = 1.0

[font]
family = "Fira Code"
size = 14.0
weight_dark = 450
weight_light = 500
line_height = 1.15
ligatures = true

[tabs]
min_width = 144
max_width = 224
branch = "auto"
spinner_delay_ms = 1000
done_after_s = 10
quiet_after_min = 5

[panes]
inactive_dim = 0.35

[terminal]
scrollback_lines = 10000
cursor_style = "bar"
cursor_blink = true
visual_bell = true
auto_shell_integration = true
padding_x = 14
padding_y = 10

[paste]
guard = "smart"              # off | smart | always

[security]
osc52 = "write_only"         # deny | write_only | allow
block_window_queries = true
sanitize_titles = true

# Your own shortcuts. They take the keys away from whatever had them; "none" frees
# the keys for the program in the terminal. Ctrl+Shift+/ lists all shortcuts.
[keybindings.bindings]
# "Ctrl+Shift+Enter" = "toggle_zoom"
# "Ctrl+0" = "none"
"##
    .to_string()
}

pub struct ConfigWatcher {
    _watcher: RecommendedWatcher,
}

impl ConfigWatcher {
    pub fn watch<F>(manager: Arc<Mutex<ConfigManager>>, mut on_change: F) -> Result<Self, ConfigIoError>
    where
        F: FnMut(Result<Config, ConfigErrorInfo>) + Send + 'static,
    {
        let watch_path = {
            let guard = manager.lock().expect("config mutex poisoned");
            guard
                .path()
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        fs::create_dir_all(&watch_path)?;

        let mgr = Arc::clone(&manager);
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else { return };
            if event.kind.is_modify() || event.kind.is_create() {
                let mut guard = match mgr.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                let target_name = guard.path().file_name().map(|n| n.to_os_string());
                let matches = event.paths.iter().any(|p| p.file_name().map(|n| n.to_os_string()) == target_name);
                if !matches {
                    return;
                }
                match guard.reload() {
                    Ok(true) => on_change(Ok(guard.config().clone())),
                    Ok(false) => {}
                    Err(err) => on_change(Err(err)),
                }
            }
        })?;

        watcher.watch(&watch_path, RecursiveMode::NonRecursive)?;
        Ok(Self { _watcher: watcher })
    }
}
