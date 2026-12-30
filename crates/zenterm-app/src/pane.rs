use crate::drag;
use crate::gl_loader::create_glow_context;
use crate::history::{first_word_suffix, new_session_id, HistoryContext, HistorySearchHit, SharedHistory};
use crate::term_area::TermArea;
use glow::HasContext;
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

static NEXT_PANE_ID: AtomicU64 = AtomicU64::new(1);

/// Drops never leave a pane smaller than this.
const MIN_PANE_COLS: f64 = 16.0;
const MIN_PANE_ROWS: f64 = 4.0;
/// Largest size (px) of the pane thumbnail shown while dragging.
pub(crate) const DRAG_THUMB_MAX: (f64, f64) = (240.0, 160.0);
/// How far (px) below-right of the pointer the thumbnail hangs.
pub(crate) const DRAG_THUMB_OFFSET: i32 = 12;

fn pane_drag_modifier_held(mods: gtk4::gdk::ModifierType, m: PaneDragModifier) -> bool {
    use gtk4::gdk::ModifierType as M;
    match m {
        PaneDragModifier::Alt => mods.contains(M::ALT_MASK),
        PaneDragModifier::CtrlShift => mods.contains(M::CONTROL_MASK | M::SHIFT_MASK),
        PaneDragModifier::Super => mods.contains(M::SUPER_MASK),
        PaneDragModifier::Off => false,
    }
}

/// A small, rounded, still image of `card` to use as the drag icon. A still
/// image keeps showing after the pane is hidden (when hovering a tab
/// switches to it) and isn't redrawn on every terminal frame.
fn drag_thumbnail(card: &gtk4::Box) -> Option<gtk4::gdk::Paintable> {
    let (cw, ch) = (card.width() as f64, card.height() as f64);
    if cw < 1.0 || ch < 1.0 {
        return None;
    }
    let scale = (DRAG_THUMB_MAX.0 / cw).min(DRAG_THUMB_MAX.1 / ch).min(1.0);
    let (tw, th) = ((cw * scale).round() as f32, (ch * scale).round() as f32);
    let live = gtk4::WidgetPaintable::new(Some(card));
    let snap = gtk4::Snapshot::new();
    let bounds = gtk4::graphene::Rect::new(0.0, 0.0, tw, th);
    snap.push_opacity(0.92);
    snap.push_rounded_clip(&gtk4::gsk::RoundedRect::from_rect(bounds, 10.0));
    snap.scale(scale as f32, scale as f32);
    live.snapshot(&snap, cw, ch);
    snap.pop();
    snap.pop();
    snap.to_paintable(Some(&gtk4::graphene::Size::new(tw, th)))
}

struct WeakPaneEntry {
    state: Weak<RefCell<PaneState>>,
    gl_area: glib::WeakRef<TermArea>,
    frame: glib::WeakRef<gtk4::Box>,
}

thread_local! {
    static ACTIVE_PANES: RefCell<HashMap<u64, WeakPaneEntry>> = RefCell::new(HashMap::new());
}
use zenterm_config::{Config, PaneDragModifier, ThemePalette};
use zenterm_pty::{
    apply_shell_integration, inspect_foreground_pid, process_icon, ContextKind, ProcessContext,
    PtyHandle, PtyReadEvent, PtySpawnConfig,
};
use zenterm_render::{FontEngine, PaneRenderState, TerminalRenderer};
use zenterm_vt::{
    LinkHit, Modifiers, PasteSafetyReport, ProgressState, QuickSelectMatch, RenderSnapshot, SearchMatch,
    SearchQuery, TermKey, TerminalSession, VtEvent,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabMeta {
    pub title: String,
    pub custom_title: Option<String>,
    pub icon: String,
    pub branch: Option<String>,
    pub chip_label: Option<String>,
    pub context_kind: ContextKind,
    pub full_cwd: Option<String>,
    pub pid: u32,
    pub foreground_name: Option<String>,
    pub is_busy: bool,
    pub command_started_at: Option<Instant>,
    pub last_command_duration: Option<Duration>,
    pub last_exit_code: Option<i32>,
    pub progress: Option<ProgressState>,
    pub has_bell: bool,
}

impl Default for TabMeta {
    fn default() -> Self {
        Self {
            title: "bash".to_string(),
            custom_title: None,
            icon: "\u{f489}".to_string(),
            branch: None,
            chip_label: None,
            context_kind: ContextKind::Local,
            full_cwd: None,
            pid: 0,
            foreground_name: None,
            is_busy: false,
            command_started_at: None,
            last_command_duration: None,
            last_exit_code: None,
            progress: None,
            has_bell: false,
        }
    }
}

struct PaneHandleWidgets {
    revealer: gtk4::Revealer,
    title_lbl: gtk4::Label,
}

struct SharedTerminal {
    session: TerminalSession,
    pending_events: Vec<VtEvent>,
    got_data: bool,
    pty_closed: bool,
}

struct FairTerminal {
    inner: Mutex<SharedTerminal>,
    ui_wants_lock: AtomicBool,
}

struct UiTermGuard<'a> {
    guard: MutexGuard<'a, SharedTerminal>,
    ui_wants_lock: &'a AtomicBool,
}

impl Deref for UiTermGuard<'_> {
    type Target = SharedTerminal;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for UiTermGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for UiTermGuard<'_> {
    fn drop(&mut self) {
        self.ui_wants_lock.store(false, Ordering::Release);
    }
}

impl FairTerminal {
    fn new(session: TerminalSession) -> Self {
        Self {
            inner: Mutex::new(SharedTerminal {
                session,
                pending_events: Vec::new(),
                got_data: false,
                pty_closed: false,
            }),
            ui_wants_lock: AtomicBool::new(false),
        }
    }

    fn lock_ui(&self) -> UiTermGuard<'_> {
        self.ui_wants_lock.store(true, Ordering::Release);
        let guard = self.inner.lock().expect("terminal mutex poisoned");
        UiTermGuard {
            guard,
            ui_wants_lock: &self.ui_wants_lock,
        }
    }

    fn lock_poller(&self) -> MutexGuard<'_, SharedTerminal> {
        while self.ui_wants_lock.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        self.inner.lock().expect("terminal mutex poisoned")
    }
}

struct PaneState {
    terminal: Arc<FairTerminal>,
    pty: PtyHandle,
    /// Shared with every pane that uses the same font settings.
    fonts: Rc<RefCell<FontEngine>>,
    renderer: Option<TerminalRenderer>,
    gl: Option<glow::Context>,
    fb_size: (i32, i32),
    render_count: u64,
    config: Config,
    is_dark: bool,
    is_focused: bool,
    window_focused: bool,
    cursor_blink_visible: bool,
    last_input_at: Instant,
    bell_cooldown_until: Option<Instant>,
    bell_source: Option<glib::SourceId>,
    scrollbar_visible: bool,
    scrollbar_hovered: bool,
    scrollbar_dragging: bool,
    scrollbar_hide_source: Option<glib::SourceId>,
    /// Where the pointer is on the terminal, while it is there.
    pointer: Option<(f64, f64)>,
    hovered_link: Option<LinkHit>,
    ctrl_held: bool,
    custom_title: Option<String>,
    app_title: Option<String>,
    cwd: Option<PathBuf>,
    program_override: Option<(PathBuf, Vec<String>)>,
    proc_ctx: ProcessContext,
    command_started_at: Option<Instant>,
    last_command_duration: Option<Duration>,
    last_exit_code: Option<i32>,
    progress: Option<ProgressState>,
    has_unseen_bell: bool,
    local_user: String,
    search_matches: Vec<SearchMatch>,
    current_search_idx: Option<usize>,
    search_gen: u64,
    cached_snapshot: RenderSnapshot,
    snapshot_valid: bool,
    snapshot_theme_dark: bool,
    snapshot_search_gen: u64,
    quick_select: Option<(Vec<QuickSelectMatch>, String)>,
    history: SharedHistory,
    ghost_suggestion: Option<(usize, usize, String)>,
    pending_history_cmd: Option<(String, Option<PathBuf>)>,
    /// The last command recorded from this pane.
    prev_history_cmd: Option<Rc<str>>,
    history_session: u32,
    /// Top folder of the git repository for the folder it was looked up for.
    repo_root: Option<(PathBuf, Option<PathBuf>)>,
    on_meta_changed: Option<Rc<dyn Fn(TabMeta)>>,
    on_hud: Option<Rc<dyn Fn(String)>>,
    on_close_requested: Option<Rc<dyn Fn()>>,
    on_focus_requested: Option<Rc<dyn Fn()>>,
    on_hover_link: Option<Rc<dyn Fn(Option<(String, bool)>, f64)>>,
    on_paste_guard: Option<Rc<dyn Fn(String, PasteSafetyReport, String)>>,
    on_history_requested: Option<Rc<dyn Fn()>>,
    on_begin_pane_drag: Option<Rc<dyn Fn() -> Option<(u64, gtk4::gdk::ContentProvider)>>>,
    on_tear_out_pane: Option<Rc<dyn Fn()>>,
    on_pop_out_to_tab: Option<Rc<dyn Fn()>>,
    on_toggle_zoom: Option<Rc<dyn Fn()>>,
    on_user_input: Option<Rc<dyn Fn(&[u8])>>,
    handle_widgets: Option<PaneHandleWidgets>,
    /// Pointer position while a mouse selection is being dragged.
    drag_select_pos: Option<(f64, f64)>,
    /// Scrolls the view while a selection drag is held near the top or bottom.
    drag_autoscroll: Option<glib::SourceId>,
    /// Viewport row the context menu was opened on.
    context_row: Option<usize>,
}

impl PaneState {
    /// Looks up the git repository once per folder, not on every key press.
    fn find_repo_root(&mut self) {
        let Some(cwd) = &self.cwd else { return };
        if self.repo_root.as_ref().is_none_or(|(of, _)| of != cwd) {
            let root = zenterm_pty::git_root_for_path(cwd).map(PathBuf::from);
            self.repo_root = Some((cwd.clone(), root));
        }
    }

    fn history_context(&self) -> HistoryContext<'_> {
        HistoryContext {
            cwd: self.cwd.as_deref().and_then(|p| p.to_str()),
            repo: self.repo_root.as_ref().and_then(|(_, root)| root.as_ref()?.to_str()),
            prev: self.prev_history_cmd.as_deref(),
        }
    }
}

/// Pointer travel (px) before a press turns into a selection drag, so a click
/// with a slightly unsteady hand doesn't select a character.
const DRAG_SELECT_THRESHOLD: f64 = 4.0;

/// A pane reference for signal handlers and timers that the pane's own widgets
/// keep alive: a strong one there would never let a closed pane be freed.
#[derive(Clone)]
struct WeakPane {
    root: glib::WeakRef<gtk4::Overlay>,
    card: glib::WeakRef<gtk4::Box>,
    gl_area: glib::WeakRef<TermArea>,
    frame: glib::WeakRef<gtk4::Box>,
    scrollbar: glib::WeakRef<gtk4::DrawingArea>,
    state: Weak<RefCell<PaneState>>,
}

impl WeakPane {
    fn upgrade(&self) -> Option<ZenPane> {
        Some(ZenPane {
            root: self.root.upgrade()?,
            card: self.card.upgrade()?,
            gl_area: self.gl_area.upgrade()?,
            frame: self.frame.upgrade()?,
            scrollbar: self.scrollbar.upgrade()?,
            state: self.state.upgrade()?,
        })
    }
}

