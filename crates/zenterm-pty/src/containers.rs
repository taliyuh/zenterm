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
        let running = state.eq_ignore_ascii_case("running") || status.starts_with("Up ");
        list.push(ContainerInfo {
            engine,
            name: name.to_string(),
            image: image.to_string(),
            status: status.to_string(),
            running,
        });
    }
    Ok(list)
}

pub fn attach_args(container: &ContainerInfo, as_root: bool) -> (String, Vec<String>) {
    let cli = container.engine.cli_name().to_string();
    let mut args = vec!["exec".to_string(), "-it".to_string()];
    if as_root {
        args.push("-u".to_string());
        args.push("0".to_string());
    }
    args.push("-e".to_string());
    args.push("TERM=xterm-256color".to_string());
    args.push(container.name.clone());
    args.push("sh".to_string());
    args.push("-c".to_string());
    args.push("if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi".to_string());
    (cli, args)
}
