use crate::pane::TabMeta;
use crate::split_tree::LayoutRect;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use zenterm_config::TabsConfig;
use zenterm_pty::ContextKind;

static NEXT_DRAG_ID: AtomicU64 = AtomicU64::new(1);

struct PendingTabDrag {
    source_view: adw::TabView,
    page: adw::TabPage,
}

thread_local! {
    static DRAG_REGISTRY: RefCell<HashMap<u64, PendingTabDrag>> = RefCell::new(HashMap::new());
}

const TAB_DRAG_PREFIX: &str = "zenterm-tab-drag:";

#[derive(Debug, Clone)]
pub struct TabVisualState {
    pub meta: TabMeta,
    pub layout_rects: Vec<LayoutRect>,
    pub pane_count: usize,
    pub is_zoomed: bool,
}

impl Default for TabVisualState {
    fn default() -> Self {
        Self {
            meta: TabMeta::default(),
            layout_rects: Vec::new(),
            pane_count: 1,
            is_zoomed: false,
        }
    }
}

#[derive(Clone)]
struct TabPillWidgets {
    page: adw::TabPage,
    button: gtk4::Box,
    icon_lbl: gtk4::Label,
    #[allow(dead_code)]
    title_stack: gtk4::Stack,
    title_lbl: gtk4::Label,
    #[allow(dead_code)]
    rename_entry: gtk4::Text,
    branch_lbl: gtk4::Label,
    chip_box: gtk4::Box,
    chip_lbl: gtk4::Label,
    layout_glyph: gtk4::DrawingArea,
    status_stack: gtk4::Stack,
    status_glyph: gtk4::DrawingArea,
    #[allow(dead_code)]
    close_btn: gtk4::Button,
    hovered: Rc<RefCell<bool>>,
    #[allow(dead_code)]
    hover_popover: gtk4::Popover,
    hover_body: gtk4::Box,
    #[allow(dead_code)]
    hover_timer: Rc<RefCell<Option<glib::SourceId>>>,
}

impl TabPillWidgets {
    fn update_visual(
        &self,
        vis: &TabVisualState,
        disambiguated_title: Option<&str>,
        width: i32,
        is_selected: bool,
    ) {
        let meta = &vis.meta;
        self.icon_lbl.set_text(&meta.icon);
        let display_title = disambiguated_title.unwrap_or(&meta.title);
        self.title_lbl.set_text(display_title);

        if let Some(branch) = &meta.branch {
            if width >= 200 {
                self.branch_lbl.set_text(branch);
                self.branch_lbl.set_visible(true);
            } else {
                self.branch_lbl.set_visible(false);
            }
        } else {
            self.branch_lbl.set_visible(false);
        }

        for class in ["container", "ssh", "root"] {
            self.chip_box.remove_css_class(class);
        }

        let context = match meta.context_kind {
            ContextKind::Container => Some(("container", "Container")),
            ContextKind::Ssh => Some(("ssh", "SSH")),
            ContextKind::Root => Some(("root", "Root shell")),
            ContextKind::Local => None,
        };
        match (context, &meta.chip_label) {
            (Some((class, kind_name)), Some(label)) => {
                self.chip_box.add_css_class(class);
                self.chip_lbl.set_text(label);
                // Root is already said by the dot; don't repeat "root" in text.
                let show_text = width >= 180 && meta.context_kind != ContextKind::Root;
                self.chip_lbl.set_visible(show_text);
                let tip = if meta.context_kind == ContextKind::Root {
                    kind_name.to_string()
                } else {
                    format!("{kind_name} · {label}")
                };
                self.chip_box.set_tooltip_text(Some(&tip));
                self.chip_box.set_visible(true);
            }
            _ => self.chip_box.set_visible(false),
        }

        self.layout_glyph
            .set_visible(vis.pane_count >= 2 && width >= 160);
        self.layout_glyph.queue_draw();
        self.status_glyph.queue_draw();

        if is_selected || *self.hovered.borrow() {
            self.status_stack.set_visible_child_name("close");
        } else {
            self.status_stack.set_visible_child_name("status");
        }

        self.rebuild_hover_card(vis);
    }

