use rustix::buffer::spare_capacity;
use rustix::event::{epoll, eventfd, poll, EventfdFlags, PollFd, PollFlags, Timespec};
use rustix::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use rustix::fs::{fcntl_getfl, fcntl_setfl, openat, Mode, OFlags, CWD};
use rustix::io::{read as rustix_read, write as rustix_write, Errno};
use rustix::process::{ioctl_tiocsctty, kill_process, setsid, Pid, Signal};
use rustix::pty::{grantpt, ioctl_tiocgptpeer, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::stdio::{dup2_stderr, dup2_stdin, dup2_stdout};
use rustix::termios::{tcgetattr, tcgetpgrp, tcsetwinsize, LocalModes, Winsize};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

#[derive(Debug, Clone)]
pub struct PtySpawnConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    pub env: BTreeMap<String, String>,
    /// Variables of this process that the program must not inherit.
    pub env_remove: Vec<String>,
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
            env_remove: Vec::new(),
        }
    }
}

pub enum PtyOutput {
    Data(Vec<u8>),
    Closed,
}

pub enum PtyReadEvent<'a> {
    Data(&'a [u8]),
    Closed,
}

const EVENTFD_TOKEN: u64 = 0;
const MAX_TURN_BYTES: usize = 256 * 1024;
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

struct PollerEntry {
    fd: Arc<OwnedFd>,
    handler: Box<dyn FnMut(PtyReadEvent<'_>) + Send>,
}

enum PollerCmd {
    Register {
        token: u64,
        fd: Arc<OwnedFd>,
        handler: Box<dyn FnMut(PtyReadEvent<'_>) + Send>,
    },
    Unregister {
        token: u64,
        ack: SyncSender<()>,
    },
}

struct PtyPoller {
    tx: Sender<PollerCmd>,
    efd: Arc<OwnedFd>,
}

static POLLER: OnceLock<std::io::Result<PtyPoller>> = OnceLock::new();

fn global_poller() -> std::io::Result<&'static PtyPoller> {
    let res = POLLER.get_or_init(PtyPoller::start);
    match res {
        Ok(p) => Ok(p),
        Err(e) => Err(std::io::Error::new(e.kind(), e.to_string())),
    }
}

impl PtyPoller {
    fn start() -> std::io::Result<Self> {
        let epfd = epoll::create(epoll::CreateFlags::CLOEXEC).map_err(io_err)?;
        let efd = Arc::new(
            eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(io_err)?,
        );
        epoll::add(
            &epfd,
            &*efd,
            epoll::EventData::new_u64(EVENTFD_TOKEN),
            epoll::EventFlags::IN,
        )
        .map_err(io_err)?;

        let (tx, rx) = mpsc::channel::<PollerCmd>();
        let efd_thread = Arc::clone(&efd);
        thread::Builder::new()
            .name("zenterm-pty-poller".to_string())
            .spawn(move || {
                poller_loop(epfd, efd_thread, rx);
            })?;

        Ok(Self { tx, efd })
    }

    fn wake(&self) {
        let val = 1u64.to_ne_bytes();
        let _ = rustix_write(self.efd.as_fd(), &val);
    }

