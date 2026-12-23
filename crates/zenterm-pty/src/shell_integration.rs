use crate::pty::PtySpawnConfig;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const BASH_INTEGRATION: &str = r#"# zenterm bash integration
if [ -f /etc/profile ]; then . /etc/profile; fi
if [ -f "$HOME/.bash_profile" ]; then
  . "$HOME/.bash_profile"
elif [ -f "$HOME/.bash_login" ]; then
  . "$HOME/.bash_login"
elif [ -f "$HOME/.profile" ]; then
  . "$HOME/.profile"
fi
if [ -f "$HOME/.bashrc" ]; then . "$HOME/.bashrc"; fi

if [ -z "${ZENTERM_SHELL_INTEGRATION_LOADED:-}" ]; then
  ZENTERM_SHELL_INTEGRATION_LOADED=1
  __zenterm_in_cmd=0
  __zenterm_ready=0

  __zenterm_osc7() {
    local p="$PWD"
    printf '\e]7;file://%s%s\a' "${HOSTNAME:-localhost}" "$p"
  }

  __zenterm_mark_exec() {
    __zenterm_in_cmd=1
    printf '\e]133;C\a'
  }

  # Append a real ESC/BEL, so the check finds it on the next prompt; also
  # accept a prompt that already spells the mark with a literal \e.
  __zenterm_mark_ps1() {
    case "${PS1:-}" in
      *$'\e]133;B'* | *'\e]133;B'*) ;;
      *) PS1="${PS1:-}"$'\\[\e]133;B\a\\]' ;;
    esac
  }

  __zenterm_precmd() {
    local ec=$?
    __zenterm_ready=0
    if [ "$__zenterm_in_cmd" -eq 1 ]; then
      printf '\e]133;D;%s\a' "$ec"
      __zenterm_in_cmd=0
    fi
    __zenterm_osc7
    printf '\e]133;A\a'
  }

  if [ -n "${bash_preexec_imported:-}${__bp_imported:-}" ]; then
    # bash-preexec owns the DEBUG trap (used by WezTerm's integration,
    # starship, atuin, ...): register through its hooks instead of fighting it.
    preexec_functions+=(__zenterm_mark_exec)
    precmd_functions+=(__zenterm_precmd __zenterm_mark_ps1)
    # It arms itself during the first prompt. A prompt hook that runs after that
    # (systemd's profile.d adds one) then passes for the first command, and the
    # one really typed goes unnoticed: arm it again after the last hook.
    if declare -F __bp_interactive_mode >/dev/null &&
      (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
      PROMPT_COMMAND+=(__bp_interactive_mode)
    fi
  else
    # Only commands typed at the prompt count: the trap ignores everything run
    # from PROMPT_COMMAND (e.g. a prompt theme) until it has finished.
    __zenterm_preexec() {
      [ "$__zenterm_ready" = 1 ] || return
      [ "$__zenterm_in_cmd" -eq 1 ] && return
      __zenterm_ready=0
      __zenterm_mark_exec
    }
    if [[ "${PROMPT_COMMAND[*]:-}" != *"__zenterm_precmd"* ]]; then
      if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then
        # bash >= 5.1 runs every element of a PROMPT_COMMAND array (systemd's
        # profile.d appends one): put ours first and the ready flag last.
        PROMPT_COMMAND=(__zenterm_precmd "${PROMPT_COMMAND[@]}" __zenterm_mark_ps1 '__zenterm_ready=1')
      else
        PROMPT_COMMAND="__zenterm_precmd${PROMPT_COMMAND:+;$PROMPT_COMMAND};__zenterm_mark_ps1"$'\n''__zenterm_ready=1'
      fi
    fi
    trap '[[ "$BASH_COMMAND" == "__zenterm_ready=1" ]] || __zenterm_preexec' DEBUG
  fi
fi
"#;

const ZSH_INTEGRATION: &str = r#"# zenterm zsh integration
if [ -n "${ZENTERM_ORIG_ZDOTDIR:-}" ] && [ -f "$ZENTERM_ORIG_ZDOTDIR/.zshrc" ]; then
  ZDOTDIR="$ZENTERM_ORIG_ZDOTDIR"
  . "$ZDOTDIR/.zshrc"
elif [ -f "$HOME/.zshrc" ]; then
  ZDOTDIR="$HOME"
  . "$HOME/.zshrc"
fi

if [ -z "${ZENTERM_SHELL_INTEGRATION_LOADED:-}" ]; then
  ZENTERM_SHELL_INTEGRATION_LOADED=1
  __zenterm_in_cmd=0

  __zenterm_preexec() {
    __zenterm_in_cmd=1
    printf '\e]133;C\a'
  }

  __zenterm_precmd() {
    local ec=$?
    if [ "$__zenterm_in_cmd" -eq 1 ]; then
      printf '\e]133;D;%s\a' "$ec"
      __zenterm_in_cmd=0
    fi
    printf '\e]7;file://%s%s\a' "${HOST:-localhost}" "$PWD"
    printf '\e]133;A\a'
    # zsh doesn't expand \e in a prompt: append a real ESC/BEL.
    case "${PS1:-}" in
      *$'\e]133;B'*) ;;
      *) PS1="${PS1:-}"$'%{\e]133;B\a%}' ;;
    esac
  }

  autoload -Uz add-zsh-hook
  add-zsh-hook precmd __zenterm_precmd
  add-zsh-hook preexec __zenterm_preexec
