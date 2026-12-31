use crate::drag::{self, DragPayload};
use crate::program_icon::{self, ProgramIcon};
use crate::pane::TabMeta;
use crate::safe_triangle::HoverCards;
use crate::split_tree::{LayoutRect, ZenSplitTree};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use zenterm_config::TabsConfig;
use zenterm_pty::ContextKind;

#[derive(Clone)]
pub struct TabStripCallbacks {
    pub on_rename: Rc<dyn Fn(adw::TabPage, Option<String>)>,
    pub on_detach_to_new_window: Rc<dyn Fn(adw::TabView, adw::TabPage, ZenSplitTree)>,
    pub on_get_tree: Rc<dyn Fn(&adw::TabPage) -> Option<ZenSplitTree>>,
    pub on_adopt_tree: Rc<dyn Fn(&adw::TabPage, ZenSplitTree)>,
    pub on_merge_tab: Rc<dyn Fn(&adw::TabPage, adw::TabView, adw::TabPage, ZenSplitTree)>,
    pub on_drop_pane_new_tab: Rc<dyn Fn(adw::TabView, adw::TabPage, ZenSplitTree, u64, i32)>,
    pub on_drop_pane_merge: Rc<dyn Fn(&adw::TabPage, adw::TabView, adw::TabPage, ZenSplitTree, u64)>,
    pub on_focus_pane_in_page: Rc<dyn Fn(&adw::TabPage, u64)>,
    pub on_pop_out_pane_in_page: Rc<dyn Fn(&adw::TabPage, u64)>,
    pub on_close_pane_in_page: Rc<dyn Fn(&adw::TabPage, u64)>,
}

#[derive(Debug, Clone)]
enum DropStripTarget {
    InsertAt { idx: i32, bar_x: f64 },
    MergeInto(adw::TabPage),
    NoOp,
}

#[derive(Debug, Clone)]
pub struct PaneSummary {
    pub leaf_id: u64,
    pub icon: String,
    pub title: String,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct TabVisualState {
    pub meta: TabMeta,
    pub layout_rects: Vec<LayoutRect>,
    pub pane_count: usize,
    pub is_zoomed: bool,
    pub pane_summaries: Vec<PaneSummary>,
}

impl Default for TabVisualState {
    fn default() -> Self {
        Self {
            meta: TabMeta::default(),
            layout_rects: Vec::new(),
            pane_count: 1,
            is_zoomed: false,
            pane_summaries: Vec::new(),
        }
    }
}

#[derive(Clone)]
struct TabPillWidgets {
    page: adw::TabPage,
    button: gtk4::Box,
    icon: ProgramIcon,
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
    callbacks: Rc<RefCell<Option<TabStripCallbacks>>>,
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
        self.icon.set(&meta.icon);
        let display_title = disambiguated_title.unwrap_or(&meta.title);
        self.title_lbl.set_text(display_title);

        if vis.pane_count >= 2 {
            self.button.add_css_class("is-split");
        } else {
            self.button.remove_css_class("is-split");
        }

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

        // Progress is worth seeing on the tab in front too; its close button shows on hover.
        let in_progress = meta.progress.is_some_and(|p| p != zenterm_vt::ProgressState::Hidden);
        if *self.hovered.borrow() || (is_selected && !in_progress) {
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

            for ps in &vis.pane_summaries {
                let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                row.add_css_class("zen-hover-pane-row");
                if ps.active {
                    row.add_css_class("active");
                }
                let icon = ProgramIcon::new(&ps.icon);
                let title_l = gtk4::Label::new(Some(&ps.title));
                title_l.set_hexpand(true);
                title_l.set_xalign(0.0);
                title_l.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                row.append(icon.widget());
                row.append(&title_l);

                let click_row = gtk4::GestureClick::new();
                click_row.set_button(1);
                let cbs_r = Rc::clone(&self.callbacks);
                let pg_r = self.page.clone();
                let lid = ps.leaf_id;
                let pop_w = self.hover_popover.downgrade();
                click_row.connect_pressed(move |_, _, _, _| {
                    if let Some(p) = pop_w.upgrade() {
                        p.popdown();
                    }
                    if let Some(cb) = &*cbs_r.borrow() {
                        (cb.on_focus_pane_in_page)(&pg_r, lid);
                    }
                });
                row.add_controller(click_row);

                let pop_btn = gtk4::Button::from_icon_name("tab-new-symbolic");
                pop_btn.add_css_class("zen-pane-handle-btn");
                pop_btn.add_css_class("flat");
                pop_btn.set_focusable(false);
                pop_btn.set_tooltip_text(Some("Pop Out to New Tab"));
                let cbs_p = Rc::clone(&self.callbacks);
                let pg_p = self.page.clone();
                let pop_wp = self.hover_popover.downgrade();
                pop_btn.connect_clicked(move |_| {
                    if let Some(p) = pop_wp.upgrade() {
                        p.popdown();
                    }
                    if let Some(cb) = &*cbs_p.borrow() {
                        (cb.on_pop_out_pane_in_page)(&pg_p, lid);
                    }
                });
                row.append(&pop_btn);

                let close_pbtn = gtk4::Button::from_icon_name("window-close-symbolic");
                close_pbtn.add_css_class("zen-pane-handle-btn");
                close_pbtn.add_css_class("flat");
                close_pbtn.set_focusable(false);
                close_pbtn.set_tooltip_text(Some("Close Pane"));
                let cbs_c = Rc::clone(&self.callbacks);
                let pg_c = self.page.clone();
                let pop_wc = self.hover_popover.downgrade();
                close_pbtn.connect_clicked(move |_| {
                    if let Some(p) = pop_wc.upgrade() {
                        p.popdown();
                    }
                    if let Some(cb) = &*cbs_c.borrow() {
                        (cb.on_close_pane_in_page)(&pg_c, lid);
                    }
                });
                row.append(&close_pbtn);

                self.hover_body.append(&row);
            }
        }
    }
}

