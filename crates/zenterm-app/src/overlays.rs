use crate::history::{format_relative_age, HistorySearchHit};
use crate::pane::ZenPane;
use gtk4::glib;
use gtk4::prelude::*;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use zenterm_pty::{attach_args, list_containers, ContainerEngine, ContainerInfo, ContainerListError};
use zenterm_vt::{PasteFlag, PasteSafetyReport, QuickSelectMatch, SearchQuery, TerminalSession};

thread_local! {
    static SEARCH_DEBOUNCE: std::cell::Cell<Option<glib::SourceId>> = const { std::cell::Cell::new(None) };
}

/// Opens a right-click menu at `x`, `y` in `parent`.
pub fn show_context_menu(
    parent: &impl IsA<gtk4::Widget>,
    menu: &gtk4::gio::Menu,
    x: f64,
    y: f64,
) {
    let pop = gtk4::PopoverMenu::from_model_full(menu, gtk4::PopoverMenuFlags::NESTED);
    pop.set_parent(parent);
    pop.set_has_arrow(false);
    pop.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    // Items such as "Close Pane" destroy the menu's parent, which must not still
    // hold the menu then.
    let pop_w = pop.downgrade();
    let on_destroy = Rc::new(Cell::new(Some(parent.as_ref().connect_destroy(move |_| {
        if let Some(pop) = pop_w.upgrade() {
            pop.unparent();
        }
    }))));
    pop.connect_closed(move |p| {
        // An item in a submenu runs its action only after the menu has closed.
        let (pop, on_destroy) = (p.clone(), Rc::clone(&on_destroy));
        glib::idle_add_local_once(move || {
            if let (Some(parent), Some(id)) = (pop.parent(), on_destroy.take()) {
                parent.disconnect(id);
                pop.unparent();
            }
        });
    });
    crate::safe_triangle::guard_submenus(&pop);
    // GTK adds the lines between sections from an idle callback and does not
    // make room for them in a menu that is already open, which would hide the
    // last item. Open the menu after that callback.
    glib::idle_add_local_once(move || {
        if pop.parent().is_some_and(|p| p.is_mapped()) {
            pop.popup();
        } else {
            pop.unparent();
        }
    });
}

/// Marks row `sel` of an overlay's list as selected and scrolls it into view.
fn select_row(list: &gtk4::Box, sel: usize) {
    let mut child = list.first_child();
    let mut i = 0;
    while let Some(row) = child {
        if i == sel {
            row.add_css_class("selected");
            if let (Some(scroller), Some(bounds)) = (scroller_of(list), row.compute_bounds(list)) {
                let top = bounds.y() as f64;
                let below = (list.margin_top() + list.margin_bottom()) as f64;
                scroller
                    .vadjustment()
                    .clamp_page(top, top + bounds.height() as f64 + below);
            }
        } else {
            row.remove_css_class("selected");
        }
        child = row.next_sibling();
        i += 1;
    }
}

fn scroller_of(list: &gtk4::Box) -> Option<gtk4::ScrolledWindow> {
    list.ancestor(gtk4::ScrolledWindow::static_type())
        .and_downcast()
}

/// Empties an overlay's list before it is filled again from the top.
fn clear_rows(list: &gtk4::Box) {
    while let Some(row) = list.first_child() {
        list.remove(&row);
    }
    if let Some(scroller) = scroller_of(list) {
        scroller.vadjustment().set_value(0.0);
    }
}

/// Pointer position before the first motion event of an open list.
const POINTER_UNKNOWN: (f64, f64) = (-1.0, -1.0);

/// Whether the pointer really moved over a list row, from a motion event at
/// `x`, `y` in the row. GTK also sends one when a row appears or scrolls under
/// a resting pointer; those must not change the selection.
fn pointer_moved(
    last: &RefCell<(f64, f64)>,
    ctrl: &gtk4::EventControllerMotion,
    sheet: &gtk4::Box,
    x: f64,
    y: f64,
) -> bool {
    // Rows move when the list scrolls, so compare positions in the sheet.
    let point = gtk4::graphene::Point::new(x as f32, y as f32);
    let Some(p) = ctrl.widget().and_then(|w| w.compute_point(sheet, &point)) else {
        return false;
    };
    let now = (p.x() as f64, p.y() as f64);
    let prev = *last.borrow();
    if prev == POINTER_UNKNOWN {
        *last.borrow_mut() = now;
        return false;
    }
    let moved = (prev.0 - now.0).abs() > 1.0 || (prev.1 - now.1).abs() > 1.0;
    if moved {
        *last.borrow_mut() = now;
    }
    moved
}

// ============================================================================
// Command Palette (Ctrl+Shift+P)
// ============================================================================

#[derive(Clone)]
pub struct PaletteItem {
    pub prefix: char,
    pub label: String,
    pub secondary: String,
    pub shortcut: String,
    pub action: Rc<dyn Fn()>,
}

pub struct CommandPalette {
    pub scrim: gtk4::Box,
    sheet: gtk4::Box,
    entry: gtk4::Entry,
    mode_chip: gtk4::Label,
    list_box: gtk4::Box,
    items: Rc<RefCell<Vec<PaletteItem>>>,
    filtered: Rc<RefCell<Vec<(PaletteItem, Vec<u32>)>>>,
    selected_idx: Rc<RefCell<usize>>,
    last_pointer: Rc<RefCell<(f64, f64)>>,
    on_close: Rc<RefCell<Option<Box<dyn Fn()>>>>,
}

impl CommandPalette {
    pub fn new(overlay: &gtk4::Overlay) -> Rc<Self> {
        let scrim = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        scrim.add_css_class("zen-scrim");
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_visible(false);

        let sheet = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        sheet.add_css_class("zen-sheet");
        sheet.set_halign(gtk4::Align::Center);
        sheet.set_valign(gtk4::Align::Start);
        sheet.set_margin_top(76);
        sheet.set_size_request(560, -1);

        let input_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        input_row.add_css_class("zen-palette-input-row");
        let icon = gtk4::Image::from_icon_name("system-search-symbolic");
        icon.set_opacity(0.6);

        let entry = gtk4::Entry::new();
        entry.add_css_class("zen-palette-input");
        entry.set_has_frame(false);
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("Search commands (>), tabs (@), containers (#)…"));

        let mode_chip = gtk4::Label::new(None);
        mode_chip.add_css_class("zen-keycap");
        mode_chip.set_visible(false);

        let esc_cap = gtk4::Label::new(Some("Esc"));
        esc_cap.add_css_class("zen-keycap");

        input_row.append(&icon);
        input_row.append(&entry);
        input_row.append(&mode_chip);
        input_row.append(&esc_cap);

        let scroller = gtk4::ScrolledWindow::new();
        scroller.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroller.set_max_content_height(352); // Ten whole rows
        scroller.set_propagate_natural_height(true);

        let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        list_box.set_margin_top(6);
        list_box.set_margin_bottom(6);
        scroller.set_child(Some(&list_box));

        let footer = gtk4::Label::new(Some("↑↓ navigate  ·  ↵ run  ·  esc close"));
        footer.add_css_class("zen-palette-footer");
        footer.set_xalign(0.0);

        sheet.append(&input_row);
        sheet.append(&scroller);
        sheet.append(&footer);

        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.set_hexpand(true);
        holder.set_vexpand(true);
        holder.append(&sheet);
        scrim.append(&holder);

        overlay.add_overlay(&scrim);

        let pal = Rc::new(Self {
            scrim,
            sheet,
            entry,
            mode_chip,
            list_box,
            items: Rc::new(RefCell::new(Vec::new())),
            filtered: Rc::new(RefCell::new(Vec::new())),
            selected_idx: Rc::new(RefCell::new(0)),
            last_pointer: Rc::new(RefCell::new(POINTER_UNKNOWN)),
            on_close: Rc::new(RefCell::new(None)),
        });

