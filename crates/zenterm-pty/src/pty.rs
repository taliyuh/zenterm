use rustix::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use rustix::fs::{openat, Mode, OFlags, CWD};
use rustix::io::{read as rustix_read, write as rustix_write, Errno};
use rustix::process::{ioctl_tiocsctty, kill_process, setsid, Pid, Signal};
use rustix::pty::{grantpt, ioctl_tiocgptpeer, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout};
use rustix::termios::{tcgetattr, tcgetpgrp, tcsetwinsize, LocalModes, Winsize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

#[derive(Debug, Clone)]
pub struct PtySpawnConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    pub env: BTreeMap<String, String>,
}

impl PtySpawnConfig {
    pub fn shell_default(cols: u16, rows: u16, cwd: Option<PathBuf>) -> Self {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/bash".to_string());
        Self {
            program: PathBuf::from(shell),
            args: Vec::new(),
            cwd,
            cols,
            rows,
            env: BTreeMap::new(),
        }
    }
}

pub enum PtyOutput {
    Data(Vec<u8>),
    Closed,
}

pub struct PtyHandle {
    controller: Arc<OwnedFd>,
    child: Mutex<Child>,
    rx: Receiver<PtyOutput>,
    _reader_thread: JoinHandle<()>,
}

impl PtyHandle {
    pub fn spawn<F>(config: PtySpawnConfig, on_wakeup: F) -> std::io::Result<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let controller = openpt(flags).map_err(io_err)?;
        grantpt(&controller).map_err(io_err)?;
        unlockpt(&controller).map_err(io_err)?;
        let user_fd = open_user_pty(&controller, flags).map_err(io_err)?;

        let winsize = Winsize {
            ws_row: config.rows.max(2),
            ws_col: config.cols.max(2),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&user_fd, winsize).map_err(io_err)?;

        let user_raw = user_fd.as_raw_fd();

        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args);
        if let Some(cwd) = &config.cwd {
            if cwd.is_dir() {
                cmd.current_dir(cwd);
            }
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "zenterm");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        // Safety: runs in child process after fork() before execve(). Only async-signal-safe
        // syscalls via rustix are invoked.
        unsafe {
            cmd.pre_exec(move || {
                setsid().map_err(io_err)?;
                let user_borrowed = BorrowedFd::borrow_raw(user_raw);
                ioctl_tiocsctty(user_borrowed).map_err(io_err)?;
                dup2_stdin(user_borrowed).map_err(io_err)?;
                dup2_stdout(user_borrowed).map_err(io_err)?;
                dup2_stderr(user_borrowed).map_err(io_err)?;
                Ok(())
            });
        }

        let child = cmd.spawn()?;
        drop(user_fd);

        let controller = Arc::new(controller);
        let reader_fd = Arc::clone(&controller);
        let (tx, rx): (SyncSender<PtyOutput>, Receiver<PtyOutput>) = mpsc::sync_channel(256);

        let reader_thread = thread::Builder::new()
            .name("zenterm-pty-reader".to_string())
            .spawn(move || {
                let mut buf = [0u8; 32 * 1024];
                loop {
                    match rustix_read(reader_fd.as_fd(), &mut buf) {
                        Ok(0) => {
                            let _ = tx.send(PtyOutput::Closed);
                            on_wakeup();
                            break;
                        }
                        Ok(n) => {
                            if tx.send(PtyOutput::Data(buf[..n].to_vec())).is_err() {
                                break;
                            }
                            on_wakeup();
                        }
                        Err(Errno::INTR) | Err(Errno::AGAIN) => continue,
                        Err(_) => {
                            let _ = tx.send(PtyOutput::Closed);
                            on_wakeup();
                            break;
                        }
                    }
                }
            })?;

        Ok(Self {
            controller,
            child: Mutex::new(child),
            rx,
            _reader_thread: reader_thread,
        })
    }

    pub fn try_recv(&self) -> Result<PtyOutput, TryRecvError> {
        self.rx.try_recv()
    }

    pub fn write_all(&self, mut data: &[u8]) -> std::io::Result<()> {
        while !data.is_empty() {
            match rustix_write(self.controller.as_fd(), data) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "short write to PTY",
                    ))
                }
                Ok(n) => data = &data[n..],
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => {
                    std::thread::yield_now();
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            }
        }
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        let ws = Winsize {
            ws_row: rows.max(2),
            ws_col: cols.max(2),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(self.controller.as_fd(), ws).map_err(io_err)
    }

    pub fn foreground_pid(&self) -> Option<i32> {
        tcgetpgrp(self.controller.as_fd())
            .ok()
            .map(|p| p.as_raw_nonzero().get())
    }

    /// Returns true when the PTY is in canonical no-echo mode (e.g. sudo/ssh/read -s
    /// password prompts). Note that interactive line editors (Readline/ZLE/Fish)
    /// disable both ICANON and ECHO and echo input themselves.
    pub fn is_password_prompt(&self) -> bool {
        tcgetattr(self.controller.as_fd())
            .map(|t| {
                t.local_modes.contains(LocalModes::ICANON)
                    && !t.local_modes.contains(LocalModes::ECHO)
            })
            .unwrap_or(false)
    }

    pub fn child_pid(&self) -> u32 {
        self.child.lock().map(|c| c.id()).unwrap_or(0)
    }

    pub fn try_wait(&self) -> std::io::Result<Option<ExitStatus>> {
        let mut guard = self.child.lock().map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::Other, "pty child lock poisoned")
        })?;
        guard.try_wait()
    }

    pub fn send_sighup(&self) {
        if let Ok(guard) = self.child.lock() {
            if let Some(pid) = Pid::from_raw(guard.id() as i32) {
                let _ = kill_process(pid, Signal::HUP);
            }
        }
    }
}

impl Drop for PtyHandle {
    fn drop(&mut self) {
        self.send_sighup();
        // Reap the child so closed panes don't leave zombie processes behind.
        let Ok(child) = self.child.get_mut() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let pid = child.id();
        let _ = thread::Builder::new()
            .name("zenterm-pty-reaper".to_string())
            .spawn(move || {
                if let Some(pid) = Pid::from_raw(pid as i32) {
                    let _ = rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty());
                }
            });
    }
}

fn open_user_pty(controller: &OwnedFd, flags: OpenptFlags) -> rustix::io::Result<OwnedFd> {
    match ioctl_tiocgptpeer(controller, flags) {
        Ok(fd) => return Ok(fd),
        Err(Errno::NOSYS) | Err(Errno::PERM) => {}
        Err(e) => return Err(e),
    }

    let name = ptsname(controller, Vec::new())?;
    let mut oflags = OFlags::RDWR | OFlags::NOCTTY;
    if flags.contains(OpenptFlags::CLOEXEC) {
        oflags |= OFlags::CLOEXEC;
    }
    openat(CWD, name.as_c_str(), oflags, Mode::empty())
}

fn io_err(err: Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(err.raw_os_error())
}

pub fn shell_basename(program: &PathBuf) -> OsString {
    program
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default()
}