    fn rebuild_hover_card(&self, vis: &TabVisualState) {
        while let Some(c) = self.hover_body.first_child() {
            self.hover_body.remove(&c);
        }
        let meta = &vis.meta;

        let title_row = gtk4::Label::new(Some(&meta.title));
        title_row.add_css_class("zen-hover-title");
        title_row.set_xalign(0.0);
        title_row.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        self.hover_body.append(&title_row);

        if let Some(cwd) = &meta.full_cwd {
            let l = gtk4::Label::new(Some(cwd));
            l.add_css_class("zen-hover-mono");
            l.set_xalign(0.0);
            l.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
            self.hover_body.append(&l);
        }

        let proc_str = match (&meta.foreground_name, meta.pid) {
            (Some(p), pid) if pid > 0 => format!("{p} · pid {pid}"),
            (Some(p), _) => p.clone(),
            _ => format!("pid {}", meta.pid),
        };
        let proc_lbl = gtk4::Label::new(Some(&proc_str));
        proc_lbl.add_css_class("zen-hover-sub");
        proc_lbl.set_xalign(0.0);
        self.hover_body.append(&proc_lbl);

        if let Some(branch) = &meta.branch {
            let b = gtk4::Label::new(Some(&format!("git: {branch}")));
            b.add_css_class("zen-hover-sub");
            b.set_xalign(0.0);
            self.hover_body.append(&b);
        }

        if let Some(chip) = &meta.chip_label {
            let prefix = match meta.context_kind {
                ContextKind::Container => "container",
                ContextKind::Ssh => "ssh",
                ContextKind::Root => "root",
                ContextKind::Local => "local",
            };
            let c = gtk4::Label::new(Some(&format!("{prefix}: {chip}")));
            c.add_css_class("zen-hover-sub");
            c.set_xalign(0.0);
            self.hover_body.append(&c);
        }

        if let Some(code) = meta.last_exit_code {
            let dur = meta
                .last_command_duration
                .map(|d| format!(" · {:.1}s", d.as_secs_f32()))
                .unwrap_or_default();
            let e = gtk4::Label::new(Some(&format!("last command{dur} · exit {code}")));
            e.add_css_class(if code == 0 { "zen-hover-sub" } else { "zen-hover-err" });
            e.set_xalign(0.0);
            self.hover_body.append(&e);
        }

        if vis.pane_count >= 2 {
            let p_str = if vis.is_zoomed {
                format!("{} panes · zoomed", vis.pane_count)
            } else {
                format!("{} panes", vis.pane_count)
            };
            let pl = gtk4::Label::new(Some(&p_str));
            pl.add_css_class("zen-hover-sub");
            pl.set_xalign(0.0);
            self.hover_body.append(&pl);
        }
    }
}

#[derive(Clone)]
pub struct ZenTabStrip {
    pub scroller: gtk4::ScrolledWindow,
    row_box: gtk4::Box,
    tab_view: adw::TabView,
    pills: Rc<RefCell<Vec<TabPillWidgets>>>,
    states: Rc<RefCell<HashMap<usize, TabVisualState>>>,
    tabs_cfg: Rc<RefCell<TabsConfig>>,
    frozen_width: Rc<RefCell<Option<i32>>>,
    on_rename: Rc<RefCell<Option<Box<dyn Fn(adw::TabPage, Option<String>)>>>>,
    on_detach_to_new_window: Rc<RefCell<Option<Box<dyn Fn(adw::TabView, adw::TabPage)>>>>,
    /// Spinner animation timer; only runs while a background tab is busy.
    spinner_source: Rc<RefCell<Option<glib::SourceId>>>,
}

/// Whether any non-selected tab still has a command whose spinner should
/// animate (started, and not yet "quiet"). With `draw`, also redraws those.
fn spinner_needed(
    tv: &adw::TabView,
    pills: &Rc<RefCell<Vec<TabPillWidgets>>>,
    states: &Rc<RefCell<HashMap<usize, TabVisualState>>>,
    cfg: &Rc<RefCell<TabsConfig>>,
    draw: bool,
) -> bool {
    let selected = tv.selected_page();
    let quiet = Duration::from_secs(cfg.borrow().quiet_after_min * 60);
    let delay = Duration::from_millis(cfg.borrow().spinner_delay_ms);
    let states = states.borrow();
    let mut needed = false;
    for pill in pills.borrow().iter() {
        if selected.as_ref() == Some(&pill.page) {
            continue;
        }
        let key = pill.page.as_ptr() as usize;
        let Some(started) = states.get(&key).and_then(|v| v.meta.command_started_at) else {
            continue;
        };
        let el = started.elapsed();
        if el < quiet {
            needed = true;
            if draw && el >= delay {
                pill.status_glyph.queue_draw();
            }
        }
    }
    needed
}

