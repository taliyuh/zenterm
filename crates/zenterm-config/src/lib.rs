pub mod schema;
pub mod theme;
pub mod watcher;

pub use schema::*;
pub use theme::*;
pub use watcher::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn default_config_roundtrip() {
        let cfg = Config::default();
        let toml_str = toml::to_string_pretty(&cfg).expect("serialize default");
        let parsed = parse_config_str(&toml_str).expect("parse default");
        assert_eq!(cfg, parsed);
    }

    #[test]
    fn partial_override_preserves_other_defaults() {
        let input = r#"
[font]
size = 16.5
"#;
        let parsed = parse_config_str(input).expect("parse partial");
        assert_eq!(parsed.font.size, 16.5);
        assert_eq!(parsed.font.family, "Fira Code");
        assert_eq!(parsed.terminal.scrollback_lines, 10_000);
        assert_eq!(parsed.security.osc52, Osc52Policy::WriteOnly);
    }

    #[test]
    fn invalid_toml_keeps_last_good_and_reports_line() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[font]\nsize = 15.0\n").unwrap();

        let mut mgr = ConfigManager::load_or_default(&path);
        assert_eq!(mgr.config().font.size, 15.0);
        assert!(mgr.last_error().is_none());

        fs::write(&path, "[font]\nsize = 15.0\nbroken line here\n").unwrap();
        let err = mgr.reload().unwrap_err();
        assert_eq!(err.line, Some(3));
        assert_eq!(mgr.config().font.size, 15.0);
        assert_eq!(mgr.last_error().unwrap().line, Some(3));
    }

    #[test]
    fn toml_edit_preserves_comments_and_dedups_self_write() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let initial = "# Important user comment\n[font]\n# keep this note\nsize = 14.0\n";
        fs::write(&path, initial).unwrap();

        let mut mgr = ConfigManager::load_or_default(&path);
        mgr.set_toml_value(&["font", "size"], toml_edit::value(16.0))
            .unwrap();

        let updated = fs::read_to_string(&path).unwrap();
        assert!(updated.contains("# Important user comment"));
        assert!(updated.contains("# keep this note"));
        assert!(updated.contains("size = 16.0"));
        assert_eq!(mgr.config().font.size, 16.0);

        // Reload right after our own write should be deduplicated (returns Ok(false))
        assert_eq!(mgr.reload().unwrap(), false);
    }

    #[test]
    fn restore_session_defaults_false_and_persists() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut mgr = ConfigManager::load_or_default(&path);
        assert!(!mgr.config().tabs.restore_session);

        mgr.set_toml_value(&["tabs", "restore_session"], toml_edit::value(true))
            .unwrap();
        assert!(mgr.config().tabs.restore_session);

        let reloaded = ConfigManager::load_or_default(&path);
        assert!(reloaded.config().tabs.restore_session);
    }
}