fi
"#;

const FISH_INTEGRATION: &str = r#"# zenterm fish integration
if status is-interactive; and not set -q ZENTERM_SHELL_INTEGRATION_LOADED
  set -g ZENTERM_SHELL_INTEGRATION_LOADED 1
  function __zenterm_preexec --on-event fish_preexec
    printf '\e]133;C\a'
  end
  function __zenterm_prompt --on-event fish_prompt
    set -l ec $status
    printf '\e]133;D;%s\a' $ec
    printf '\e]7;file://%s%s\a' (hostname) "$PWD"
    printf '\e]133;A\a'
    if functions -q fish_prompt; and not functions -q __zenterm_orig_fish_prompt
      functions -c fish_prompt __zenterm_orig_fish_prompt
      function fish_prompt
        __zenterm_orig_fish_prompt
        printf '\e]133;B\a'
      end
    end
  end
end
"#;

pub fn integration_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("zenterm").join("shell-integration")
}

pub fn ensure_integration_scripts() -> std::io::Result<PathBuf> {
    let dir = integration_dir();
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    fs::write(dir.join("bash.rc"), BASH_INTEGRATION)?;
    fs::write(dir.join(".zshrc"), ZSH_INTEGRATION)?;
    fs::write(dir.join("init.fish"), FISH_INTEGRATION)?;
    Ok(dir)
}

pub fn apply_shell_integration(cfg: &mut PtySpawnConfig) {
    if !cfg.args.is_empty() {
        // Explicit command invocation (e.g. `docker exec` or `-e`): do not wrap.
        return;
    }
    let Ok(dir) = ensure_integration_scripts() else {
        return;
    };
    let name = Path::new(&cfg.program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");

    match name {
        "bash" => {
            cfg.args.push("--rcfile".to_string());
            cfg.args.push(dir.join("bash.rc").to_string_lossy().into_owned());
        }
        "zsh" => {
            if let Ok(orig) = std::env::var("ZDOTDIR") {
                cfg.env.insert("ZENTERM_ORIG_ZDOTDIR".to_string(), orig);
            }
            cfg.env
                .insert("ZDOTDIR".to_string(), dir.to_string_lossy().into_owned());
        }
        "fish" => {
            let fish_init = dir.join("init.fish");
            cfg.args.push("-C".to_string());
            cfg.args
                .push(format!("source '{}'", fish_init.to_string_lossy()));
        }
        _ => {}
    }
}
