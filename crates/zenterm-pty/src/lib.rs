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

    fn output_of(cfg: PtySpawnConfig) -> String {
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
        String::from_utf8_lossy(&collected).into_owned()
    }

    #[test]
    fn pty_spawns_and_captures_output() {
        let cfg = PtySpawnConfig {
            program: PathBuf::from("/bin/echo"),
            args: vec!["hello_zenterm".to_string()],
            cwd: None,
            cols: 80,
            rows: 24,
            env: Default::default(),
            env_remove: Vec::new(),
        };
        let text = output_of(cfg);
        assert!(text.contains("hello_zenterm"), "got output: {text:?}");
    }

    #[test]
    fn a_program_does_not_inherit_removed_variables() {
        // Cargo sets this for tests, so without removing it the shell has it.
        assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
        let cfg = PtySpawnConfig {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_string(), "echo [${CARGO_PKG_NAME-unset}]".to_string()],
            cwd: None,
            cols: 80,
            rows: 24,
            env: Default::default(),
            env_remove: vec!["CARGO_PKG_NAME".to_string()],
        };
        let text = output_of(cfg);
        assert!(text.contains("[unset]"), "got output: {text:?}");
    }

    #[test]
    fn closing_a_pty_ends_and_reaps_the_child() {
        let cfg = PtySpawnConfig {
            program: PathBuf::from("/bin/sleep"),
            args: vec!["1000".to_string()],
            cwd: None,
            cols: 80,
            rows: 24,
            env: Default::default(),
            env_remove: Vec::new(),
        };
        let mut pty = PtyHandle::spawn(cfg, || {}).expect("spawn pty");
        let proc_dir = PathBuf::from(format!("/proc/{}", pty.child_pid()));
        assert!(proc_dir.exists());

        // The handle is still alive, but the child must be gone: a zombie
        // would keep its /proc entry.
        pty.close();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while proc_dir.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!proc_dir.exists(), "child still there");

        // A closed handle is inert.
        pty.close();
        assert!(pty.write_all(b"x").is_ok());
        assert!(pty.resize(100, 30, 0, 0).is_ok());
        assert_eq!(pty.foreground_pid(), None);
        assert!(!pty.is_password_prompt());
    }

    #[test]
    fn a_program_starts_with_the_size_set_before_it() {
        let cfg = |program: &str| PtySpawnConfig {
            program: PathBuf::from(program),
            args: vec!["-c".into(), "stty size".into()],
            cwd: None,
            cols: 120,
            rows: 32,
            env: Default::default(),
            env_remove: Vec::new(),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let pty = PtyHandle::open(cfg("sh"), move |ev| {
            let _ = tx.send(match ev {
                PtyReadEvent::Data(d) => Some(d.to_vec()),
                PtyReadEvent::Closed => None,
            });
        })
        .expect("open pty");
        assert!(!pty.is_started());
        assert_eq!((pty.child_pid(), pty.foreground_pid()), (0, None));
        pty.resize(95, 23, 950, 460).unwrap();
        pty.start().unwrap();
        assert!(pty.is_started());
        let mut text = Vec::new();
        while let Some(data) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("output") {
            text.extend(data);
        }
        assert_eq!(String::from_utf8_lossy(&text).trim(), "23 95");

        for missing in ["/nonexistent/shell", "no-such-program-zt", "/etc/passwd"] {
            assert!(PtyHandle::open(cfg(missing), |_| {}).is_err(), "{missing}");
        }
    }

    #[test]
    fn a_program_that_does_not_read_never_blocks_us() {
        let dir = tempdir().unwrap();
        let out = dir.path().join("got");
        let cfg = PtySpawnConfig {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                format!("stty raw -echo; echo ready; sleep 0.4; head -c 3000000 | md5sum > '{}'", out.display()),
            ],
            cwd: None,
            cols: 80,
            rows: 24,
            env: Default::default(),
            env_remove: Vec::new(),
        };
        let pty = PtyHandle::spawn(cfg, || {}).expect("spawn pty");
        while !matches!(pty.try_recv(), Ok(PtyOutput::Data(d)) if d.starts_with(b"ready")) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let started = std::time::Instant::now();
        for chunk in data.chunks(100_000) {
            pty.write_all(chunk).unwrap();
        }
        assert!(started.elapsed().as_millis() < 200, "took {:?}", started.elapsed());
        // Everything arrives, in order.
        let deadline = started + std::time::Duration::from_secs(8);
        let mut got = String::new();
        while got.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            got = fs::read_to_string(&out).unwrap_or_default();
        }
        let want_file = dir.path().join("want");
        fs::write(&want_file, &data).unwrap();
        let want = std::process::Command::new("md5sum").arg(&want_file).output().unwrap().stdout;
        assert_eq!(got.split(' ').next(), String::from_utf8_lossy(&want).split(' ').next());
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

    fn fake_container(running: bool, paused: bool) -> ContainerInfo {
        ContainerInfo {
            engine: ContainerEngine::Docker,
            name: "acados".into(),
            image: "img".into(),
            status: "Exited (0) 2 hours ago".into(),
            running,
            paused,
        }
    }

    #[test]
    fn attach_running_container_is_plain_exec() {
        let (cli, args) = attach_args(&fake_container(true, false), true);
        assert_eq!(cli, "docker");
        assert_eq!(&args[..4], &["exec", "-it", "-u", "0"]);
        assert!(args.contains(&"acados".to_string()));
    }

    /// Runs the generated wrapper against a fake `docker` that logs its argv.
    fn run_wrapper(c: &ContainerInfo, start_ok: bool) -> (String, Option<i32>) {
        let dir = tempdir().unwrap();
        let log = dir.path().join("calls.log");
        let fake = dir.path().join("docker");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = start ] || [ \"$1\" = unpause ]; then exit {}; fi\nexit 0\n",
                log.display(),
                if start_ok { 0 } else { 1 }
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

        let (prog, mut args) = attach_args(c, false);
        assert_eq!(prog, "sh");
        // Point the wrapper at the fake CLI (positional $1).
        args[3] = fake.display().to_string();
        let out = std::process::Command::new("sh")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (fs::read_to_string(&log).unwrap_or_default(), out.status.code())
    }

    #[test]
    fn attach_stopped_container_starts_then_execs() {
        let (calls, code) = run_wrapper(&fake_container(false, false), true);
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(lines.len(), 2, "calls: {calls}");
        assert_eq!(lines[0], "start acados");
        assert!(lines[1].starts_with("exec -it -e TERM=xterm-256color acados sh -c if command -v bash"));
        assert_eq!(code, Some(0));
    }

    #[test]
    fn attach_paused_container_unpauses_and_failed_start_does_not_exec() {
        let (calls, _) = run_wrapper(&fake_container(false, true), true);
        assert!(calls.starts_with("unpause acados\n"), "calls: {calls}");

        let (calls, code) = run_wrapper(&fake_container(false, false), false);
        assert_eq!(calls.trim(), "start acados");
        assert_eq!(code, Some(1));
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