#[derive(Clone)]
pub struct ZenPane {
    pub root: gtk4::Overlay,
    #[allow(dead_code)]
    pub card: gtk4::Box,
    pub gl_area: TermArea,
    pub frame: gtk4::Box,
    pub scrollbar: gtk4::DrawingArea,
    state: Rc<RefCell<PaneState>>,
}

impl ZenPane {
    pub fn new(
        config: Config,
        is_dark: bool,
        cwd: Option<PathBuf>,
        program_override: Option<(PathBuf, Vec<String>)>,
        history: SharedHistory,
    ) -> std::io::Result<Self> {
        let cols = config.terminal.initial_cols;
        let rows = config.terminal.initial_rows;

        let saved_program_override = program_override.clone();
        let mut spawn_cfg = if let Some((prog, args)) = program_override {
            PtySpawnConfig {
                program: prog,
                args,
                cwd: cwd.clone(),
                cols,
                rows,
                env: Default::default(),
                env_remove: Vec::new(),
            }
        } else {
            PtySpawnConfig::shell_default(cols, rows, cwd.clone())
        };
        spawn_cfg.env_remove.extend(crate::renderer::own_var().map(String::from));

        if config.terminal.auto_shell_integration {
            apply_shell_integration(&mut spawn_cfg);
        }

        let root = gtk4::Overlay::new();
        root.set_hexpand(true);
        root.set_vexpand(true);

        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        card.add_css_class("zen-pane-card");
        card.set_overflow(gtk4::Overflow::Hidden);
        card.set_hexpand(true);
        card.set_vexpand(true);

        let gl_area = TermArea::default();
        gl_area.set_hexpand(true);
        gl_area.set_vexpand(true);
        gl_area.set_focusable(true);
        gl_area.set_can_focus(true);
        gl_area.set_focus_on_click(true);
        gl_area.set_auto_render(false);
        gl_area.set_has_depth_buffer(false);
        gl_area.set_has_stencil_buffer(false);
        card.append(&gl_area);

        root.set_child(Some(&card));

        let frame = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        frame.add_css_class("zen-pane-frame");
        frame.add_css_class("focused");
        frame.set_can_target(false);
        frame.set_hexpand(true);
        frame.set_vexpand(true);
        root.add_overlay(&frame);

        let scrollbar = gtk4::DrawingArea::new();
        scrollbar.set_halign(gtk4::Align::End);
        scrollbar.set_valign(gtk4::Align::Fill);
        scrollbar.set_content_width(14);
        scrollbar.set_hexpand(false);
        scrollbar.set_vexpand(true);
        root.add_overlay(&scrollbar);

        let mut session = TerminalSession::new(
            cols,
            rows,
            config.terminal.scrollback_lines,
            config.security.clone(),
            config.paste.clone(),
        );
        session.set_command_duration_threshold(Duration::from_secs(
            config.terminal.command_duration_threshold_secs,
        ));
        let fonts = FontEngine::shared(config.font.clone(), 1.0, is_dark);

        let terminal = Arc::new(FairTerminal::new(session));
        let pane_id = NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed);
        let wake_pending = Arc::new(AtomicBool::new(false));
        let wake_flag_cb = Arc::clone(&wake_pending);
        let term_for_pty = Arc::clone(&terminal);

        let pty = PtyHandle::spawn_with_handler(spawn_cfg, move |ev| {
            match ev {
                PtyReadEvent::Data(bytes) => {
                    let mut guard = term_for_pty.lock_poller();
                    let evs = guard.session.feed(bytes);
                    guard.got_data = true;
                    for e in evs {
                        if !matches!(e, VtEvent::Wakeup) {
                            guard.pending_events.push(e);
                        }
                    }
                }
                PtyReadEvent::Closed => {
                    let mut guard = term_for_pty.lock_poller();
                    guard.pty_closed = true;
                }
            }
            if !wake_flag_cb.swap(true, Ordering::AcqRel) {
                let flag_inner = Arc::clone(&wake_flag_cb);
                glib::MainContext::default().invoke(move || {
                    flag_inner.store(false, Ordering::Release);
                    drain_pane_by_id(pane_id);
                });
            }
        })?;

        let local_user = std::env::var("USER").unwrap_or_default();
        let initial_ctx = ProcessContext {
            cwd: cwd.clone(),
            ..Default::default()
        };

        let state = Rc::new(RefCell::new(PaneState {
            terminal,
            pty,
            fonts,
            renderer: None,
            gl: None,
            fb_size: (0, 0),
            render_count: 0,
            config,
            is_dark,
            is_focused: true,
            window_focused: true,
            cursor_blink_visible: true,
            last_input_at: Instant::now(),
            bell_cooldown_until: None,
            bell_source: None,
            scrollbar_visible: false,
            scrollbar_hovered: false,
            scrollbar_dragging: false,
            drag_select_pos: None,
            drag_autoscroll: None,
            context_row: None,
            scrollbar_hide_source: None,
            pointer: None,
            hovered_link: None,
            ctrl_held: false,
            custom_title: None,
            app_title: None,
            cwd,
            program_override: saved_program_override,
            proc_ctx: initial_ctx,
            command_started_at: None,
            last_command_duration: None,
            last_exit_code: None,
            progress: None,
            has_unseen_bell: false,
            local_user,
            search_matches: Vec::new(),
            current_search_idx: None,
            search_gen: 0,
            cached_snapshot: RenderSnapshot::default(),
            snapshot_valid: false,
            snapshot_theme_dark: is_dark,
            snapshot_search_gen: 0,
            quick_select: None,
            history,
            ghost_suggestion: None,
            pending_history_cmd: None,
            prev_history_cmd: None,
            history_session: new_session_id(pane_id),
            repo_root: None,
            on_meta_changed: None,
            on_hud: None,
            on_close_requested: None,
            on_focus_requested: None,
            on_hover_link: None,
            on_paste_guard: None,
            on_history_requested: None,
            on_begin_pane_drag: None,
            on_tear_out_pane: None,
            on_pop_out_to_tab: None,
            on_toggle_zoom: None,
            on_user_input: None,
            handle_widgets: None,
        }));

        let pane = Self {
            root,
            card,
            gl_area,
            frame,
            scrollbar,
            state,
        };

        ACTIVE_PANES.with(|m| {
            m.borrow_mut().insert(
                pane_id,
                WeakPaneEntry {
                    state: Rc::downgrade(&pane.state),
                    gl_area: pane.gl_area.downgrade(),
                    frame: pane.frame.downgrade(),
                },
            );
        });

        pane.setup_gl();
        pane.setup_scrollbar();
        pane.setup_input();
        pane.setup_timers(pane_id);

