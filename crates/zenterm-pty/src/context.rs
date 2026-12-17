use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextKind {
    Local,
    Container,
    Ssh,
    Root,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessContext {
    pub foreground_name: Option<String>,
    pub icon: Option<&'static str>,
    pub container: Option<String>,
    pub ssh_target: Option<String>,
    pub is_root: bool,
    pub cwd: Option<PathBuf>,
    pub git_branch: Option<String>,
}

impl ProcessContext {
    pub fn kind(&self) -> ContextKind {
        if self.is_root {
            ContextKind::Root
        } else if self.container.is_some() {
            ContextKind::Container
        } else if self.ssh_target.is_some() {
            ContextKind::Ssh
        } else {
            ContextKind::Local
        }
    }
}

pub fn process_icon(proc_name: &str) -> Option<&'static str> {
    match proc_name {
        "nvim" | "vim" => Some("\u{e6ae}"),
        "ssh" => Some("\u{f08c0}"),
        "python" | "python3" => Some("\u{e73c}"),
        "htop" | "btop" | "top" => Some("\u{f035b}"),
        "git" | "lazygit" => Some("\u{e702}"),
        "make" => Some("\u{e673}"),
        "cargo" | "rustc" => Some("\u{e7a8}"),
        "node" => Some("\u{e718}"),
        "ros2" => Some("\u{f06a9}"),
        "docker" | "podman" => Some("\u{f0868}"),
        _ => None,
    }
}

pub fn inspect_foreground_pid(pid: i32, local_user: &str) -> ProcessContext {
    let mut ctx = ProcessContext::default();
    if pid <= 0 {
        return ctx;
    }

    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if let Ok(raw_cmd) = fs::read(proc_dir.join("cmdline")) {
        let argv: Vec<String> = raw_cmd
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();

        if let Some(first) = argv.first() {
            let bin = Path::new(first)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(first.as_str())
                .to_string();
            ctx.icon = process_icon(&bin);
            ctx.foreground_name = Some(bin);
        }

        ctx.container = container_from_argv(&argv);
        ctx.ssh_target = ssh_from_argv(&argv, local_user);
    }

    if let Ok(cwd) = fs::read_link(proc_dir.join("cwd")) {
        ctx.git_branch = git_branch_for_path(&cwd);
        ctx.cwd = Some(cwd);
    }

    if let Ok(status) = fs::read_to_string(proc_dir.join("status")) {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let effective_uid = rest.split_whitespace().nth(1);
                if effective_uid == Some("0") {
                    ctx.is_root = true;
                }
                break;
            }
        }
    }

    ctx
}

pub fn container_from_argv(argv: &[String]) -> Option<String> {
    if argv.len() < 2 {
        return None;
    }
    let cli = Path::new(&argv[0]).file_name()?.to_str()?;
    if cli != "docker" && cli != "podman" {
        return None;
    }

    let mut i = 1;
    while i < argv.len() && !matches!(argv[i].as_str(), "exec" | "run" | "attach") {
        i += 1;
    }
    if i >= argv.len() {
        return None;
    }

    let mut name: Option<String> = None;
    i += 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a.starts_with('-') {
            if a == "--name" {
                if let Some(v) = argv.get(i + 1) {
                    name = Some(v.clone());
                }
            } else if let Some(v) = a.strip_prefix("--name=") {
                name = Some(v.to_string());
            }
            if is_container_value_flag(a) && !a.contains('=') {
                i += 1;
            }
        } else {
            let target = name.as_deref().unwrap_or(a);
            let tail = target.rsplit('/').next().unwrap_or(target);
            let short = tail.split(':').next().unwrap_or(tail);
            return Some(short.to_string());
        }
        i += 1;
    }

    name
}

fn is_container_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-e" | "--env"
            | "--env-file"
            | "-u"
            | "--user"
            | "-w"
            | "--workdir"
            | "-v"
            | "--volume"
            | "--mount"
            | "-p"
            | "--publish"
            | "-h"
            | "--hostname"
            | "--name"
            | "--network"
            | "--entrypoint"
            | "--gpus"
            | "--platform"
            | "--detach-keys"
            | "-f"
            | "--file"
            | "--project-name"
    )
}

pub fn ssh_from_argv(argv: &[String], local_user: &str) -> Option<String> {
    if argv.len() < 2 {
        return None;
    }
    let cli = Path::new(&argv[0]).file_name()?.to_str()?;
    if cli != "ssh" {
        return None;
    }

    let mut explicit_user: Option<&str> = None;
    let mut i = 1;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if a.starts_with('-') && a.len() > 1 {
            if a == "-l" {
                explicit_user = argv.get(i + 1).map(String::as_str);
                i += 2;
                continue;
            }
            if is_ssh_value_flag(a) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        return Some(format_ssh_target(a, explicit_user, local_user));
    }
    argv.get(i)
        .map(|dest| format_ssh_target(dest, explicit_user, local_user))
}

fn is_ssh_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "-b" | "-c"
            | "-D"
            | "-E"
            | "-e"
            | "-F"
            | "-I"
            | "-i"
            | "-J"
            | "-L"
            | "-l"
            | "-m"
            | "-O"
            | "-o"
            | "-p"
            | "-Q"
            | "-R"
            | "-S"
            | "-W"
            | "-w"
    )
}

fn format_ssh_target(dest: &str, explicit_user: Option<&str>, local_user: &str) -> String {
    if let Some((user, host)) = dest.split_once('@') {
        if !local_user.is_empty() && user == local_user {
            host.to_string()
        } else {
            format!("{user}@{host}")
        }
    } else if let Some(user) = explicit_user {
        if !local_user.is_empty() && user == local_user {
            dest.to_string()
        } else {
            format!("{user}@{dest}")
        }
    } else {
        dest.to_string()
    }
}

pub fn git_branch_for_path(start: &Path) -> Option<String> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let git_path = dir.join(".git");
        let head_path = if git_path.is_dir() {
            git_path.join("HEAD")
        } else if git_path.is_file() {
            // Submodule or worktree `.git` file pointing to `gitdir: ...`
            if let Ok(content) = fs::read_to_string(&git_path) {
                if let Some(rel) = content.trim().strip_prefix("gitdir:") {
                    let p = PathBuf::from(rel.trim());
                    let resolved = if p.is_absolute() { p } else { dir.join(p) };
                    resolved.join("HEAD")
                } else {
                    return None;
                }
            } else {
                return None;
            }
        } else {
            cur = dir.parent();
            continue;
        };

        if let Ok(head) = fs::read_to_string(head_path) {
            let trimmed = head.trim();
            if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
                return Some(branch.to_string());
            }
            if trimmed.len() >= 7 {
                return Some(trimmed[..7].to_string());
            }
        }
        return None;
    }
    None
}