    fn register<F>(&self, fd: Arc<OwnedFd>, handler: F) -> std::io::Result<u64>
    where
        F: FnMut(PtyReadEvent<'_>) + Send + 'static,
    {
        let fl = fcntl_getfl(fd.as_fd()).map_err(io_err)?;
        fcntl_setfl(fd.as_fd(), fl | OFlags::NONBLOCK).map_err(io_err)?;
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        self.tx
            .send(PollerCmd::Register {
                token,
                fd,
                handler: Box::new(handler),
            })
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty poller stopped"))?;
        self.wake();
        Ok(token)
    }

    fn unregister(&self, token: u64) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .send(PollerCmd::Unregister { token, ack: ack_tx })
            .is_ok()
        {
            self.wake();
            let _ = ack_rx.recv();
        }
    }
}

fn drain_cmds(
    epfd: &OwnedFd,
    efd: &OwnedFd,
    rx: &Receiver<PollerCmd>,
    entries: &mut HashMap<u64, PollerEntry>,
) {
    let mut tmp = [0u8; 8];
    while rustix_read(efd.as_fd(), &mut tmp).is_ok() {}
    while let Ok(cmd) = rx.try_recv() {
        match cmd {
            PollerCmd::Register { token, fd, handler } => {
                if epoll::add(
                    epfd,
                    &*fd,
                    epoll::EventData::new_u64(token),
                    epoll::EventFlags::IN | epoll::EventFlags::HUP | epoll::EventFlags::ERR,
                )
                .is_ok()
                {
                    entries.insert(token, PollerEntry { fd, handler });
                }
            }
            PollerCmd::Unregister { token, ack } => {
                if let Some(entry) = entries.remove(&token) {
                    let _ = epoll::delete(epfd, &*entry.fd);
                    drop(entry);
                }
                let _ = ack.send(());
            }
        }
    }
}

fn poller_loop(epfd: OwnedFd, efd: Arc<OwnedFd>, rx: Receiver<PollerCmd>) {
    let mut entries: HashMap<u64, PollerEntry> = HashMap::new();
    let mut read_buf = vec![0u8; 64 * 1024];
    let mut events: Vec<epoll::Event> = Vec::with_capacity(64);

    loop {
        events.clear();
        match epoll::wait(&epfd, spare_capacity(&mut events), None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(_) => break,
        }

        let has_cmd = events.iter().any(|ev| ev.data.u64() == EVENTFD_TOKEN);
        if has_cmd {
            drain_cmds(&epfd, &efd, &rx, &mut entries);
        }

        for ev in &events {
            let token = ev.data.u64();
            let ev_flags = ev.flags;
            if token == EVENTFD_TOKEN {
                continue;
            }
            let Some(entry) = entries.get_mut(&token) else {
                continue;
            };

            let mut closed = false;
            let mut turn_bytes = 0usize;
            while turn_bytes < MAX_TURN_BYTES {
                match rustix_read(entry.fd.as_fd(), &mut read_buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => {
                        (entry.handler)(PtyReadEvent::Data(&read_buf[..n]));
                        turn_bytes += n;
                        if n < read_buf.len() {
                            break;
                        }
                    }
                    Err(Errno::INTR) => continue,
                    Err(Errno::AGAIN) => break,
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }

            if !closed
                && turn_bytes == 0
                && ev_flags.intersects(epoll::EventFlags::HUP | epoll::EventFlags::ERR)
            {
                closed = true;
            }

            if closed {
                if let Some(mut entry) = entries.remove(&token) {
                    let _ = epoll::delete(&epfd, &*entry.fd);
                    (entry.handler)(PtyReadEvent::Closed);
                }
            }
        }
    }
}

pub struct PtyHandle {
    /// `None` once closed.
    controller: Option<Arc<OwnedFd>>,
    child: Mutex<Child>,
    poller_token: u64,
    rx: Option<Receiver<PtyOutput>>,
}

impl PtyHandle {
    pub fn spawn_with_handler<F>(config: PtySpawnConfig, handler: F) -> std::io::Result<Self>
    where
        F: FnMut(PtyReadEvent<'_>) + Send + 'static,
    {
        let (controller, child) = spawn_pty_child(config)?;
        let controller = Arc::new(controller);
        let poller = global_poller()?;
        let poller_token = poller.register(Arc::clone(&controller), handler)?;
        Ok(Self {
            controller: Some(controller),
            child: Mutex::new(child),
            poller_token,
            rx: None,
        })
    }

    pub fn spawn<F>(config: PtySpawnConfig, on_wakeup: F) -> std::io::Result<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let (tx, rx): (SyncSender<PtyOutput>, Receiver<PtyOutput>) = mpsc::sync_channel(256);
        let mut handle = Self::spawn_with_handler(config, move |ev| {
            match ev {
                PtyReadEvent::Data(bytes) => {
                    if tx.send(PtyOutput::Data(bytes.to_vec())).is_ok() {
                        on_wakeup();
                    }
                }
                PtyReadEvent::Closed => {
                    let _ = tx.send(PtyOutput::Closed);
                    on_wakeup();
                }
            }
        })?;
        handle.rx = Some(rx);
        Ok(handle)
    }

    pub fn try_recv(&self) -> Result<PtyOutput, TryRecvError> {
        match &self.rx {
            Some(rx) => rx.try_recv(),
            None => Err(TryRecvError::Empty),
        }
    }

    pub fn write_all(&self, mut data: &[u8]) -> std::io::Result<()> {
        let Some(controller) = &self.controller else {
            return Ok(());
        };
        let timeout = Timespec {
            tv_sec: 0,
            tv_nsec: 50_000_000,
        };
        while !data.is_empty() {
            match rustix_write(controller.as_fd(), data) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "short write to PTY",
                    ))
                }
                Ok(n) => data = &data[n..],
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => {
                    let mut pfd = [PollFd::new(controller, PollFlags::OUT)];
                    let _ = poll(&mut pfd, Some(&timeout));
                    continue;
                }
                Err(e) => return Err(io_err(e)),
            }
        }
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        let Some(controller) = &self.controller else {
            return Ok(());
        };
        let ws = Winsize {
            ws_row: rows.max(2),
            ws_col: cols.max(2),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(controller.as_fd(), ws).map_err(io_err)
    }

    pub fn foreground_pid(&self) -> Option<i32> {
        tcgetpgrp(self.controller.as_ref()?.as_fd())
            .ok()
            .map(|p| p.as_raw_nonzero().get())
    }

    /// Returns true when the PTY is in canonical no-echo mode (e.g. sudo/ssh/read -s
    /// password prompts). Note that interactive line editors (Readline/ZLE/Fish)
    /// disable both ICANON and ECHO and echo input themselves.
    pub fn is_password_prompt(&self) -> bool {
        let Some(controller) = &self.controller else {
            return false;
        };
        tcgetattr(controller.as_fd())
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
        // Once closed, the child is reaped and its pid may belong to another process.
        if self.controller.is_none() {
            return;
        }
        if let Ok(guard) = self.child.lock() {
            if let Some(pid) = Pid::from_raw(guard.id() as i32) {
                let _ = kill_process(pid, Signal::HUP);
            }
        }
    }
}

impl PtyHandle {
    /// Hangs up the child, closes the PTY and reaps the child, without waiting
    /// for the handle to be dropped. Later calls do nothing.
    pub fn close(&mut self) {
        if self.controller.is_none() {
            return;
        }
        if let Ok(poller) = global_poller() {
            poller.unregister(self.poller_token);
        }
        self.send_sighup();
        self.controller = None;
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

impl Drop for PtyHandle {
    fn drop(&mut self) {
        self.close();
    }
}

fn spawn_pty_child(config: PtySpawnConfig) -> std::io::Result<(OwnedFd, Child)> {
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
    for k in &config.env_remove {
        cmd.env_remove(k);
    }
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
    Ok((controller, child))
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