        Ok(pane)
    }

    fn downgrade(&self) -> WeakPane {
        WeakPane {
            root: self.root.downgrade(),
            card: self.card.downgrade(),
            gl_area: self.gl_area.downgrade(),
            frame: self.frame.downgrade(),
            scrollbar: self.scrollbar.downgrade(),
            state: Rc::downgrade(&self.state),
        }
    }

    /// Ends a pane that is being closed for good (not moved): hangs up its
    /// shell, frees the scrollback and drops the callbacks that keep the pane
    /// alive. GTK can hold on to a closed window's last widgets, so this doesn't
    /// wait for the pane itself to be dropped.
    pub fn shutdown(&self) {
        let (callbacks, handle, timers) = {
            let mut st = self.state.borrow_mut();
            st.pty.close();
            {
                let mut term = st.terminal.lock_ui();
                term.session = TerminalSession::new(2, 2, 0, st.config.security.clone(), st.config.paste.clone());
                term.pending_events = Vec::new();
            }
            st.cached_snapshot = RenderSnapshot::default();
            st.snapshot_valid = false;
            (
                (
                    st.on_meta_changed.take(),
                    st.on_hud.take(),
                    st.on_close_requested.take(),
                    st.on_focus_requested.take(),
                    st.on_hover_link.take(),
                    st.on_paste_guard.take(),
                    st.on_history_requested.take(),
                    (
                        st.on_begin_pane_drag.take(),
                        st.on_tear_out_pane.take(),
                        st.on_pop_out_to_tab.take(),
                        st.on_toggle_zoom.take(),
                        st.on_user_input.take(),
                    ),
                ),
                st.handle_widgets.take(),
                [
                    st.bell_source.take(),
                    st.scrollbar_hide_source.take(),
                    st.drag_autoscroll.take(),
                ],
            )
        };
        for src in timers.into_iter().flatten() {
            src.remove();
        }
        // Dropped outside the borrow: these hold other panes and widgets.
        drop(callbacks);
        if let Some(hw) = handle {
            self.root.remove_overlay(&hw.revealer);
        }
        // The rest goes once the closing tab has let go of its widgets.
        glib::idle_add_local_once(trim_glibc_heap);
    }

    pub fn set_callbacks<M, H, C, F, L, P>(
        &self,
        on_meta_changed: M,
        on_hud: H,
        on_close_requested: C,
        on_focus_requested: F,
        on_hover_link: L,
        on_paste_guard: P,
    ) where
        M: Fn(TabMeta) + 'static,
        H: Fn(String) + 'static,
        C: Fn() + 'static,
        F: Fn() + 'static,
        L: Fn(Option<(String, bool)>, f64) + 'static,
        P: Fn(String, PasteSafetyReport, String) + 'static,
    {
        let (meta, cb) = {
            let mut st = self.state.borrow_mut();
            let meta_cb: Rc<dyn Fn(TabMeta)> = Rc::new(on_meta_changed);
            st.on_meta_changed = Some(Rc::clone(&meta_cb));
            st.on_hud = Some(Rc::new(on_hud));
            st.on_close_requested = Some(Rc::new(on_close_requested));
            st.on_focus_requested = Some(Rc::new(on_focus_requested));
            st.on_hover_link = Some(Rc::new(on_hover_link));
            st.on_paste_guard = Some(Rc::new(on_paste_guard));
            (build_tab_meta(&st), meta_cb)
        };
        cb(meta);
    }

    pub fn set_on_history_requested<F: Fn() + 'static>(&self, cb: F) {
        self.state.borrow_mut().on_history_requested = Some(Rc::new(cb));
    }

    pub fn set_on_user_input(&self, cb: Option<Rc<dyn Fn(&[u8])>>) {
        self.state.borrow_mut().on_user_input = cb;
    }

    pub fn set_broadcast_style(&self, active: bool) {
        if active {
            self.frame.add_css_class("broadcast");
        } else {
            self.frame.remove_css_class("broadcast");
        }
    }

    pub fn write_raw_input(&self, bytes: &[u8]) {
        {
            let mut st = self.state.borrow_mut();
            let _ = st.pty.write_all(bytes);
            st.terminal.lock_ui().session.scroll_to_bottom();
            st.last_input_at = Instant::now();
            st.cursor_blink_visible = true;
        }
        self.gl_area.queue_render();
    }

    pub fn set_pane_tile_callbacks<B, T, P, Z>(
        &self,
        on_begin_pane_drag: B,
        on_tear_out_pane: T,
        on_pop_out_to_tab: P,
        on_toggle_zoom: Z,
    ) where
        B: Fn() -> Option<(u64, gtk4::gdk::ContentProvider)> + 'static,
        T: Fn() + 'static,
        P: Fn() + 'static,
        Z: Fn() + 'static,
    {
        let mut st = self.state.borrow_mut();
        st.on_begin_pane_drag = Some(Rc::new(on_begin_pane_drag));
        st.on_tear_out_pane = Some(Rc::new(on_tear_out_pane));
        st.on_pop_out_to_tab = Some(Rc::new(on_pop_out_to_tab));
        st.on_toggle_zoom = Some(Rc::new(on_toggle_zoom));
    }

    pub fn set_multi_pane(&self, multi: bool) {
        // The focus ring only tells panes apart: a lone pane doesn't get one.
        if multi {
            self.frame.add_css_class("multi");
        } else {
            self.frame.remove_css_class("multi");
        }
        if multi {
            let needs_create = self.state.borrow().handle_widgets.is_none();
            if !needs_create {
                return;
            }
            let title = build_tab_meta(&self.state.borrow()).title;
            let revealer = gtk4::Revealer::new();
            revealer.set_transition_type(gtk4::RevealerTransitionType::Crossfade);
            revealer.set_transition_duration(120);
            revealer.set_halign(gtk4::Align::Center);
            revealer.set_valign(gtk4::Align::Start);
            revealer.set_margin_top(6);
            revealer.set_reveal_child(false);
            // Hidden, the handle must not take the pointer: the terminal
            // underneath has to see it to reveal the handle.
            revealer.set_can_target(false);
            revealer.connect_reveal_child_notify(|r| r.set_can_target(r.reveals_child()));

            let pill = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            pill.add_css_class("zen-pane-handle");

            let grip = gtk4::Label::new(Some("⠿"));
            grip.add_css_class("zen-pane-handle-grip");

            let title_lbl = gtk4::Label::new(Some(&title));
            title_lbl.add_css_class("zen-pane-handle-title");
            title_lbl.set_max_width_chars(20);
            title_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

            let zoom_btn = gtk4::Button::from_icon_name("view-fullscreen-symbolic");
            zoom_btn.add_css_class("zen-pane-handle-btn");
            zoom_btn.add_css_class("flat");
            zoom_btn.set_focusable(false);
            zoom_btn.set_focus_on_click(false);
            zoom_btn.set_tooltip_text(Some("Zoom Pane"));
            let state_z = Rc::clone(&self.state);
            zoom_btn.connect_clicked(move |_| {
                let (focus_cb, zoom_cb) = {
                    let st = state_z.borrow();
                    (st.on_focus_requested.clone(), st.on_toggle_zoom.clone())
                };
                if let Some(f) = focus_cb {
                    f();
                }
                if let Some(z) = zoom_cb {
                    z();
                }
            });

            let pop_btn = gtk4::Button::from_icon_name("tab-new-symbolic");
            pop_btn.add_css_class("zen-pane-handle-btn");
            pop_btn.add_css_class("flat");
            pop_btn.set_focusable(false);
            pop_btn.set_focus_on_click(false);
            pop_btn.set_tooltip_text(Some("Pop Out to New Tab"));
            let state_p = Rc::clone(&self.state);
            pop_btn.connect_clicked(move |_| {
                let cb = state_p.borrow().on_pop_out_to_tab.clone();
                if let Some(c) = cb {
                    c();
                }
            });

            let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
            close_btn.add_css_class("zen-pane-handle-btn");
            close_btn.add_css_class("flat");
            close_btn.set_focusable(false);
            close_btn.set_focus_on_click(false);
            close_btn.set_tooltip_text(Some("Close Pane"));
            let state_c = Rc::clone(&self.state);
            close_btn.connect_clicked(move |_| {
                let cb = state_c.borrow().on_close_requested.clone();
                if let Some(c) = cb {
                    c();
                }
            });

            pill.append(&grip);
            pill.append(&title_lbl);
            pill.append(&zoom_btn);
            pill.append(&pop_btn);
            pill.append(&close_btn);

            self.attach_pane_drag_source(&pill, false);

            revealer.set_child(Some(&pill));
            {
                let mut st = self.state.borrow_mut();
                st.handle_widgets = Some(PaneHandleWidgets {
                    revealer: revealer.clone(),
                    title_lbl,
                });
            }
            self.root.add_overlay(&revealer);
        } else {
            let old = {
                let mut st = self.state.borrow_mut();
                st.handle_widgets.take()
            };
            if let Some(hw) = old {
                self.root.remove_overlay(&hw.revealer);
            }
        }
    }

    fn attach_pane_drag_source(&self, widget: &impl IsA<gtk4::Widget>, require_modifier: bool) {
        let drag_src = gtk4::DragSource::new();
        drag_src.set_actions(gtk4::gdk::DragAction::MOVE);
        let active_id: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));

        let state_prep = Rc::clone(&self.state);
        let active_prep = Rc::clone(&active_id);
        drag_src.connect_prepare(move |src, _, _| {
            if require_modifier {
                let m = state_prep.borrow().config.terminal.pane_drag_modifier;
                if !pane_drag_modifier_held(src.current_event_state(), m) {
                    return None;
                }
            }
            let cb = state_prep.borrow().on_begin_pane_drag.clone()?;
            let (id, content) = cb()?;
            active_prep.set(Some(id));
            Some(content)
        });

        let card_weak = self.card.downgrade();
        drag_src.connect_drag_begin(move |src, _| {
            let Some(card) = card_weak.upgrade() else {
                return;
            };
            if let Some(thumb) = drag_thumbnail(&card) {
                // Hang the thumbnail below-right of the pointer so the drop
                // preview under the pointer stays visible.
                src.set_icon(Some(&thumb), -DRAG_THUMB_OFFSET, -DRAG_THUMB_OFFSET);
            }
            // Dim the pane being moved (after taking the thumbnail).
            card.add_css_class("drag-source");
        });

        let state_cancel = Rc::clone(&self.state);
        drag_src.connect_drag_cancel(move |src, _, reason| {
            let cb = state_cancel.borrow().on_tear_out_pane.clone();
            cb.is_some_and(|tear_out| drag::released_outside(src, reason, move || tear_out()))
        });

        let active_end = Rc::clone(&active_id);
        let card_end = self.card.downgrade();
        drag_src.connect_drag_end(move |_, _, _| {
            if let Some(card) = card_end.upgrade() {
                card.remove_css_class("drag-source");
            }
            if let Some(id) = active_end.take() {
                drag::cancel_drag(id);
            }
        });

        widget.add_controller(drag_src);
    }

    /// Cell size in logical px.
    pub fn cell_size(&self) -> (f64, f64) {
        let st = self.state.borrow();
        let scale = self.gl_area.scale_factor().max(1) as f64;
        let m = st.fonts.borrow().metrics();
        (m.cell_width as f64 / scale, m.cell_height as f64 / scale)
    }

    /// Smallest size (logical px) a drop may shrink a pane to.
    pub fn min_drop_size(&self) -> (f64, f64) {
        let (cw, ch) = self.cell_size();
        let st = self.state.borrow();
        let pad_x = st.config.terminal.padding_x as f64 * 2.0;
        let pad_y = st.config.terminal.padding_y as f64 * 2.0;
        (MIN_PANE_COLS * cw + pad_x, MIN_PANE_ROWS * ch + pad_y)
    }

    pub fn set_pane_focused(&self, focused: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.is_focused = focused;
            let active = focused && st.window_focused;
            st.terminal.lock_ui().session.set_focused(active);
            if focused {
                st.has_unseen_bell = false;
                st.last_input_at = Instant::now();
                st.cursor_blink_visible = true;
            }
        }
        if focused {
            self.frame.add_css_class("focused");
        } else {
            self.frame.remove_css_class("focused");
        }
        self.gl_area.queue_render();
    }

    pub fn scroll_to_prompt(&self, direction: i32) -> bool {
        let moved = self
            .state
            .borrow()
            .terminal
            .lock_ui()
            .session
            .scroll_to_prompt(direction);
        if moved {
            self.wake_scrollbar();
            self.gl_area.queue_render();
            self.scrollbar.queue_draw();
        }
        moved
    }

    pub fn search(&self, query: &SearchQuery) -> Result<Vec<SearchMatch>, String> {
        self.state
            .borrow()
            .terminal
            .lock_ui()
            .session
            .search(query)
            .map_err(|e| e.to_string())
    }

    pub fn set_search_highlights(&self, matches: Vec<SearchMatch>, current: Option<usize>) {
        {
            let mut st = self.state.borrow_mut();
            let jump_offset = current.and_then(|idx| matches.get(idx)).map(|m| {
                let history_size = st.terminal.lock_ui().session.history_size() as i32;
                let target_row = 3i32;
                (target_row - m.line).clamp(0, history_size) as usize
            });
            st.search_matches = matches;
            st.current_search_idx = current;
            st.search_gen = st.search_gen.wrapping_add(1);
            if let Some(off) = jump_offset {
                st.terminal.lock_ui().session.scroll_to_offset(off);
            }
        }
        self.gl_area.queue_render();
        self.scrollbar.queue_draw();
    }

    pub fn selected_text(&self) -> Option<String> {
        self.state.borrow().terminal.lock_ui().session.selected_text()
    }

    pub fn find_quick_select_matches(&self) -> Vec<QuickSelectMatch> {
        self.state
            .borrow()
            .terminal
            .lock_ui()
            .session
            .find_quick_select_matches()
    }

    pub fn set_quick_select(&self, state: Option<(Vec<QuickSelectMatch>, String)>) {
        self.state.borrow_mut().quick_select = state;
        self.gl_area.queue_render();
    }

    pub fn write_paste_text(&self, text: &str) {
        let (payload, cb) = {
            let mut st = self.state.borrow_mut();
            let payload = {
                let mut term = st.terminal.lock_ui();
                let p = term.session.format_paste_for_pty(text);
                term.session.scroll_to_bottom();
                p
            };
            let _ = st.pty.write_all(&payload);
            st.last_input_at = Instant::now();
            st.cursor_blink_visible = true;
            (payload, st.on_user_input.clone())
        };
        self.gl_area.queue_render();
        if let Some(cb) = cb {
            cb(&payload);
        }
    }

    /// The command typed so far, when the cursor is at its end.
    pub fn typed_command(&self) -> Option<String> {
        let st = self.state.borrow();
        if st.pty.is_password_prompt() {
            return None;
        }
        let term = st.terminal.lock_ui();
        term.session.current_prompt_input().map(|(_, _, typed)| typed)
    }

    /// Puts `command` at the prompt in place of what is typed there.
    pub fn replace_typed_command(&self, command: &str) {
        let typed = self.state.borrow().terminal.lock_ui().session.has_prompt_input();
        if typed {
            // Ctrl+E, Ctrl+U: to the end of the line, then delete it.
            write_user_bytes(&self.state, &self.gl_area.downgrade(), b"\x05\x15");
        }
        self.write_paste_text(command);
    }

    /// Commands matching `query`, ranked for this pane's prompt.
    pub fn search_history(&self, query: &str, cwd_only: bool, limit: usize) -> Vec<HistorySearchHit> {
        let cwd = self.cwd();
        let mut st = self.state.borrow_mut();
        st.find_repo_root();
        let ctx = HistoryContext {
            cwd: cwd.as_deref().and_then(|p| p.to_str()),
            ..st.history_context()
        };
        let hits = st.history.borrow_mut().search_fuzzy(query, ctx, cwd_only, limit);
        hits
    }

    pub fn send_text_as_keystrokes(&self, text: &str) {
        let mut st = self.state.borrow_mut();
        {
            let mut term = st.terminal.lock_ui();
            for ch in text.chars() {
                let key = match ch {
                    '\r' | '\n' => TermKey::Enter,
                    '\t' => TermKey::Tab,
                    c => TermKey::Char(c),
                };
                if let Some(bytes) = term.session.encode_key(key, Modifiers::default()) {
                    let _ = st.pty.write_all(&bytes);
                }
            }
            term.session.scroll_to_bottom();
        }
        st.last_input_at = Instant::now();
        st.cursor_blink_visible = true;
        self.gl_area.queue_render();
    }

    pub fn debug_stats(&self) -> (bool, bool, (i32, i32), u64, String) {
        let st = self.state.borrow();
        let text = st.terminal.lock_ui().session.copy_all_scrollback();
        (
            self.gl_area.has_focus(),
            st.renderer.is_some(),
            st.fb_size,
            st.render_count,
            text,
        )
    }

    pub fn current_ghost_text(&self) -> Option<String> {
        self.state
            .borrow()
            .ghost_suggestion
            .as_ref()
            .map(|(_, _, s)| s.clone())
    }

    pub fn context_target_name(&self) -> String {
        let st = self.state.borrow();
        if let Some(c) = &st.proc_ctx.container {
            return format!("container {c}");
        }
        if let Some(ssh) = &st.proc_ctx.ssh_target {
            return ssh.clone();
        }
        if st.proc_ctx.is_root {
            return "root shell".to_string();
        }
        st.cwd
            .as_deref()
            .map(format_cwd_basename)
            .unwrap_or_else(|| "terminal".to_string())
    }

    pub fn current_meta(&self) -> TabMeta {
        let st = self.state.borrow();
        build_tab_meta(&st)
    }

    pub fn cwd(&self) -> Option<PathBuf> {
        let st = self.state.borrow();
        st.cwd.clone().or_else(|| {
            std::fs::read_link(format!("/proc/{}/cwd", st.pty.child_pid())).ok()
        })
    }

    pub fn custom_title(&self) -> Option<String> {
        self.state.borrow().custom_title.clone()
    }

    pub fn program_override(&self) -> Option<(PathBuf, Vec<String>)> {
        self.state.borrow().program_override.clone()
    }

    pub fn set_custom_title(&self, title: Option<String>) {
        let meta = {
            let mut st = self.state.borrow_mut();
            st.custom_title = title.and_then(|t| {
                let trimmed = t.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            });
            build_tab_meta(&st)
        };
        self.emit_meta(meta);
    }

    pub fn apply_config_and_theme(&self, config: Config, is_dark: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.config = config.clone();
            st.is_dark = is_dark;
            st.snapshot_valid = false;
            {
                let mut term = st.terminal.lock_ui();
                term.session
                    .update_configs(config.security.clone(), config.paste.clone());
                term.session.set_command_duration_threshold(Duration::from_secs(
                    config.terminal.command_duration_threshold_secs,
                ));
            }
            if !config.terminal.inline_suggestions {
                st.ghost_suggestion = None;
            }
            let scale = self.gl_area.scale_factor() as f64;
            sync_fonts(&mut st, scale);
        }
        self.gl_area.queue_render();
        self.scrollbar.queue_draw();
    }

    pub fn set_window_focused(&self, focused: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.window_focused = focused;
            let active = focused && st.is_focused;
            st.terminal.lock_ui().session.set_focused(active);
            if focused {
                st.has_unseen_bell = false;
                st.last_input_at = Instant::now();
                st.cursor_blink_visible = true;
            }
        }
        self.gl_area.queue_render();
    }

    pub fn grab_terminal_focus(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.has_unseen_bell = false;
            st.last_exit_code = None;
            st.last_input_at = Instant::now();
            st.cursor_blink_visible = true;
        }
        self.gl_area.grab_focus();
        self.gl_area.queue_render();
    }

    pub fn copy_selection(&self) {
        let text = self.state.borrow().terminal.lock_ui().session.selected_text();
        if let Some(text) = text {
            if !text.is_empty() {
                if let Some(display) = gtk4::gdk::Display::default() {
                    display.clipboard().set_text(&text);
                }
                self.notify_hud("Copied selection".to_string());
            }
        }
    }

    fn set_clipboard(text: &str) {
        if let Some(display) = gtk4::gdk::Display::default() {
            display.clipboard().set_text(text);
        }
    }

    fn lines_label(n: usize) -> String {
        if n == 1 { "1 line".to_string() } else { format!("{n} lines") }
    }

    /// Copies the most recent command's output (needs shell integration).
    pub fn copy_last_output(&self) {
        let out = self.state.borrow().terminal.lock_ui().session.last_output_text();
        match out {
            Some((text, n)) => {
                Self::set_clipboard(&text);
                self.notify_hud(format!("Copied command and output ({})", Self::lines_label(n)));
            }
            None => self.notify_hud("No command output to copy".to_string()),
        }
    }

    /// Selects the most recent command's output and scrolls to its start.
    pub fn select_last_output(&self) {
        let n = self.state.borrow().terminal.lock_ui().session.select_last_output();
        match n {
            Some(n) => {
                self.notify_hud(format!("Selected command and output ({})", Self::lines_label(n)));
                self.wake_scrollbar();
                self.scrollbar.queue_draw();
                self.gl_area.queue_render();
            }
            None => self.notify_hud("No command output to select".to_string()),
        }
    }

    /// Copies the output of the command under the last right-click.
    pub fn copy_context_output(&self) {
        let Some(row) = self.state.borrow_mut().context_row.take() else {
            return self.copy_last_output();
        };
        let out = self.state.borrow().terminal.lock_ui().session.output_text_at(row);
        if let Some((text, n)) = out {
            Self::set_clipboard(&text);
            self.notify_hud(format!("Copied command and output ({})", Self::lines_label(n)));
        }
    }

    /// Selects the output of the command under the last right-click.
    pub fn select_context_output(&self) {
        let Some(row) = self.state.borrow_mut().context_row.take() else {
            return self.select_last_output();
        };
        let n = self.state.borrow().terminal.lock_ui().session.select_output_at(row);
        if let Some(n) = n {
            self.notify_hud(format!("Selected command and output ({})", Self::lines_label(n)));
            self.gl_area.queue_render();
        }
    }

    /// Moves the dragged selection's end to the pointer, after the view
    /// scrolled under it (wheel or edge autoscroll).
    fn follow_drag_pointer(&self) {
        let Some((x, y)) = self.state.borrow().drag_select_pos else {
            return;
        };
        if let Some((col, row)) = self.pixel_to_cell(x, y) {
            self.state.borrow().terminal.lock_ui().session.update_selection(col, row);
        }
    }

    /// Lines per tick to autoscroll for a selection drag at height `y`:
    /// negative scrolls towards the bottom, 0 when away from the edges.
    fn drag_autoscroll_speed(&self, y: f64) -> i32 {
        const EDGE: f64 = 14.0;
        let h = self.gl_area.height() as f64;
        let over = if y < EDGE {
            EDGE - y
        } else if y > h - EDGE {
            -(y - (h - EDGE))
        } else {
            return 0;
        };
        // Faster the further past the edge, capped.
        let lines = (1.0 + over.abs() / 24.0).min(12.0) as i32;
        lines * over.signum() as i32
    }

    fn update_drag_autoscroll(&self) {
        let Some((_, y)) = self.state.borrow().drag_select_pos else {
            return self.stop_drag_autoscroll();
        };
        if self.drag_autoscroll_speed(y) == 0 {
            return self.stop_drag_autoscroll();
        }
        if self.state.borrow().drag_autoscroll.is_some() {
            return;
        }
        let weak = self.downgrade();
        let src = glib::timeout_add_local(Duration::from_millis(40), move || {
            let Some(pane) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let speed = match pane.state.borrow().drag_select_pos {
                Some((_, y)) => pane.drag_autoscroll_speed(y),
                None => 0,
            };
            if speed == 0 {
                pane.state.borrow_mut().drag_autoscroll = None;
                return glib::ControlFlow::Break;
            }
            let moved = {
                let st = pane.state.borrow();
                let mut term = st.terminal.lock_ui();
                let before = term.session.display_offset();
                term.session.scroll_display(speed);
                term.session.display_offset() != before
            };
            if moved {
                pane.follow_drag_pointer();
                pane.wake_scrollbar();
                pane.scrollbar.queue_draw();
                pane.gl_area.queue_render();
            }
            glib::ControlFlow::Continue
        });
        self.state.borrow_mut().drag_autoscroll = Some(src);
    }

    fn stop_drag_autoscroll(&self) {
        if let Some(src) = self.state.borrow_mut().drag_autoscroll.take() {
            src.remove();
        }
    }

    pub fn copy_all_scrollback(&self) {
        let text = self
            .state
            .borrow()
            .terminal
            .lock_ui()
            .session
            .copy_all_scrollback();
        if let Some(display) = gtk4::gdk::Display::default() {
            display.clipboard().set_text(&text);
        }
        self.notify_hud("Copied scrollback".to_string());
    }

    pub fn paste_clipboard(&self) {
        let Some(display) = gtk4::gdk::Display::default() else {
            return;
        };
        let state_rc = Rc::clone(&self.state);
        let pane_clone = self.clone();
        display
            .clipboard()
            .read_text_async(gtk4::gio::Cancellable::NONE, move |res| {
                let Ok(Some(text)) = res else { return };
                let report = state_rc
                    .borrow()
                    .terminal
                    .lock_ui()
                    .session
                    .inspect_paste(&text);
                if report.requires_confirmation {
                    let target = pane_clone.context_target_name();
                    let cb = state_rc.borrow().on_paste_guard.clone();
                    if let Some(cb) = cb {
                        cb(text.to_string(), report, target);
                        return;
                    }
                }
                pane_clone.write_paste_text(&text);
            });
    }

    pub fn select_all(&self) {
        self.state.borrow().terminal.lock_ui().session.select_all();
        self.gl_area.queue_render();
    }

    pub fn clear_scrollback(&self) {
        self.state.borrow().terminal.lock_ui().session.clear_scrollback();
        trim_glibc_heap();
        self.gl_area.queue_render();
        self.scrollbar.queue_draw();
    }

    pub fn adjust_font_size(&self, delta: f32) {
        let new_size = {
            let mut st = self.state.borrow_mut();
            st.config.font.size = (st.config.font.size + delta).clamp(8.0, 32.0);
            let scale = self.gl_area.scale_factor() as f64;
            sync_fonts(&mut st, scale);
            st.config.font.size
        };
        self.gl_area.queue_render();
        self.notify_hud(format!("Font size: {:.0} pt", new_size));
    }

    pub fn reset_font_size(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.config.font.size = 14.0;
            let scale = self.gl_area.scale_factor() as f64;
            sync_fonts(&mut st, scale);
        }
        self.gl_area.queue_render();
        self.notify_hud("Font size: 14 pt".to_string());
    }

    fn emit_meta(&self, meta: TabMeta) {
        let cb = self.state.borrow().on_meta_changed.clone();
        if let Some(cb) = cb {
            cb(meta);
        }
    }

    fn notify_hud(&self, msg: String) {
        let cb = self.state.borrow().on_hud.clone();
        if let Some(cb) = cb {
            cb(msg);
        }
    }

    fn setup_gl(&self) {
        let state_rc = Rc::clone(&self.state);
        self.gl_area.connect_realize(move |area| {
            area.make_current();
            if let Some(err) = area.error() {
                eprintln!("[zenterm] GLArea realize error: {err}");
                return;
            }
            let gl = unsafe { create_glow_context() };
            let renderer = match unsafe { TerminalRenderer::new(&gl) } {
                Ok(r) => Some(r),
                Err(e) => {
                    eprintln!("[zenterm] GL renderer init failed: {e}");
                    None
                }
            };
            let mut st = state_rc.borrow_mut();
            st.gl = Some(gl);
            st.renderer = renderer;
            drop(st);
            area.queue_render();
        });

        let state_rc = Rc::clone(&self.state);
        self.gl_area.connect_resize(move |area, w, h| {
            state_rc.borrow_mut().fb_size = (w, h);
            area.queue_render();
        });

        let weak = self.downgrade();
        self.gl_area.connect_map(move |_| {
            let Some(p) = weak.upgrade() else {
                return;
            };
            glib::idle_add_local_once(move || {
                // Every pane of a tab maps when the tab is shown or its
                // layout is rebuilt; only the tab's active pane takes focus.
                let active = p.state.borrow().is_focused;
                if active && p.gl_area.is_mapped() {
                    p.grab_terminal_focus();
                }
            });
        });

        let state_rc = Rc::clone(&self.state);
        self.gl_area.connect_unrealize(move |area| {
            area.make_current();
            let mut st = state_rc.borrow_mut();
            if let (Some(renderer), Some(gl)) = (st.renderer.take(), st.gl.take()) {
                unsafe { renderer.destroy(&gl) };
            }
        });

        let state_rc = Rc::clone(&self.state);
        let scrollbar_weak = self.scrollbar.downgrade();
        let weak = self.downgrade();
        self.gl_area.connect_render(move |area, _ctx| {
            let mut st = state_rc.borrow_mut();
            let scale = area.scale_factor().max(1) as f64;

            let (fb_w, fb_h) = if st.fb_size.0 > 0 && st.fb_size.1 > 0 {
                st.fb_size
            } else {
                let mut vp = [0i32; 4];
                if let Some(gl) = &st.gl {
                    unsafe {
                        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut vp);
                    }
                }
                if vp[2] > 0 && vp[3] > 0 {
                    (vp[2], vp[3])
                } else {
                    (
                        (area.width() as f64 * scale).round() as i32,
                        (area.height() as f64 * scale).round() as i32,
                    )
                }
            };

            sync_fonts(&mut st, scale);

            let metrics = st.fonts.borrow().metrics();
            let pad_x = (st.config.terminal.padding_x as f64 * scale).round() as i32 * 2;
            let pad_y = (st.config.terminal.padding_y as f64 * scale).round() as i32 * 2;
            let new_cols = ((fb_w - pad_x).max(metrics.cell_width as i32 * 2)
                / metrics.cell_width as i32)
                .max(2) as u16;
            let new_rows = ((fb_h - pad_y).max(metrics.cell_height as i32 * 2)
                / metrics.cell_height as i32)
                .max(2) as u16;

            let theme = ThemePalette::for_mode(st.is_dark, &st.config.appearance);
            let mut snap = std::mem::take(&mut st.cached_snapshot);
            let mut snapped = false;
            {
                let mut term = st.terminal.lock_ui();
                if new_cols as usize != term.session.cols() || new_rows as usize != term.session.rows() {
                    term.session.resize(new_cols, new_rows);
                    let _ = st.pty.resize(new_cols, new_rows);
                }

                let needs_snap = !st.snapshot_valid
                    || term.session.is_dirty()
                    || st.snapshot_theme_dark != st.is_dark
                    || st.snapshot_search_gen != st.search_gen;
                if needs_snap {
                    term.session.snapshot_into(
                        &mut snap,
                        &theme,
                        (!st.search_matches.is_empty()).then_some(st.search_matches.as_slice()),
                        st.current_search_idx,
                    );
                    term.session.clear_dirty();
                    snapped = true;
                }
            }
            if snapped {
                st.snapshot_valid = true;
                st.snapshot_theme_dark = st.is_dark;
                st.snapshot_search_gen = st.search_gen;
            }
            st.cached_snapshot = snap;

            // The text moved or changed under a resting pointer.
            if let (true, Some((x, y))) = (snapped, st.pointer) {
                let link = st.link_at(area, x, y);
                if link != st.hovered_link {
                    st.hovered_link = link;
                    let weak = weak.clone();
                    glib::idle_add_local_once(move || {
                        if let Some(pane) = weak.upgrade() {
                            pane.show_hovered_link();
                        }
                    });
                }
            }

            let hovered = st.hovered_link.clone();
            let qs_owned = st.quick_select.clone();
            let ghost_owned = st.ghost_suggestion.clone();
            let render_state = PaneRenderState {
                is_focused: st.is_focused,
                window_focused: st.window_focused,
                cursor_blink_visible: st.cursor_blink_visible,
                cursor_style_override: st.config.terminal.cursor_style,
                inactive_dim: st.config.panes.inactive_dim,
                padding_x: st.config.terminal.padding_x,
                padding_y: st.config.terminal.padding_y,
                hovered_link: hovered.as_ref(),
                ctrl_held: st.ctrl_held,
                quick_select: qs_owned
                    .as_ref()
                    .map(|(m, p)| (m.as_slice(), p.as_str())),
                ghost_text: ghost_owned
                    .as_ref()
                    .map(|(r, c, s)| (*r, *c, s.as_str())),
            };

            let PaneState {
                ref gl,
                ref mut renderer,
                ref fonts,
                ref cached_snapshot,
                ..
            } = *st;
            let rendered = if let (Some(gl), Some(renderer)) = (gl.as_ref(), renderer.as_mut()) {
                let mut fonts = fonts.borrow_mut();
                unsafe {
                    renderer.render(
                        gl,
                        &mut fonts,
                        cached_snapshot,
                        (fb_w, fb_h),
                        scale,
                        &theme,
                        render_state,
                    );
                }
                true
            } else {
                false
            };
            if rendered {
                st.render_count = st.render_count.saturating_add(1);
            }

            if let Some(sb) = scrollbar_weak.upgrade() {
                sb.queue_draw();
            }

            glib::Propagation::Stop
        });
    }

    fn setup_scrollbar(&self) {
        let state_rc = Rc::clone(&self.state);
        self.scrollbar.set_draw_func(move |_area, cr, w, h| {
            let st = state_rc.borrow();
            let has_ticks = !st.search_matches.is_empty();
            if !st.scrollbar_visible && !st.scrollbar_hovered && !st.scrollbar_dragging && !has_ticks {
                return;
            }
            let theme = ThemePalette::for_mode(st.is_dark, &st.config.appearance);
            let (history, rows, display_offset, top_line, bottom_line, prompt_lines) = {
                let term = st.terminal.lock_ui();
                let history = term.session.history_size();
                if history == 0 && !has_ticks {
                    return;
                }
                let (top_line, bottom_line) = term.session.topmost_and_bottommost();
                let prompt_lines = if st.scrollbar_visible || st.scrollbar_hovered || st.scrollbar_dragging {
                    term.session.active_prompt_lines()
                } else {
                    Vec::new()
                };
                (
                    history,
                    term.session.rows(),
                    term.session.display_offset(),
                    top_line,
                    bottom_line,
                    prompt_lines,
                )
            };
            let span = (bottom_line - top_line + 1).max(1) as f64;

            // Prompt & failed-command tick marks
            if !prompt_lines.is_empty() {
                for (pline, exit_code) in prompt_lines {
                    let y = ((pline - top_line) as f64 / span) * (h as f64 - 8.0) + 4.0;
                    if matches!(exit_code, Some(c) if c != 0) {
                        let [r, g, b] = theme.error.dot.to_f32_array();
                        cr.set_source_rgba(r as f64, g as f64, b as f64, 0.85);
                        cr.rectangle(w as f64 - 10.0, y, 7.0, 2.0);
                    } else {
                        let [r, g, b, a] = theme.scroll_mark_prompt.to_f32_array();
                        cr.set_source_rgba(r as f64, g as f64, b as f64, a as f64);
                        cr.rectangle(w as f64 - 8.0, y, 5.0, 1.5);
                    }
                    let _ = cr.fill();
                }
            }

            // Search match tick marks
            if !st.search_matches.is_empty() {
                let [r, g, b] = theme.scroll_mark_match.to_f32_array();
                cr.set_source_rgba(r as f64, g as f64, b as f64, 0.90);
                for m in &st.search_matches {
                    let y = ((m.line - top_line) as f64 / span) * (h as f64 - 8.0) + 4.0;
                    cr.rectangle(w as f64 - 11.0, y, 8.0, 2.0);
                    let _ = cr.fill();
                }
            }

            if history == 0 {
                return;
            }
            let total = (history + rows) as f64;
            let visible = rows as f64;
            let thumb_h = ((visible / total) * h as f64).max(32.0).min(h as f64 - 8.0);
            let max_y = (h as f64 - 8.0 - thumb_h).max(0.0);
            let frac = 1.0 - (display_offset as f64 / history as f64);
            let thumb_y = 4.0 + frac * max_y;

            let thumb_w = if st.scrollbar_hovered || st.scrollbar_dragging {
                8.0
            } else {
                4.0
            };
            let thumb_x = w as f64 - 3.0 - thumb_w;
            let col = if st.scrollbar_dragging {
                theme.scroll_thumb_drag
            } else if st.scrollbar_hovered {
                theme.scroll_thumb_hover
            } else {
                theme.scroll_thumb_idle
            };
            let [r, g, b, a] = col.to_f32_array();
            cr.set_source_rgba(r as f64, g as f64, b as f64, a as f64);
            rounded_rect(cr, thumb_x, thumb_y, thumb_w, thumb_h, thumb_w / 2.0);
            let _ = cr.fill();
        });

        let motion = gtk4::EventControllerMotion::new();
        let state_rc = Rc::clone(&self.state);
        let sb_weak = self.scrollbar.downgrade();
        motion.connect_enter(move |_, _, _| {
            let mut st = state_rc.borrow_mut();
            st.scrollbar_hovered = true;
            st.scrollbar_visible = true;
            if let Some(sb) = sb_weak.upgrade() {
                sb.queue_draw();
            }
        });
        let state_rc = Rc::clone(&self.state);
        let sb_weak = self.scrollbar.downgrade();
        motion.connect_leave(move |_| {
            let mut st = state_rc.borrow_mut();
            st.scrollbar_hovered = false;
            if let Some(sb) = sb_weak.upgrade() {
                sb.queue_draw();
            }
        });
        self.scrollbar.add_controller(motion);

        let drag = gtk4::GestureDrag::new();
        let state_rc = Rc::clone(&self.state);
        let gl_weak = self.gl_area.downgrade();
        let sb_weak = self.scrollbar.downgrade();
        drag.connect_drag_update(move |gesture, _dx, dy| {
            let Some((_, start_y)) = gesture.start_point() else {
                return;
            };
            let h = sb_weak.upgrade().map(|s| s.height() as f64).unwrap_or(1.0).max(1.0);
            let y = (start_y + dy).clamp(0.0, h);
            let frac = 1.0 - (y / h);
            let mut st = state_rc.borrow_mut();
            st.scrollbar_dragging = true;
            {
                let mut term = st.terminal.lock_ui();
                let hist = term.session.history_size();
                let target = (frac * hist as f64).round() as usize;
                term.session.scroll_to_offset(target);
            }
            if let Some(gl) = gl_weak.upgrade() {
                gl.queue_render();
            }
        });
        let state_rc = Rc::clone(&self.state);
        drag.connect_drag_end(move |_, _, _| {
            state_rc.borrow_mut().scrollbar_dragging = false;
        });
        self.scrollbar.add_controller(drag);
    }

    fn setup_input(&self) {
        // IME context + focus lifecycle
        let im = gtk4::IMMulticontext::new();
        // The IM context and the widget hold each other while this is set.
        let im_realize = im.clone();
        self.gl_area
            .connect_realize(move |area| im_realize.set_client_widget(Some(area)));
        let im_unrealize = im.clone();
        self.gl_area
            .connect_unrealize(move |_| im_unrealize.set_client_widget(gtk4::Widget::NONE));
        let state_rc = Rc::clone(&self.state);
        let gl_weak = self.gl_area.downgrade();
        im.connect_commit(move |_, text| {
            let bytes = text.as_bytes();
            write_user_bytes(&state_rc, &gl_weak, bytes);
        });

        let focus_ctrl = gtk4::EventControllerFocus::new();
        let im_enter = im.clone();
        let state_rc = Rc::clone(&self.state);
        let gl_weak = self.gl_area.downgrade();
        focus_ctrl.connect_enter(move |_| {
            im_enter.focus_in();
            let focus_cb = {
                let mut st = state_rc.borrow_mut();
                st.is_focused = true;
                st.last_input_at = Instant::now();
                st.cursor_blink_visible = true;
                st.on_focus_requested.clone()
            };
            // Keep the tab's active pane in step with keyboard focus,
            // however the focus got here.
            if let Some(cb) = focus_cb {
                cb();
            }
            if let Some(gl) = gl_weak.upgrade() {
                gl.queue_render();
            }
        });
        let im_leave = im.clone();
        focus_ctrl.connect_leave(move |_| {
            im_leave.focus_out();
        });
        self.gl_area.add_controller(focus_ctrl);

        let key_ctrl = gtk4::EventControllerKey::new();
        key_ctrl.set_im_context(Some(&im));

        let state_rc = Rc::clone(&self.state);
        let gl_weak = self.gl_area.downgrade();
        key_ctrl.connect_key_pressed(move |_, keyval, _keycode, state| {
            let mods = Modifiers {
                shift: state.contains(gtk4::gdk::ModifierType::SHIFT_MASK),
                ctrl: state.contains(gtk4::gdk::ModifierType::CONTROL_MASK),
                alt: state.contains(gtk4::gdk::ModifierType::ALT_MASK),
            };

            if mods.ctrl && mods.shift {
                return glib::Propagation::Proceed;
            }
            if mods.alt
                && matches!(
                    keyval,
                    gtk4::gdk::Key::Left
                        | gtk4::gdk::Key::Right
                        | gtk4::gdk::Key::Up
                        | gtk4::gdk::Key::Down
                )
            {
                return glib::Propagation::Proceed;
            }
            if mods.ctrl && !mods.alt {
                if let Some(ch) = keyval.to_unicode() {
                    if ch.is_ascii_digit() {
                        return glib::Propagation::Proceed;
                    }
                }
                if matches!(
                    keyval,
                    gtk4::gdk::Key::Page_Up
                        | gtk4::gdk::Key::Page_Down
                        | gtk4::gdk::Key::plus
                        | gtk4::gdk::Key::equal
                        | gtk4::gdk::Key::minus
                        | gtk4::gdk::Key::comma
                ) {
                    return glib::Propagation::Proceed;
                }
                if matches!(keyval, gtk4::gdk::Key::r | gtk4::gdk::Key::R) {
                    let cb = {
                        let st = state_rc.borrow();
                        if !st.terminal.lock_ui().session.is_alt_screen() {
                            st.on_history_requested.clone()
                        } else {
                            None
                        }
                    };
                    if let Some(cb) = cb {
                        cb();
                        return glib::Propagation::Stop;
                    }
                }
            }

            if !mods.ctrl
                && !mods.alt
                && !mods.shift
                && matches!(keyval, gtk4::gdk::Key::Right | gtk4::gdk::Key::End)
            {
                let taken = state_rc.borrow_mut().ghost_suggestion.take();
                if let Some((_, _, suffix)) = taken {
                    write_user_bytes(&state_rc, &gl_weak, suffix.as_bytes());
                    return glib::Propagation::Stop;
                }
            }

            if (mods.ctrl && !mods.alt && !mods.shift && keyval == gtk4::gdk::Key::Right)
                || (mods.alt
                    && !mods.ctrl
                    && !mods.shift
                    && matches!(keyval, gtk4::gdk::Key::f | gtk4::gdk::Key::F))
            {
                let chunk_opt = {
                    let mut st = state_rc.borrow_mut();
                    st.ghost_suggestion.take().map(|(row, col, suffix)| {
                        let chunk = first_word_suffix(&suffix).to_string();
                        let rest = &suffix[chunk.len()..];
                        if !rest.is_empty() {
                            st.ghost_suggestion =
                                Some((row, col + zenterm_render::text_cols(&chunk), rest.to_string()));
                        }
                        chunk
                    })
                };
                if let Some(chunk) = chunk_opt {
                    write_user_bytes(&state_rc, &gl_weak, chunk.as_bytes());
                    return glib::Propagation::Stop;
                }
            }

            if let Some(term_key) = gdk_to_term_key(keyval) {
                let encoded = state_rc.borrow().terminal.lock_ui().session.encode_key(term_key, mods);
                if let Some(bytes) = encoded {
                    write_user_bytes(&state_rc, &gl_weak, &bytes);
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });

        self.gl_area.add_controller(key_ctrl);

        // Mouse click & multi-click selection + Ctrl+Click link
        let left_click = gtk4::GestureClick::new();
        left_click.set_button(1);
        let state_rc = Rc::clone(&self.state);
        let gl_weak = self.gl_area.downgrade();
        let weak = self.downgrade();
        left_click.connect_pressed(move |gesture, n_press, x, y| {
            let Some(pane_clone) = weak.upgrade() else {
                return;
            };
            let focus_cb = state_rc.borrow().on_focus_requested.clone();
            if let Some(cb) = focus_cb {
                cb();
            }
            pane_clone.grab_terminal_focus();
            let mods = gesture.current_event_state();
            let drag_mod = state_rc.borrow().config.terminal.pane_drag_modifier;
            if pane_drag_modifier_held(mods, drag_mod) {
                return;
            }
            let ctrl = mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
            let Some((col, row)) = pane_clone.pixel_to_cell(x, y) else {
                return;
            };
            if ctrl && n_press == 1 {
                let uri = state_rc.borrow().terminal.lock_ui().session.hyperlink_at(col, row);
                if let Some(uri) = uri {
                    crate::renderer::open_uri(&uri);
                    return;
                }
            }

            {
                let st = state_rc.borrow();
                let mut term = st.terminal.lock_ui();
                let shift = mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                match n_press {
                    1 if shift => term.session.extend_selection(col, row),
                    2 => term.session.select_word(col, row),
                    3 => term.session.select_line(col, row),
                    // Fourth click: the whole output of the command under it.
                    4 => {
                        if term.session.select_output_at(row).is_none() {
                            term.session.select_line(col, row);
                        }
                    }
                    _ => term.session.start_simple_selection(col, row),
                }
            }
            if let Some(gl) = gl_weak.upgrade() {
                gl.queue_render();
            }
        });
        self.gl_area.add_controller(left_click);

        let drag_sel = gtk4::GestureDrag::new();
        drag_sel.set_button(1);
        let state_rc = Rc::clone(&self.state);
        let gl_weak = self.gl_area.downgrade();
        let weak = self.downgrade();
        drag_sel.connect_drag_update(move |gesture, dx, dy| {
            let drag_mod = state_rc.borrow().config.terminal.pane_drag_modifier;
            if pane_drag_modifier_held(gesture.current_event_state(), drag_mod) {
                return;
            }
            let Some((sx, sy)) = gesture.start_point() else {
                return;
            };
            let dragging = state_rc.borrow().drag_select_pos.is_some();
            if !dragging && dx.hypot(dy) < DRAG_SELECT_THRESHOLD {
                return;
            }
            let Some(pane_clone) = weak.upgrade() else {
                return;
            };
            state_rc.borrow_mut().drag_select_pos = Some((sx + dx, sy + dy));
            pane_clone.follow_drag_pointer();
            pane_clone.update_drag_autoscroll();
            if let Some(gl) = gl_weak.upgrade() {
                gl.queue_render();
            }
        });
        let weak = self.downgrade();
        drag_sel.connect_drag_end(move |_, _, _| {
            let Some(pane_clone) = weak.upgrade() else {
                return;
            };
            pane_clone.state.borrow_mut().drag_select_pos = None;
            pane_clone.stop_drag_autoscroll();
        });
        let weak = self.downgrade();
        drag_sel.connect_cancel(move |_, _| {
            let Some(pane_clone) = weak.upgrade() else {
                return;
            };
            pane_clone.state.borrow_mut().drag_select_pos = None;
            pane_clone.stop_drag_autoscroll();
        });
        self.gl_area.add_controller(drag_sel);

        // Modifier+drag (Alt by default) anywhere on a pane moves it
        self.attach_pane_drag_source(&self.gl_area, true);

        // Right-click native PopoverMenu
        let right_click = gtk4::GestureClick::new();
        right_click.set_button(3);
        let weak = self.downgrade();
        let state_rc = Rc::clone(&self.state);
        right_click.connect_pressed(move |_, _, x, y| {
            let Some(pane_clone) = weak.upgrade() else {
                return;
            };
            let focus_cb = state_rc.borrow().on_focus_requested.clone();
            if let Some(cb) = focus_cb {
                cb();
            }
            let row = pane_clone.pixel_to_cell(x, y).map(|(_, r)| r);
            let (output_here, last_output) = {
                let st = state_rc.borrow();
                let term = st.terminal.lock_ui();
                (
                    row.and_then(|r| term.session.output_lines_at(r)),
                    term.session.has_last_output(),
                )
            };
            state_rc.borrow_mut().context_row = row.filter(|_| output_here.is_some());
            let menu = gtk4::gio::Menu::new();
            let link = state_rc.borrow().link_at(&pane_clone.gl_area, x, y);
            if let Some(link) = link {
                let sec_link = gtk4::gio::Menu::new();
                for (label, action) in [("Open Link", "win.open-link"), ("Copy Link", "win.copy-link")] {
                    let item = gtk4::gio::MenuItem::new(Some(label), None);
                    item.set_action_and_target_value(Some(action), Some(&link.uri.to_variant()));
                    sec_link.append_item(&item);
                }
                menu.append_section(None, &sec_link);
            }
            let sec1 = gtk4::gio::Menu::new();
            sec1.append(Some("Copy"), Some("win.copy"));
            sec1.append(Some("Paste"), Some("win.paste"));
            sec1.append(Some("Select All"), Some("win.select-all"));
            sec1.append(Some("Copy All Scrollback"), Some("win.copy-all"));
            menu.append_section(None, &sec1);

            let sec_out = gtk4::gio::Menu::new();
            if let Some(n) = output_here {
                let lines = if n == 1 { "1 line".to_string() } else { format!("{n} lines") };
                sec_out.append(Some(&format!("Copy Command and Output ({lines})")), Some("win.copy-output-here"));
                sec_out.append(Some("Select Command and Output"), Some("win.select-output-here"));
            }
            if last_output {
                sec_out.append(Some("Copy Last Command and Output"), Some("win.copy-last-output"));
            }
            if sec_out.n_items() > 0 {
                menu.append_section(None, &sec_out);
            }

            let sec_split = gtk4::gio::Menu::new();
            sec_split.append(Some("Split Right"), Some("win.split-horizontal"));
            sec_split.append(Some("Split Down"), Some("win.split-vertical"));
            // The rest go in a submenu, to keep the menu short.
            let pane_menu = gtk4::gio::Menu::new();
            let pane_view = gtk4::gio::Menu::new();
            pane_view.append(Some("Zoom Pane"), Some("win.toggle-zoom"));
            pane_view.append(Some("Broadcast Input to Tab"), Some("win.toggle-broadcast"));
            pane_menu.append_section(None, &pane_view);
            let pane_out = gtk4::gio::Menu::new();
            pane_out.append(Some("Pop Out to New Tab"), Some("win.break-pane-to-tab"));
            pane_out.append(Some("Pop Out to New Window"), Some("win.break-pane-to-window"));
            pane_menu.append_section(None, &pane_out);
            let pane_layout = gtk4::gio::Menu::new();
            pane_layout.append(Some("Rotate Split"), Some("win.rotate-split"));
            pane_layout.append(Some("Equalise Splits"), Some("win.equalize-splits"));
            pane_layout.append(Some("Unsplit All Panes"), Some("win.unsplit-tab"));
            pane_menu.append_section(None, &pane_layout);
            sec_split.append_submenu(Some("Pane"), &pane_menu);
            menu.append_section(None, &sec_split);

            let sec_tools = gtk4::gio::Menu::new();
            sec_tools.append(Some("Find…"), Some("win.find"));
            sec_tools.append(Some("Command Palette…"), Some("win.command-palette"));
            menu.append_section(None, &sec_tools);

            let sec2 = gtk4::gio::Menu::new();
            sec2.append(Some("Clear Scrollback"), Some("win.clear-scrollback"));
            sec2.append(Some("Close Pane"), Some("win.close-tab"));
            menu.append_section(None, &sec2);

            crate::overlays::show_context_menu(&pane_clone.gl_area, &menu, x, y);
        });
        self.gl_area.add_controller(right_click);

        // Motion for cursor & link hover
        let motion = gtk4::EventControllerMotion::new();
        let weak = self.downgrade();
        motion.connect_motion(move |ctrl, x, y| {
            if let Some(pane) = weak.upgrade() {
                let mods = ctrl.current_event_state();
                pane.update_hover(Some((x, y)), mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK));
            }
        });
        let weak = self.downgrade();
        motion.connect_leave(move |_| {
            if let Some(pane) = weak.upgrade() {
                pane.update_hover(None, false);
            }
        });
        self.gl_area.add_controller(motion);

        // The pane's handle shows while the pointer is near the top. The whole
        // pane decides: the terminal is left as soon as the handle appears
        // under the pointer, which would hide it again.
        let near_top = gtk4::EventControllerMotion::new();
        near_top.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let handle = |state: &Rc<RefCell<PaneState>>| {
            let st = state.borrow();
            st.handle_widgets.as_ref().map(|hw| hw.revealer.clone())
        };
        let state_rc = Rc::clone(&self.state);
        near_top.connect_motion(move |_, _, y| {
            if let Some(rev) = handle(&state_rc) {
                let reach = rev.height() + 2 * rev.margin_top();
                rev.set_reveal_child(y <= f64::from(reach.max(34)));
            }
        });
        let state_rc = Rc::clone(&self.state);
        near_top.connect_leave(move |_| {
            if let Some(rev) = handle(&state_rc) {
                rev.set_reveal_child(false);
            }
        });
        self.root.add_controller(near_top);

        // Mouse wheel scrollback
        let scroll = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::VERTICAL);
        let weak = self.downgrade();
        scroll.connect_scroll(move |_, _dx, dy| {
            let Some(pane_clone) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let lines = (-dy * 3.0).round() as i32;
            if lines != 0 {
                pane_clone.state.borrow().terminal.lock_ui().session.scroll_display(lines);
                // Scrolling mid-drag keeps the selection following the pointer.
                pane_clone.follow_drag_pointer();
                pane_clone.wake_scrollbar();
                pane_clone.gl_area.queue_render();
                pane_clone.scrollbar.queue_draw();
            }
            glib::Propagation::Stop
        });
        self.gl_area.add_controller(scroll);
    }

    fn pixel_to_cell(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        self.state.borrow().pixel_to_cell(&self.gl_area, x, y)
    }

    /// Finds the link under the pointer again; `pointer` is `None` once it has
    /// left the terminal.
    fn update_hover(&self, pointer: Option<(f64, f64)>, ctrl_held: bool) {
        let changed = {
            let mut st = self.state.borrow_mut();
            let link = pointer.and_then(|(x, y)| st.link_at(&self.gl_area, x, y));
            let changed = st.hovered_link != link || st.ctrl_held != ctrl_held || st.pointer.is_none();
            st.pointer = pointer;
            st.hovered_link = link;
            st.ctrl_held = ctrl_held;
            changed
        };
        if changed {
            self.show_hovered_link();
            self.gl_area.queue_render();
        }
    }

    /// Ctrl went down or up, which the pointer's own events don't tell while it
    /// rests on a link.
    pub fn set_ctrl_held(&self, held: bool) {
        let pointer = self.state.borrow().pointer;
        if pointer.is_some() {
            self.update_hover(pointer, held);
        }
    }

    /// Sets the pointer's shape and the address label for the hovered link.
    fn show_hovered_link(&self) {
        let (link, ctrl_held, pointer, hover_cb) = {
            let st = self.state.borrow();
            let uri = st.hovered_link.as_ref().map(|link| link.uri.clone());
            (uri, st.ctrl_held, st.pointer, st.on_hover_link.clone())
        };
        let shape = if link.is_some() && ctrl_held { "pointer" } else { "text" };
        self.gl_area.set_cursor_from_name(Some(shape));
        if let Some(cb) = hover_cb {
            let rel_x = pointer.map_or(0.5, |(x, _)| x / self.gl_area.width().max(1) as f64);
            cb(link.map(|uri| (uri, ctrl_held)), rel_x);
        }
    }

    fn wake_scrollbar(&self) {
        let mut st = self.state.borrow_mut();
        st.scrollbar_visible = true;
        if let Some(old) = st.scrollbar_hide_source.take() {
            old.remove();
        }
        let state_rc = Rc::clone(&self.state);
        let sb_weak = self.scrollbar.downgrade();
        let src = glib::timeout_add_local_once(Duration::from_millis(900), move || {
            let mut st = state_rc.borrow_mut();
            st.scrollbar_hide_source = None;
            if !st.scrollbar_hovered && !st.scrollbar_dragging {
                st.scrollbar_visible = false;
                if let Some(sb) = sb_weak.upgrade() {
                    sb.queue_draw();
                }
            }
        });
        st.scrollbar_hide_source = Some(src);
    }

    fn setup_timers(&self, pane_id: u64) {
        // Initial drain on idle in case child wrote before registration
        glib::idle_add_local_once(move || {
            drain_pane_by_id(pane_id);
        });

        // Cursor blink and /proc context inspection run from one shared
        // ticker for all panes instead of two timers per pane.
        ensure_pane_ticker();
    }
}

