use crate::pty::PtySpawnConfig;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const BASH_INTEGRATION: &str = r#"# zenterm bash integration
if [ -f /etc/profile ]; then . /etc/profile; fi
# Most profiles read ~/.bashrc themselves: running it twice is slow, and adds
# everything it adds (PATH, prompt hooks) twice.
__zenterm_rc="$HOME/.bashrc"
for __zenterm_f in "$HOME/.bash_profile" "$HOME/.bash_login" "$HOME/.profile"; do
  [ -f "$__zenterm_f" ] || continue
  if [[ $'\n'"$(<"$__zenterm_f")" =~ $'\n'[^#$'\n']*(\.|source)[[:space:]]+[^#$'\n']*bashrc ]]; then
    __zenterm_rc=
  fi
  . "$__zenterm_f"
  break
done
if [ -n "$__zenterm_rc" ] && [ -f "$__zenterm_rc" ]; then . "$__zenterm_rc"; fi
unset __zenterm_rc __zenterm_f

if [ -z "${ZENTERM_SHELL_INTEGRATION_LOADED:-}" ]; then
  ZENTERM_SHELL_INTEGRATION_LOADED=1
  __zenterm_in_cmd=0
  __zenterm_ready=0

  # Percent-encodes $1 into REPLY, for a URL. Everything outside ASCII too.
  __zenterm_encode() {
    local LC_ALL=C i c hex
    REPLY=
    for ((i = 0; i < ${#1}; i++)); do
      c=${1:i:1}
      case "$c" in
        [a-zA-Z0-9/._~-]) REPLY+=$c ;;
        *) printf -v hex '%d' "'$c"; printf -v hex '%%%02X' $((hex & 255)); REPLY+=$hex ;;
      esac
    done
  }

  __zenterm_osc7() {
    local REPLY=$PWD
    case "$PWD" in *[!a-zA-Z0-9/._~-]*) __zenterm_encode "$PWD" ;; esac
    printf '\e]7;file://%s%s\a' "${HOSTNAME:-localhost}" "$REPLY"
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
    # Continuation lines: what PS2 prints is not part of the command.
    case "${PS2:-}" in
      '' | *$'\e]133;'*) ;;
      *) PS2=$'\\[\e]133;A;k=s\a\\]'"$PS2"$'\\[\e]133;B;k=s\a\\]' ;;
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
    # Bash redraws only the prompt's last line when the window's width changes.
    printf '\e]133;A;redraw=last\a'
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

/// Read as `.zshenv`, before anything of the user's. It puts `ZDOTDIR` back, so
/// zsh goes on to read the user's own files as it always does, and hooks itself in
/// at the first prompt.
const ZSH_INTEGRATION: &str = r#"# zenterm zsh integration
if [[ -n "${ZENTERM_ORIG_ZDOTDIR+x}" ]]; then
  export ZDOTDIR="$ZENTERM_ORIG_ZDOTDIR"
  unset ZENTERM_ORIG_ZDOTDIR
else
  unset ZDOTDIR
fi

if [[ -o interactive && -z "${ZENTERM_SHELL_INTEGRATION_LOADED:-}" ]]; then
  ZENTERM_SHELL_INTEGRATION_LOADED=1
  typeset -g __zenterm_in_cmd=0

  # Percent-encodes $1 into REPLY, for a URL.
  __zenterm_encode() {
    emulate -L zsh -o no_multibyte -o extended_glob
    local MATCH MBEGIN MEND match mbegin mend
    REPLY=${1//(#m)[^a-zA-Z0-9\/._~-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
  }

  __zenterm_preexec() {
    __zenterm_in_cmd=1
    local REPLY
    if (( ${#1} < 4096 )); then
      __zenterm_encode "$1"
      print -rn -- $'\e]133;C;cmdline_url='"$REPLY"$'\a'
    else
      print -rn -- $'\e]133;C\a'
    fi
  }

  __zenterm_precmd() {
    local ec=$? REPLY
    if (( __zenterm_in_cmd )); then
      print -rn -- $'\e]133;D;'"$ec"$'\a'
      __zenterm_in_cmd=0
    fi
    __zenterm_encode "$PWD"
    print -rn -- $'\e]7;file://'"${HOST:-localhost}$REPLY"$'\a\e]133;A\a'
  }

  # Runs after the user's prompt theme has set the prompt.
  __zenterm_mark_prompts() {
    # zsh doesn't expand \e in a prompt: append a real ESC/BEL.
    [[ "${PS1:-}" == *$'\e]133;B'* ]] || PS1="${PS1:-}"$'%{\e]133;B\a%}'
    # Continuation lines: what PS2 prints is not part of the command.
    [[ -z "${PS2:-}" || "$PS2" == *$'\e]133;'* ]] ||
      PS2=$'%{\e]133;A;k=s\a%}'"$PS2"$'%{\e]133;B;k=s\a%}'
    return 0
  }

  # The first prompt: the user's files have been read, their hooks are known.
  __zenterm_init() {
    precmd_functions=(__zenterm_precmd ${precmd_functions:#__zenterm_init} __zenterm_mark_prompts)
    preexec_functions+=(__zenterm_preexec)
    __zenterm_precmd
    periodic_functions+=(__zenterm_first_prompt)
    __zenterm_mark_prompts
    unfunction __zenterm_init
    return 0
  }
  # At the first prompt the user's hooks still run from the old list. Periodic
  # functions run after all of them, so the last word on the prompt is had there.
  # (A negative period is always over.)
  PERIOD=-1000
  __zenterm_first_prompt() {
    __zenterm_mark_prompts
    periodic_functions=(${periodic_functions:#__zenterm_first_prompt})
    [[ "$PERIOD" == -1000 ]] && unset PERIOD
    unfunction __zenterm_first_prompt
  }
  typeset -ga precmd_functions preexec_functions
  precmd_functions+=(__zenterm_init)
fi

if [[ -f "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
  . "${ZDOTDIR:-$HOME}/.zshenv"
fi
"#;

const FISH_INTEGRATION: &str = r#"# zenterm fish integration
if status is-interactive; and not set -q ZENTERM_SHELL_INTEGRATION_LOADED
  set -g ZENTERM_SHELL_INTEGRATION_LOADED 1

  function __zenterm_preexec --on-event fish_preexec
    set -g __zenterm_in_cmd 1
    printf '\e]133;C;cmdline_url=%s\a' (string join0 -- $argv[1] | string escape --style=url | string collect)
  end

  function __zenterm_postexec --on-event fish_postexec
    set -l ec $status
    if set -q __zenterm_in_cmd
      set -e __zenterm_in_cmd
      printf '\e]133;D;%s\a' $ec
    end
  end

  function __zenterm_prompt --on-event fish_prompt
    printf '\e]7;file://%s%s\a' "$hostname" (string escape --style=url -- "$PWD" | string collect)
    printf '\e]133;A\a'
    if functions -q fish_prompt; and not functions -q __zenterm_orig_fish_prompt
      functions -c fish_prompt __zenterm_orig_fish_prompt
      function fish_prompt
        __zenterm_orig_fish_prompt $argv
        printf '\e]133;B;lines=shell\a'
      end
    end
  end

  # Between the lines of a command. Within a long line that wraps, the
  # terminal moves the cursor itself.
  for mode in default insert visual
    bind -M $mode \e\[1\;5A up-line 2>/dev/null
    bind -M $mode \e\[1\;5B down-line 2>/dev/null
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
    install(&dir.join("bash.rc"), BASH_INTEGRATION)?;
    install(&dir.join(".zshenv"), ZSH_INTEGRATION)?;
    // Written by earlier versions; zsh would no longer read it anyway.
    let _ = fs::remove_file(dir.join(".zshrc"));
    install(&dir.join("init.fish"), FISH_INTEGRATION)?;
    Ok(dir)
}

/// Puts a script in place in one go: a shell that is starting right now must
/// never read half of it.
fn install(path: &Path, text: &str) -> std::io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    if fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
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