/// Opens the hover card of `tab` after `delay`, but not while the pointer is
/// only crossing the tab on its way to the card of another one.
fn open_card_after(
    delay: Duration,
    tab: glib::WeakRef<gtk4::Widget>,
    card: glib::WeakRef<gtk4::Popover>,
    timer: Rc<RefCell<Option<glib::SourceId>>>,
    cards: HoverCards,
) {
    let timer_c = Rc::clone(&timer);
    let src = glib::timeout_add_local_once(delay, move || {
        *timer_c.borrow_mut() = None;
        if cards.pointer_on_the_way() {
            open_card_after(Duration::from_millis(100), tab, card, timer_c, cards);
        } else if let (Some(tab), Some(card)) = (tab.upgrade(), card.upgrade()) {
            cards.open(&tab, &card);
        }
    });
    *timer.borrow_mut() = Some(src);
}

pub struct ZenTabStrip {
    pub container: gtk4::Overlay,
    pub scroller: gtk4::ScrolledWindow,
    row_box: gtk4::Box,
    drop_indicator: gtk4::DrawingArea,
    indicator_x: Rc<Cell<Option<f64>>>,
    spring_timer: Rc<RefCell<Option<(usize, glib::SourceId)>>>,
    tab_view: adw::TabView,
    pills: Rc<RefCell<Vec<TabPillWidgets>>>,
    states: Rc<RefCell<HashMap<usize, TabVisualState>>>,
    hover_cards: HoverCards,
    multi_selected: Rc<RefCell<HashSet<usize>>>,
    tabs_cfg: Rc<RefCell<TabsConfig>>,
    frozen_width: Rc<RefCell<Option<i32>>>,
    callbacks: Rc<RefCell<Option<TabStripCallbacks>>>,
    /// Spinner animation timer; only runs while a background tab is busy.
    spinner_source: Rc<RefCell<Option<glib::SourceId>>>,
    /// Scrolls the strip while a drag hovers near one of its ends.
    autoscroll: Rc<RefCell<Option<glib::SourceId>>>,
    /// Last drag x (scroller coordinates), for the autoscroll ticks.
    autoscroll_x: Rc<Cell<f64>>,
}

/// How close (px) to an end of the strip a drag must hover to scroll it.
const AUTOSCROLL_EDGE: f64 = 28.0;
/// How far (px) the strip scrolls per 16 ms tick while autoscrolling.
const AUTOSCROLL_STEP: f64 = 9.0;
/// Space between and around the tabs (`--zen-gap` in style.css). It is inside
/// the clipping `ScrolledWindow`, so the selected tab's shadow is not cut off.
const TAB_GAP: i32 = 6;

impl ZenTabStrip {
    pub fn new(tab_view: adw::TabView) -> Rc<Self> {
        let container = gtk4::Overlay::new();
        container.set_vexpand(false);
        container.set_hexpand(false);
        container.set_valign(gtk4::Align::Center);

        let scroller = gtk4::ScrolledWindow::new();
        scroller.add_css_class("zen-tab-strip");
        scroller.set_policy(gtk4::PolicyType::External, gtk4::PolicyType::Never);
        scroller.set_vexpand(false);
        scroller.set_hexpand(false);
        scroller.set_valign(gtk4::Align::Center);
        scroller.set_propagate_natural_width(true);
        scroller.set_focusable(false);

        let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        row_box.add_css_class("zen-tab-row");
        row_box.set_valign(gtk4::Align::Center);
        scroller.set_child(Some(&row_box));
        container.set_child(Some(&scroller));

        let drop_indicator = gtk4::DrawingArea::new();
        drop_indicator.set_can_target(false);
        drop_indicator.set_visible(false);
        drop_indicator.set_hexpand(true);
        drop_indicator.set_vexpand(true);
        let indicator_x = Rc::new(Cell::new(None::<f64>));
        let ind_x_draw = Rc::clone(&indicator_x);
        drop_indicator.set_draw_func(move |_, cr, _w, h| {
            let Some(x) = ind_x_draw.get() else {
                return;
            };
            cr.set_source_rgba(0.04, 0.52, 1.0, 0.95);
            let bar_x = (x - 1.0).max(0.0);
            let pad_y = TAB_GAP as f64 + 2.0;
            let bar_h = (h as f64 - pad_y * 2.0).max(4.0);
            cr.rectangle(bar_x, pad_y, 2.5, bar_h);
            let _ = cr.fill();
        });
        container.add_overlay(&drop_indicator);

        let strip = Rc::new(Self {
            container,
            scroller,
            row_box,
            drop_indicator,
            indicator_x,
            spring_timer: Rc::new(RefCell::new(None)),
            tab_view,
            pills: Rc::new(RefCell::new(Vec::new())),
            states: Rc::new(RefCell::new(HashMap::new())),
            hover_cards: HoverCards::default(),
            multi_selected: Rc::new(RefCell::new(HashSet::new())),
            tabs_cfg: Rc::new(RefCell::new(TabsConfig::default())),
            frozen_width: Rc::new(RefCell::new(None)),
            callbacks: Rc::new(RefCell::new(None)),
            spinner_source: Rc::new(RefCell::new(None)),
            autoscroll: Rc::new(RefCell::new(None)),
            autoscroll_x: Rc::new(Cell::new(0.0)),
        });

        strip.wire_scroll_and_drop();
        strip.wire_model();
        strip.wire_spinner_tick();
        strip
    }