thread_local! {
    static PANE_TICKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One 500 ms timer for every pane: toggles the cursor blink of focused panes
/// and refreshes process/git context (every 1 s for visible panes, every 5 s
/// for panes in background tabs). Stops itself when no panes remain.
fn ensure_pane_ticker() {
    if PANE_TICKER.with(|t| t.replace(true)) {
        return;
    }
    let mut tick: u64 = 0;
    glib::timeout_add_local(Duration::from_millis(500), move || {
        tick = tick.wrapping_add(1);
        let entries: Vec<(Rc<RefCell<PaneState>>, TermArea)> = ACTIVE_PANES.with(|m| {
            m.borrow()
                .values()
                .filter_map(|e| Some((e.state.upgrade()?, e.gl_area.upgrade()?)))
                .collect()
        });
        if entries.is_empty() {
            PANE_TICKER.with(|t| t.set(false));
            return glib::ControlFlow::Break;
        }
        for (state_rc, gl) in entries {
            tick_cursor_blink(&state_rc, &gl);
            let mapped = gl.is_mapped();
            if (mapped && tick % 2 == 0) || tick % 10 == 0 {
                tick_process_context(&state_rc);
            }
        }
        glib::ControlFlow::Continue
    });
}

fn tick_cursor_blink(state_rc: &Rc<RefCell<PaneState>>, gl: &TermArea) {
    let mut st = state_rc.borrow_mut();
    if !st.config.terminal.cursor_blink || !st.is_focused || !st.window_focused {
        return;
    }
    if st.last_input_at.elapsed() > Duration::from_secs(10) {
        if !st.cursor_blink_visible {
            st.cursor_blink_visible = true;
            gl.queue_render();
        }
        return;
    }
    st.cursor_blink_visible = !st.cursor_blink_visible;
    gl.queue_render();
}

fn tick_process_context(state_rc: &Rc<RefCell<PaneState>>) {
    let (meta, cb) = {
        let mut st = state_rc.borrow_mut();
        let fg_pid = st.pty.foreground_pid().unwrap_or(st.pty.child_pid() as i32);
        let mut ctx = inspect_foreground_pid(fg_pid, &st.local_user);
        // The process's own directory isn't readable (e.g. it runs as root):
        // use the last one the shell reported. Otherwise "no branch" means the
        // directory isn't in a repository.
        if ctx.cwd.is_none() {
            ctx.cwd = st.cwd.clone();
            ctx.git_branch = ctx.cwd.as_deref().and_then(zenterm_pty::git_branch_for_path);
        }
        if ctx == st.proc_ctx {
            return;
        }
        if let Some(c) = ctx.cwd.clone() {
            st.cwd = Some(c);
        }
        st.proc_ctx = ctx;
        (build_tab_meta(&st), st.on_meta_changed.clone())
    };
    if let Some(cb) = cb {
        cb(meta);
    }
}

/// Points the pane at the shared font engine for its current settings.
fn sync_fonts(st: &mut PaneState, scale: f64) {
    let up_to_date = st.fonts.borrow().matches(&st.config.font, scale, st.is_dark);
    if !up_to_date {
        st.fonts = FontEngine::shared(st.config.font.clone(), scale, st.is_dark);
    }
}

fn drain_pane_by_id(pane_id: u64) {
    let entry = ACTIVE_PANES.with(|m| {
        let map = m.borrow();
        map.get(&pane_id).and_then(|e| {
            e.state
                .upgrade()
                .map(|st| (st, e.gl_area.clone(), e.frame.clone()))
        })
    });

    let Some((state_rc, gl_weak, frame_weak)) = entry else {
        ACTIVE_PANES.with(|m| {
            m.borrow_mut().remove(&pane_id);
        });
        return;
    };

    let mut bell_ring = false;
    let mut meta_dirty = false;
    let mut pty_replies = Vec::new();
    let mut osc52_clip: Option<String> = None;

    let (events, got_data, closed, last_exec_cmd, inline_prompt) = {
        let st = state_rc.borrow();
        let is_pw = st.pty.is_password_prompt();
        let mut term = st.terminal.lock_ui();
        let events = std::mem::take(&mut term.pending_events);
        let got_data = std::mem::replace(&mut term.got_data, false);
        let closed = term.pty_closed;
        let has_cmd_exec = events
            .iter()
            .any(|e| matches!(e, VtEvent::PromptMark(zenterm_vt::PromptMark::CommandExecuted)));
        let last_exec_cmd = if has_cmd_exec && !is_pw {
            term.session.take_last_executed_command()
        } else {
            None
        };
        let inline_prompt = if got_data && st.config.terminal.inline_suggestions && !is_pw {
            term.session.current_prompt_input()
        } else {
            None
        };
        (events, got_data, closed, last_exec_cmd, inline_prompt)
    };

    {
        let mut st = state_rc.borrow_mut();
        let mut used_exec_cmd = last_exec_cmd;
        for ev in events {
            match ev {
                VtEvent::TitleChanged(t) => {
                    st.app_title = t;
                    meta_dirty = true;
                }
                VtEvent::CwdChanged(p) => {
                    st.proc_ctx.git_branch = zenterm_pty::git_branch_for_path(&p);
                    st.cwd = Some(p);
                    meta_dirty = true;
                }
                VtEvent::PromptMark(mark) => match mark {
                    zenterm_vt::PromptMark::CommandExecuted => {
                        if let Some(cmd) = used_exec_cmd.take() {
                            st.pending_history_cmd = Some((cmd, st.cwd.clone()));
                        }
                        st.ghost_suggestion = None;
                        st.command_started_at = Some(Instant::now());
                        st.last_command_duration = None;
                        meta_dirty = true;
                    }
                    zenterm_vt::PromptMark::CommandFinished { exit_code } => {
                        if let Some((cmd, cmd_cwd)) = st.pending_history_cmd.take() {
                            let recorded = st.history.borrow_mut().record(
                                &cmd,
                                cmd_cwd.as_deref(),
                                exit_code,
                                st.history_session,
                                st.prev_history_cmd.as_deref(),
                            );
                            if recorded.is_some() {
                                st.prev_history_cmd = recorded;
                            }
                        }
                        st.last_command_duration =
                            st.command_started_at.map(|t| t.elapsed());
                        st.command_started_at = None;
                        st.last_exit_code = exit_code;
                        meta_dirty = true;
                    }
                    _ => {}
                },
                VtEvent::Progress(p) => {
                    st.progress = match p {
                        ProgressState::Hidden => None,
                        other => Some(other),
                    };
                    meta_dirty = true;
                }
                VtEvent::Bell => {
                    bell_ring = true;
                    if !st.is_focused || !st.window_focused {
                        st.has_unseen_bell = true;
                        meta_dirty = true;
                    }
                }
                VtEvent::ClipboardWrite(text) => {
                    osc52_clip = Some(text);
                }
                VtEvent::PtyWrite(reply) => {
                    pty_replies.push(reply);
                }
                _ => {}
            }
        }
        for reply in pty_replies {
            let _ = st.pty.write_all(reply.as_bytes());
        }
        if got_data {
            st.ghost_suggestion = inline_prompt.and_then(|(row, col, typed)| {
                st.find_repo_root();
                let suffix = st
                    .history
                    .borrow_mut()
                    .suggest_inline(&typed, st.history_context())?;
                Some((row, col, suffix))
            });
        }
    }

    if let Some(text) = osc52_clip {
        if let Some(display) = gtk4::gdk::Display::default() {
            display.clipboard().set_text(&text);
        }
    }

    if bell_ring {
        let mut st = state_rc.borrow_mut();
        if st.config.terminal.visual_bell {
            let now = Instant::now();
            if st.bell_cooldown_until.is_none_or(|t| now >= t) {
                st.bell_cooldown_until = Some(now + Duration::from_millis(500));
                if let Some(f) = frame_weak.upgrade() {
                    f.add_css_class("bell");
                }
                if let Some(old) = st.bell_source.take() {
                    old.remove();
                }
                let fw = frame_weak.clone();
                let sr = Rc::clone(&state_rc);
                let src = glib::timeout_add_local_once(Duration::from_millis(120), move || {
                    if let Some(f) = fw.upgrade() {
                        f.remove_css_class("bell");
                    }
                    sr.borrow_mut().bell_source = None;
                });
                st.bell_source = Some(src);
            }
        }
    }

    if meta_dirty {
        let (meta, cb) = {
            let st = state_rc.borrow();
            let meta = build_tab_meta(&st);
            if let Some(hw) = &st.handle_widgets {
                if hw.title_lbl.text() != meta.title {
                    hw.title_lbl.set_text(&meta.title);
                }
            }
            (meta, st.on_meta_changed.clone())
        };
        if let Some(cb) = cb {
            cb(meta);
        }
    }

    if got_data {
        if let Some(gl) = gl_weak.upgrade() {
            gl.queue_render();
        }
    }

    if closed {
        ACTIVE_PANES.with(|m| {
            m.borrow_mut().remove(&pane_id);
        });
        trim_glibc_heap();
        let cb = state_rc.borrow().on_close_requested.clone();
        if let Some(cb) = cb {
            cb();
        }
    }
}

#[cfg(target_env = "gnu")]
fn trim_glibc_heap() {
    extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(target_env = "gnu"))]
