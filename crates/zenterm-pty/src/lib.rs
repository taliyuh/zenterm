pub mod containers;
pub mod context;
pub mod pty;
pub mod shell_integration;

pub use containers::*;
pub use context::*;
pub use pty::*;
pub use shell_integration::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::tempdir;

    #[test]
    fn pty_spawns_and_captures_output() {
        let cfg = PtySpawnConfig {
            program: PathBuf::from("/bin/echo"),
            args: vec!["hello_zenterm".to_string()],
            cwd: None,
            cols: 80,
            rows: 24,
            env: Default::default(),
        };
        let pty = PtyHandle::spawn(cfg, || {}).expect("spawn pty");
        let mut collected = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            match pty.try_recv() {
                Ok(PtyOutput::Data(bytes)) => collected.extend_from_slice(&bytes),
                Ok(PtyOutput::Closed) => break,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
        let text = String::from_utf8_lossy(&collected);
        assert!(text.contains("hello_zenterm"), "got output: {text:?}");
    }

    #[test]
    fn parses_docker_and_podman_argv() {
        let argv = vec![
            "docker".into(),
            "exec".into(),
            "-it".into(),
            "-e".into(),
            "FOO=1".into(),
            "ros-humble".into(),
            "bash".into(),
        ];
        assert_eq!(container_from_argv(&argv).as_deref(), Some("ros-humble"));

        let compose = vec![
            "docker".into(),
            "compose".into(),
            "exec".into(),
            "-u".into(),
            "root".into(),
            "app".into(),
            "sh".into(),
        ];
        assert_eq!(container_from_argv(&compose).as_deref(), Some("app"));

        let podman_run = vec![
            "podman".into(),
            "run".into(),
            "--name".into(),
            "dev".into(),
            "docker.io/library/alpine:latest".into(),
        ];
        assert_eq!(container_from_argv(&podman_run).as_deref(), Some("dev"));
    }

    #[test]
    fn parses_ssh_argv_and_omits_matching_local_user() {
        let a1 = vec!["ssh".into(), "-p".into(), "2222".into(), "pi@rover".into()];
        assert_eq!(ssh_from_argv(&a1, "bartek").as_deref(), Some("pi@rover"));

        let a2 = vec!["ssh".into(), "bartek@prod".into()];
        assert_eq!(ssh_from_argv(&a2, "bartek").as_deref(), Some("prod"));
    }

    #[test]
    fn reads_git_branch_from_head() {
        let dir = tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/zen-tabs\n").unwrap();
        let sub = dir.path().join("crates/app");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(git_branch_for_path(&sub).as_deref(), Some("feat/zen-tabs"));
    }
}
