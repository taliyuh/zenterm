use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerEngine {
    Docker,
    Podman,
}

impl ContainerEngine {
    pub fn cli_name(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    pub engine: ContainerEngine,
    pub name: String,
    pub image: String,
    pub status: String,
    pub running: bool,
    /// Running but frozen (`docker pause`); must be unpaused before exec.
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerListError {
    NotInstalled,
    PermissionDenied(String),
    CommandFailed(String),
}

pub fn list_containers() -> (Vec<ContainerInfo>, Vec<(ContainerEngine, ContainerListError)>) {
    let mut results = Vec::new();
    let mut errors = Vec::new();

    for engine in [ContainerEngine::Docker, ContainerEngine::Podman] {
        match list_for_engine(engine) {
            Ok(mut items) => results.append(&mut items),
            Err(ContainerListError::NotInstalled) => {}
            Err(err) => errors.push((engine, err)),
        }
    }

    results.sort_by(|a, b| b.running.cmp(&a.running).then_with(|| a.name.cmp(&b.name)));
    (results, errors)
}

fn list_for_engine(engine: ContainerEngine) -> Result<Vec<ContainerInfo>, ContainerListError> {
    let output = Command::new(engine.cli_name())
        .args([
            "ps",
            "-a",
            "--format",
            "{{.Names}}\t{{.Image}}\t{{.Status}}\t{{.State}}",
        ])
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ContainerListError::NotInstalled
            } else {
                ContainerListError::CommandFailed(e.to_string())
            }
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.to_ascii_lowercase().contains("permission denied") {
            return Err(ContainerListError::PermissionDenied(stderr));
        }
        return Err(ContainerListError::CommandFailed(stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut list = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let Some(name) = parts.next() else { continue };
        let Some(image) = parts.next() else { continue };
        let Some(status) = parts.next() else { continue };
        let state = parts.next().unwrap_or("");
        let paused = state.eq_ignore_ascii_case("paused") || status.contains("(Paused)");
        let running = !paused && (state.eq_ignore_ascii_case("running") || status.starts_with("Up "));
        list.push(ContainerInfo {
            engine,
            name: name.to_string(),
            image: image.to_string(),
            status: status.to_string(),
            running,
            paused,
        });
    }
    Ok(list)
}

/// Shell snippet that picks the best shell inside the container.
const INNER_SHELL: &str = "if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi";

/// Command that opens an interactive shell in `container`.
///
/// For a running container this is a plain `<cli> exec -it ...`. For a stopped
/// (or paused) one it is a small `sh` wrapper that starts (or unpauses) the
/// container first, then `exec`s the same attach command, so the pane ends up
/// running exactly what it would for an already-running container. If starting
/// fails, the error stays visible until Enter is pressed.
pub fn attach_args(container: &ContainerInfo, as_root: bool) -> (String, Vec<String>) {
    let cli = container.engine.cli_name().to_string();
    let mut exec_args = vec!["exec".to_string(), "-it".to_string()];
    if as_root {
        exec_args.push("-u".to_string());
        exec_args.push("0".to_string());
    }
    exec_args.push("-e".to_string());
    exec_args.push("TERM=xterm-256color".to_string());
    exec_args.push(container.name.clone());
    exec_args.push("sh".to_string());
    exec_args.push("-c".to_string());
    exec_args.push(INNER_SHELL.to_string());

    if container.running {
        return (cli, exec_args);
    }

    let (verb, progress) = if container.paused {
        ("unpause", "Resuming")
    } else {
        ("start", "Starting")
    };
    // User-controlled values (cli, name, attach args) are passed as positional
    // parameters, never spliced into the script text.
    let script = format!(
        r#"cli="$1"; name="$2"; shift 2
printf '\033[2m{progress} container %s\342\200\246\033[0m\r\n' "$name"
if ! "$cli" {verb} "$name" >/dev/null; then
  printf '\r\n\033[31mCould not {verb} container %s.\033[0m Press Enter to close.' "$name"
  read -r _
  exit 1
fi
exec "$cli" "$@""#
    );
    let mut args = vec!["-c".to_string(), script, "zenterm-attach".to_string(), cli, container.name.clone()];
    args.extend(exec_args);
    ("sh".to_string(), args)
}