fn trim_glibc_heap() {}

fn build_tab_meta(st: &PaneState) -> TabMeta {
    let cwd_title = st.cwd.as_deref().map(format_cwd_basename);
    let fg_title = st.proc_ctx.foreground_name.clone();
    let title = st
        .custom_title
        .clone()
        .or_else(|| {
            st.app_title
                .as_ref()
                .filter(|t| !t.trim().is_empty())
                .cloned()
        })
        .or(cwd_title)
        .or(fg_title)
        .unwrap_or_else(|| "shell".to_string());

    let icon = st
        .proc_ctx
        .foreground_name
        .as_deref()
        .and_then(process_icon)
        .unwrap_or("\u{f489}")
        .to_string();

    let kind = st.proc_ctx.kind();
    let chip_label = match kind {
        ContextKind::Root => Some("root".to_string()),
        ContextKind::Container => st.proc_ctx.container.clone(),
        ContextKind::Ssh => st.proc_ctx.ssh_target.clone(),
        ContextKind::Local => None,
    };

    TabMeta {
        title,
        custom_title: st.custom_title.clone(),
        icon,
        branch: st.proc_ctx.git_branch.clone(),
        chip_label,
        context_kind: kind,
        full_cwd: st.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
        pid: st.pty.foreground_pid().unwrap_or(st.pty.child_pid() as i32) as u32,
        foreground_name: st.proc_ctx.foreground_name.clone(),
        is_busy: st.command_started_at.is_some(),
        command_started_at: st.command_started_at,
        last_command_duration: st.last_command_duration,
        last_exit_code: st.last_exit_code,
        progress: st.progress,
        has_bell: st.has_unseen_bell,
    }
}