    pub fn apply_tabs_config(&self, cfg: TabsConfig) {
        *self.tabs_cfg.borrow_mut() = cfg;
        self.relayout_widths();
    }

    pub fn set_callbacks(&self, cbs: TabStripCallbacks) {
        *self.callbacks.borrow_mut() = Some(cbs);
    }

    pub fn multi_selected_pages(&self) -> Vec<adw::TabPage> {
        let sel = self.multi_selected.borrow();
        let n = self.tab_view.n_pages();
        let mut out = Vec::new();
        for i in 0..n {
            let p = self.tab_view.nth_page(i);
            if sel.contains(&(p.as_ptr() as usize)) {
                out.push(p);
            }
        }
        out
    }

    pub fn clear_multi_selection(&self) {
        if !self.multi_selected.borrow().is_empty() {
            self.multi_selected.borrow_mut().clear();
            self.sync_selected();
        }
    }

    pub fn update_page_visual(self: &Rc<Self>, page: &adw::TabPage, vis: TabVisualState) {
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
                .container
                .parent()
                .map(|p| p.width())
                .filter(|&w| w > 300)
                .map(|w| (w - 260).max(min_w))
                .unwrap_or(600);
            let gap_total = (n + 1) * TAB_GAP;
            ((avail - gap_total) / n).clamp(min_w, max_w)
        };