/// Starts the 60 ms spinner timer if some background tab is running a
/// command; the timer stops itself once none is, so an idle window has no
/// periodic wakeups from the tab strip.
fn ensure_spinner_tick(
    tv: &adw::TabView,
    scroller_weak: glib::WeakRef<gtk4::ScrolledWindow>,
    pills: &Rc<RefCell<Vec<TabPillWidgets>>>,
    states: &Rc<RefCell<HashMap<usize, TabVisualState>>>,
    cfg: &Rc<RefCell<TabsConfig>>,
    source: &Rc<RefCell<Option<glib::SourceId>>>,
) {
    if source.borrow().is_some() || !spinner_needed(tv, pills, states, cfg, false) {
        return;
    }
    let pills_rc = Rc::clone(pills);
    let states_rc = Rc::clone(states);
    let tv_weak = tv.downgrade();
    let cfg_rc = Rc::clone(cfg);
    let source_rc = Rc::clone(source);
    let src = glib::timeout_add_local(Duration::from_millis(60), move || {
        let keep = match (scroller_weak.upgrade(), tv_weak.upgrade()) {
            (Some(_), Some(tv)) => spinner_needed(&tv, &pills_rc, &states_rc, &cfg_rc, true),
            _ => false,
        };
        if keep {
            glib::ControlFlow::Continue
        } else {
            *source_rc.borrow_mut() = None;
            glib::ControlFlow::Break
        }
    });
    *source.borrow_mut() = Some(src);
}

impl ZenTabStrip {
    pub fn new(tab_view: adw::TabView) -> Self {
        let scroller = gtk4::ScrolledWindow::new();
        scroller.add_css_class("zen-tab-strip");
        scroller.set_policy(gtk4::PolicyType::External, gtk4::PolicyType::Never);
        scroller.set_vexpand(false);
        scroller.set_hexpand(false);
        scroller.set_valign(gtk4::Align::Center);
        scroller.set_min_content_height(28);
        scroller.set_propagate_natural_width(true);
        scroller.set_focusable(false);

        let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        row_box.set_valign(gtk4::Align::Center);
        scroller.set_child(Some(&row_box));

        let strip = Self {
            scroller,
            row_box,
            tab_view,
            pills: Rc::new(RefCell::new(Vec::new())),
            states: Rc::new(RefCell::new(HashMap::new())),
            tabs_cfg: Rc::new(RefCell::new(TabsConfig::default())),
            frozen_width: Rc::new(RefCell::new(None)),
            on_rename: Rc::new(RefCell::new(None)),
            on_detach_to_new_window: Rc::new(RefCell::new(None)),
            spinner_source: Rc::new(RefCell::new(None)),
        };

        strip.wire_scroll_and_drop();
        strip.wire_model();
        strip.wire_spinner_tick();
        strip
    }

    pub fn apply_tabs_config(&self, cfg: TabsConfig) {
        *self.tabs_cfg.borrow_mut() = cfg;
        self.relayout_widths();
    }

    pub fn set_callbacks<R, D>(&self, on_rename: R, on_detach_to_new_window: D)
    where
        R: Fn(adw::TabPage, Option<String>) + 'static,
        D: Fn(adw::TabView, adw::TabPage) + 'static,
    {
        *self.on_rename.borrow_mut() = Some(Box::new(on_rename));
        *self.on_detach_to_new_window.borrow_mut() = Some(Box::new(on_detach_to_new_window));
    }

    pub fn update_page_visual(&self, page: &adw::TabPage, vis: TabVisualState) {
        let key = page.as_ptr() as usize;
        self.states.borrow_mut().insert(key, vis);
        self.refresh_all_pills();
        self.ensure_spinner_tick();
    }

    pub fn set_backdrop(&self, is_backdrop: bool) {
        for pill in self.pills.borrow().iter() {
            if is_backdrop {
                pill.button.add_css_class("backdrop");
            } else {
                pill.button.remove_css_class("backdrop");
            }
        }
    }