impl PaneState {
    fn pixel_to_cell(&self, gl_area: &TermArea, x: f64, y: f64) -> Option<(usize, usize)> {
        let scale = gl_area.scale_factor().max(1) as f64;
        let metrics = self.fonts.borrow().metrics();
        let fb_w = (gl_area.width() as f64 * scale).round() as i32;
        let fb_h = (gl_area.height() as f64 * scale).round() as i32;
        let (cols, rows) = {
            let term = self.terminal.lock_ui();
            (term.session.cols(), term.session.rows())
        };
        let (ox, oy) = TerminalRenderer::grid_origin(
            (fb_w, fb_h),
            cols,
            rows,
            metrics,
            self.config.terminal.padding_x,
            self.config.terminal.padding_y,
            scale,
        );
        let px = x * scale - ox as f64;
        let py = y * scale - oy as f64;
        let col = (px / metrics.cell_width as f64).floor().max(0.0) as usize;
        let row = (py / metrics.cell_height as f64).floor().max(0.0) as usize;
        Some((
            col.min(cols.saturating_sub(1)),
            row.min(rows.saturating_sub(1)),
        ))
    }

    fn link_at(&self, gl_area: &TermArea, x: f64, y: f64) -> Option<LinkHit> {
        let (col, row) = self.pixel_to_cell(gl_area, x, y)?;
        self.terminal.lock_ui().session.link_at(col, row)
    }
}