        for pill in pills.iter() {
            pill.button.set_width_request(target_w);
        }
        drop(pills);
        self.refresh_all_pills();
    }

    fn wire_spinner_tick(self: &Rc<Self>) {
        self.tab_view.connect_selected_page_notify(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |_| strip.ensure_spinner_tick()
        ));
    }

    /// Whether any non-selected tab still has a command whose spinner should
    /// animate (started, and not yet "quiet"). With `draw`, also redraws those.
    fn spinner_needed(&self, draw: bool) -> bool {
        let selected = self.tab_view.selected_page();
        let quiet = Duration::from_secs(self.tabs_cfg.borrow().quiet_after_min * 60);
        let delay = Duration::from_millis(self.tabs_cfg.borrow().spinner_delay_ms);
        let states = self.states.borrow();
        let mut needed = false;
        for pill in self.pills.borrow().iter() {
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
    fn ensure_spinner_tick(self: &Rc<Self>) {
        if self.spinner_source.borrow().is_some() || !self.spinner_needed(false) {
            return;
        }
        let src = glib::timeout_add_local(Duration::from_millis(60), glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] glib::ControlFlow::Break,
            move || {
                if strip.spinner_needed(true) {
                    glib::ControlFlow::Continue
                } else {
                    *strip.spinner_source.borrow_mut() = None;
                    glib::ControlFlow::Break
                }
            }
        ));
        *self.spinner_source.borrow_mut() = Some(src);
    }

    fn wire_scroll_and_drop(self: &Rc<Self>) {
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
        motion.connect_leave(glib::clone!(#[weak(rename_to = strip)] self, move |_| {
            let strip2 = strip.clone();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                *strip2.frozen_width.borrow_mut() = None;
                strip2.relayout_widths();
            });
        }));
        self.scroller.add_controller(motion);

        let drop_target = drag::new_drop_target();
        drop_target.connect_motion(glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] gtk4::gdk::DragAction::empty(),
            move |_, x, _y| {
                strip.drag_hover_at(x);
                gtk4::gdk::DragAction::MOVE
            }
        ));

        drop_target.connect_leave(glib::clone!(#[weak(rename_to = strip)] self, move |_| {
            strip.clear_drag_hover();
        }));

        drop_target.connect_drop(glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] false,
            move |_, val, x, _y| strip.drop_at(x, val)
        ));
        self.scroller.add_css_class("zen-drop-host");
        self.scroller.add_controller(drop_target);
    }

    /// Shows where a drag hovering at `x` (scroller coordinates) would land.
    pub fn drag_hover_at(self: &Rc<Self>, x: f64) {
        if drag::peek_active_drag(|_| ()).is_none() {
            self.clear_drag_hover();
            return;
        }
        let target = self.classify_drop(x);
        self.apply_drop_feedback(&target);
        self.update_autoscroll(x);
    }

    pub fn clear_drag_hover(&self) {
        self.stop_autoscroll();
        self.clear_drop_feedback();
    }

    /// Handles a drop at `x` (scroller coordinates). Returns whether the
    /// value was a zenterm drag this strip took.
    pub fn drop_at(self: &Rc<Self>, x: f64, val: &glib::Value) -> bool {
        self.clear_drag_hover();
        // Classify before taking the payload: classification peeks at it.
        let Some(target) = drag::peek_active_drag(|p| self.classify_drop_with_payload(x, Some(p))) else {
            return false;
        };
        let Some(pending) = drag::take_dropped(val) else {
            return false;
        };
        // Change tabs once the drag has finished: doing it inside the drop
        // would destroy the widget the drag started from.
        let strip = self.clone();
        glib::idle_add_local_once(move || strip.apply_drop(pending, target));
        true
    }

    fn apply_drop(&self, pending: DragPayload, target: DropStripTarget) {
        let cbs = self.callbacks.borrow().clone();
        match (pending, target) {
            (_, DropStripTarget::NoOp) => {}
            (
                DragPayload::Tab {
                    source_view,
                    page,
                    tree,
                },
                DropStripTarget::InsertAt { idx, .. },
            ) => {
                if !drag::view_has_page(&source_view, &page) {
                    return;
                }
                if source_view == self.tab_view {
                    let src_pos = self.tab_view.page_position(&page);
                    let target_idx = if idx > src_pos { idx - 1 } else { idx };
                    self.tab_view.reorder_page(&page, target_idx);
                } else {
                    let idx = idx.clamp(0, self.tab_view.n_pages());
                    source_view.transfer_page(&page, &self.tab_view, idx);
                    if let Some(cb) = &cbs {
                        (cb.on_adopt_tree)(&page, tree);
                    }
                }
                self.tab_view.set_selected_page(&page);
            }
            (
                DragPayload::Tab {
                    source_view,
                    page,
                    tree,
                },
                DropStripTarget::MergeInto(target_page),
            ) => {
                if let Some(cb) = &cbs {
                    (cb.on_merge_tab)(&target_page, source_view, page, tree);
                }
            }
            (
                DragPayload::Pane {
                    source_view,
                    source_page,
                    source_tree,
                    leaf_id,
                },
                DropStripTarget::InsertAt { idx, .. },
            ) => {
                if let Some(cb) = &cbs {
                    (cb.on_drop_pane_new_tab)(source_view, source_page, source_tree, leaf_id, idx);
                }
            }
            (
                DragPayload::Pane {
                    source_view,
                    source_page,
                    source_tree,
                    leaf_id,
                },
                DropStripTarget::MergeInto(target_page),
            ) => {
                if let Some(cb) = &cbs {
                    (cb.on_drop_pane_merge)(&target_page, source_view, source_page, source_tree, leaf_id);
                }
            }
        }
    }

    /// Scrolls the strip while a drag hovers near one of its ends, so tabs
    /// scrolled out of view can still be reached.
    fn update_autoscroll(self: &Rc<Self>, x: f64) {
        self.autoscroll_x.set(x);
        let hadj = self.scroller.hadjustment();
        let overflows = hadj.upper() - hadj.page_size() > 0.5;
        let w = self.scroller.width() as f64;
        let near_end = x < AUTOSCROLL_EDGE || x > w - AUTOSCROLL_EDGE;
        if !overflows || !near_end {
            self.stop_autoscroll();
            return;
        }
        if self.autoscroll.borrow().is_some() {
            return;
        }
        let src = glib::timeout_add_local(Duration::from_millis(16), glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] glib::ControlFlow::Break,
            move || {
                if drag::peek_active_drag(|_| ()).is_none() {
                    *strip.autoscroll.borrow_mut() = None;
                    return glib::ControlFlow::Break;
                }
                let x = strip.autoscroll_x.get();
                let w = strip.scroller.width() as f64;
                let dir = if x < AUTOSCROLL_EDGE {
                    -1.0
                } else if x > w - AUTOSCROLL_EDGE {
                    1.0
                } else {
                    0.0
                };
                let hadj = strip.scroller.hadjustment();
                let max = (hadj.upper() - hadj.page_size()).max(0.0);
                let next = (hadj.value() + dir * AUTOSCROLL_STEP).clamp(hadj.lower(), max);
                if dir == 0.0 || (next - hadj.value()).abs() < 0.01 {
                    *strip.autoscroll.borrow_mut() = None;
                    return glib::ControlFlow::Break;
                }
                hadj.set_value(next);
                let target = strip.classify_drop(x);
                strip.apply_drop_feedback(&target);
                glib::ControlFlow::Continue
            }
        ));
        *self.autoscroll.borrow_mut() = Some(src);
    }

    fn stop_autoscroll(&self) {
        if let Some(src) = self.autoscroll.borrow_mut().take() {
            src.remove();
        }
    }

    fn cancel_spring_timer(&self) {
        if let Some((_, src)) = self.spring_timer.borrow_mut().take() {
            src.remove();
        }
    }

    fn clear_drop_feedback(&self) {
        self.cancel_spring_timer();
        for pill in self.pills.borrow().iter() {
            pill.button.remove_css_class("drop-merge-target");
        }
        if self.indicator_x.get().is_some() {
            self.indicator_x.set(None);
            self.drop_indicator.set_visible(false);
        }
    }

    fn apply_drop_feedback(&self, target: &DropStripTarget) {
        match target {
            DropStripTarget::MergeInto(target_page) => {
                if self.indicator_x.get().is_some() {
                    self.indicator_x.set(None);
                    self.drop_indicator.set_visible(false);
                }
                let target_ptr = target_page.as_ptr() as usize;
                for pill in self.pills.borrow().iter() {
                    if pill.page.as_ptr() as usize == target_ptr {
                        pill.button.add_css_class("drop-merge-target");
                    } else {
                        pill.button.remove_css_class("drop-merge-target");
                    }
                }
                let already_selected = self
                    .tab_view
                    .selected_page()
                    .is_some_and(|p| p.as_ptr() as usize == target_ptr);
                if already_selected {
                    self.cancel_spring_timer();
                } else {
                    let same_timer = self
                        .spring_timer
                        .borrow()
                        .as_ref()
                        .is_some_and(|(ptr, _)| *ptr == target_ptr);
                    if !same_timer {
                        self.cancel_spring_timer();
                        let tv_weak = self.tab_view.downgrade();
                        let page_weak = target_page.downgrade();
                        let timer_cell = Rc::clone(&self.spring_timer);
                        let src = glib::timeout_add_local_once(
                            Duration::from_millis(380),
                            move || {
                                *timer_cell.borrow_mut() = None;
                                if let (Some(tv), Some(pg)) =
                                    (tv_weak.upgrade(), page_weak.upgrade())
                                {
                                    tv.set_selected_page(&pg);
                                }
                            },
                        );
                        *self.spring_timer.borrow_mut() = Some((target_ptr, src));
                    }
                }
            }
            DropStripTarget::NoOp => {
                self.clear_drop_feedback();
            }
            DropStripTarget::InsertAt { bar_x, .. } => {
                self.cancel_spring_timer();
                for pill in self.pills.borrow().iter() {
                    pill.button.remove_css_class("drop-merge-target");
                }
                let changed = self
                    .indicator_x
                    .get()
                    .is_none_or(|prev| (prev - *bar_x).abs() > 0.5);
                if changed {
                    self.indicator_x.set(Some(*bar_x));
                    self.drop_indicator.set_visible(true);
                    self.drop_indicator.queue_draw();
                }
            }
        }
    }

    fn classify_drop(&self, x: f64) -> DropStripTarget {
        drag::peek_active_drag(|p| self.classify_drop_with_payload(x, Some(p)))
            .unwrap_or_else(|| self.classify_drop_with_payload(x, None))
    }

    fn classify_drop_with_payload(&self, x: f64, payload: Option<&DragPayload>) -> DropStripTarget {
        let hadj = self.scroller.hadjustment().value();
        let abs_x = x + hadj;
        let pills = self.pills.borrow();

        for pill in pills.iter() {
            if let Some(bounds) = pill.button.compute_bounds(&self.row_box) {
                let bx = bounds.x() as f64;
                let bw = bounds.width() as f64;
                if abs_x >= bx + bw * 0.25 && abs_x <= bx + bw * 0.75 {
                    let eligible = match payload {
                        Some(DragPayload::Tab { page, .. }) => *page != pill.page,
                        // A pane's own tab is already showing; dropping on
                        // its button would only shuffle the pane.
                        Some(DragPayload::Pane { source_page, .. }) => *source_page != pill.page,
                        None => true,
                    };
                    if eligible {
                        return DropStripTarget::MergeInto(pill.page.clone());
                    }
                    return DropStripTarget::NoOp;
                }
            }
        }

        let mut idx = 0i32;
        let mut rects: Vec<(f64, f64)> = Vec::with_capacity(pills.len());
        for pill in pills.iter() {
            if let Some(bounds) = pill.button.compute_bounds(&self.row_box) {
                let bx = bounds.x() as f64;
                let bw = bounds.width() as f64;
                rects.push((bx, bx + bw));
                if abs_x > bx + bw * 0.5 {
                    idx += 1;
                }
            }
        }

        let same_tab_noop = match payload {
            Some(DragPayload::Tab {
                source_view, page, ..
            }) if *source_view == self.tab_view => {
                let pos = self.tab_view.page_position(page);
                idx == pos || idx == pos + 1
            }
            Some(DragPayload::Pane {
                source_view,
                source_page,
                source_tree,
                ..
            }) if *source_view == self.tab_view && source_tree.pane_count() <= 1 => {
                let pos = self.tab_view.page_position(source_page);
                idx == pos || idx == pos + 1
            }
            _ => false,
        };
        if same_tab_noop {
            return DropStripTarget::NoOp;
        }
        let max_w = (self.scroller.width() as f64 - 3.0).max(1.0);
        let raw_bar_x = if rects.is_empty() {
            2.0
        } else if idx <= 0 {
            rects[0].0 - hadj
        } else if (idx as usize) >= rects.len() {
            rects.last().unwrap().1 - hadj
        } else {
            let prev_r = rects[idx as usize - 1].1;
            let next_l = rects[idx as usize].0;
            (prev_r + next_l) * 0.5 - hadj
        };
        let bar_x = raw_bar_x.clamp(1.0, max_w);
        DropStripTarget::InsertAt { idx, bar_x }
    }

    fn wire_model(self: &Rc<Self>) {
        self.tab_view.connect_page_attached(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |_, _, _| {
                strip.rebuild();
            }
        ));

        self.tab_view.connect_page_detached(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |_, page, _| {
                let key = page.as_ptr() as usize;
                strip.states.borrow_mut().remove(&key);
                strip.multi_selected.borrow_mut().remove(&key);
                strip.rebuild();
            }
        ));

        self.tab_view.connect_page_reordered(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |_, _, _| {
                strip.rebuild();
            }
        ));

        self.tab_view.connect_selected_page_notify(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |_| {
                strip.sync_selected();
                strip.reveal_selected();
            }
        ));

        self.scroller.connect_map(glib::clone!(#[weak(rename_to = strip)] self, move |_| {
            let strip_idle = strip.clone();
            glib::idle_add_local_once(move || {
                strip_idle.relayout_widths();
            });
        }));

        self.rebuild();
    }

    fn sync_selected(&self) {
        let selected = self.tab_view.selected_page();
        let multi = self.multi_selected.borrow();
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
            if multi.contains(&(pill.page.as_ptr() as usize)) {
                pill.button.add_css_class("multi-selected");
            } else {
                pill.button.remove_css_class("multi-selected");
            }
        }
    }

    /// Scrolls the strip just far enough to show the selected tab, once it
    /// has been laid out. A drag scrolls the strip itself: leave it alone.
    fn reveal_selected(self: &Rc<Self>) {
        let frames = Cell::new(0u8);
        self.scroller.add_tick_callback(glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] glib::ControlFlow::Break,
            move |_, _| {
                if drag::peek_active_drag(|_| ()).is_some() {
                    return glib::ControlFlow::Break;
                }
                let bounds = strip.tab_view.selected_page().and_then(|sel| {
                    let pills = strip.pills.borrow();
                    // A tab not laid out yet reports a small box at a bogus x.
                    let pill = pills.iter().find(|p| p.page == sel && p.button.width() > 0)?;
                    pill.button.compute_bounds(&strip.row_box)
                });
                let Some(b) = bounds else {
                    // Not laid out yet: retry for a few frames, then give up.
                    frames.set(frames.get() + 1);
                    return if frames.get() < 10 {
                        glib::ControlFlow::Continue
                    } else {
                        glib::ControlFlow::Break
                    };
                };
                let hadj = strip.scroller.hadjustment();
                let pad_x = TAB_GAP as f64;
                let (left, right) = (
                    (b.x() as f64 - pad_x).max(0.0),
                    b.x() as f64 + b.width() as f64 + pad_x,
                );
                let max = (hadj.upper() - hadj.page_size()).max(hadj.lower());
                // A tab wider than the strip shows its start.
                let next = hadj
                    .value()
                    .clamp((right - hadj.page_size()).min(left), left)
                    .clamp(hadj.lower(), max);
                hadj.set_value(next);
                glib::ControlFlow::Break
            }
        ));
    }

    fn rebuild(self: &Rc<Self>) {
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

    fn build_pill(self: &Rc<Self>, page: &adw::TabPage) -> TabPillWidgets {
        let button = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        button.add_css_class("zen-tab");
        button.set_valign(gtk4::Align::Center);

        let icon = ProgramIcon::new(program_icon::TERMINAL);
        icon.widget().add_css_class("zen-tab-icon");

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
        let glyph_click = gtk4::GestureClick::new();
        glyph_click.set_button(1);
        let states_g = Rc::clone(&self.states);
        let cbs_g = Rc::clone(&self.callbacks);
        let pg_g = page.clone();
        let glyph_weak = layout_glyph.downgrade();
        glyph_click.connect_pressed(move |g, _, x, y| {
            let Some(gw) = glyph_weak.upgrade() else {
                return;
            };
            let fw = (gw.width() - 2).max(1) as f32;
            let fh = (gw.height() - 2).max(1) as f32;
            let nx = ((x as f32 - 1.0) / fw).clamp(0.0, 1.0);
            let ny = ((y as f32 - 1.0) / fh).clamp(0.0, 1.0);
            let leaf_id = states_g.borrow().get(&page_key).and_then(|vis| {
                vis.layout_rects
                    .iter()
                    .find(|r| nx >= r.x && nx <= r.x + r.w + 0.01 && ny >= r.y && ny <= r.y + r.h + 0.01)
                    .map(|r| r.leaf_id)
            });
            if let Some(lid) = leaf_id {
                g.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(cb) = &*cbs_g.borrow() {
                    (cb.on_focus_pane_in_page)(&pg_g, lid);
                }
            }
        });
        layout_glyph.add_controller(glyph_click);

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

        button.append(icon.widget());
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
        let cards = self.hover_cards.clone();
        motion.connect_enter(move |ctrl, _, _| {
            *hovered_ent.borrow_mut() = true;
            if let Some(st) = stack_weak.upgrade() {
                st.set_visible_child_name("close");
            }
            if let Some(old) = timer_ent.borrow_mut().take() {
                old.remove();
            }
            if let Some(tab) = ctrl.widget() {
                open_card_after(
                    Duration::from_millis(500),
                    tab.downgrade(),
                    pop_weak.clone(),
                    Rc::clone(&timer_ent),
                    cards.clone(),
                );
            }
        });

        let hovered_lv = Rc::clone(&hovered);
        let stack_weak = status_stack.downgrade();
        let tv_weak = self.tab_view.downgrade();
        let page_weak = page.downgrade();
        let timer_lv = Rc::clone(&hover_timer);
        motion.connect_leave(move |_| {
            *hovered_lv.borrow_mut() = false;
            if let Some(old) = timer_lv.borrow_mut().take() {
                old.remove();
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
        let page_clone = page.clone();
        let btn_weak = button.downgrade();
        close_btn.connect_clicked(glib::clone!(#[weak(rename_to = strip)] self, move |_| {
            if let Some(b) = btn_weak.upgrade() {
                *strip.frozen_width.borrow_mut() = Some(b.width().max(144));
            }
            strip.tab_view.close_page(&page_clone);
        }));

        // Left click selects (with Ctrl/Shift multi-select); double-click triggers inline rename
        let left_click = gtk4::GestureClick::new();
        left_click.set_button(1);
        let tv_clone = self.tab_view.clone();
        let page_clone = page.clone();
        let stack_weak = title_stack.downgrade();
        let entry_weak = rename_entry.downgrade();
        let lbl_weak = title_lbl.downgrade();
        let pop_weak = hover_popover.downgrade();
        let timer_press = Rc::clone(&hover_timer);
        left_click.connect_pressed(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |gesture, n_press, _, _| {
                // A card opening under a pressed button would end a drag before it starts.
                if let Some(timer) = timer_press.take() {
                    timer.remove();
                }
                if let Some(p) = pop_weak.upgrade() {
                    p.popdown();
                }
                let state = gesture.current_event_state();
                let ctrl = state.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                let shift = state.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                let key = page_clone.as_ptr() as usize;

                if ctrl {
                    let mut multi = strip.multi_selected.borrow_mut();
                    if multi.is_empty() {
                        if let Some(cur) = tv_clone.selected_page() {
                            multi.insert(cur.as_ptr() as usize);
                        }
                    }
                    if multi.contains(&key) {
                        multi.remove(&key);
                    } else {
                        multi.insert(key);
                    }
                    drop(multi);
                    strip.sync_selected();
                    return;
                }

                if shift {
                    let anchor = tv_clone
                        .selected_page()
                        .map(|p| tv_clone.page_position(&p))
                        .unwrap_or(0);
                    let target = tv_clone.page_position(&page_clone);
                    let (lo, hi) = if anchor <= target {
                        (anchor, target)
                    } else {
                        (target, anchor)
                    };
                    {
                        let mut multi = strip.multi_selected.borrow_mut();
                        multi.clear();
                        for idx in lo..=hi {
                            let pg = tv_clone.nth_page(idx);
                            multi.insert(pg.as_ptr() as usize);
                        }
                    }
                    strip.sync_selected();
                    return;
                }

                strip.clear_multi_selection();
                tv_clone.set_selected_page(&page_clone);
                if n_press == 2 {
                    // Otherwise the title bar maximises the window as well.
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    if let (Some(st), Some(en), Some(lb)) =
                        (stack_weak.upgrade(), entry_weak.upgrade(), lbl_weak.upgrade())
                    {
                        en.set_text(&lb.text());
                        st.set_visible_child_name("rename");
                        en.grab_focus();
                        en.select_region(0, -1);
                    }
                }
            }
        ));
        button.add_controller(left_click);

        // Local tab actions for right-click context menu
        let tab_actions = gtk4::gio::SimpleActionGroup::new();
        let act_rename = gtk4::gio::SimpleAction::new("rename", None);
        let stack_rn = title_stack.downgrade();
        let entry_rn = rename_entry.downgrade();
        let lbl_rn = title_lbl.downgrade();
        act_rename.connect_activate(move |_, _| {
            if let (Some(st), Some(en), Some(lb)) =
                (stack_rn.upgrade(), entry_rn.upgrade(), lbl_rn.upgrade())
            {
                en.set_text(&lb.text());
                st.set_visible_child_name("rename");
                en.grab_focus();
                en.select_region(0, -1);
            }
        });
        tab_actions.add_action(&act_rename);

        let act_close = gtk4::gio::SimpleAction::new("close", None);
        let tv_cl = self.tab_view.clone();
        let pg_cl = page.clone();
        act_close.connect_activate(move |_, _| {
            tv_cl.close_page(&pg_cl);
        });
        tab_actions.add_action(&act_close);
        button.insert_action_group("tab", Some(&tab_actions));

        // Right-click context menu on tab pill
        let right_click = gtk4::GestureClick::new();
        right_click.set_button(3);
        let pg_rc = page.clone();
        let btn_rc = button.downgrade();
        let pop_rc = hover_popover.downgrade();
        right_click.connect_pressed(glib::clone!(
            #[weak(rename_to = strip)] self,
            move |gesture, _, x, y| {
                // Otherwise the title bar opens the window menu as well.
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(p) = pop_rc.upgrade() {
                    p.popdown();
                }
                let Some(btn) = btn_rc.upgrade() else {
                    return;
                };
                let key = pg_rc.as_ptr() as usize;
                let in_multi = strip.multi_selected.borrow().contains(&key);
                if !in_multi {
                    strip.clear_multi_selection();
                    strip.tab_view.set_selected_page(&pg_rc);
                }

                let n_pages = strip.tab_view.n_pages();
                let multi_count = strip.multi_selected.borrow().len();
                let pane_count = strip
                    .states
                    .borrow()
                    .get(&key)
                    .map(|v| v.pane_count)
                    .unwrap_or(1);

                let menu = gtk4::gio::Menu::new();
                let sec_tile = gtk4::gio::Menu::new();
                if multi_count >= 2 {
                    sec_tile.append(
                        Some(&format!("Tile {multi_count} Selected Tabs")),
                        Some("win.tile-selected-tabs"),
                    );
                } else if n_pages > 1 {
                    sec_tile.append(Some("Split with Next Tab"), Some("win.tile-selected-tabs"));
                }
                if n_pages > 1 {
                    sec_tile.append(
                        Some("Move Tab to New Window"),
                        Some("win.move-tab-to-new-window"),
                    );
                }
                if sec_tile.n_items() > 0 {
                    menu.append_section(None, &sec_tile);
                }

                if pane_count >= 2 {
                    let sec_split = gtk4::gio::Menu::new();
                    sec_split.append(Some("Unsplit into Separate Tabs"), Some("win.unsplit-tab"));
                    sec_split.append(Some("Cycle Split Layout"), Some("win.cycle-layout"));
                    sec_split.append(Some("Equalise Splits"), Some("win.equalize-splits"));
                    sec_split.append(Some("Broadcast Input to Tab"), Some("win.toggle-broadcast"));
                    menu.append_section(None, &sec_split);
                }

                let sec_tab = gtk4::gio::Menu::new();
                sec_tab.append(Some("Rename Tab"), Some("tab.rename"));
                sec_tab.append(Some("Duplicate Tab"), Some("win.duplicate-tab"));
                if n_pages > 1 {
                    sec_tab.append(Some("Close Other Tabs"), Some("win.close-other-tabs"));
                }
                sec_tab.append(Some("Close Tab"), Some("tab.close"));
                menu.append_section(None, &sec_tab);

                crate::overlays::show_context_menu(&btn, &menu, x, y);
            }
        ));
        button.add_controller(right_click);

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
        let page_clone = page.clone();
        rename_entry.connect_activate(glib::clone!(#[weak(rename_to = strip)] self, move |entry| {
            let text = entry.text().to_string();
            if let Some(st) = stack_weak.upgrade() {
                st.set_visible_child_name("label");
            }
            if let Some(cb) = &*strip.callbacks.borrow() {
                (cb.on_rename)(page_clone.clone(), Some(text));
            };
        }));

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

        // Drag to reorder, merge into split, or tear out
        let drag_source = gtk4::DragSource::new();
        drag_source.set_actions(gtk4::gdk::DragAction::MOVE);
        let page_clone = page.clone();
        let btn_weak = button.downgrade();
        let active_drag_id: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));
        let active_drag_prep = Rc::clone(&active_drag_id);
        drag_source.connect_prepare(glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] None,
            move |src, _, _| {
                let tree = strip
                    .callbacks
                    .borrow()
                    .as_ref()
                    .and_then(|cb| (cb.on_get_tree)(&page_clone))?;
                let (id, content) = drag::register_drag(DragPayload::Tab {
                    source_view: strip.tab_view.clone(),
                    page: page_clone.clone(),
                    tree,
                });
                active_drag_prep.set(Some(id));
                // DragSource doesn't claim the press, so the title bar's window
                // handle would start moving the window from the same motion.
                src.set_state(gtk4::EventSequenceState::Claimed);
                Some(content)
            }
        ));
        drag_source.connect_drag_begin(move |src, _| {
            if let Some(b) = btn_weak.upgrade() {
                // A still image: it survives the tab strip rebuilding mid-drag.
                let paintable = gtk4::WidgetPaintable::new(Some(&b)).current_image();
                src.set_icon(Some(&paintable), b.width() / 2, b.height() / 2);
            }
        });
        let page_clone = page.clone();
        drag_source.connect_drag_cancel(glib::clone!(
            #[weak(rename_to = strip)] self,
            #[upgrade_or] false,
            move |src, _, reason| {
                let Some(cb) = strip.callbacks.borrow().clone() else {
                    return false;
                };
                if strip.tab_view.n_pages() <= 1 {
                    return false;
                }
                let (view, page) = (strip.tab_view.clone(), page_clone.clone());
                drag::released_outside(src, reason, move || {
                    if view.n_pages() > 1 && drag::view_has_page(&view, &page) {
                        if let Some(tree) = (cb.on_get_tree)(&page) {
                            (cb.on_detach_to_new_window)(view, page, tree);
                        }
                    }
                })
            }
        ));
        let active_drag_end = Rc::clone(&active_drag_id);
        drag_source.connect_drag_end(move |_, _, _| {
            if let Some(id) = active_drag_end.take() {
                drag::cancel_drag(id);
            }
        });
        button.add_controller(drag_source.clone());

        // GTK starts a drag no sooner than 100 ms after the press, but the
        // title bar moves the window at once. Take a quick drag away from it.
        let quick_drag = gtk4::GestureDrag::new();
        quick_drag.connect_drag_update(|g, dx, dy| {
            if g.widget().is_some_and(|w| w.drag_check_threshold(0, 0, dx as i32, dy as i32)) {
                g.set_state(gtk4::EventSequenceState::Claimed);
            }
        });
        button.add_controller(quick_drag.clone());
        quick_drag.group_with(&drag_source);

        let pill = TabPillWidgets {
            page: page.clone(),
            button,
            icon,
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
            callbacks: Rc::clone(&self.callbacks),
        };

        let key = page.as_ptr() as usize;
        if let Some(vis) = self.states.borrow().get(&key) {
            pill.update_visual(vis, None, self.tabs_cfg.borrow().max_width.min(224) as i32, false);
        }

        pill
    }
}