    fn disambiguated_titles(&self) -> HashMap<usize, String> {
        let states = self.states.borrow();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for pill in self.pills.borrow().iter() {
            let key = pill.page.as_ptr() as usize;
            if let Some(vis) = states.get(&key) {
                if vis.meta.custom_title.is_none() {
                    *counts.entry(vis.meta.title.clone()).or_insert(0) += 1;
                }
            }
        }
        let mut out = HashMap::new();
        for pill in self.pills.borrow().iter() {
            let key = pill.page.as_ptr() as usize;
            if let Some(vis) = states.get(&key) {
                if vis.meta.custom_title.is_none()
                    && counts.get(&vis.meta.title).copied().unwrap_or(0) > 1
                {
                    if let Some(full) = &vis.meta.full_cwd {
                        let p = Path::new(full);
                        if let (Some(parent), Some(base)) =
                            (p.parent().and_then(|x| x.file_name()), p.file_name())
                        {
                            out.insert(
                                key,
                                format!(
                                    "{}/{}",
                                    parent.to_string_lossy(),
                                    base.to_string_lossy()
                                ),
                            );
                        }
                    }
                }
            }
        }
        out
    }

    fn refresh_all_pills(&self) {
        let disambig = self.disambiguated_titles();
        let selected = self.tab_view.selected_page();
        let states = self.states.borrow();
        for pill in self.pills.borrow().iter() {
            let key = pill.page.as_ptr() as usize;
            if let Some(vis) = states.get(&key) {
                let w = pill.button.width_request();
                let is_sel = selected.as_ref() == Some(&pill.page);
                pill.update_visual(vis, disambig.get(&key).map(String::as_str), w, is_sel);
            }
        }
    }

    fn relayout_widths(&self) {
        let pills = self.pills.borrow();
        let n = pills.len() as i32;
        if n == 0 {
            return;
        }
        let cfg = self.tabs_cfg.borrow();
        let min_w = (cfg.min_width as i32).max(100);
        let max_w = (cfg.max_width as i32).max(min_w);
        drop(cfg);

        let target_w = if let Some(frozen) = *self.frozen_width.borrow() {
            frozen
        } else {
            let avail = self
                .scroller
                .parent()
                .map(|p| p.width())
                .filter(|&w| w > 300)
                .map(|w| (w - 260).max(min_w))
                .unwrap_or(600);
            let gap_total = (n - 1) * 4;
            ((avail - gap_total) / n).clamp(min_w, max_w)
        };

        for pill in pills.iter() {
            pill.button.set_width_request(target_w);
        }
        drop(pills);
        self.refresh_all_pills();
    }

    fn wire_spinner_tick(&self) {
        let scroller_weak = self.scroller.downgrade();
        let pills = Rc::clone(&self.pills);
        let states = Rc::clone(&self.states);
        let cfg = Rc::clone(&self.tabs_cfg);
        let source = Rc::clone(&self.spinner_source);
        self.tab_view.connect_selected_page_notify(move |tv| {
            ensure_spinner_tick(tv, scroller_weak.clone(), &pills, &states, &cfg, &source);
        });
    }

    fn ensure_spinner_tick(&self) {
        ensure_spinner_tick(
            &self.tab_view,
            self.scroller.downgrade(),
            &self.pills,
            &self.states,
            &self.tabs_cfg,
            &self.spinner_source,
        );
    }