fn write_user_bytes(
    state_rc: &Rc<RefCell<PaneState>>,
    gl_weak: &glib::WeakRef<TermArea>,
    bytes: &[u8],
) {
    let cb = {
        let mut st = state_rc.borrow_mut();
        let _ = st.pty.write_all(bytes);
        st.terminal.lock_ui().session.scroll_to_bottom();
        st.last_input_at = Instant::now();
        st.cursor_blink_visible = true;
        st.on_user_input.clone()
    };
    if let Some(gl) = gl_weak.upgrade() {
        gl.queue_render();
    }
    if let Some(cb) = cb {
        cb(bytes);
    }
}

fn format_cwd_basename(path: &std::path::Path) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if path == std::path::Path::new(&home) {
            return "~".to_string();
        }
    }
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string())
}

fn rounded_rect(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    let deg = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -90.0 * deg, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, 90.0 * deg);
    cr.arc(x + r, y + h - r, r, 90.0 * deg, 180.0 * deg);
    cr.arc(x + r, y + r, r, 180.0 * deg, 270.0 * deg);
    cr.close_path();
}

fn gdk_to_term_key(key: gtk4::gdk::Key) -> Option<TermKey> {
    use gtk4::gdk::Key;
    match key {
        Key::Return | Key::KP_Enter => Some(TermKey::Enter),
        Key::Tab => Some(TermKey::Tab),
        Key::ISO_Left_Tab => Some(TermKey::BackTab),
        Key::BackSpace => Some(TermKey::Backspace),
        Key::Escape => Some(TermKey::Escape),
        Key::Up | Key::KP_Up => Some(TermKey::Up),
        Key::Down | Key::KP_Down => Some(TermKey::Down),
        Key::Left | Key::KP_Left => Some(TermKey::Left),
        Key::Right | Key::KP_Right => Some(TermKey::Right),
        Key::Home | Key::KP_Home => Some(TermKey::Home),
        Key::End | Key::KP_End => Some(TermKey::End),
        Key::Page_Up | Key::KP_Page_Up => Some(TermKey::PageUp),
        Key::Page_Down | Key::KP_Page_Down => Some(TermKey::PageDown),
        Key::Insert | Key::KP_Insert => Some(TermKey::Insert),
        Key::Delete | Key::KP_Delete => Some(TermKey::Delete),
        Key::F1 => Some(TermKey::F(1)),
        Key::F2 => Some(TermKey::F(2)),
        Key::F3 => Some(TermKey::F(3)),
        Key::F4 => Some(TermKey::F(4)),
        Key::F5 => Some(TermKey::F(5)),
        Key::F6 => Some(TermKey::F(6)),
        Key::F7 => Some(TermKey::F(7)),
        Key::F8 => Some(TermKey::F(8)),
        Key::F9 => Some(TermKey::F(9)),
        Key::F10 => Some(TermKey::F(10)),
        Key::F11 => Some(TermKey::F(11)),
        Key::F12 => Some(TermKey::F(12)),
        _ => key.to_unicode().map(TermKey::Char),
    }
}
