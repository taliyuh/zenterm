use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SavedSession {
    #[serde(default)]
    pub windows: Vec<SavedWindow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedWindow {
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub active_tab: usize,
    #[serde(default)]
    pub tabs: Vec<SavedTab>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedTab {
    #[serde(default)]
    pub active_leaf_index: usize,
    pub root: SavedSplitNode,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SavedOrientation {
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SavedLeaf {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub custom_title: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedSplitNode {
    Leaf(SavedLeaf),
    Branch {
        orientation: SavedOrientation,
        ratio: f64,
        first: Box<SavedSplitNode>,
        second: Box<SavedSplitNode>,
    },
}

/// Returns the XDG state file path used to persist saved windows/tabs across sessions.
pub fn session_file_path() -> PathBuf {
    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        let trimmed = state_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("zenterm").join("session.toml");
        }
    }
    if let Some(base) = dirs::state_dir().or_else(dirs::data_local_dir) {
        return base.join("zenterm").join("session.toml");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("zenterm")
        .join("session.toml")
}

pub fn save_session(session: &SavedSession) -> std::io::Result<()> {
    save_session_to(&session_file_path(), session)
}

pub fn save_session_to(path: &Path, session: &SavedSession) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let serialized =
        toml::to_string_pretty(session).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, serialized)?;
    fs::rename(tmp, path)
}

pub fn load_session() -> Option<SavedSession> {
    load_session_from(&session_file_path())
}

pub fn load_session_from(path: &Path) -> Option<SavedSession> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed: SavedSession = toml::from_str(&raw).ok()?;
    if parsed.windows.iter().all(|w| w.tabs.is_empty()) {
        return None;
    }
    Some(parsed)
}

pub fn clear_session() {
    clear_session_at(&session_file_path());
}

pub fn clear_session_at(path: &Path) {
    let _ = fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn session_roundtrip_nested_splits_atomic_save_and_clear() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("zenterm").join("session.toml");

        let session = SavedSession {
            windows: vec![SavedWindow {
                width: 1120,
                height: 740,
                active_tab: 1,
                tabs: vec![
                    SavedTab {
                        active_leaf_index: 0,
                        root: SavedSplitNode::Leaf(SavedLeaf {
                            cwd: Some("/home/bartek/zen_terminal".to_string()),
                            custom_title: Some("build".to_string()),
                            program: None,
                            args: Vec::new(),
                        }),
                    },
                    SavedTab {
                        active_leaf_index: 1,
                        root: SavedSplitNode::Branch {
                            orientation: SavedOrientation::Horizontal,
                            ratio: 0.42,
                            first: Box::new(SavedSplitNode::Leaf(SavedLeaf {
                                cwd: Some("/tmp".to_string()),
                                custom_title: None,
                                program: Some("/usr/bin/docker".to_string()),
                                args: vec!["exec".to_string(), "-it".to_string(), "acados".to_string()],
                            })),
                            second: Box::new(SavedSplitNode::Leaf(SavedLeaf {
                                cwd: Some("/home/bartek".to_string()),
                                custom_title: None,
                                program: None,
                                args: Vec::new(),
                            })),
                        },
                    },
                ],
            }],
        };

        save_session_to(&path, &session).unwrap();
        let loaded = load_session_from(&path).expect("session should load");
        assert_eq!(loaded, session);

        clear_session_at(&path);
        assert!(load_session_from(&path).is_none());
    }
}