    fn wire_scroll_and_drop(&self) {
        let scroll = gtk4::EventControllerScroll::new(
            gtk4::EventControllerScrollFlags::VERTICAL | gtk4::EventControllerScrollFlags::HORIZONTAL,
        );
        let scroller_weak = self.scroller.downgrade();
        scroll.connect_scroll(move |_, dx, dy| {
            let Some(sc) = scroller_weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let hadj = sc.hadjustment();
            let delta = if dx.abs() > dy.abs() { dx } else { dy } * 48.0;
            let next = (hadj.value() + delta)
                .clamp(hadj.lower(), (hadj.upper() - hadj.page_size()).max(0.0));
            hadj.set_value(next);
            glib::Propagation::Stop
        });
        self.scroller.add_controller(scroll);

        let motion = gtk4::EventControllerMotion::new();
        let strip_clone = self.clone();
        motion.connect_leave(move |_| {
            let strip2 = strip_clone.clone();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                *strip2.frozen_width.borrow_mut() = None;
                strip2.relayout_widths();
            });
        });
        self.scroller.add_controller(motion);

        let drop_target = gtk4::DropTarget::new(glib::Type::STRING, gtk4::gdk::DragAction::MOVE);
        let strip_clone = self.clone();
        drop_target.connect_drop(move |_, val, x, _y| {
            let Ok(payload) = val.get::<String>() else {
                return false;
            };
            let Some(id_str) = payload.strip_prefix(TAB_DRAG_PREFIX) else {
                return false;
            };
            let Ok(drag_id) = id_str.parse::<u64>() else {
                return false;
            };
            let pending = DRAG_REGISTRY.with(|r| r.borrow_mut().remove(&drag_id));
            let Some(pending) = pending else {
                return false;
            };
            let insert_idx = strip_clone.insertion_index_for_x(x);
            if pending.source_view == strip_clone.tab_view {
                strip_clone.tab_view.reorder_page(&pending.page, insert_idx);
            } else {
                pending
                    .source_view
                    .transfer_page(&pending.page, &strip_clone.tab_view, insert_idx);
            }
            strip_clone.tab_view.set_selected_page(&pending.page);
            true
        });
        self.scroller.add_controller(drop_target);
    }

    fn insertion_index_for_x(&self, x: f64) -> i32 {
        let hadj = self.scroller.hadjustment().value();
        let abs_x = x + hadj;
        let pills = self.pills.borrow();
        let mut idx = 0i32;
        for pill in pills.iter() {
            if let Some(bounds) = pill.button.compute_bounds(&self.row_box) {
                let mid = bounds.x() as f64 + bounds.width() as f64 * 0.5;
                if abs_x > mid {
                    idx += 1;
                }
            }
        }
        idx
    }

    fn wire_model(&self) {
        let strip_clone = self.clone();
        self.tab_view.connect_page_attached(move |_, _, _| {
            strip_clone.rebuild();
        });

        let strip_clone = self.clone();
        self.tab_view.connect_page_detached(move |_, _, _| {
            strip_clone.rebuild();
        });

        let strip_clone = self.clone();
        self.tab_view.connect_page_reordered(move |_, _, _| {
            strip_clone.rebuild();
        });

        let strip_clone = self.clone();
        self.tab_view.connect_selected_page_notify(move |_| {
            strip_clone.sync_selected();
        });

        let strip_clone = self.clone();
        self.scroller.connect_map(move |_| {
            let strip_idle = strip_clone.clone();
            glib::idle_add_local_once(move || {
                strip_idle.relayout_widths();
            });
        });

        self.rebuild();
    }

    fn sync_selected(&self) {
        let selected = self.tab_view.selected_page();
        for pill in self.pills.borrow().iter() {
            let is_sel = selected.as_ref() == Some(&pill.page);
            if is_sel {
                pill.button.add_css_class("selected");
                pill.status_stack.set_visible_child_name("close");
            } else {
                pill.button.remove_css_class("selected");
                if !*pill.hovered.borrow() {
                    pill.status_stack.set_visible_child_name("status");
                }
            }
        }
    }

    fn rebuild(&self) {
        while let Some(child) = self.row_box.first_child() {
            self.row_box.remove(&child);
        }
        self.pills.borrow_mut().clear();

        let n = self.tab_view.n_pages();
        for i in 0..n {
            let page = self.tab_view.nth_page(i);
            let pill = self.build_pill(&page);
            self.row_box.append(&pill.button);
            self.pills.borrow_mut().push(pill);
        }
        self.sync_selected();
        self.relayout_widths();
    }

    fn build_pill(&self, page: &adw::TabPage) -> TabPillWidgets {
        let button = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        button.add_css_class("zen-tab");
        button.set_valign(gtk4::Align::Center);

        let icon_lbl = gtk4::Label::new(Some("\u{f489}"));
        icon_lbl.set_width_request(16);
        icon_lbl.set_valign(gtk4::Align::Center);

        let title_stack = gtk4::Stack::new();
        title_stack.set_hexpand(true);
        title_stack.set_vhomogeneous(false);
        title_stack.set_hhomogeneous(false);
        title_stack.set_valign(gtk4::Align::Center);
        let title_lbl = gtk4::Label::new(Some(&page.title()));
        title_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        title_lbl.set_xalign(0.0);
        title_lbl.set_hexpand(true);

        let rename_entry = gtk4::Text::new();
        rename_entry.add_css_class("zen-tab-rename");
        rename_entry.set_hexpand(true);

        title_stack.add_named(&title_lbl, Some("label"));
        title_stack.add_named(&rename_entry, Some("rename"));
        title_stack.set_visible_child_name("label");

        let branch_lbl = gtk4::Label::new(None);
        branch_lbl.add_css_class("zen-tab-branch");
        branch_lbl.set_valign(gtk4::Align::Center);
        branch_lbl.set_visible(false);
        branch_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);

        // Context marker (container / ssh / root): a small tinted dot followed
        // by the name in the tab's secondary text style.
        let chip_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 5);
        chip_box.add_css_class("zen-tab-ctx");
        chip_box.set_valign(gtk4::Align::Center);
        chip_box.set_visible(false);
        let chip_dot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        chip_dot.add_css_class("zen-tab-ctx-dot");
        chip_dot.set_valign(gtk4::Align::Center);
        chip_dot.set_halign(gtk4::Align::Center);
        let chip_lbl = gtk4::Label::new(None);
        chip_lbl.add_css_class("zen-tab-ctx-label");
        chip_lbl.set_valign(gtk4::Align::Center);
        chip_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        chip_lbl.set_max_width_chars(14);
        chip_box.append(&chip_dot);
        chip_box.append(&chip_lbl);

        // 12x10 mini split layout glyph
        let layout_glyph = gtk4::DrawingArea::new();
        layout_glyph.set_content_width(14);
        layout_glyph.set_content_height(12);
        layout_glyph.set_valign(gtk4::Align::Center);
        layout_glyph.set_visible(false);

        let states_rc = Rc::clone(&self.states);
        let page_key = page.as_ptr() as usize;
        layout_glyph.set_draw_func(move |_, cr, w, h| {
            let states = states_rc.borrow();
            let Some(vis) = states.get(&page_key) else {
                return;
            };
            if vis.pane_count < 2 {
                return;
            }
            if vis.is_zoomed {
                cr.set_source_rgba(0.30, 0.64, 1.0, 0.90);
                cr.rectangle(1.0, 1.0, (w - 2) as f64, (h - 2) as f64);
                let _ = cr.fill();
                return;
            }
            let fw = (w - 2) as f64;
            let fh = (h - 2) as f64;
            for r in &vis.layout_rects {
                let rx = 1.0 + r.x as f64 * fw;
                let ry = 1.0 + r.y as f64 * fh;
                let rw = (r.w as f64 * fw - 1.0).max(2.0);
                let rh = (r.h as f64 * fh - 1.0).max(2.0);
                if r.active {
                    cr.set_source_rgba(0.65, 0.72, 0.80, 0.90);
                    cr.rectangle(rx, ry, rw, rh);
                    let _ = cr.fill();
                } else {
                    cr.set_source_rgba(0.65, 0.72, 0.80, 0.35);
                    cr.set_line_width(1.0);
                    cr.rectangle(rx + 0.5, ry + 0.5, (rw - 1.0).max(1.0), (rh - 1.0).max(1.0));
                    let _ = cr.stroke();
                }
            }
        });

        // Reserved 24x24 status/close slot
        let status_stack = gtk4::Stack::new();
        status_stack.set_size_request(24, 24);
        status_stack.set_valign(gtk4::Align::Center);

        let status_glyph = gtk4::DrawingArea::new();
        status_glyph.set_size_request(24, 24);

        let states_rc2 = Rc::clone(&self.states);
        let cfg_rc2 = Rc::clone(&self.tabs_cfg);
        status_glyph.set_draw_func(move |_, cr, w, h| {
            let states = states_rc2.borrow();
            let Some(vis) = states.get(&page_key) else {
                return;
            };
            let meta = &vis.meta;
            let cfg = cfg_rc2.borrow();
            let cx = w as f64 * 0.5;
            let cy = h as f64 * 0.5;

            if let Some(prog) = meta.progress {
                let frac = match prog {
                    zenterm_vt::ProgressState::Normal(p)
                    | zenterm_vt::ProgressState::Paused(p) => p as f64 / 100.0,
                    zenterm_vt::ProgressState::Error(p) => p as f64 / 100.0,
                    zenterm_vt::ProgressState::Indeterminate => 0.35,
                    zenterm_vt::ProgressState::Hidden => 0.0,
                };
                if frac > 0.0 {
                    cr.set_source_rgba(0.30, 0.64, 1.0, 0.25);
                    cr.set_line_width(1.6);
                    cr.arc(cx, cy, 5.5, 0.0, std::f64::consts::TAU);
                    let _ = cr.stroke();
                    cr.set_source_rgba(0.30, 0.64, 1.0, 0.92);
                    cr.arc(
                        cx,
                        cy,
                        5.5,
                        -std::f64::consts::FRAC_PI_2,
                        -std::f64::consts::FRAC_PI_2 + std::f64::consts::TAU * frac,
                    );
                    let _ = cr.stroke();
                    return;
                }
            }

            if let Some(started) = meta.command_started_at {
                let el = started.elapsed();
                if el >= Duration::from_secs(cfg.quiet_after_min * 60) {
                    cr.set_source_rgba(0.65, 0.65, 0.70, 0.60);
                    cr.set_line_width(1.5);
                    cr.arc(cx, cy, 3.0, 0.0, std::f64::consts::TAU);
                    let _ = cr.stroke();
                    return;
                } else if el >= Duration::from_millis(cfg.spinner_delay_ms) {
                    let secs = el.as_secs_f64();
                    let start_a = (secs * std::f64::consts::TAU) % std::f64::consts::TAU;
                    cr.set_source_rgba(0.65, 0.72, 0.80, 0.65);
                    cr.set_line_width(1.6);
                    cr.arc(cx, cy, 5.2, start_a, start_a + std::f64::consts::PI * 1.25);
                    let _ = cr.stroke();
                    return;
                }
            }

            if let Some(code) = meta.last_exit_code {
                if code != 0 {
                    cr.set_source_rgba(1.0, 0.27, 0.23, 0.92);
                    cr.arc(cx, cy, 3.5, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                    return;
                } else if meta
                    .last_command_duration
                    .is_some_and(|d| d >= Duration::from_secs(cfg.done_after_s))
                {
                    cr.set_source_rgba(0.19, 0.82, 0.35, 0.92);
                    cr.arc(cx, cy, 3.5, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                    return;
                }
            }

            if meta.has_bell {
                cr.set_source_rgba(0.04, 0.52, 1.0, 0.92);
                cr.arc(cx, cy, 3.5, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
            }
        });

        let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
        close_btn.add_css_class("zen-tab-close");
        close_btn.add_css_class("flat");
        close_btn.set_valign(gtk4::Align::Center);
        close_btn.set_focusable(false);
        close_btn.set_focus_on_click(false);

        status_stack.add_named(&status_glyph, Some("status"));
        status_stack.add_named(&close_btn, Some("close"));
        status_stack.set_visible_child_name("status");

        button.append(&icon_lbl);
        button.append(&title_stack);
        button.append(&branch_lbl);
        button.append(&chip_box);
        button.append(&layout_glyph);
        button.append(&status_stack);

        // Hover card popover (500ms delay)
        let hover_popover = gtk4::Popover::new();
        hover_popover.set_parent(&button);
        hover_popover.set_autohide(false);
        hover_popover.set_has_arrow(false);
        hover_popover.set_position(gtk4::PositionType::Bottom);
        hover_popover.add_css_class("zen-hover-card");

        let hover_body = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        hover_body.set_width_request(280);
        hover_popover.set_child(Some(&hover_body));

        let hovered = Rc::new(RefCell::new(false));
        let hover_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));

        let motion = gtk4::EventControllerMotion::new();
        let hovered_ent = Rc::clone(&hovered);
        let stack_weak = status_stack.downgrade();
        let pop_weak = hover_popover.downgrade();
        let timer_ent = Rc::clone(&hover_timer);
        motion.connect_enter(move |_, _, _| {
            *hovered_ent.borrow_mut() = true;
            if let Some(st) = stack_weak.upgrade() {
                st.set_visible_child_name("close");
            }
            if let Some(old) = timer_ent.borrow_mut().take() {
                old.remove();
            }
            let pw2 = pop_weak.clone();
            let tc = Rc::clone(&timer_ent);
            let src = glib::timeout_add_local_once(Duration::from_millis(500), move || {
                *tc.borrow_mut() = None;
                if let Some(p) = pw2.upgrade() {
                    p.popup();
                }
            });
            *timer_ent.borrow_mut() = Some(src);
        });

        let hovered_lv = Rc::clone(&hovered);
        let stack_weak = status_stack.downgrade();
        let tv_weak = self.tab_view.downgrade();
        let page_weak = page.downgrade();
        let pop_weak = hover_popover.downgrade();
        let timer_lv = Rc::clone(&hover_timer);
        motion.connect_leave(move |_| {
            *hovered_lv.borrow_mut() = false;
            if let Some(old) = timer_lv.borrow_mut().take() {
                old.remove();
            }
            if let Some(p) = pop_weak.upgrade() {
                p.popdown();
            }
            if let (Some(st), Some(tv), Some(pg)) =
                (stack_weak.upgrade(), tv_weak.upgrade(), page_weak.upgrade())
            {
                if tv.selected_page().as_ref() != Some(&pg) {
                    st.set_visible_child_name("status");
                }
            }
        });
        button.add_controller(motion);

        // Close button click freezes width like a browser
        let strip_clone = self.clone();
        let page_clone = page.clone();
        let btn_weak = button.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(b) = btn_weak.upgrade() {
                *strip_clone.frozen_width.borrow_mut() = Some(b.width().max(144));
            }
            strip_clone.tab_view.close_page(&page_clone);
        });

        // Left click selects; double-click triggers inline rename
        let left_click = gtk4::GestureClick::new();
        left_click.set_button(1);
        let tv_clone = self.tab_view.clone();
        let page_clone = page.clone();
        let stack_weak = title_stack.downgrade();
        let entry_weak = rename_entry.downgrade();
        let lbl_weak = title_lbl.downgrade();
        let pop_weak = hover_popover.downgrade();
        left_click.connect_pressed(move |_, n_press, _, _| {
            if let Some(p) = pop_weak.upgrade() {
                p.popdown();
            }
            tv_clone.set_selected_page(&page_clone);
            if n_press == 2 {
                if let (Some(st), Some(en), Some(lb)) =
                    (stack_weak.upgrade(), entry_weak.upgrade(), lbl_weak.upgrade())
                {
                    en.set_text(&lb.text());
                    st.set_visible_child_name("rename");
                    en.grab_focus();
                    en.select_region(0, -1);
                }
            }
        });
        button.add_controller(left_click);

        // Middle-click closes tab
        let mid_click = gtk4::GestureClick::new();
        mid_click.set_button(2);
        let tv_clone = self.tab_view.clone();
        let page_clone = page.clone();
        mid_click.connect_pressed(move |_, _, _, _| {
            tv_clone.close_page(&page_clone);
        });
        button.add_controller(mid_click);

        // Inline rename commit/cancel
        let stack_weak = title_stack.downgrade();
        let strip_clone = self.clone();
        let page_clone = page.clone();
        rename_entry.connect_activate(move |entry| {
            let text = entry.text().to_string();
            if let Some(st) = stack_weak.upgrade() {
                st.set_visible_child_name("label");
            }
            if let Some(cb) = &*strip_clone.on_rename.borrow() {
                cb(page_clone.clone(), Some(text));
            }
        });

        let key_ctrl = gtk4::EventControllerKey::new();
        let stack_weak = title_stack.downgrade();
        key_ctrl.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gtk4::gdk::Key::Escape {
                if let Some(st) = stack_weak.upgrade() {
                    st.set_visible_child_name("label");
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        rename_entry.add_controller(key_ctrl);

        // Drag to reorder or tear out
        let drag_source = gtk4::DragSource::new();
        drag_source.set_actions(gtk4::gdk::DragAction::MOVE);
        let strip_clone = self.clone();
        let page_clone = page.clone();
        let btn_weak = button.downgrade();
        drag_source.connect_prepare(move |_, _, _| {
            let id = NEXT_DRAG_ID.fetch_add(1, Ordering::Relaxed);
            DRAG_REGISTRY.with(|r| {
                r.borrow_mut().insert(
                    id,
                    PendingTabDrag {
                        source_view: strip_clone.tab_view.clone(),
                        page: page_clone.clone(),
                    },
                );
            });
            let payload = format!("{TAB_DRAG_PREFIX}{id}");
            Some(gtk4::gdk::ContentProvider::for_value(&payload.to_value()))
        });
        drag_source.connect_drag_begin(move |src, _| {
            if let Some(b) = btn_weak.upgrade() {
                let paintable = gtk4::WidgetPaintable::new(Some(&b));
                src.set_icon(Some(&paintable), b.width() / 2, b.height() / 2);
            }
        });
        let strip_clone = self.clone();
        let page_clone = page.clone();
        drag_source.connect_drag_cancel(move |_, _drag, reason| {
            if reason == gtk4::gdk::DragCancelReason::NoTarget {
                if let Some(cb) = &*strip_clone.on_detach_to_new_window.borrow() {
                    cb(strip_clone.tab_view.clone(), page_clone.clone());
                    return true;
                }
            }
            false
        });
        button.add_controller(drag_source);

        let pill = TabPillWidgets {
            page: page.clone(),
            button,
            icon_lbl,
            title_stack,
            title_lbl,
            rename_entry,
            branch_lbl,
            chip_box,
            chip_lbl,
            layout_glyph,
            status_stack,
            status_glyph,
            close_btn,
            hovered,
            hover_popover,
            hover_body,
            hover_timer,
        };

        let key = page.as_ptr() as usize;
        if let Some(vis) = self.states.borrow().get(&key) {
            pill.update_visual(vis, None, self.tabs_cfg.borrow().max_width.min(224) as i32, false);
        }

        pill
    }
}