        pal.wire_events();
        pal
    }

    pub fn set_on_close<F: Fn() + 'static>(&self, cb: F) {
        *self.on_close.borrow_mut() = Some(Box::new(cb));
    }

    pub fn open(self: &Rc<Self>, items: Vec<PaletteItem>, window_width: i32) {
        let w = ((window_width as f64) * 0.6).clamp(480.0, 680.0).round() as i32;
        self.sheet.set_size_request(w, -1);
        *self.last_pointer.borrow_mut() = POINTER_UNKNOWN;
        *self.items.borrow_mut() = items;
        *self.selected_idx.borrow_mut() = 0;
        self.entry.set_text("");
        self.refilter();
        self.scrim.set_visible(true);
        self.entry.grab_focus();
    }

    pub fn close(&self) {
        if !self.scrim.is_visible() {
            return;
        }
        self.scrim.set_visible(false);
        // The items hold tabs, which may be closed before the next use.
        self.items.borrow_mut().clear();
        self.filtered.borrow_mut().clear();
        if let Some(cb) = &*self.on_close.borrow() {
            cb();
        }
    }

    pub fn is_open(&self) -> bool {
        self.scrim.is_visible()
    }

    fn wire_events(self: &Rc<Self>) {
        self.entry.connect_changed(glib::clone!(#[weak(rename_to = pal)] self, move |_| {
            *pal.selected_idx.borrow_mut() = 0;
            pal.refilter();
        }));

        self.entry.connect_activate(glib::clone!(#[weak(rename_to = pal)] self, move |_| {
            pal.activate_selected();
        }));

        let key = gtk4::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = pal)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, keyval, _, _| {
                let count = pal.filtered.borrow().len();
                match keyval {
                    gtk4::gdk::Key::Escape => {
                        pal.close();
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Down => {
                        if count > 0 {
                            let mut idx = pal.selected_idx.borrow_mut();
                            *idx = (*idx + 1) % count;
                            drop(idx);
                            pal.update_selection_classes();
                        }
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Up => {
                        if count > 0 {
                            let mut idx = pal.selected_idx.borrow_mut();
                            *idx = if *idx == 0 { count - 1 } else { *idx - 1 };
                            drop(idx);
                            pal.update_selection_classes();
                        }
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        self.entry.add_controller(key);

        // Clicking scrim outside sheet closes palette
        let click = gtk4::GestureClick::new();
        let sheet_weak = self.sheet.downgrade();
        click.connect_pressed(glib::clone!(#[weak(rename_to = pal)] self, move |_, _, x, y| {
            if let Some(s) = sheet_weak.upgrade() {
                if let Some(bounds) = s.compute_bounds(&pal.scrim) {
                    if !bounds.contains_point(&gtk4::graphene::Point::new(x as f32, y as f32)) {
                        pal.close();
                    }
                }
            }
        }));
        self.scrim.add_controller(click);
    }

    fn activate_selected(&self) {
        let idx = *self.selected_idx.borrow();
        let action = self
            .filtered
            .borrow()
            .get(idx)
            .map(|(it, _)| Rc::clone(&it.action));
        self.close();
        if let Some(act) = action {
            act();
        }
    }

    fn refilter(self: &Rc<Self>) {
        let raw = self.entry.text().to_string();
        let trimmed = raw.trim_start();
        let (prefix_filter, query) = if let Some(rest) = trimmed.strip_prefix('>') {
            self.mode_chip.set_text("Commands");
            self.mode_chip.set_visible(true);
            (Some('>'), rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix('@') {
            self.mode_chip.set_text("Tabs");
            self.mode_chip.set_visible(true);
            (Some('@'), rest.trim())
        } else if let Some(rest) = trimmed.strip_prefix('#') {
            self.mode_chip.set_text("Containers");
            self.mode_chip.set_visible(true);
            (Some('#'), rest.trim())
        } else {
            self.mode_chip.set_visible(false);
            (None, trimmed)
        };

        let mut matcher = Matcher::new(NucleoConfig::DEFAULT);
        let pat = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
        let mut results: Vec<(u32, PaletteItem, Vec<u32>)> = Vec::new();
        let mut buf = Vec::new();

        for item in self.items.borrow().iter() {
            if let Some(pf) = prefix_filter {
                if item.prefix != pf {
                    continue;
                }
            }
            if query.is_empty() {
                results.push((100, item.clone(), Vec::new()));
            } else {
                buf.clear();
                let mut indices = Vec::new();
                let hay = Utf32Str::new(&item.label, &mut buf);
                if let Some(score) = pat.indices(hay, &mut matcher, &mut indices) {
                    results.push((score, item.clone(), indices));
                }
            }
        }

        if !query.is_empty() {
            results.sort_by(|a, b| b.0.cmp(&a.0));
        }
        results.truncate(30);

        let list: Vec<(PaletteItem, Vec<u32>)> = results
            .into_iter()
            .map(|(_, it, idxs)| (it, idxs))
            .collect();
        *self.filtered.borrow_mut() = list;
        self.rebuild_rows();
    }

    fn rebuild_rows(self: &Rc<Self>) {
        clear_rows(&self.list_box);

        let filtered = self.filtered.borrow();
        let sel = (*self.selected_idx.borrow()).min(filtered.len().saturating_sub(1));
        *self.selected_idx.borrow_mut() = sel;

        for (idx, (item, match_idxs)) in filtered.iter().enumerate() {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            row.add_css_class("zen-palette-row");
            if idx == sel {
                row.add_css_class("selected");
            }

            let title_lbl = gtk4::Label::new(None);
            title_lbl.add_css_class("zen-palette-title");
            title_lbl.set_xalign(0.0);
            title_lbl.set_hexpand(true);
            title_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            title_lbl.set_markup(&highlight_markup(&item.label, match_idxs));

            row.append(&title_lbl);

            if !item.secondary.is_empty() {
                let sec = gtk4::Label::new(Some(&item.secondary));
                sec.add_css_class("zen-palette-sub");
                sec.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
                row.append(&sec);
            }

            if !item.shortcut.is_empty() {
                let cap = gtk4::Label::new(Some(&item.shortcut));
                cap.add_css_class("zen-keycap");
                cap.set_valign(gtk4::Align::Center);
                row.append(&cap);
            }

            // Mouse hover selects only on actual pointer movement
            let motion = gtk4::EventControllerMotion::new();
            motion.connect_motion(glib::clone!(#[weak(rename_to = pal)] self, move |ctrl, x, y| {
                if pointer_moved(&pal.last_pointer, ctrl, &pal.sheet, x, y) {
                    *pal.selected_idx.borrow_mut() = idx;
                    pal.update_selection_classes();
                }
            }));
            row.add_controller(motion);

            let click = gtk4::GestureClick::new();
            click.connect_pressed(glib::clone!(#[weak(rename_to = pal)] self, move |_, _, _, _| {
                *pal.selected_idx.borrow_mut() = idx;
                pal.activate_selected();
            }));
            row.add_controller(click);

            self.list_box.append(&row);
        }
    }

    fn update_selection_classes(&self) {
        select_row(&self.list_box, *self.selected_idx.borrow());
    }
}

// ============================================================================
// Docker / Podman Container Picker (Ctrl+Shift+D or right-click +)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum EngineFilter {
    All,
    Docker,
    Podman,
}

pub struct DockerPicker {
    pub scrim: gtk4::Box,
    sheet: gtk4::Box,
    entry: gtk4::Entry,
    list_box: gtk4::Box,
    pill_all: gtk4::Button,
    pill_docker: gtk4::Button,
    pill_podman: gtk4::Button,
    filter: Rc<RefCell<EngineFilter>>,
    containers: Rc<RefCell<Vec<ContainerInfo>>>,
    filtered: Rc<RefCell<Vec<ContainerInfo>>>,
    selected_idx: Rc<RefCell<usize>>,
    error_msg: Rc<RefCell<Option<String>>>,
    on_attach: Rc<RefCell<Option<Box<dyn Fn(ContainerInfo, bool, bool)>>>>,
    on_close: Rc<RefCell<Option<Box<dyn Fn()>>>>,
}

impl DockerPicker {
    pub fn new(overlay: &gtk4::Overlay) -> Rc<Self> {
        let scrim = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        scrim.add_css_class("zen-scrim");
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_visible(false);

        let sheet = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        sheet.add_css_class("zen-sheet");
        sheet.set_halign(gtk4::Align::Center);
        sheet.set_valign(gtk4::Align::Start);
        sheet.set_margin_top(76);
        sheet.set_size_request(560, -1);

        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        header.add_css_class("zen-palette-input-row");

        let icon = crate::program_icon::ProgramIcon::new(crate::program_icon::CONTAINER);
        let entry = gtk4::Entry::new();
        entry.add_css_class("zen-palette-input");
        entry.set_has_frame(false);
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("Filter Docker & Podman containers…"));

        let pill_all = gtk4::Button::with_label("All");
        pill_all.add_css_class("zen-picker-pill");
        pill_all.add_css_class("active");
        pill_all.add_css_class("flat");

        let pill_docker = gtk4::Button::with_label("Docker");
        pill_docker.add_css_class("zen-picker-pill");
        pill_docker.add_css_class("flat");

        let pill_podman = gtk4::Button::with_label("Podman");
        pill_podman.add_css_class("zen-picker-pill");
        pill_podman.add_css_class("flat");

        header.append(icon.widget());
        header.append(&entry);
        header.append(&pill_all);
        header.append(&pill_docker);
        header.append(&pill_podman);

        let scroller = gtk4::ScrolledWindow::new();
        scroller.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroller.set_max_content_height(324); // Eight whole rows
        scroller.set_propagate_natural_height(true);

        let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        list_box.set_margin_top(6);
        list_box.set_margin_bottom(6);
        scroller.set_child(Some(&list_box));

        let footer = gtk4::Label::new(Some("↵ open in tab  ·  ⇧↵ open in split  ·  ⌃↵ as root  ·  ⇥ engine"));
        footer.add_css_class("zen-palette-footer");
        footer.set_xalign(0.0);

        sheet.append(&header);
        sheet.append(&scroller);
        sheet.append(&footer);

        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.set_hexpand(true);
        holder.set_vexpand(true);
        holder.append(&sheet);
        scrim.append(&holder);
        overlay.add_overlay(&scrim);

        let dp = Rc::new(Self {
            scrim,
            sheet,
            entry,
            list_box,
            pill_all,
            pill_docker,
            pill_podman,
            filter: Rc::new(RefCell::new(EngineFilter::All)),
            containers: Rc::new(RefCell::new(Vec::new())),
            filtered: Rc::new(RefCell::new(Vec::new())),
            selected_idx: Rc::new(RefCell::new(0)),
            error_msg: Rc::new(RefCell::new(None)),
            on_attach: Rc::new(RefCell::new(None)),
            on_close: Rc::new(RefCell::new(None)),
        });

        dp.wire_events();
        dp
    }

    pub fn set_callbacks<A, C>(&self, on_attach: A, on_close: C)
    where
        A: Fn(ContainerInfo, bool, bool) + 'static,
        C: Fn() + 'static,
    {
        *self.on_attach.borrow_mut() = Some(Box::new(on_attach));
        *self.on_close.borrow_mut() = Some(Box::new(on_close));
    }

    pub fn is_open(&self) -> bool {
        self.scrim.is_visible()
    }

    pub fn open(self: &Rc<Self>) {
        self.entry.set_text("");
        *self.selected_idx.borrow_mut() = 0;
        *self.error_msg.borrow_mut() = None;
        self.containers.borrow_mut().clear();
        self.filtered.borrow_mut().clear();
        self.show_loading_placeholder();
        self.scrim.set_visible(true);
        self.entry.grab_focus();

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(list_containers());
        });

        glib::timeout_add_local(std::time::Duration::from_millis(30), glib::clone!(
            #[weak(rename_to = dp)] self,
            #[upgrade_or] glib::ControlFlow::Break,
            move || {
                if !dp.is_open() {
                    return glib::ControlFlow::Break;
                }
                if let Ok((items, errs)) = rx.try_recv() {
                    *dp.containers.borrow_mut() = items;
                    let err_str = errs.into_iter().next().map(|(eng, e)| match e {
                        ContainerListError::PermissionDenied(m) => {
                            format!("{} permission denied: {m}", eng.cli_name())
                        }
                        ContainerListError::CommandFailed(m) => {
                            format!("{} failed: {m}", eng.cli_name())
                        }
                        ContainerListError::NotInstalled => String::new(),
                    });
                    *dp.error_msg.borrow_mut() = err_str.filter(|s| !s.is_empty());
                    dp.refilter();
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            }
        ));
    }

    pub fn close(&self) {
        if !self.scrim.is_visible() {
            return;
        }
        self.scrim.set_visible(false);
        if let Some(cb) = &*self.on_close.borrow() {
            cb();
        }
    }

    fn show_loading_placeholder(&self) {
        clear_rows(&self.list_box);
        let lbl = gtk4::Label::new(Some("Scanning Docker / Podman containers…"));
        lbl.add_css_class("zen-palette-sub");
        lbl.set_margin_top(16);
        lbl.set_margin_bottom(16);
        self.list_box.append(&lbl);
    }

    fn set_filter(self: &Rc<Self>, f: EngineFilter) {
        *self.filter.borrow_mut() = f;
        for (b, target) in [
            (&self.pill_all, EngineFilter::All),
            (&self.pill_docker, EngineFilter::Docker),
            (&self.pill_podman, EngineFilter::Podman),
        ] {
            if f == target {
                b.add_css_class("active");
            } else {
                b.remove_css_class("active");
            }
        }
        *self.selected_idx.borrow_mut() = 0;
        self.refilter();
    }

    fn wire_events(self: &Rc<Self>) {
        self.pill_all.connect_clicked(glib::clone!(
            #[weak(rename_to = dp)] self,
            move |_| dp.set_filter(EngineFilter::All)
        ));
        self.pill_docker.connect_clicked(glib::clone!(
            #[weak(rename_to = dp)] self,
            move |_| dp.set_filter(EngineFilter::Docker)
        ));
        self.pill_podman.connect_clicked(glib::clone!(
            #[weak(rename_to = dp)] self,
            move |_| dp.set_filter(EngineFilter::Podman)
        ));

        self.entry.connect_changed(glib::clone!(#[weak(rename_to = dp)] self, move |_| {
            *dp.selected_idx.borrow_mut() = 0;
            dp.refilter();
        }));

        // The entry handles a plain Enter itself, before the key handler below.
        self.entry.connect_activate(glib::clone!(
            #[weak(rename_to = dp)] self,
            move |_| dp.activate_selected(false, false)
        ));

        let key = gtk4::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = dp)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, keyval, _, state| {
                let count = dp.filtered.borrow().len();
                match keyval {
                    gtk4::gdk::Key::Escape => {
                        dp.close();
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Tab => {
                        let next = match *dp.filter.borrow() {
                            EngineFilter::All => EngineFilter::Docker,
                            EngineFilter::Docker => EngineFilter::Podman,
                            EngineFilter::Podman => EngineFilter::All,
                        };
                        dp.set_filter(next);
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Down => {
                        if count > 0 {
                            let mut i = dp.selected_idx.borrow_mut();
                            *i = (*i + 1) % count;
                            drop(i);
                            dp.update_selection();
                        }
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Up => {
                        if count > 0 {
                            let mut i = dp.selected_idx.borrow_mut();
                            *i = if *i == 0 { count - 1 } else { *i - 1 };
                            drop(i);
                            dp.update_selection();
                        }
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter => {
                        let as_split = state.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                        let as_root = state.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                        dp.activate_selected(as_split, as_root);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        self.entry.add_controller(key);

        let click = gtk4::GestureClick::new();
        let sheet_weak = self.sheet.downgrade();
        click.connect_pressed(glib::clone!(#[weak(rename_to = dp)] self, move |_, _, x, y| {
            if let Some(s) = sheet_weak.upgrade() {
                if let Some(bounds) = s.compute_bounds(&dp.scrim) {
                    if !bounds.contains_point(&gtk4::graphene::Point::new(x as f32, y as f32)) {
                        dp.close();
                    }
                }
            }
        }));
        self.scrim.add_controller(click);
    }

    fn activate_selected(&self, as_split: bool, as_root: bool) {
        let idx = *self.selected_idx.borrow();
        let item = self.filtered.borrow().get(idx).cloned();
        if let Some(c) = item {
            self.close();
            if let Some(cb) = &*self.on_attach.borrow() {
                cb(c, as_split, as_root);
            }
        }
    }

    fn refilter(self: &Rc<Self>) {
        let q = self.entry.text().to_string().to_ascii_lowercase();
        let f = *self.filter.borrow();
        let items: Vec<ContainerInfo> = self
            .containers
            .borrow()
            .iter()
            .filter(|c| match f {
                EngineFilter::All => true,
                EngineFilter::Docker => c.engine == ContainerEngine::Docker,
                EngineFilter::Podman => c.engine == ContainerEngine::Podman,
            })
            .filter(|c| {
                q.is_empty()
                    || c.name.to_ascii_lowercase().contains(&q)
                    || c.image.to_ascii_lowercase().contains(&q)
            })
            .cloned()
            .collect();
        *self.filtered.borrow_mut() = items;
        self.rebuild_rows();
    }

    fn rebuild_rows(self: &Rc<Self>) {
        clear_rows(&self.list_box);

        if let Some(err) = self.error_msg.borrow().as_ref() {
            let err_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
            err_box.set_margin_start(14);
            err_box.set_margin_end(14);
            err_box.set_margin_top(8);
            err_box.set_margin_bottom(8);
            let lbl = gtk4::Label::new(Some(err));
            lbl.add_css_class("zen-hover-err");
            lbl.set_wrap(true);
            lbl.set_xalign(0.0);
            err_box.append(&lbl);

            if err.to_ascii_lowercase().contains("permission") {
                let fix = gtk4::Button::with_label("Copy fix: sudo usermod -aG docker $USER");
                fix.add_css_class("zen-keycap");
                fix.connect_clicked(|_| {
                    if let Some(d) = gtk4::gdk::Display::default() {
                        d.clipboard().set_text("sudo usermod -aG docker $USER");
                    }
                });
                err_box.append(&fix);
            }
            self.list_box.append(&err_box);
        }

        let items = self.filtered.borrow();
        if items.is_empty() {
            let empty = gtk4::Label::new(Some("No matching containers found"));
            empty.add_css_class("zen-palette-sub");
            empty.set_margin_top(16);
            empty.set_margin_bottom(16);
            self.list_box.append(&empty);
            return;
        }

        let sel = (*self.selected_idx.borrow()).min(items.len().saturating_sub(1));
        *self.selected_idx.borrow_mut() = sel;

        for (idx, c) in items.iter().enumerate() {
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            row.add_css_class("zen-palette-row");
            if idx == sel {
                row.add_css_class("selected");
            }

            let dot = gtk4::Label::new(Some(if c.running { "●" } else { "○" }));
            if c.running {
                dot.add_css_class("zen-docker-running");
            } else {
                dot.add_css_class("zen-palette-sub");
            }

            let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 1);
            text_col.set_hexpand(true);
            let name_lbl = gtk4::Label::new(Some(&c.name));
            name_lbl.add_css_class("zen-palette-title");
            name_lbl.set_xalign(0.0);
            let meta_lbl = gtk4::Label::new(Some(&format!("{} · {}", c.image, c.status)));
            meta_lbl.add_css_class("zen-hover-mono");
            meta_lbl.set_xalign(0.0);
            meta_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
            text_col.append(&name_lbl);
            text_col.append(&meta_lbl);

            let eng_lbl = gtk4::Label::new(Some(c.engine.cli_name()));
            eng_lbl.add_css_class("zen-keycap");
            eng_lbl.set_valign(gtk4::Align::Center);

            row.append(&dot);
            row.append(&text_col);
            row.append(&eng_lbl);

            let click = gtk4::GestureClick::new();
            click.connect_pressed(glib::clone!(#[weak(rename_to = dp)] self, move |g, _, _, _| {
                let mods = g.current_event_state();
                *dp.selected_idx.borrow_mut() = idx;
                dp.activate_selected(
                    mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK),
                    mods.contains(gtk4::gdk::ModifierType::CONTROL_MASK),
                );
            }));
            row.add_controller(click);

            self.list_box.append(&row);
        }
    }

    fn update_selection(&self) {
        select_row(&self.list_box, *self.selected_idx.borrow());
    }
}

pub fn container_spawn_command(info: &ContainerInfo, as_root: bool) -> (PathBuf, Vec<String>) {
    let (cli, args) = attach_args(info, as_root);
    (PathBuf::from(cli), args)
}

// ============================================================================
// Per-Pane Floating Search Pill (Ctrl+Shift+F)
// ============================================================================

pub struct SearchPill {
    pub container: gtk4::Box,
    entry: gtk4::Entry,
    counter_lbl: gtk4::Label,
    case_btn: gtk4::Button,
    regex_btn: gtk4::Button,
    word_btn: gtk4::Button,
    case_sensitive: Rc<RefCell<bool>>,
    regex_mode: Rc<RefCell<bool>>,
    whole_word: Rc<RefCell<bool>>,
    target_pane: Rc<RefCell<Option<ZenPane>>>,
    target_watch: Rc<RefCell<Vec<glib::SignalHandlerId>>>,
    match_count: Rc<RefCell<usize>>,
    current_idx: Rc<RefCell<usize>>,
    on_close: Rc<RefCell<Option<Box<dyn Fn()>>>>,
}

impl SearchPill {
    pub fn new(overlay: &gtk4::Overlay) -> Rc<Self> {
        let container = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        container.add_css_class("zen-search-pill");
        container.set_halign(gtk4::Align::End);
        container.set_valign(gtk4::Align::Start);
        container.set_visible(false);

        let icon = gtk4::Image::from_icon_name("system-search-symbolic");
        icon.set_opacity(0.65);

        let entry = gtk4::Entry::new();
        entry.add_css_class("zen-search-entry");
        entry.set_has_frame(false);
        entry.set_placeholder_text(Some("Find in terminal…"));
        entry.set_hexpand(true);
        entry.set_width_chars(6);
        entry.set_max_width_chars(18);

        let counter_lbl = gtk4::Label::new(Some("0/0"));
        counter_lbl.add_css_class("zen-counter");
        counter_lbl.add_css_class("zen-palette-sub");

        let case_btn = gtk4::Button::with_label("Aa");
        case_btn.add_css_class("zen-search-toggle");
        case_btn.add_css_class("flat");
        case_btn.set_tooltip_text(Some("Match Case"));

        let regex_btn = gtk4::Button::with_label(".*");
        regex_btn.add_css_class("zen-search-toggle");
        regex_btn.add_css_class("flat");
        regex_btn.set_tooltip_text(Some("Regular Expression"));

        let word_btn = gtk4::Button::with_label("ab|");
        word_btn.add_css_class("zen-search-toggle");
        word_btn.add_css_class("flat");
        word_btn.set_tooltip_text(Some("Whole Word"));

        let prev_btn = gtk4::Button::from_icon_name("go-up-symbolic");
        prev_btn.add_css_class("zen-search-toggle");
        prev_btn.add_css_class("flat");

        let next_btn = gtk4::Button::from_icon_name("go-down-symbolic");
        next_btn.add_css_class("zen-search-toggle");
        next_btn.add_css_class("flat");

        let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
        close_btn.add_css_class("zen-search-toggle");
        close_btn.add_css_class("flat");

        container.append(&icon);
        container.append(&entry);
        container.append(&counter_lbl);
        container.append(&case_btn);
        container.append(&regex_btn);
        container.append(&word_btn);
        container.append(&prev_btn);
        container.append(&next_btn);
        container.append(&close_btn);

        overlay.add_overlay(&container);

        let sp = Rc::new(Self {
            container,
            entry,
            counter_lbl,
            case_btn,
            regex_btn,
            word_btn,
            case_sensitive: Rc::new(RefCell::new(false)),
            regex_mode: Rc::new(RefCell::new(false)),
            whole_word: Rc::new(RefCell::new(false)),
            target_pane: Rc::new(RefCell::new(None)),
            target_watch: Rc::new(RefCell::new(Vec::new())),
            match_count: Rc::new(RefCell::new(0)),
            current_idx: Rc::new(RefCell::new(0)),
            on_close: Rc::new(RefCell::new(None)),
        });

        sp.place_over_target(overlay);
        sp.wire_events(prev_btn, next_btn, close_btn);
        sp
    }

    /// Puts the pill in the top right corner of the pane it searches. In a pane
    /// too narrow for it, it shrinks, then reaches out to the left.
    fn place_over_target(&self, overlay: &gtk4::Overlay) {
        const MARGIN: i32 = 6;
        let container = self.container.downgrade();
        let target = Rc::downgrade(&self.target_pane);
        overlay.connect_get_child_position(move |overlay, child| {
            let container = container.upgrade()?;
            if child != container.upcast_ref::<gtk4::Widget>() {
                return None;
            }
            let target = target.upgrade()?;
            let pane = target.borrow().as_ref()?.root.compute_bounds(overlay)?;
            let (min, natural) = container.preferred_size();
            let width = natural
                .width()
                .min(pane.width() as i32 - 2 * MARGIN)
                .max(min.width());
            let right = (pane.x() + pane.width()) as i32 - MARGIN;
            Some(gtk4::gdk::Rectangle::new(
                (right - width).max(MARGIN),
                pane.y() as i32 + MARGIN,
                width,
                natural.height(),
            ))
        });
    }

    /// Follows the searched pane: moves the pill when the pane is resized and
    /// closes the search when the pane is no longer shown in this window.
    fn watch_target(self: &Rc<Self>, pane: &ZenPane) {
        let container = self.container.downgrade();
        let resized = pane.gl_area.connect_resize(move |_, _, _| {
            if let Some(overlay) = container.upgrade().and_then(|c| c.parent()) {
                overlay.queue_allocate();
            }
        });
        let unmapped = pane.gl_area.connect_unmap(glib::clone!(
            #[weak(rename_to = sp)] self,
            move |area| {
                // Rearranging panes also unmaps them, but only for a moment.
                let sp = sp.clone();
                let area = area.clone();
                glib::idle_add_local_once(move || {
                    let still_target = sp
                        .target_pane
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.gl_area == area);
                    if still_target && (!area.is_mapped() || area.root() != sp.container.root()) {
                        sp.close();
                    }
                });
            }
        ));
        self.target_watch.borrow_mut().extend([resized, unmapped]);
    }

    fn release_target(&self) {
        let Some(pane) = self.target_pane.take() else {
            return;
        };
        for id in self.target_watch.take() {
            pane.gl_area.disconnect(id);
        }
        pane.set_search_highlights(Vec::new(), None);
    }

    pub fn set_on_close<F: Fn() + 'static>(&self, cb: F) {
        *self.on_close.borrow_mut() = Some(Box::new(cb));
    }

    pub fn open_for_pane(self: &Rc<Self>, pane: ZenPane) {
        self.release_target();
        *self.target_pane.borrow_mut() = Some(pane.clone());
        self.watch_target(&pane);
        if let Some(overlay) = self.container.parent() {
            overlay.queue_allocate();
        }
        if !self.container.is_visible() {
            if let Some(sel) = pane.selected_text() {
                let first_line = sel.lines().next().unwrap_or("").trim();
                if !first_line.is_empty() && first_line.len() < 120 {
                    self.entry.set_text(first_line);
                }
            }
            self.container.set_visible(true);
        }
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
        self.run_search(true);
    }

    pub fn close(&self) {
        if !self.container.is_visible() {
            return;
        }
        self.container.set_visible(false);
        self.container.remove_css_class("no-results");
        self.release_target();
        if let Some(cb) = &*self.on_close.borrow() {
            cb();
        }
    }

    fn wire_events(self: &Rc<Self>, prev_btn: gtk4::Button, next_btn: gtk4::Button, close_btn: gtk4::Button) {
        self.entry.connect_changed(glib::clone!(#[weak(rename_to = sp)] self, move |_| {
            // Debounce search-as-you-type: scanning the whole scrollback on
            // every keystroke is wasted work while the user is still typing.
            SEARCH_DEBOUNCE.with(|d| {
                if let Some(src) = d.take() {
                    src.remove();
                }
            });
            let sp2 = sp.clone();
            let src = glib::timeout_add_local_once(std::time::Duration::from_millis(90), move || {
                SEARCH_DEBOUNCE.with(|d| d.set(None));
                sp2.run_search(true);
            });
            SEARCH_DEBOUNCE.with(|d| d.set(Some(src)));
        }));

        self.entry.connect_activate(glib::clone!(#[weak(rename_to = sp)] self, move |_| sp.step(1)));

        self.case_btn.connect_clicked(glib::clone!(#[weak(rename_to = sp)] self, move |b| {
            let mut v = sp.case_sensitive.borrow_mut();
            *v = !*v;
            if *v { b.add_css_class("active"); } else { b.remove_css_class("active"); }
            drop(v);
            sp.run_search(true);
        }));

        self.regex_btn.connect_clicked(glib::clone!(#[weak(rename_to = sp)] self, move |b| {
            let mut v = sp.regex_mode.borrow_mut();
            *v = !*v;
            if *v { b.add_css_class("active"); } else { b.remove_css_class("active"); }
            drop(v);
            sp.run_search(true);
        }));

        self.word_btn.connect_clicked(glib::clone!(#[weak(rename_to = sp)] self, move |b| {
            let mut v = sp.whole_word.borrow_mut();
            *v = !*v;
            if *v { b.add_css_class("active"); } else { b.remove_css_class("active"); }
            drop(v);
            sp.run_search(true);
        }));

        prev_btn.connect_clicked(glib::clone!(#[weak(rename_to = sp)] self, move |_| sp.step(-1)));
        next_btn.connect_clicked(glib::clone!(#[weak(rename_to = sp)] self, move |_| sp.step(1)));
        close_btn.connect_clicked(glib::clone!(#[weak(rename_to = sp)] self, move |_| sp.close()));

        let key = gtk4::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = sp)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, keyval, _, state| {
                if keyval == gtk4::gdk::Key::Escape {
                    sp.close();
                    return glib::Propagation::Stop;
                }
                if (keyval == gtk4::gdk::Key::Return || keyval == gtk4::gdk::Key::KP_Enter)
                    && state.contains(gtk4::gdk::ModifierType::SHIFT_MASK)
                {
                    sp.step(-1);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        self.entry.add_controller(key);
    }

    fn run_search(&self, jump_last: bool) {
        let Some(pane) = self.target_pane.borrow().clone() else {
            return;
        };
        let pattern = self.entry.text().to_string();
        if pattern.is_empty() {
            self.container.remove_css_class("no-results");
            self.counter_lbl.set_text("0/0");
            *self.match_count.borrow_mut() = 0;
            pane.set_search_highlights(Vec::new(), None);
            return;
        }
        let q = SearchQuery {
            pattern,
            case_sensitive: *self.case_sensitive.borrow(),
            regex: *self.regex_mode.borrow(),
            whole_word: *self.whole_word.borrow(),
        };
        match pane.search(&q) {
            Ok(matches) => {
                let n = matches.len();
                *self.match_count.borrow_mut() = n;
                if n == 0 {
                    self.container.add_css_class("no-results");
                    self.counter_lbl.set_text("No results");
                    pane.set_search_highlights(Vec::new(), None);
                } else {
                    self.container.remove_css_class("no-results");
                    let idx = if jump_last {
                        n - 1
                    } else {
                        (*self.current_idx.borrow()).min(n - 1)
                    };
                    *self.current_idx.borrow_mut() = idx;
                    self.counter_lbl.set_text(&format!("{}/{}", idx + 1, n));
                    pane.set_search_highlights(matches, Some(idx));
                }
            }
            Err(_) => {
                self.container.add_css_class("no-results");
                self.counter_lbl.set_text("Invalid regex");
            }
        }
    }

    fn step(&self, dir: isize) {
        let n = *self.match_count.borrow();
        if n == 0 {
            return;
        }
        let cur = *self.current_idx.borrow() as isize;
        let next = (cur + dir).rem_euclid(n as isize) as usize;
        *self.current_idx.borrow_mut() = next;
        self.run_search(false);
    }
}

// ============================================================================
// Safe Paste Guard
// ============================================================================

pub struct PasteGuardSheet {
    pub scrim: gtk4::Box,
    title_lbl: gtk4::Label,
    subtitle_lbl: gtk4::Label,
    chips_box: gtk4::Box,
    preview_lbl: gtk4::Label,
    more_lbl: gtk4::Label,
    chk_strip_ctrl: gtk4::CheckButton,
    chk_join_lines: gtk4::CheckButton,
    chk_strip_nl: gtk4::CheckButton,
    paste_sanitized_btn: gtk4::Button,
    paste_raw_btn: gtk4::Button,
    raw_text: Rc<RefCell<String>>,
    target_pane: Rc<RefCell<Option<ZenPane>>>,
    on_close: Rc<RefCell<Option<Box<dyn Fn()>>>>,
}

impl PasteGuardSheet {
    pub fn new(overlay: &gtk4::Overlay) -> Rc<Self> {
        let scrim = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        scrim.add_css_class("zen-scrim");
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_visible(false);

        let sheet = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        sheet.add_css_class("zen-sheet");
        sheet.set_halign(gtk4::Align::Center);
        sheet.set_valign(gtk4::Align::End);
        sheet.set_margin_bottom(24);
        sheet.set_size_request(520, -1);
        sheet.set_margin_start(16);
        sheet.set_margin_end(16);

        let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        inner.set_margin_top(16);
        inner.set_margin_bottom(16);
        inner.set_margin_start(16);
        inner.set_margin_end(16);

        let title_lbl = gtk4::Label::new(None);
        title_lbl.add_css_class("zen-hover-title");
        title_lbl.set_xalign(0.0);

        let subtitle_lbl = gtk4::Label::new(None);
        subtitle_lbl.add_css_class("zen-hover-sub");
        subtitle_lbl.set_xalign(0.0);

        let chips_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);

        let preview_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
        preview_box.add_css_class("zen-paste-preview");
        let preview_lbl = gtk4::Label::new(None);
        preview_lbl.set_xalign(0.0);
        preview_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        preview_lbl.set_max_width_chars(72);
        let more_lbl = gtk4::Label::new(None);
        more_lbl.add_css_class("zen-palette-sub");
        more_lbl.set_xalign(0.0);
        more_lbl.set_visible(false);
        preview_box.append(&preview_lbl);
        preview_box.append(&more_lbl);

        let options_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        let chk_strip_ctrl = gtk4::CheckButton::with_label("Strip control chars");
        let chk_join_lines = gtk4::CheckButton::with_label("Join lines");
        let chk_strip_nl = gtk4::CheckButton::with_label("Remove trailing ⏎");
        options_box.append(&chk_strip_ctrl);
        options_box.append(&chk_join_lines);
        options_box.append(&chk_strip_nl);

        let btn_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        btn_row.set_halign(gtk4::Align::End);
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let paste_raw_btn = gtk4::Button::with_label("Paste Anyway");
        let paste_sanitized_btn = gtk4::Button::with_label("Paste");
        paste_sanitized_btn.add_css_class("suggested-action");

        btn_row.append(&cancel_btn);
        btn_row.append(&paste_raw_btn);
        btn_row.append(&paste_sanitized_btn);

        inner.append(&title_lbl);
        inner.append(&subtitle_lbl);
        inner.append(&chips_box);
        inner.append(&preview_box);
        inner.append(&options_box);
        inner.append(&btn_row);
        sheet.append(&inner);

        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.set_hexpand(true);
        holder.set_vexpand(true);
        let spacer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        spacer.set_vexpand(true);
        holder.append(&spacer);
        holder.append(&sheet);
        scrim.append(&holder);
        overlay.add_overlay(&scrim);

        let pg = Rc::new(Self {
            scrim,
            title_lbl,
            subtitle_lbl,
            chips_box,
            preview_lbl,
            more_lbl,
            chk_strip_ctrl,
            chk_join_lines,
            chk_strip_nl,
            paste_sanitized_btn,
            paste_raw_btn,
            raw_text: Rc::new(RefCell::new(String::new())),
            target_pane: Rc::new(RefCell::new(None)),
            on_close: Rc::new(RefCell::new(None)),
        });

        pg.wire_events(cancel_btn);
        pg
    }

    pub fn set_on_close<F: Fn() + 'static>(&self, cb: F) {
        *self.on_close.borrow_mut() = Some(Box::new(cb));
    }

    pub fn open(&self, pane: ZenPane, text: String, report: PasteSafetyReport, target_name: String) {
        *self.target_pane.borrow_mut() = Some(pane);
        *self.raw_text.borrow_mut() = text;

        self.title_lbl.set_text(&format!(
            "Paste {} {} ({}) into {}?",
            report.line_count,
            if report.line_count == 1 { "line" } else { "lines" },
            glib::format_size(report.byte_len as u64),
            target_name
        ));

        let unbracketed = report
            .flags
            .iter()
            .any(|f| matches!(f, PasteFlag::UnbracketedMultiline { .. }));
        if report.dangerous {
            self.subtitle_lbl.set_text(
                "Detected escape sequences or control characters — review before pasting.",
            );
        } else if unbracketed {
            self.subtitle_lbl
                .set_text("Bracketed paste is off — each line runs as it is pasted.");
        } else {
            self.subtitle_lbl
                .set_text("Large or multi-line clipboard content.");
        }

        while let Some(c) = self.chips_box.first_child() {
            self.chips_box.remove(&c);
        }
        for flag in &report.flags {
            match flag {
                PasteFlag::ControlChars(list) => {
                    for item in list.iter().take(4) {
                        let c = gtk4::Label::new(Some(item));
                        c.add_css_class("zen-chip-error");
                        self.chips_box.append(&c);
                    }
                }
                PasteFlag::BracketedPasteEscape => {
                    let c = gtk4::Label::new(Some("ESC[201~ breakout"));
                    c.add_css_class("zen-chip-error");
                    self.chips_box.append(&c);
                }
                PasteFlag::TrailingNewline => {
                    let c = gtk4::Label::new(Some("⏎ runs immediately"));
                    c.add_css_class("zen-chip-warn");
                    self.chips_box.append(&c);
                }
                _ => {}
            }
        }

        let preview = report
            .preview_lines
            .iter()
            .enumerate()
            .map(|(i, l)| format!("{:>2} | {l}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        self.preview_lbl.set_text(&preview);
        if report.remaining_lines > 0 {
            self.more_lbl
                .set_text(&format!("…and {} more lines", report.remaining_lines));
            self.more_lbl.set_visible(true);
        } else {
            self.more_lbl.set_visible(false);
        }

        self.chk_strip_ctrl.set_active(report.dangerous);
        self.chk_join_lines.set_active(false);
        self.chk_strip_nl.set_active(
            report
                .flags
                .iter()
                .any(|f| matches!(f, PasteFlag::TrailingNewline)),
        );

        if report.dangerous {
            self.paste_sanitized_btn.set_label("Paste Sanitised");
            self.paste_raw_btn.set_visible(true);
        } else {
            self.paste_sanitized_btn.set_label("Paste");
            self.paste_raw_btn.set_visible(false);
        }

        self.scrim.set_visible(true);
        self.paste_sanitized_btn.grab_focus();
    }

    pub fn close(&self) {
        if !self.scrim.is_visible() {
            return;
        }
        self.scrim.set_visible(false);
        *self.target_pane.borrow_mut() = None;
        if let Some(cb) = &*self.on_close.borrow() {
            cb();
        }
    }

    fn wire_events(self: &Rc<Self>, cancel_btn: gtk4::Button) {
        cancel_btn.connect_clicked(glib::clone!(#[weak(rename_to = pg)] self, move |_| pg.close()));

        self.paste_sanitized_btn.connect_clicked(glib::clone!(
            #[weak(rename_to = pg)] self,
            move |_| {
                let sanitized = TerminalSession::sanitize_paste(
                    &pg.raw_text.borrow(),
                    pg.chk_strip_ctrl.is_active(),
                    pg.chk_join_lines.is_active(),
                    pg.chk_strip_nl.is_active(),
                );
                let pane = pg.target_pane.borrow().clone();
                pg.close();
                if let Some(p) = pane {
                    p.write_paste_text(&sanitized);
                }
            }
        ));

        self.paste_raw_btn.connect_clicked(glib::clone!(#[weak(rename_to = pg)] self, move |_| {
            let raw = pg.raw_text.borrow().clone();
            let pane = pg.target_pane.borrow().clone();
            pg.close();
            if let Some(p) = pane {
                p.write_paste_text(&raw);
            }
        }));

        let key = gtk4::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = pg)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, keyval, _, _| {
                if keyval == gtk4::gdk::Key::Escape {
                    pg.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        self.scrim.add_controller(key);
    }
}

// ============================================================================
// URL Hover Pill
// ============================================================================

#[derive(Clone)]
pub struct UrlHoverPill {
    pub pill: gtk4::Box,
    scheme_lbl: gtk4::Label,
    host_lbl: gtk4::Label,
    path_lbl: gtk4::Label,
    keycap_lbl: gtk4::Label,
}

impl UrlHoverPill {
    pub fn new(overlay: &gtk4::Overlay) -> Self {
        let pill = gtk4::Box::new(gtk4::Orientation::Horizontal, 2);
        pill.add_css_class("zen-url-pill");
        pill.set_halign(gtk4::Align::Start);
        pill.set_valign(gtk4::Align::End);
        pill.set_margin_start(16);
        pill.set_margin_end(16);
        pill.set_margin_bottom(16);
        pill.set_can_target(false);
        pill.set_visible(false);

        let scheme_lbl = gtk4::Label::new(None);
        scheme_lbl.add_css_class("zen-palette-sub");

        let host_lbl = gtk4::Label::new(None);
        host_lbl.add_css_class("zen-hover-title");

        let path_lbl = gtk4::Label::new(None);
        path_lbl.add_css_class("zen-hover-sub");
        path_lbl.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        path_lbl.set_max_width_chars(36);

        let keycap_lbl = gtk4::Label::new(Some("Ctrl+Click"));
        keycap_lbl.add_css_class("zen-keycap");
        keycap_lbl.set_margin_start(6);

        pill.append(&scheme_lbl);
        pill.append(&host_lbl);
        pill.append(&path_lbl);
        pill.append(&keycap_lbl);
        overlay.add_overlay(&pill);

        Self {
            pill,
            scheme_lbl,
            host_lbl,
            path_lbl,
            keycap_lbl,
        }
    }

    pub fn update(&self, hovered: Option<(String, bool)>, rel_x: f64) {
        let Some((uri, ctrl_held)) = hovered else {
            self.pill.set_visible(false);
            return;
        };
        if !ctrl_held {
            self.pill.set_visible(false);
            return;
        }
        if rel_x < 0.45 {
            self.pill.set_halign(gtk4::Align::End);
        } else {
            self.pill.set_halign(gtk4::Align::Start);
        }

        if let Ok(parsed) = url::Url::parse(&uri) {
            let slashes = if parsed.cannot_be_a_base() { "" } else { "//" };
            self.scheme_lbl
                .set_text(&format!("{}:{slashes}", parsed.scheme()));
            let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            self.host_lbl
                .set_text(&format!("{}{port}", parsed.host_str().unwrap_or("")));
            let tail = format!(
                "{}{}",
                parsed.path(),
                parsed
                    .query()
                    .map(|q| format!("?{q}"))
                    .unwrap_or_default()
            );
            self.path_lbl.set_text(&tail);
        } else {
            self.scheme_lbl.set_text("");
            self.host_lbl.set_text(&uri);
            self.path_lbl.set_text("");
        }
        let _ = &self.keycap_lbl;
        self.pill.set_visible(true);
    }
}

// ============================================================================
// QuickSelect Controller (Ctrl+Shift+Space)
// ============================================================================

#[derive(Clone)]
pub struct QuickSelectState {
    pub active: bool,
    pub pane: Option<ZenPane>,
    pub matches: Vec<QuickSelectMatch>,
    pub typed: String,
}

impl Default for QuickSelectState {
    fn default() -> Self {
        Self {
            active: false,
            pane: None,
            matches: Vec::new(),
            typed: String::new(),
        }
    }
}

fn highlight_markup(text: &str, match_indices: &[u32]) -> String {
    let mut out = String::with_capacity(text.len() + match_indices.len() * 24);
    let mut open = false;
    for (idx, ch) in text.chars().enumerate() {
        let hit = match_indices.contains(&(idx as u32));
        if hit != open {
            out.push_str(if hit { "<span foreground=\"#4DA3FF\" weight=\"bold\">" } else { "</span>" });
            open = hit;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            // Pango rejects the whole text for these.
            c if c.is_control() && !matches!(c, '\n' | '\t') => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    if open {
        out.push_str("</span>");
    }
    out
}

// ============================================================================
// Smart Command History Overlay (Ctrl+R / Ctrl+Shift+R)
// ============================================================================

struct HistoryRow {
    root: gtk4::Box,
    dot: gtk4::Label,
    command: gtk4::Label,
    exit: gtk4::Label,
    cwd: gtk4::Label,
    age: gtk4::Label,
}

pub struct HistoryOverlay {
    pub scrim: gtk4::Box,
    sheet: gtk4::Box,
    entry: gtk4::Entry,
    scope_btn: gtk4::Button,
    scroller: gtk4::ScrolledWindow,
    list_box: gtk4::Box,
    /// Row widgets, made as needed and then reused for every search.
    rows: Rc<RefCell<Vec<HistoryRow>>>,
    no_hits: gtk4::Label,
    target_pane: Rc<RefCell<Option<ZenPane>>>,
    cwd_only: Rc<RefCell<bool>>,
    hits: Rc<RefCell<Vec<HistorySearchHit>>>,
    selected_idx: Rc<RefCell<usize>>,
    last_pointer: Rc<RefCell<(f64, f64)>>,
    on_close: Rc<RefCell<Option<Box<dyn Fn()>>>>,
}

impl HistoryOverlay {
    pub fn new(overlay: &gtk4::Overlay) -> Rc<Self> {
        let scrim = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        scrim.add_css_class("zen-scrim");
        scrim.set_hexpand(true);
        scrim.set_vexpand(true);
        scrim.set_visible(false);

        let sheet = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        sheet.add_css_class("zen-sheet");
        sheet.set_halign(gtk4::Align::Center);
        sheet.set_valign(gtk4::Align::Start);
        sheet.set_margin_top(76);
        sheet.set_size_request(600, -1);

        let input_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        input_row.add_css_class("zen-palette-input-row");
        let icon = gtk4::Image::from_icon_name("document-open-recent-symbolic");
        icon.set_opacity(0.65);

        let entry = gtk4::Entry::new();
        entry.add_css_class("zen-palette-input");
        entry.set_has_frame(false);
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("Search command history…"));

        let scope_btn = gtk4::Button::with_label("All");
        scope_btn.add_css_class("zen-picker-pill");
        scope_btn.add_css_class("flat");
        scope_btn.set_focusable(false);
        scope_btn.set_tooltip_text(Some("Toggle All vs This Directory (Tab)"));

        let esc_cap = gtk4::Label::new(Some("Esc"));
        esc_cap.add_css_class("zen-keycap");

        input_row.append(&icon);
        input_row.append(&entry);
        input_row.append(&scope_btn);
        input_row.append(&esc_cap);

        let scroller = gtk4::ScrolledWindow::new();
        scroller.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scroller.set_max_content_height(352); // Ten whole rows
        scroller.set_propagate_natural_height(true);

        let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        list_box.set_margin_top(6);
        list_box.set_margin_bottom(6);
        scroller.set_child(Some(&list_box));

        let footer = gtk4::Label::new(Some(
            "↵ insert  ·  Shift+↵ run  ·  Tab this dir  ·  'exact  ^start  !without  ·  esc close",
        ));
        footer.add_css_class("zen-palette-footer");
        footer.set_xalign(0.0);

        let no_hits = gtk4::Label::new(Some("No matching commands in history"));
        no_hits.add_css_class("zen-palette-sub");
        no_hits.set_margin_top(18);
        no_hits.set_margin_bottom(18);

        sheet.append(&input_row);
        sheet.append(&scroller);
        sheet.append(&no_hits);
        sheet.append(&footer);

        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.set_hexpand(true);
        holder.set_vexpand(true);
        holder.append(&sheet);
        scrim.append(&holder);

        overlay.add_overlay(&scrim);

        let h = Rc::new(Self {
            scrim,
            sheet,
            entry,
            scope_btn,
            scroller,
            list_box,
            rows: Rc::new(RefCell::new(Vec::new())),
            no_hits,
            target_pane: Rc::new(RefCell::new(None)),
            cwd_only: Rc::new(RefCell::new(false)),
            hits: Rc::new(RefCell::new(Vec::new())),
            selected_idx: Rc::new(RefCell::new(0)),
            last_pointer: Rc::new(RefCell::new(POINTER_UNKNOWN)),
            on_close: Rc::new(RefCell::new(None)),
        });

        h.wire_events();
        h
    }

    pub fn set_on_close<F: Fn() + 'static>(&self, cb: F) {
        *self.on_close.borrow_mut() = Some(Box::new(cb));
    }

    pub fn is_open(&self) -> bool {
        self.scrim.is_visible()
    }

    /// Opens a search for what is typed in `pane` so far.
    pub fn open(self: &Rc<Self>, pane: ZenPane, window_width: i32) {
        let w = ((window_width as f64) * 0.66).clamp(520.0, 760.0).round() as i32;
        self.sheet.set_size_request(w, -1);
        *self.last_pointer.borrow_mut() = POINTER_UNKNOWN;
        // Without a pane yet, setting the text doesn't search.
        self.entry.set_text(&pane.typed_command().unwrap_or_default());
        *self.target_pane.borrow_mut() = Some(pane);
        *self.selected_idx.borrow_mut() = 0;
        self.sync_scope_button();
        self.refilter();
        self.scrim.set_visible(true);
        self.entry.grab_focus();
        self.entry.set_position(-1);
    }

    pub fn close(&self) {
        if !self.scrim.is_visible() {
            return;
        }
        self.scrim.set_visible(false);
        *self.target_pane.borrow_mut() = None;
        self.hits.borrow_mut().clear();
        if let Some(cb) = &*self.on_close.borrow() {
            cb();
        }
    }

    fn toggle_scope(self: &Rc<Self>) {
        let mut cur = self.cwd_only.borrow_mut();
        *cur = !*cur;
        drop(cur);
        *self.selected_idx.borrow_mut() = 0;
        self.sync_scope_button();
        self.refilter();
    }

    fn sync_scope_button(&self) {
        if *self.cwd_only.borrow() {
            self.scope_btn.set_label("This Dir");
            self.scope_btn.add_css_class("active");
        } else {
            self.scope_btn.set_label("All");
            self.scope_btn.remove_css_class("active");
        }
    }

    fn wire_events(self: &Rc<Self>) {
        self.entry.connect_changed(glib::clone!(#[weak(rename_to = h)] self, move |_| {
            *h.selected_idx.borrow_mut() = 0;
            h.refilter();
        }));

        // The entry handles a plain Enter itself, before the key handler below.
        self.entry.connect_activate(glib::clone!(
            #[weak(rename_to = h)] self,
            move |_| h.activate_selected(false)
        ));

        self.scope_btn.connect_clicked(glib::clone!(#[weak(rename_to = h)] self, move |_| {
            h.toggle_scope();
            h.entry.grab_focus();
        }));

        let key = gtk4::EventControllerKey::new();
        key.connect_key_pressed(glib::clone!(
            #[weak(rename_to = h)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, keyval, _, state| {
                let count = h.hits.borrow().len();
                let ctrl = state.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                let shift = state.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                match keyval {
                    gtk4::gdk::Key::Escape => {
                        h.close();
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Tab | gtk4::gdk::Key::ISO_Left_Tab => {
                        h.toggle_scope();
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Return | gtk4::gdk::Key::KP_Enter if shift => {
                        h.activate_selected(true);
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Down => {
                        h.move_selection(1, count);
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::Up => {
                        h.move_selection(-1, count);
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::n | gtk4::gdk::Key::N | gtk4::gdk::Key::j | gtk4::gdk::Key::J
                        if ctrl =>
                    {
                        h.move_selection(1, count);
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::p | gtk4::gdk::Key::P | gtk4::gdk::Key::k | gtk4::gdk::Key::K
                        if ctrl =>
                    {
                        h.move_selection(-1, count);
                        glib::Propagation::Stop
                    }
                    gtk4::gdk::Key::r | gtk4::gdk::Key::R if ctrl => {
                        h.move_selection(1, count);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        self.entry.add_controller(key);

        let click = gtk4::GestureClick::new();
        let sheet_weak = self.sheet.downgrade();
        click.connect_pressed(glib::clone!(#[weak(rename_to = h)] self, move |_, _, x, y| {
            if let Some(s) = sheet_weak.upgrade() {
                if let Some(bounds) = s.compute_bounds(&h.scrim) {
                    if !bounds.contains_point(&gtk4::graphene::Point::new(x as f32, y as f32)) {
                        h.close();
                    }
                }
            }
        }));
        self.scrim.add_controller(click);
    }

    fn move_selection(&self, delta: isize, count: usize) {
        if count == 0 {
            return;
        }
        let mut idx = self.selected_idx.borrow_mut();
        let cur = *idx as isize;
        let next = (cur + delta).rem_euclid(count as isize) as usize;
        *idx = next;
        drop(idx);
        self.update_selection_classes();
    }

    fn activate_selected(&self, execute: bool) {
        let idx = *self.selected_idx.borrow();
        let cmd = self.hits.borrow().get(idx).map(|h| h.command.clone());
        let pane = self.target_pane.borrow().clone();
        self.close();
        if let (Some(cmd), Some(p)) = (cmd, pane) {
            p.replace_typed_command(&cmd);
            if execute {
                p.send_text_as_keystrokes("\r");
            }
        }
    }

    fn refilter(self: &Rc<Self>) {
        let Some(pane) = self.target_pane.borrow().clone() else {
            return;
        };
        let cwd_only = *self.cwd_only.borrow();
        *self.hits.borrow_mut() = pane.search_history(&self.entry.text(), cwd_only, 40);
        self.fill_rows();
    }

    fn fill_rows(self: &Rc<Self>) {
        let hits = self.hits.borrow();
        let mut rows = self.rows.borrow_mut();
        while rows.len() < hits.len() {
            let row = self.new_row(rows.len());
            self.list_box.append(&row.root);
            rows.push(row);
        }
        for row in &rows[hits.len()..] {
            row.root.set_visible(false);
        }
        for (row, hit) in rows.iter().zip(hits.iter()) {
            row.show(hit);
        }
        self.scroller.set_visible(!hits.is_empty());
        self.no_hits.set_visible(hits.is_empty());

        let mut sel = self.selected_idx.borrow_mut();
        *sel = (*sel).min(hits.len().saturating_sub(1));
        for (idx, row) in rows.iter().enumerate() {
            if idx == *sel {
                row.root.add_css_class("selected");
            } else {
                row.root.remove_css_class("selected");
            }
        }
        self.scroller.vadjustment().set_value(0.0);
    }

    fn new_row(self: &Rc<Self>, idx: usize) -> HistoryRow {
        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        root.add_css_class("zen-palette-row");

        let dot = gtk4::Label::new(Some("●"));
        let command = gtk4::Label::new(None);
        command.add_css_class("zen-history-cmd");
        command.set_xalign(0.0);
        command.set_hexpand(true);
        command.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        let exit = gtk4::Label::new(None);
        exit.add_css_class("zen-hover-err");
        let cwd = gtk4::Label::new(None);
        cwd.add_css_class("zen-palette-sub");
        cwd.set_ellipsize(gtk4::pango::EllipsizeMode::Middle);
        let age = gtk4::Label::new(None);
        age.add_css_class("zen-palette-sub");
        age.add_css_class("zen-counter");
        for label in [&dot, &command, &exit, &cwd, &age] {
            root.append(label);
        }

        let motion = gtk4::EventControllerMotion::new();
        motion.connect_motion(glib::clone!(#[weak(rename_to = h)] self, move |ctrl, x, y| {
            if pointer_moved(&h.last_pointer, ctrl, &h.sheet, x, y) {
                *h.selected_idx.borrow_mut() = idx;
                h.update_selection_classes();
            }
        }));
        root.add_controller(motion);

        let click = gtk4::GestureClick::new();
        click.connect_pressed(glib::clone!(#[weak(rename_to = h)] self, move |g, _, _, _| {
            let shift = g
                .current_event_state()
                .contains(gtk4::gdk::ModifierType::SHIFT_MASK);
            *h.selected_idx.borrow_mut() = idx;
            h.activate_selected(shift);
        }));
        root.add_controller(click);

        HistoryRow { root, dot, command, exit, cwd, age }
    }

    fn update_selection_classes(&self) {
        select_row(&self.list_box, *self.selected_idx.borrow());
    }
}

impl HistoryRow {
    fn show(&self, hit: &HistorySearchHit) {
        let failed = hit.last_exit_code.filter(|&c| c != 0);
        self.dot.set_css_classes(&[if failed.is_some() { "zen-history-err" } else { "zen-history-ok" }]);
        self.command.set_markup(&highlight_markup(&hit.command, &hit.match_indices));
        set_or_hide(&self.exit, &failed.map(|c| format!("exit {c}")).unwrap_or_default());
        let cwd = hit.cwd.as_deref().unwrap_or_default();
        set_or_hide(&self.cwd, cwd.rsplit('/').find(|s| !s.is_empty()).unwrap_or(cwd));
        set_or_hide(&self.age, &format_relative_age(hit.timestamp));
        self.root.set_visible(true);
    }
}

fn set_or_hide(label: &gtk4::Label, text: &str) {
    label.set_text(text);
    label.set_visible(!text.is_empty());
}
