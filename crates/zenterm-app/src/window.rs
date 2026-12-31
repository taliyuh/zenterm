use crate::drag::{self, DragPayload, DropContext, DropZone, ViewportDropTarget};
use crate::history::SharedHistory;
use crate::overlays::{
    container_spawn_command, CommandPalette, DockerPicker, HistoryOverlay, PaletteItem,
    PasteGuardSheet, QuickSelectState, SearchPill, UrlHoverPill,
};
use crate::pane::{TabMeta, ZenPane, DRAG_THUMB_MAX, DRAG_THUMB_OFFSET};
use crate::session_store::{SavedLeaf, SavedTab, SavedWindow};
use crate::split_tree::{LayoutRect, SplitOrientation, ZenSplitTree};
use crate::tab_strip::{PaneSummary, TabStripCallbacks, TabVisualState, ZenTabStrip};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use zenterm_config::Config;
use zenterm_pty::ContextKind;

pub enum SpawnWindowSource {
    TransferTab {
        source_view: adw::TabView,
        page: adw::TabPage,
        tree: ZenSplitTree,
    },
    Tree(ZenSplitTree),
}

/// One terminal window. The app's list of open windows is what keeps it alive:
/// handlers of its widgets must only hold it weakly (`#[weak]`), or the window
/// and all its widgets would stay in memory after it is closed.
pub struct ZenWindow {
    pub window: adw::ApplicationWindow,
    pub tab_view: adw::TabView,
    pub tab_strip: Rc<ZenTabStrip>,
    topbar: gtk4::Box,
    status_pill: gtk4::Button,
    hud_revealer: gtk4::Revealer,
    hud_label: gtk4::Label,
    hud_hide_source: Rc<RefCell<Option<glib::SourceId>>>,
    trees: Rc<RefCell<HashMap<usize, ZenSplitTree>>>,
    palette: Rc<CommandPalette>,
    docker_picker: Rc<DockerPicker>,
    history_overlay: Rc<HistoryOverlay>,
    search_pill: Rc<SearchPill>,
    paste_guard: Rc<PasteGuardSheet>,
    asking_to_close: std::cell::Cell<bool>,
    /// The user has agreed to stop what still runs.
    pub close_confirmed: std::cell::Cell<bool>,
    url_pill: UrlHoverPill,
    quick_select: Rc<RefCell<QuickSelectState>>,
    history: SharedHistory,
    config: Rc<RefCell<Config>>,
    is_dark: Rc<RefCell<bool>>,
    on_spawn_window: Rc<RefCell<Option<Box<dyn Fn(SpawnWindowSource, i32, i32)>>>>,
    on_open_settings: Rc<RefCell<Option<Box<dyn Fn(adw::ApplicationWindow)>>>>,
}

/// What a `win.` action does.
type WindowAction = Box<dyn Fn(&Rc<ZenWindow>)>;

/// The main menu. All windows share one: GTK (seen in 4.22) never frees a menu
/// with sections once a button has shown it.
fn main_menu() -> gtk4::gio::Menu {
    thread_local! {
        static MENU: gtk4::gio::Menu = build_main_menu();
    }
    MENU.with(Clone::clone)
}

fn build_main_menu() -> gtk4::gio::Menu {
    let menu_model = gtk4::gio::Menu::new();
    let s1 = gtk4::gio::Menu::new();
    s1.append(Some("New Tab"), Some("win.new-tab"));
    s1.append(Some("New Window"), Some("win.new-window"));
    s1.append(Some("Attach to Container…"), Some("win.docker-picker"));
    s1.append(Some("Save Tabs Between Sessions"), Some("app.restore-session"));
    menu_model.append_section(None, &s1);
    let s2 = gtk4::gio::Menu::new();
    s2.append(Some("Command Palette…"), Some("win.command-palette"));
    s2.append(Some("Command History…"), Some("win.history-search"));
    s2.append(Some("Find…"), Some("win.find"));
    s2.append(Some("Split Right"), Some("win.split-horizontal"));
    s2.append(Some("Split Down"), Some("win.split-vertical"));
    menu_model.append_section(None, &s2);
    let s3 = gtk4::gio::Menu::new();
    s3.append(Some("Copy"), Some("win.copy"));
    s3.append(Some("Paste"), Some("win.paste"));
    s3.append(Some("Copy All Scrollback"), Some("win.copy-all"));
    s3.append(Some("Copy Last Command and Output"), Some("win.copy-last-output"));
    menu_model.append_section(None, &s3);
    let s4 = gtk4::gio::Menu::new();
    s4.append(Some("Preferences…"), Some("win.settings"));
    s4.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
    menu_model.append_section(None, &s4);
    menu_model
}

impl ZenWindow {
    pub fn new<W, S>(
        app: &adw::Application,
        config: Config,
        is_dark: bool,
        history: SharedHistory,
        on_spawn_window: W,
        on_open_settings: S,
    ) -> Rc<Self>
    where
        W: Fn(SpawnWindowSource, i32, i32) + 'static,
        S: Fn(adw::ApplicationWindow) + 'static,
    {
        let window = adw::ApplicationWindow::new(app);
        window.add_css_class("zen");
        window.set_title(Some("zenterm"));
        window.set_default_size(1100, 720);

        let overlay = gtk4::Overlay::new();
        overlay.set_widget_name("window-overlay");
        window.set_content(Some(&overlay));

        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        overlay.set_child(Some(&root_box));

        // Unified CSD headerbar inside GtkWindowHandle (never call set_titlebar!)
        let win_handle = gtk4::WindowHandle::new();
        let topbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        topbar.add_css_class("zen-topbar");
        win_handle.set_child(Some(&topbar));

        let start_controls = gtk4::WindowControls::new(gtk4::PackType::Start);
        start_controls
            .bind_property("empty", &start_controls, "visible")
            .sync_create()
            .invert_boolean()
            .build();
        let tab_view = adw::TabView::new();
        tab_view.set_shortcuts(adw::TabViewShortcuts::NONE);
        tab_view.set_hexpand(true);
        tab_view.set_vexpand(true);

        let tab_strip = ZenTabStrip::new(tab_view.clone());
        tab_strip.apply_tabs_config(config.tabs.clone());

        let new_tab_btn = gtk4::Button::from_icon_name("list-add-symbolic");
        new_tab_btn.add_css_class("zen-new-tab-btn");
        new_tab_btn.add_css_class("flat");
        new_tab_btn.set_valign(gtk4::Align::Center);
        new_tab_btn.set_focusable(false);
        new_tab_btn.set_focus_on_click(false);
        new_tab_btn.set_tooltip_text(Some("New Tab (Ctrl+Shift+T) · Right-click for containers"));
        new_tab_btn.set_action_name(Some("win.new-tab"));

        let drag_space = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        drag_space.set_hexpand(true);
        drag_space.set_width_request(64);

        let status_pill = gtk4::Button::new();
        status_pill.add_css_class("zen-status-pill");
        status_pill.add_css_class("flat");
        status_pill.set_valign(gtk4::Align::Center);
        status_pill.set_focusable(false);
        status_pill.set_focus_on_click(false);
        status_pill.set_visible(false);

        let menu_btn = gtk4::MenuButton::new();
        menu_btn.set_icon_name("open-menu-symbolic");
        menu_btn.add_css_class("zen-menu-btn");
        menu_btn.add_css_class("flat");
        menu_btn.set_valign(gtk4::Align::Center);
        menu_btn.set_focusable(false);
        menu_btn.set_focus_on_click(false);
        menu_btn.set_menu_model(Some(&main_menu()));

        let end_controls = gtk4::WindowControls::new(gtk4::PackType::End);

        topbar.append(&start_controls);
        topbar.append(&tab_strip.container);
        topbar.append(&new_tab_btn);
        topbar.append(&drag_space);
        topbar.append(&status_pill);
        topbar.append(&menu_btn);
        topbar.append(&end_controls);

        let frame_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        frame_box.add_css_class("zen-frame");
        frame_box.set_hexpand(true);
        frame_box.set_vexpand(true);

        let viewport_overlay = gtk4::Overlay::new();
        viewport_overlay.set_hexpand(true);
        viewport_overlay.set_vexpand(true);
        viewport_overlay.set_child(Some(&tab_view));

        let drop_overlay = gtk4::DrawingArea::new();
        drop_overlay.set_can_target(false);
        drop_overlay.set_visible(false);
        drop_overlay.set_hexpand(true);
        drop_overlay.set_vexpand(true);
        viewport_overlay.add_overlay(&drop_overlay);
        frame_box.append(&viewport_overlay);

        root_box.append(&win_handle);
        root_box.append(&frame_box);

        let url_pill = UrlHoverPill::new(&overlay);
        let search_pill = SearchPill::new(&overlay);
        let palette = CommandPalette::new(&overlay);
        let docker_picker = DockerPicker::new(&overlay);
        let history_overlay = HistoryOverlay::new(&overlay);
        let paste_guard = PasteGuardSheet::new(&overlay);

        // HUD pill overlay (bottom centre)
        let hud_revealer = gtk4::Revealer::new();
        hud_revealer.set_transition_type(gtk4::RevealerTransitionType::Crossfade);
        hud_revealer.set_transition_duration(140);
        hud_revealer.set_halign(gtk4::Align::Center);
        hud_revealer.set_valign(gtk4::Align::End);
        hud_revealer.set_margin_bottom(4);
        hud_revealer.set_can_target(false);

        let hud_label = gtk4::Label::new(None);
        hud_label.add_css_class("zen-hud-pill");
        // Room for the shadow, which the revealer would cut off.
        hud_label.set_margin_top(12);
        hud_label.set_margin_bottom(20);
        hud_label.set_margin_start(18);
        hud_label.set_margin_end(18);
        hud_revealer.set_child(Some(&hud_label));
        overlay.add_overlay(&hud_revealer);

        let zw = Rc::new(Self {
            window,
            tab_view,
            tab_strip,
            topbar,
            status_pill,
            hud_revealer,
            hud_label,
            hud_hide_source: Rc::new(RefCell::new(None)),
            trees: Rc::new(RefCell::new(HashMap::new())),
            palette,
            docker_picker,
            history_overlay,
            search_pill,
            paste_guard,
            asking_to_close: Default::default(),
            close_confirmed: Default::default(),
            url_pill,
            quick_select: Rc::new(RefCell::new(QuickSelectState::default())),
            history,
            config: Rc::new(RefCell::new(config)),
            is_dark: Rc::new(RefCell::new(is_dark)),
            on_spawn_window: Rc::new(RefCell::new(Some(Box::new(on_spawn_window)))),
            on_open_settings: Rc::new(RefCell::new(Some(Box::new(on_open_settings)))),
        });

        // Right-click on `+` opens Docker picker
        let plus_right = gtk4::GestureClick::new();
        plus_right.set_button(3);
        plus_right.connect_pressed(glib::clone!(#[weak] zw, move |gesture, _, _, _| {
            // Otherwise the title bar opens the window menu as well.
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            zw.open_docker_picker();
        }));
        new_tab_btn.add_controller(plus_right);

        zw.wire_viewport_drop(&viewport_overlay, &drop_overlay);
        zw.apply_density();
        zw.wire_drop_fallbacks(&overlay);
        zw.wire_overlays();
        zw.wire_actions();
        zw.wire_tab_events();
        zw.wire_window_events();
        zw
    }

    pub fn spawn_tab(
        self: &Rc<Self>,
        cwd: Option<PathBuf>,
        program_override: Option<(PathBuf, Vec<String>)>,
    ) {
        let cfg = self.config.borrow().clone();
        let dark = *self.is_dark.borrow();
        let inherited_cwd = cwd.or_else(|| self.active_pane().and_then(|p| p.cwd()));
        let Ok(pane) = ZenPane::new(
            cfg,
            dark,
            inherited_cwd,
            program_override,
            Rc::clone(&self.history),
        ) else {
            self.show_hud("Failed to spawn terminal PTY".to_string());
            return;
        };

        let shown = self.tab_view.selected_page().and_then(|p| self.tree_for_page(&p));
        if let Some([only]) = shown.map(|t| t.all_panes()).as_deref() {
            pane.start_sized_like(only);
        }

        let tree = ZenSplitTree::new(pane.clone());
        let page = self.tab_view.append(&tree.root);
        self.register_tree_page(&page, tree.clone());
        self.wire_pane_callbacks(&page, &tree, &pane);
        self.tab_view.set_selected_page(&page);
        pane.grab_terminal_focus();
    }

    /// Shows a new window. It is laid out first, so that the shell learns its
    /// size and starts while the graphics are still being set up.
    pub fn present_new(&self) {
        thread_local! {
            /// Cleared where the desktop gives windows a size of its own.
            static SIZE_IS_OURS: Cell<bool> = const { Cell::new(true) };
        }
        let window = &self.window;
        let (w, h) = window.default_size();
        let ours = SIZE_IS_OURS.get() && w > 0 && h > 0 && !window.is_maximized() && !window.is_fullscreen();
        if ours {
            // GTK wants to be asked for the size it needs before it is given one.
            window.measure(gtk4::Orientation::Horizontal, -1);
            window.measure(gtk4::Orientation::Vertical, w);
            window.allocate(w, h, -1, None);
        }
        window.present();
        if ours {
            let window = window.downgrade();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                if let Some(window) = window.upgrade().filter(|win| win.is_mapped()) {
                    SIZE_IS_OURS.set((window.width(), window.height()) == (w, h));
                }
            });
        }
    }

    pub fn snapshot_window(&self) -> SavedWindow {
        let selected = self.tab_view.selected_page();
        let n = self.tab_view.n_pages();
        let mut active_tab = 0usize;
        let mut tabs = Vec::with_capacity(n as usize);
        for i in 0..n {
            let page = self.tab_view.nth_page(i);
            if selected.as_ref() == Some(&page) {
                active_tab = tabs.len();
            }
            if let Some(tree) = self.tree_for_page(&page) {
                tabs.push(tree.to_saved_tab());
            }
        }
        SavedWindow {
            width: self.window.width().max(600),
            height: self.window.height().max(400),
            active_tab,
            tabs,
        }
    }

    pub fn restore_tab(self: &Rc<Self>, saved: &SavedTab) -> bool {
        let cfg = self.config.borrow().clone();
        let dark = *self.is_dark.borrow();
        let mut spawn_leaf = |leaf: &SavedLeaf| -> Option<ZenPane> {
            let cwd = leaf
                .cwd
                .as_ref()
                .map(PathBuf::from)
                .filter(|p| p.is_dir());
            let prog = leaf
                .program
                .as_ref()
                .map(|p| (PathBuf::from(p), leaf.args.clone()));
            let pane = ZenPane::new(
                cfg.clone(),
                dark,
                cwd.clone(),
                prog.clone(),
                Rc::clone(&self.history),
            )
            .or_else(|_| {
                if prog.is_some() {
                    ZenPane::new(cfg.clone(), dark, cwd, None, Rc::clone(&self.history))
                } else {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            "spawn failed",
                        ))
                    }
                })
                .ok()?;
            if let Some(custom) = &leaf.custom_title {
                pane.set_custom_title(Some(custom.clone()));
            }
            Some(pane)
        };

        let Some(tree) = ZenSplitTree::from_saved_tab(saved, &mut spawn_leaf) else {
            return false;
        };

        let page = self.tab_view.append(&tree.root);
        self.register_tree_page(&page, tree.clone());
        for pane in tree.all_panes() {
            self.wire_pane_callbacks(&page, &tree, &pane);
        }
        true
    }

    pub fn split_active(
        self: &Rc<Self>,
        orientation: SplitOrientation,
        program_override: Option<(PathBuf, Vec<String>)>,
    ) {
        let Some(page) = self.tab_view.selected_page() else {
            return;
        };
        let Some(tree) = self.tree_for_page(&page) else {
            return;
        };
        let cfg = self.config.borrow().clone();
        let dark = *self.is_dark.borrow();
        let inherited_cwd = tree.active_pane().and_then(|p| p.cwd());
        let Ok(pane) = ZenPane::new(
            cfg,
            dark,
            inherited_cwd,
            program_override,
            Rc::clone(&self.history),
        ) else {
            self.show_hud("Failed to spawn split PTY".to_string());
            return;
        };
        tree.split_active(orientation, pane.clone());
        self.wire_pane_callbacks(&page, &tree, &pane);
        self.sync_page_visual(&page, &tree);
    }

    pub fn adopt_tree_page(self: &Rc<Self>, page: &adw::TabPage, tree: ZenSplitTree) {
        self.register_tree_page(page, tree.clone());
        for pane in tree.all_panes() {
            self.wire_pane_callbacks(page, &tree, &pane);
        }
        self.sync_page_visual(page, &tree);
    }

    pub fn spawn_tab_from_tree(self: &Rc<Self>, tree: ZenSplitTree, insert_idx: Option<i32>) -> adw::TabPage {
        let page = match insert_idx {
            Some(idx) => {
                let clamped = idx.clamp(0, self.tab_view.n_pages());
                self.tab_view.insert(&tree.root, clamped)
            }
            None => self.tab_view.append(&tree.root),
        };
        self.adopt_tree_page(&page, tree.clone());
        self.tab_view.set_selected_page(&page);
        if let Some(p) = tree.active_pane() {
            p.grab_terminal_focus();
        }
        page
    }

    pub fn spawn_tab_from_pane(self: &Rc<Self>, pane: ZenPane, insert_idx: Option<i32>) -> adw::TabPage {
        crate::split_tree::detach_from_parent(&pane.root);
        let tree = ZenSplitTree::new(pane);
        self.spawn_tab_from_tree(tree, insert_idx)
    }

    pub fn merge_tab_into_page(
        self: &Rc<Self>,
        target_page: &adw::TabPage,
        source_view: &adw::TabView,
        source_page: &adw::TabPage,
        source_tree: &ZenSplitTree,
        target_leaf_id: Option<u64>,
        zone: DropZone,
    ) {
        if source_page == target_page || !drag::view_has_page(source_view, source_page) {
            return;
        }
        let Some(target_tree) = self.tree_for_page(target_page) else {
            return;
        };
        let Some(subtree) = source_tree.take_all_subtree() else {
            return;
        };
        source_view.close_page(source_page);
        let paused = target_tree.stop_broadcast();
        target_tree.insert_subtree(target_leaf_id, zone, subtree);
        for pane in target_tree.all_panes() {
            self.wire_pane_callbacks(target_page, &target_tree, &pane);
        }
        self.tab_view.set_selected_page(target_page);
        self.sync_page_visual(target_page, &target_tree);
        if let Some(p) = target_tree.active_pane() {
            p.grab_terminal_focus();
        }
        if paused {
            self.show_broadcast_paused_hud();
        }
    }

    /// Joining a broadcasting tab must not silently send the newcomer's
    /// keystrokes to every pane (or theirs to it), so broadcast is paused.
    fn show_broadcast_paused_hud(&self) {
        self.show_hud("Broadcast paused: a pane joined · Ctrl+Shift+I resumes".to_string());
    }

    pub fn move_pane_to_page(
        self: &Rc<Self>,
        target_page: &adw::TabPage,
        source_view: &adw::TabView,
        source_page: &adw::TabPage,
        source_tree: &ZenSplitTree,
        leaf_id: u64,
        target_leaf_id: Option<u64>,
        zone: DropZone,
    ) {
        let Some(target_tree) = self.tree_for_page(target_page) else {
            return;
        };
        if source_tree.root == target_tree.root {
            if target_tree.move_leaf_within_tree(leaf_id, target_leaf_id, zone) {
                self.sync_page_visual(target_page, &target_tree);
            }
            return;
        }
        let Some((pane, empty)) = source_tree.extract_leaf(leaf_id) else {
            return;
        };
        if empty && drag::view_has_page(source_view, source_page) {
            source_view.close_page(source_page);
        }
        let paused = target_tree.stop_broadcast();
        target_tree.insert_pane(target_leaf_id, zone, pane.clone());
        self.wire_pane_callbacks(target_page, &target_tree, &pane);
        self.tab_view.set_selected_page(target_page);
        self.sync_page_visual(target_page, &target_tree);
        pane.grab_terminal_focus();
        if paused {
            self.show_broadcast_paused_hud();
        }
    }

    pub fn drop_pane_to_new_tab(
        self: &Rc<Self>,
        source_view: &adw::TabView,
        source_page: &adw::TabPage,
        source_tree: &ZenSplitTree,
        leaf_id: u64,
        insert_idx: i32,
    ) {
        if source_tree.pane_count() <= 1 {
            if !drag::view_has_page(source_view, source_page) {
                return;
            }
            let insert_idx = insert_idx.clamp(0, self.tab_view.n_pages());
            if *source_view == self.tab_view {
                // `insert_idx` is a gap between tabs; moving right, the
                // tab's own slot closes up first.
                let pos = self.tab_view.page_position(source_page);
                let target = if insert_idx > pos { insert_idx - 1 } else { insert_idx };
                self.tab_view.reorder_page(source_page, target.min(self.tab_view.n_pages() - 1));
            } else {
                source_view.transfer_page(source_page, &self.tab_view, insert_idx);
                self.adopt_tree_page(source_page, source_tree.clone());
            }
            self.tab_view.set_selected_page(source_page);
            return;
        }
        let Some((pane, empty)) = source_tree.extract_leaf(leaf_id) else {
            return;
        };
        if empty && drag::view_has_page(source_view, source_page) {
            source_view.close_page(source_page);
        }
        self.spawn_tab_from_pane(pane, Some(insert_idx));
    }

    pub fn tear_out_pane_to_new_window(
        &self,
        source_view: &adw::TabView,
        source_page: &adw::TabPage,
        source_tree: &ZenSplitTree,
        leaf_id: u64,
    ) {
        if source_tree.pane_count() <= 1 {
            if !drag::view_has_page(source_view, source_page) {
                return;
            }
            if source_view.n_pages() <= 1 {
                self.show_hud("Already in its own window".to_string());
                return;
            }
            if let Some(cb) = &*self.on_spawn_window.borrow() {
                cb(
                    SpawnWindowSource::TransferTab {
                        source_view: source_view.clone(),
                        page: source_page.clone(),
                        tree: source_tree.clone(),
                    },
                    self.window.width(),
                    self.window.height(),
                );
            }
            return;
        }
        let Some((pane, empty)) = source_tree.extract_leaf(leaf_id) else {
            return;
        };
        if empty && drag::view_has_page(source_view, source_page) {
            source_view.close_page(source_page);
        }
        crate::split_tree::detach_from_parent(&pane.root);
        let new_tree = ZenSplitTree::new(pane);
        if let Some(cb) = &*self.on_spawn_window.borrow() {
            cb(
                SpawnWindowSource::Tree(new_tree),
                self.window.width(),
                self.window.height(),
            );
        }
    }

    fn register_tree_page(self: &Rc<Self>, page: &adw::TabPage, tree: ZenSplitTree) {
        let key = tree.root.as_ptr() as usize;
        self.trees.borrow_mut().insert(key, tree.clone());
        let page_weak = page.downgrade();
        let tree_c = tree.clone();
        tree.set_on_structure_changed(glib::clone!(#[weak(rename_to = zw)] self, move || {
            if let Some(p) = page_weak.upgrade() {
                zw.sync_page_visual(&p, &tree_c);
            }
        }));
        self.sync_page_visual(page, &tree);
    }

    fn wire_pane_callbacks(self: &Rc<Self>, page: &adw::TabPage, tree: &ZenSplitTree, pane: &ZenPane) {
        let page_weak = page.downgrade();
        let tree_c1 = tree.clone();

        let page_weak2 = page.downgrade();
        let tree_c2 = tree.clone();
        let pane_c2 = pane.clone();

        let tree_c3 = tree.clone();
        let pane_c3 = pane.clone();
        let pane_meta = pane.clone();

        let pane_c4 = pane.clone();

        pane.set_on_history_requested(glib::clone!(#[weak(rename_to = zw)] self, move || {
            zw.open_history_overlay();
        }));

        let page_weak_n = page.downgrade();
        let key = pane.key();
        pane.set_on_notification(glib::clone!(#[weak(rename_to = zw)] self, move |title, body| {
            let (Some(app), Some(page)) = (zw.window.application(), page_weak_n.upgrade()) else {
                return;
            };
            let heading = title.unwrap_or_else(|| page.title().to_string());
            let note = gtk4::gio::Notification::new(&heading);
            note.set_body(Some(&body));
            note.set_default_action_and_target_value("app.show-pane", Some(&key.to_variant()));
            app.send_notification(Some(&format!("pane-{key}")), &note);
        }));

        let page_weak_d = page.downgrade();
        let tree_d = tree.clone();
        let pane_d = pane.clone();

        let page_weak_t = page.downgrade();
        let tree_t = tree.clone();
        let pane_t = pane.clone();

        let page_weak_p = page.downgrade();
        let tree_p = tree.clone();
        let pane_p = pane.clone();

        pane.set_pane_tile_callbacks(
            glib::clone!(
                #[weak(rename_to = zw)] self,
                #[upgrade_or] None,
                move || {
                    let source_page = page_weak_d.upgrade()?;
                    let leaf_id = tree_d.leaf_id_for_pane(&pane_d)?;
                    Some(drag::register_drag(DragPayload::Pane {
                        source_view: zw.tab_view.clone(),
                        source_page,
                        source_tree: tree_d.clone(),
                        leaf_id,
                    }))
                }
            ),
            glib::clone!(#[weak(rename_to = zw)] self, move || {
                let Some(source_page) = page_weak_t.upgrade() else {
                    return;
                };
                let Some(leaf_id) = tree_t.leaf_id_for_pane(&pane_t) else {
                    return;
                };
                zw.tear_out_pane_to_new_window(
                    &zw.tab_view,
                    &source_page,
                    &tree_t,
                    leaf_id,
                );
            }),
            glib::clone!(#[weak(rename_to = zw)] self, move || {
                let Some(source_page) = page_weak_p.upgrade() else {
                    return;
                };
                let Some(leaf_id) = tree_p.leaf_id_for_pane(&pane_p) else {
                    return;
                };
                let pos = zw.tab_view.page_position(&source_page) + 1;
                zw.drop_pane_to_new_tab(&zw.tab_view, &source_page, &tree_p, leaf_id, pos);
            }),
            glib::clone!(#[weak(rename_to = zw)] self, move || {
                if let Some(tree) = zw.active_tree() {
                    let (zoomed, idx, total) = tree.toggle_zoom();
                    if zoomed {
                        zw.show_hud(format!("Zoomed · {idx} of {total} · Ctrl+Shift+Z"));
                    }
                }
            }),
        );

        pane.set_callbacks(
            glib::clone!(#[weak(rename_to = zw)] self, move |meta| {
                if let Some(p) = page_weak.upgrade() {
                    if tree_c1
                        .active_pane()
                        .is_some_and(|ap| ap.root == pane_meta.root)
                        || tree_c1.pane_count() == 1
                    {
                        p.set_title(&meta.title);
                        zw.sync_page_visual(&p, &tree_c1);
                    }
                }
            }),
            glib::clone!(#[weak(rename_to = zw)] self, move |msg| {
                zw.show_hud(msg);
            }),
            glib::clone!(#[weak(rename_to = zw)] self, move || {
                let (tree, pane, page) = (tree_c2.clone(), pane_c2.clone(), page_weak2.clone());
                zw.close_pane_of(&tree_c2, &pane_c2, move |zw| {
                    if tree.close_pane(&pane) {
                        if let Some(p) = page.upgrade() {
                            zw.tab_view.close_page(&p);
                        }
                    }
                });
            }),
            move || {
                tree_c3.focus_pane(&pane_c3);
            },
            glib::clone!(#[weak(rename_to = zw)] self, move |hovered, rel_x| {
                zw.url_pill.update(hovered, rel_x);
            }),
            glib::clone!(#[weak(rename_to = zw)] self, move |text, report, target| {
                // The label from a copy just before would cover the sheet.
                zw.hud_revealer.set_reveal_child(false);
                zw
                    .paste_guard
                    .open(pane_c4.clone(), text, report, target);
            }),
        );
    }

    fn sync_page_visual(&self, page: &adw::TabPage, tree: &ZenSplitTree) {
        let Some(active) = tree.active_pane() else {
            return;
        };
        let meta = active.current_meta();
        if page.title() != meta.title {
            page.set_title(&meta.title);
        }
        let pane_count = tree.pane_count();
        let pane_summaries = if pane_count >= 2 {
            let active_id = tree.active_id();
            tree.leaf_panes()
                .into_iter()
                .map(|(leaf_id, p)| {
                    let pm = p.current_meta();
                    PaneSummary {
                        leaf_id,
                        icon: pm.icon,
                        title: pm.title,
                        active: leaf_id == active_id,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let vis = TabVisualState {
            meta: meta.clone(),
            layout_rects: tree.layout_rects(),
            pane_count,
            is_zoomed: tree.is_zoomed(),
            pane_summaries,
        };
        self.tab_strip.update_page_visual(page, vis);
        if self.tab_view.selected_page().as_ref() == Some(page) {
            self.update_available_actions(pane_count);
            self.update_window_context_tint(&meta);
        }
    }

    /// Switches off what has nothing to act on, so that its keys reach the app
    /// in the terminal instead of doing nothing.
    fn update_available_actions(&self, pane_count: usize) {
        let set = |name: &str, on: bool| {
            let action = self.window.lookup_action(name).and_downcast::<gtk4::gio::SimpleAction>();
            if let Some(action) = action.filter(|a| a.is_enabled() != on) {
                action.set_enabled(on);
            }
        };
        for what in ["focus", "resize", "swap"] {
            for side in ["left", "right", "up", "down"] {
                set(&format!("{what}-{side}"), pane_count > 1);
            }
        }
        let tabs = self.tab_view.n_pages() > 1;
        set("prev-tab", tabs);
        set("next-tab", tabs);
        for i in 1..=9 {
            set(&format!("tab-{i}"), tabs);
        }
    }

    /// Brings the pane with this id to the front. Returns whether it is here.
    pub fn show_pane(&self, id: u64) -> bool {
        for page in (0..self.tab_view.n_pages()).map(|i| self.tab_view.nth_page(i)) {
            let Some(tree) = self.tree_for_page(&page) else {
                continue;
            };
            if let Some(pane) = tree.all_panes().into_iter().find(|p| p.key() == id) {
                self.tab_view.set_selected_page(&page);
                tree.focus_pane(&pane);
                self.window.present();
                pane.grab_terminal_focus();
                return true;
            }
        }
        false
    }

    fn tree_for_page(&self, page: &adw::TabPage) -> Option<ZenSplitTree> {
        let key = page.child().as_ptr() as usize;
        self.trees.borrow().get(&key).cloned()
    }

    pub fn active_tree(&self) -> Option<ZenSplitTree> {
        let page = self.tab_view.selected_page()?;
        self.tree_for_page(&page)
    }

    pub fn active_pane(&self) -> Option<ZenPane> {
        self.active_tree()?.active_pane()
    }

    pub fn focus_active_pane(&self) {
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
    }

    pub fn topbar_height(&self) -> i32 {
        self.topbar.height()
    }

    pub fn any_overlay_open(&self) -> bool {
        self.palette.is_open()
            || self.docker_picker.is_open()
            || self.history_overlay.is_open()
            || self.search_pill.container.is_visible()
            || self.paste_guard.scrim.is_visible()
    }

    pub fn apply_config_and_theme(&self, config: Config, is_dark: bool) {
        *self.config.borrow_mut() = config.clone();
        *self.is_dark.borrow_mut() = is_dark;
        self.tab_strip.apply_tabs_config(config.tabs.clone());
        self.apply_density();
        for tree in self.trees.borrow().values() {
            for pane in tree.all_panes() {
                pane.apply_config_and_theme(config.clone(), is_dark);
            }
        }
        if let Some(p) = self.active_pane() {
            let meta = p.current_meta();
            self.update_window_context_tint(&meta);
        }
    }

    /// Ends every pane of a window that is closing.
    pub fn shutdown(&self) {
        let trees: Vec<ZenSplitTree> = self.trees.borrow_mut().drain().map(|(_, t)| t).collect();
        for tree in trees {
            tree.shutdown();
        }
    }

    pub fn set_config_error_pill(&self, msg: Option<String>) {
        if let Some(err) = msg {
            self.status_pill.set_label(&err);
            self.status_pill.set_visible(true);
        } else {
            self.status_pill.set_visible(false);
        }
    }

    pub fn show_hud(&self, msg: String) {
        self.hud_label.set_text(&msg);
        self.hud_revealer.set_reveal_child(true);
        if let Some(old) = self.hud_hide_source.borrow_mut().take() {
            old.remove();
        }
        let rev_weak = self.hud_revealer.downgrade();
        let src_cell = Rc::clone(&self.hud_hide_source);
        let src = glib::timeout_add_local_once(Duration::from_millis(1200), move || {
            if let Some(r) = rev_weak.upgrade() {
                r.set_reveal_child(false);
            }
            *src_cell.borrow_mut() = None;
        });
        *self.hud_hide_source.borrow_mut() = Some(src);
    }

    fn apply_density(&self) {
        if self.config.borrow().appearance.density == zenterm_config::Density::Compact {
            self.window.add_css_class("zen-compact");
        } else {
            self.window.remove_css_class("zen-compact");
        }
    }

    fn update_window_context_tint(&self, meta: &TabMeta) {
        self.window.remove_css_class("zen-ctx-container");
        self.window.remove_css_class("zen-ctx-ssh");
        self.window.remove_css_class("zen-ctx-root");

        let cfg = self.config.borrow();
        if cfg.appearance.context_tint == zenterm_config::ContextTint::Off
            && meta.context_kind != ContextKind::Root
        {
            return;
        }
        match meta.context_kind {
            ContextKind::Container => self.window.add_css_class("zen-ctx-container"),
            ContextKind::Ssh => self.window.add_css_class("zen-ctx-ssh"),
            ContextKind::Root => self.window.add_css_class("zen-ctx-root"),
            ContextKind::Local => {}
        }
        let _ = &self.topbar;
    }

    fn wire_overlays(self: &Rc<Self>) {
        let restore = glib::clone!(#[weak(rename_to = zw)] self, move || {
            if let Some(p) = zw.active_pane() {
                p.grab_terminal_focus();
            }
        });

        self.palette.set_on_close(restore.clone());
        self.history_overlay.set_on_close(restore.clone());
        self.search_pill.set_on_close(restore.clone());
        self.paste_guard.set_on_close(restore.clone());

        self.docker_picker.set_callbacks(
            glib::clone!(#[weak(rename_to = zw)] self, move |container, as_split, as_root| {
                let cmd = container_spawn_command(&container, as_root);
                if as_split {
                    zw.split_active(SplitOrientation::Horizontal, Some(cmd));
                } else {
                    zw.spawn_tab(None, Some(cmd));
                }
            }),
            restore,
        );

        // QuickSelect window-level capture controller
        let qs_ctrl = gtk4::EventControllerKey::new();
        qs_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        qs_ctrl.connect_key_pressed(glib::clone!(
            #[weak(rename_to = zw)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, keyval, _, state| {
                let mut qs = zw.quick_select.borrow_mut();
                if !qs.active {
                    return glib::Propagation::Proceed;
                }
                if keyval == gtk4::gdk::Key::Escape {
                    if let Some(p) = qs.pane.take() {
                        p.set_quick_select(None);
                    }
                    qs.active = false;
                    qs.matches.clear();
                    qs.typed.clear();
                    drop(qs);
                    zw.hud_revealer.set_reveal_child(false);
                    return glib::Propagation::Stop;
                }
                if keyval == gtk4::gdk::Key::BackSpace {
                    qs.typed.pop();
                    if let Some(p) = &qs.pane {
                        p.set_quick_select(Some((qs.matches.clone(), qs.typed.clone())));
                    }
                    return glib::Propagation::Stop;
                }
                if let Some(ch) = keyval.to_unicode() {
                    if ch.is_ascii_alphabetic() {
                        let lc = ch.to_ascii_lowercase();
                        qs.typed.push(lc);
                        let typed_now = qs.typed.clone();
                        let exact = qs.matches.iter().find(|m| m.label == typed_now).cloned();
                        let any_prefix = qs.matches.iter().any(|m| m.label.starts_with(&typed_now));

                        if let Some(matched) = exact {
                            if let Some(p) = qs.pane.take() {
                                p.set_quick_select(None);
                                let shift = state.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                                let ctrl = state.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                                if ctrl {
                                    let uri = match matched.kind {
                                        zenterm_vt::QuickSelectKind::Url => zenterm_vt::link_uri(&matched.text),
                                        _ => matched.text.clone(),
                                    };
                                    crate::renderer::open_uri(&uri);
                                } else {
                                    if let Some(d) = gtk4::gdk::Display::default() {
                                        d.clipboard().set_text(&matched.text);
                                    }
                                    if shift {
                                        p.write_paste_text(&matched.text);
                                    }
                                }
                                let done = if ctrl { "Opened" } else { "Copied" };
                                zw.show_hud(format!("{done} {}", matched.text));
                            }
                            qs.active = false;
                            qs.matches.clear();
                            qs.typed.clear();
                            return glib::Propagation::Stop;
                        } else if !any_prefix {
                            qs.typed.pop();
                        }
                        if let Some(p) = &qs.pane {
                            p.set_quick_select(Some((qs.matches.clone(), qs.typed.clone())));
                        }
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Stop
            }
        ));
        self.window.add_controller(qs_ctrl);

        let ctrl_keys = gtk4::EventControllerKey::new();
        ctrl_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let is_ctrl = |key| matches!(key, gtk4::gdk::Key::Control_L | gtk4::gdk::Key::Control_R);
        ctrl_keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = zw)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if is_ctrl(key) {
                    zw.set_ctrl_held(true);
                }
                glib::Propagation::Proceed
            }
        ));
        ctrl_keys.connect_key_released(glib::clone!(#[weak(rename_to = zw)] self, move |_, key, _, _| {
            if is_ctrl(key) {
                zw.set_ctrl_held(false);
            }
        }));
        self.window.add_controller(ctrl_keys);
    }

    pub fn open_history_overlay(&self) {
        if self.history_overlay.is_open() {
            self.history_overlay.close();
            return;
        }
        if let Some(pane) = self.active_pane() {
            self.history_overlay.open(pane, self.window.width());
        }
    }

    pub fn open_command_palette(&self) {
        if self.palette.is_open() {
            self.palette.close();
            return;
        }
        let mut items = Vec::new();
        let actions: [(&str, &str); 35] = [
            ("New Tab", "new-tab"),
            ("New Window", "new-window"),
            ("Move Tab to New Window", "move-tab-to-new-window"),
            ("Duplicate Tab", "duplicate-tab"),
            ("Close Pane / Tab", "close-tab"),
            ("Split Right", "split-horizontal"),
            ("Split Down", "split-vertical"),
            ("Tile Selected / Adjacent Tabs", "tile-selected-tabs"),
            ("Join Tab into Split…", "join-tab-picker"),
            ("Pop Pane Out to New Tab", "break-pane-to-tab"),
            ("Pop Pane Out to New Window", "break-pane-to-window"),
            ("Unsplit Tab into Separate Tabs", "unsplit-tab"),
            ("Cycle Split Layout", "cycle-layout"),
            ("Rotate Active Split", "rotate-split"),
            ("Equalise Split Ratios", "equalize-splits"),
            ("Toggle Broadcast Input to Tab", "toggle-broadcast"),
            ("Toggle Pane Zoom", "toggle-zoom"),
            ("Search Command History", "history-search"),
            ("Attach to Docker / Podman Container", "docker-picker"),
            ("Find in Terminal", "find"),
            ("QuickSelect Hints", "quick-select"),
            ("Copy Selection", "copy"),
            ("Paste Clipboard", "paste"),
            ("Copy All Scrollback", "copy-all"),
            ("Copy Last Command and Output", "copy-last-output"),
            ("Select Last Command and Output", "select-last-output"),
            ("Clear Scrollback", "clear-scrollback"),
            ("Paste Selection", "paste-selection"),
            ("Previous Prompt", "prev-prompt"),
            ("Next Prompt", "next-prompt"),
            ("Larger Text", "font-inc"),
            ("Smaller Text", "font-dec"),
            ("Normal Text Size", "font-reset"),
            ("Open Settings", "settings"),
            ("Keyboard Shortcuts", "shortcuts"),
        ];
        let app = self.window.application();
        for (label, act_name) in actions {
            let win = self.window.clone();
            let shortcut = match act_name {
                // Both work only in the terminal itself.
                "history-search" => "Ctrl+R".to_string(),
                "paste-selection" => "Shift+Insert".to_string(),
                _ => app.as_ref().map_or(String::new(), |app| crate::shortcuts::label(app, act_name)),
            };
            items.push(PaletteItem {
                prefix: '>',
                label: label.to_string(),
                secondary: String::new(),
                shortcut,
                action: Rc::new(move || {
                    gtk4::prelude::ActionGroupExt::activate_action(&win, act_name, None);
                }),
            });
        }

        let n = self.tab_view.n_pages();
        for i in 0..n {
            let page = self.tab_view.nth_page(i);
            let tv = self.tab_view.clone();
            let page_c = page.clone();
            let secondary = self
                .tree_for_page(&page)
                .and_then(|t| t.active_pane())
                .and_then(|p| p.current_meta().full_cwd)
                .unwrap_or_default();
            items.push(PaletteItem {
                prefix: '@',
                label: format!("{} · Tab {}", page.title(), i + 1),
                secondary,
                shortcut: String::new(),
                action: Rc::new(move || {
                    tv.set_selected_page(&page_c);
                }),
            });
        }

        self.palette.open(items, self.window.width());
    }

    pub fn open_join_tab_picker(self: &Rc<Self>) {
        if self.palette.is_open() {
            self.palette.close();
            return;
        }
        let Some(target_page) = self.tab_view.selected_page() else {
            return;
        };
        let n = self.tab_view.n_pages();
        let mut items = Vec::new();
        for i in 0..n {
            let p = self.tab_view.nth_page(i);
            if p == target_page {
                continue;
            }
            let Some(src_tree) = self.tree_for_page(&p) else {
                continue;
            };
            let secondary = src_tree
                .active_pane()
                .and_then(|ap| ap.current_meta().full_cwd)
                .unwrap_or_default();
            let tp = target_page.clone();
            items.push(PaletteItem {
                prefix: '+',
                label: format!("Join {} · Tab {}", p.title(), i + 1),
                secondary,
                shortcut: String::new(),
                action: Rc::new(glib::clone!(#[weak(rename_to = zw)] self, move || {
                    zw.merge_tab_into_page(&tp, &zw.tab_view, &p, &src_tree, None, DropZone::Right);
                })),
            });
        }
        if items.is_empty() {
            self.show_hud("No other tabs to join".to_string());
            return;
        }
        self.palette.open(items, self.window.width());
    }

    pub fn tile_selected_tabs(self: &Rc<Self>) {
        let mut pages = self.tab_strip.multi_selected_pages();
        if pages.len() < 2 {
            let n = self.tab_view.n_pages();
            if n < 2 {
                self.show_hud("Need at least 2 tabs to tile".to_string());
                return;
            }
            let Some(cur) = self.tab_view.selected_page() else {
                return;
            };
            let pos = self.tab_view.page_position(&cur);
            let other_pos = if pos + 1 < n { pos + 1 } else { pos - 1 };
            let other = self.tab_view.nth_page(other_pos);
            pages = if pos < other_pos {
                vec![cur, other]
            } else {
                vec![other, cur]
            };
        }

        let first_pos = self.tab_view.page_position(&pages[0]);
        let count = pages.len();
        let mut all_panes = Vec::new();
        for p in &pages {
            if let Some(tree) = self.tree_for_page(p) {
                all_panes.extend(tree.extract_all_panes());
            }
        }
        let Some(grid_tree) = ZenSplitTree::build_balanced_grid(all_panes) else {
            return;
        };
        let new_page = self.spawn_tab_from_tree(grid_tree, Some(first_pos));
        for p in &pages {
            self.tab_view.close_page(p);
        }
        self.tab_strip.clear_multi_selection();
        self.tab_view.set_selected_page(&new_page);
        self.show_hud(format!("Tiled {count} tabs"));
    }

    pub fn unsplit_active_tab(self: &Rc<Self>) {
        let Some(page) = self.tab_view.selected_page() else {
            return;
        };
        let Some(tree) = self.tree_for_page(&page) else {
            return;
        };
        if tree.pane_count() <= 1 {
            self.show_hud("Tab has only 1 pane".to_string());
            return;
        }
        let pos = self.tab_view.page_position(&page);
        let panes = tree.extract_all_panes();
        let count = panes.len();
        let mut first_new = None;
        for (offset, pane) in panes.into_iter().enumerate() {
            let pg = self.spawn_tab_from_pane(pane, Some(pos + 1 + offset as i32));
            if first_new.is_none() {
                first_new = Some(pg);
            }
        }
        self.tab_view.close_page(&page);
        if let Some(pg) = first_new {
            self.tab_view.set_selected_page(&pg);
        }
        self.show_hud(format!("Unsplit into {count} tabs"));
    }

    pub fn duplicate_active_tab(self: &Rc<Self>) {
        let Some(pane) = self.active_pane() else {
            return;
        };
        let cwd = pane.cwd();
        let prog = pane.program_override();
        self.spawn_tab(cwd, prog);
    }

    /// Closes one pane of `tree` with `close`, which asks first if a program runs in it.
    /// The last pane goes with its tab, and closing that asks by itself.
    fn close_pane_of(self: &Rc<Self>, tree: &ZenSplitTree, pane: &ZenPane, close: impl FnOnce(&Rc<Self>) + 'static) {
        if tree.pane_count() <= 1 {
            close(self);
            return;
        }
        self.ask_to_close("Close Pane?", std::slice::from_ref(pane), move |zw, yes| {
            if yes {
                close(zw);
            }
        });
    }

    fn finish_closing_page(&self, page: &adw::TabPage) {
        let key = page.child().as_ptr() as usize;
        let tree = self.trees.borrow_mut().remove(&key);
        self.tab_view.close_page_finish(page, true);
        if let Some(tree) = tree {
            tree.shutdown();
        }
        if self.tab_view.n_pages() == 0 {
            self.window.close();
        }
    }

    /// Every pane in this window.
    pub fn all_panes(&self) -> Vec<ZenPane> {
        self.trees.borrow().values().flat_map(|t| t.all_panes()).collect()
    }

    /// The programs running in `panes`, if they are a reason to ask before closing.
    pub fn programs_to_ask_about(&self, panes: &[ZenPane]) -> Vec<String> {
        let mut running: Vec<String> = Vec::new();
        if self.config.borrow().tabs.confirm_close && !self.close_confirmed.get() {
            for name in panes.iter().filter_map(ZenPane::running_program) {
                if !running.contains(&name) {
                    running.push(name);
                }
            }
        }
        running
    }

    /// Calls `then` with whether to close: at once if nothing runs in `panes`, or after asking.
    pub fn ask_to_close(self: &Rc<Self>, heading: &str, panes: &[ZenPane], then: impl FnOnce(&Rc<Self>, bool) + 'static) {
        let mut running = self.programs_to_ask_about(panes);
        if running.is_empty() {
            then(self, true);
            return;
        }
        if self.asking_to_close.replace(true) {
            then(self, false);
            return;
        }
        let more = running.len().saturating_sub(3);
        running.truncate(3);
        let names = running.join(", ") + &(if more > 0 { format!(" and {more} more") } else { String::new() });
        let (verb, them) = if running.len() == 1 { ("is", "it") } else { ("are", "them") };
        let dialog = adw::AlertDialog::new(Some(heading), Some(&format!("{names} {verb} still running. Closing stops {them}.")));
        dialog.add_responses(&[("cancel", "Cancel"), ("close", "Close")]);
        dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("close"));
        dialog.set_close_response("cancel");
        let zw = Rc::downgrade(self);
        dialog.choose(Some(&self.window), gtk4::gio::Cancellable::NONE, move |answer| {
            let Some(zw) = zw.upgrade() else { return };
            zw.asking_to_close.set(false);
            then(&zw, answer == "close");
            if let Some(pane) = zw.active_pane() {
                pane.grab_terminal_focus();
            }
        });
    }

    pub fn close_other_tabs(self: &Rc<Self>) {
        let Some(selected) = self.tab_view.selected_page() else {
            return;
        };
        let mut others = Vec::new();
        for i in 0..self.tab_view.n_pages() {
            let p = self.tab_view.nth_page(i);
            if p != selected {
                others.push(p);
            }
        }
        let panes: Vec<ZenPane> =
            others.iter().filter_map(|p| self.tree_for_page(p)).flat_map(|t| t.all_panes()).collect();
        self.ask_to_close("Close Other Tabs?", &panes, move |zw, yes| {
            if yes {
                zw.close_confirmed.set(true);
                for p in others {
                    zw.tab_view.close_page(&p);
                }
                zw.close_confirmed.set(false);
            }
        });
    }

    pub fn move_active_tab_to_new_window(&self) {
        if self.tab_view.n_pages() <= 1 {
            self.show_hud("Already in its own window".to_string());
            return;
        }
        let Some(page) = self.tab_view.selected_page() else {
            return;
        };
        let Some(tree) = self.tree_for_page(&page) else {
            return;
        };
        if let Some(cb) = &*self.on_spawn_window.borrow() {
            cb(
                SpawnWindowSource::TransferTab {
                    source_view: self.tab_view.clone(),
                    page,
                    tree,
                },
                self.window.width(),
                self.window.height(),
            );
        }
    }

    pub fn open_docker_picker(&self) {
        if self.docker_picker.is_open() {
            self.docker_picker.close();
        } else {
            self.docker_picker.open();
        }
    }

    pub fn open_quick_select(&self) {
        let Some(pane) = self.active_pane() else {
            return;
        };
        let matches = pane.find_quick_select_matches();
        if matches.is_empty() {
            self.show_hud("QuickSelect: no links or hashes visible".to_string());
            return;
        }
        pane.set_quick_select(Some((matches.clone(), String::new())));
        let mut qs = self.quick_select.borrow_mut();
        qs.active = true;
        qs.pane = Some(pane);
        qs.matches = matches;
        qs.typed.clear();
        self.hud_label
            .set_text("QuickSelect · type label · ⇧ paste · ⌃ open · Esc");
        self.hud_revealer.set_reveal_child(true);
    }

    fn wire_tab_events(self: &Rc<Self>) {

        self.tab_strip.set_callbacks(TabStripCallbacks {
            on_rename: Rc::new(glib::clone!(#[weak(rename_to = zw)] self, move |page, new_title| {
                if let Some(tree) = zw.tree_for_page(&page) {
                    if let Some(pane) = tree.active_pane() {
                        pane.set_custom_title(new_title);
                    }
                }
            })),
            on_detach_to_new_window: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                move |src_view, page, tree| {
                    if let Some(cb) = &*zw.on_spawn_window.borrow() {
                        cb(
                            SpawnWindowSource::TransferTab {
                                source_view: src_view,
                                page,
                                tree,
                            },
                            zw.window.width(),
                            zw.window.height(),
                        );
                    };
                }
            )),
            on_get_tree: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                #[upgrade_or] None,
                move |page| zw.tree_for_page(page)
            )),
            on_adopt_tree: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                move |page, tree| zw.adopt_tree_page(page, tree)
            )),
            on_merge_tab: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                move |target_page, src_view, src_page, src_tree| {
                    zw.merge_tab_into_page(
                        target_page,
                        &src_view,
                        &src_page,
                        &src_tree,
                        None,
                        DropZone::Right,
                    );
                }
            )),
            on_drop_pane_new_tab: Rc::new(
                glib::clone!(
                    #[weak(rename_to = zw)] self,
                    move |src_view, src_page, src_tree, leaf_id, idx| {
                        zw.drop_pane_to_new_tab(
                            &src_view,
                            &src_page,
                            &src_tree,
                            leaf_id,
                            idx,
                        );
                    }
                ),
            ),
            on_drop_pane_merge: Rc::new(
                glib::clone!(
                    #[weak(rename_to = zw)] self,
                    move |target_page, src_view, src_page, src_tree, leaf_id| {
                        zw.move_pane_to_page(
                            target_page,
                            &src_view,
                            &src_page,
                            &src_tree,
                            leaf_id,
                            None,
                            DropZone::Right,
                        );
                    }
                ),
            ),
            on_focus_pane_in_page: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                move |page, leaf_id| {
                    zw.tab_view.set_selected_page(page);
                    if let Some(tree) = zw.tree_for_page(page) {
                        tree.focus_leaf_id(leaf_id);
                    }
                }
            )),
            on_pop_out_pane_in_page: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                move |page, leaf_id| {
                    if let Some(tree) = zw.tree_for_page(page) {
                        let pos = zw.tab_view.page_position(page) + 1;
                        zw.drop_pane_to_new_tab(
                            &zw.tab_view,
                            page,
                            &tree,
                            leaf_id,
                            pos,
                        );
                    }
                }
            )),
            on_close_pane_in_page: Rc::new(glib::clone!(
                #[weak(rename_to = zw)] self,
                move |page, leaf_id| {
                    if let Some(tree) = zw.tree_for_page(page) {
                        let Some(pane) = tree.find_pane(leaf_id) else { return };
                        let (page, closing) = (page.clone(), tree.clone());
                        zw.close_pane_of(&tree, &pane, move |zw| {
                            if closing.close_leaf_id(leaf_id) {
                                zw.tab_view.close_page(&page);
                            }
                        });
                    }
                }
            )),
        });

        self.tab_view.connect_selected_page_notify(glib::clone!(
            #[weak(rename_to = zw)] self,
            move |tv| {
                if let Some(page) = tv.selected_page() {
                    if let Some(tree) = zw.tree_for_page(&page) {
                        if let Some(pane) = tree.active_pane() {
                            pane.grab_terminal_focus();
                            zw.sync_page_visual(&page, &tree);
                        }
                    }
                }
            }
        ));

        self.tab_view.connect_page_attached(glib::clone!(
            #[weak(rename_to = zw)] self,
            move |_, page, _| {
                if let Some(tree) = zw.tree_for_page(page) {
                    zw.register_tree_page(page, tree);
                }
            }
        ));

        self.tab_view.connect_close_page(glib::clone!(
            #[weak(rename_to = zw)] self,
            #[upgrade_or] glib::Propagation::Proceed,
            move |_, page| {
                let panes = zw.tree_for_page(page).map_or(Vec::new(), |t| t.all_panes());
                let closing = page.clone();
                let still = panes.clone();
                zw.ask_to_close("Close Tab?", &panes, move |zw, close| {
                    // The program may have ended, and its shell too, while the question was open.
                    if close || still.iter().all(|p| !p.is_alive()) {
                        zw.finish_closing_page(&closing);
                    } else {
                        zw.tab_view.close_page_finish(&closing, false);
                    }
                });
                glib::Propagation::Stop
            }
        ));

        self.tab_view.connect_page_detached(glib::clone!(
            #[weak(rename_to = zw)] self,
            move |tv, page, _| {
                let key = page.child().as_ptr() as usize;
                zw.trees.borrow_mut().remove(&key);
                if tv.n_pages() == 0 {
                    zw.window.close();
                }
            }
        ));
    }

    /// The visible panes' real positions, as shares of the viewport. Uses
    /// the actual allocations, so the 8 px gaps and any position GTK had to
    /// adjust are reflected; falls back to the split ratios.
    fn viewport_rects(tree: &ZenSplitTree, vo: &gtk4::Overlay) -> Vec<LayoutRect> {
        let active = tree.active_id();
        if tree.is_zoomed() {
            return vec![LayoutRect {
                leaf_id: active,
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
                active: true,
            }];
        }
        let (vw, vh) = (vo.width() as f32, vo.height() as f32);
        if vw < 1.0 || vh < 1.0 {
            return tree.layout_rects();
        }
        let mut out = Vec::new();
        for (leaf_id, pane) in tree.leaf_panes() {
            match pane.root.compute_bounds(vo) {
                Some(b) if b.width() > 0.0 && b.height() > 0.0 => out.push(LayoutRect {
                    leaf_id,
                    x: b.x() / vw,
                    y: b.y() / vh,
                    w: b.width() / vw,
                    h: b.height() / vh,
                    active: leaf_id == active,
                }),
                _ => return tree.layout_rects(),
            }
        }
        out
    }

    fn wire_viewport_drop(
        self: &Rc<Self>,
        viewport_overlay: &gtk4::Overlay,
        drop_overlay: &gtk4::DrawingArea,
    ) {
        let preview: Rc<Cell<Option<ViewportDropTarget>>> = Rc::new(Cell::new(None));
        // Pointer position over the viewport, to keep the label clear of the
        // drag thumbnail.
        let pointer: Rc<Cell<(f64, f64)>> = Rc::new(Cell::new((0.0, 0.0)));
        let preview_draw = Rc::clone(&preview);
        let pointer_draw = Rc::clone(&pointer);
        let dark_draw = Rc::clone(&self.is_dark);

        drop_overlay.set_draw_func(move |_, cr, _w, _h| {
            let Some(target) = preview_draw.get() else {
                return;
            };
            let (rx, ry, rw, rh) = target.preview_rect;
            let pad = 4.0;
            let x = rx + pad;
            let y = ry + pad;
            let w = (rw - pad * 2.0).max(8.0);
            let h = (rh - pad * 2.0).max(8.0);
            // Parallel to the corners of the pane around it (`--zen-r`)
            let r = (9.0 - pad).min(w * 0.5).min(h * 0.5);
            let deg = std::f64::consts::PI / 180.0;

            let path = |cr: &gtk4::cairo::Context| {
                cr.new_sub_path();
                cr.arc(x + w - r, y + r, r, -90.0 * deg, 0.0);
                cr.arc(x + w - r, y + h - r, r, 0.0, 90.0 * deg);
                cr.arc(x + r, y + h - r, r, 90.0 * deg, 180.0 * deg);
                cr.arc(x + r, y + r, r, 180.0 * deg, 270.0 * deg);
                cr.close_path();
            };

            let accent = adw::StyleManager::default().accent_color_rgba();
            let (ar, ag, ab) = (accent.red() as f64, accent.green() as f64, accent.blue() as f64);
            let is_dark = *dark_draw.borrow();
            let fill_alpha = if is_dark { 0.22 } else { 0.16 };
            path(cr);
            cr.set_source_rgba(ar, ag, ab, fill_alpha);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(ar, ag, ab, 0.90);
            cr.set_line_width(2.0);
            let _ = cr.stroke();

            let label = target.zone.label();
            cr.select_font_face(
                "Sans",
                gtk4::cairo::FontSlant::Normal,
                gtk4::cairo::FontWeight::Bold,
            );
            cr.set_font_size(12.0);
            if let Ok(ext) = cr.text_extents(label) {
                let pill_w = ext.width() + 20.0;
                let pill_h = 26.0;
                let mut px = x + (w - pill_w) * 0.5;
                let mut py = y + (h - pill_h) * 0.5;
                // The thumbnail hangs below and right of the pointer: if the
                // centred label would sit under it, put it above the pointer.
                let (cx, cy) = pointer_draw.get();
                let off = DRAG_THUMB_OFFSET as f64;
                let (tx, ty) = (cx + off, cy + off);
                let (tw, th) = DRAG_THUMB_MAX;
                let covered = px < tx + tw && px + pill_w > tx && py < ty + th && py + pill_h > ty;
                if covered {
                    px = (cx - pill_w * 0.5).clamp(x, (x + w - pill_w).max(x));
                    py = (cy - off - pill_h).clamp(y, (y + h - pill_h).max(y));
                }
                let pr = pill_h * 0.5;
                cr.new_sub_path();
                cr.arc(px + pill_w - pr, py + pr, pr, -90.0 * deg, 0.0);
                cr.arc(px + pill_w - pr, py + pill_h - pr, pr, 0.0, 90.0 * deg);
                cr.arc(px + pr, py + pill_h - pr, pr, 90.0 * deg, 180.0 * deg);
                cr.arc(px + pr, py + pr, pr, 180.0 * deg, 270.0 * deg);
                cr.close_path();
                cr.set_source_rgba(ar, ag, ab, 0.92);
                let _ = cr.fill();

                cr.set_source_rgba(1.0, 1.0, 1.0, 0.98);
                cr.move_to(
                    px + (pill_w - ext.width()) * 0.5 - ext.x_bearing(),
                    py + (pill_h + ext.height()) * 0.5,
                );
                let _ = cr.show_text(label);
            }
        });

        // Pane rects for the current hover, measured once per tab/layout:
        // (page, viewport width, height, pane count, zoomed) -> rects.
        type RectCacheKey = (usize, i32, i32, usize, bool);
        type RectCache = Rc<RefCell<Option<(RectCacheKey, Vec<LayoutRect>)>>>;
        let rect_cache: RectCache = Rc::new(RefCell::new(None));

        let compute = {
            let vo_weak = viewport_overlay.downgrade();
            let cache = Rc::clone(&rect_cache);
            glib::clone!(
                #[weak(rename_to = zw)] self,
                #[upgrade_or] None,
                move |x: f64, y: f64, prev: Option<ViewportDropTarget>| -> Option<ViewportDropTarget> {
                    let vo = vo_weak.upgrade()?;
                    let active_page = zw.tab_view.selected_page()?;
                    let tree = zw.tree_for_page(&active_page)?;
                    // Some(dragged leaf) for a pane already in this tab, Some(None)
                    // for tabs and panes from elsewhere, None for nothing to drop.
                    let dragged = drag::peek_active_drag(|p| match p {
                        DragPayload::Tab { page, .. } => (*page != active_page).then_some(None),
                        DragPayload::Pane {
                            source_tree,
                            leaf_id,
                            ..
                        } => Some((tree.root == source_tree.root).then_some(*leaf_id)),
                    })??;

                    let key: RectCacheKey = (
                        active_page.as_ptr() as usize,
                        vo.width(),
                        vo.height(),
                        tree.pane_count(),
                        tree.is_zoomed(),
                    );
                    let rects = {
                        let mut c = cache.borrow_mut();
                        match &*c {
                            Some((k, r)) if *k == key => r.clone(),
                            _ => {
                                let r = Self::viewport_rects(&tree, &vo);
                                *c = Some((key, r.clone()));
                                r
                            }
                        }
                    };
                    let (min_pane_w, min_pane_h) = tree
                        .active_pane()
                        .map(|p| p.min_drop_size())
                        .unwrap_or((0.0, 0.0));
                    let ctx = DropContext {
                        width: vo.width() as f64,
                        height: vo.height() as f64,
                        dragged_leaf_id: dragged,
                        dock_only: tree.is_zoomed(),
                        min_pane_w,
                        min_pane_h,
                    };
                    let target = drag::compute_with_hysteresis(&rects, &ctx, x, y, prev)?;
                    // Don't offer moves that would leave the layout as it is.
                    if let Some(d) = dragged {
                        if !tree.move_changes_layout(d, target.leaf_id, target.zone) {
                            return None;
                        }
                    }
                    Some(target)
                }
            )
        };
        let compute = Rc::new(compute);

        let show_preview = {
            let preview = Rc::clone(&preview);
            let ov_weak = drop_overlay.downgrade();
            move |target: Option<ViewportDropTarget>| {
                if preview.get() == target {
                    return;
                }
                preview.set(target);
                if let Some(ov) = ov_weak.upgrade() {
                    ov.set_visible(target.is_some());
                    if target.is_some() {
                        ov.queue_draw();
                    }
                }
            }
        };
        let show_preview = Rc::new(show_preview);

        let drop_target = drag::new_drop_target();
        let preview_m = Rc::clone(&preview);
        let comp_m = Rc::clone(&compute);
        let show_m = Rc::clone(&show_preview);
        let pointer_m = Rc::clone(&pointer);
        let ov_m = drop_overlay.downgrade();
        drop_target.connect_motion(move |_, x, y| {
            pointer_m.set((x, y));
            let target = comp_m(x, y, preview_m.get());
            let unchanged = target.is_some() && target == preview_m.get();
            show_m(target);
            if unchanged {
                // Same zone, but the label may have to dodge the thumbnail.
                if let Some(ov) = ov_m.upgrade() {
                    ov.queue_draw();
                }
            }
            // Accept everywhere, so releasing where nothing would happen is a
            // no-op rather than tearing the pane out into a new window.
            gtk4::gdk::DragAction::MOVE
        });

        let show_l = Rc::clone(&show_preview);
        let cache_l = Rc::clone(&rect_cache);
        drop_target.connect_leave(move |_| {
            show_l(None);
            *cache_l.borrow_mut() = None;
        });

        let preview_d = Rc::clone(&preview);
        let comp_d = Rc::clone(&compute);
        let show_d = Rc::clone(&show_preview);
        let cache_d = Rc::clone(&rect_cache);
        drop_target.connect_drop(glib::clone!(
            #[weak(rename_to = zw)] self,
            #[upgrade_or] false,
            move |_, val, x, y| {
                // Apply exactly what the preview showed (same hysteresis), and
                // work it out before taking the payload: compute peeks at it.
                let target = comp_d(x, y, preview_d.get());
                show_d(None);
                *cache_d.borrow_mut() = None;
                let Some(pending) = drag::take_dropped(val) else {
                    return false;
                };
                let (Some(target), Some(target_page)) = (target, zw.tab_view.selected_page()) else {
                    return true;
                };
                // Rearrange once the drag has finished: doing it inside the drop
                // would destroy the widget the drag started from.
                let zw = zw.clone();
                glib::idle_add_local_once(move || {
                    zw.apply_viewport_drop(&target_page, pending, target);
                });
                true
            }
        ));

        viewport_overlay.add_css_class("zen-drop-host");
        viewport_overlay.add_controller(drop_target);
    }

    fn apply_viewport_drop(
        self: &Rc<Self>,
        target_page: &adw::TabPage,
        pending: DragPayload,
        target: ViewportDropTarget,
    ) {
        match pending {
            DragPayload::Tab {
                source_view,
                page,
                tree,
            } => {
                self.merge_tab_into_page(
                    target_page,
                    &source_view,
                    &page,
                    &tree,
                    target.leaf_id,
                    target.zone,
                );
            }
            DragPayload::Pane {
                source_view,
                source_page,
                source_tree,
                leaf_id,
            } => {
                self.move_pane_to_page(
                    target_page,
                    &source_view,
                    &source_page,
                    &source_tree,
                    leaf_id,
                    target.leaf_id,
                    target.zone,
                );
            }
        }
    }

    /// Drop targets for the rest of the window, so that only releasing a
    /// drag outside every zenterm window tears a pane or tab out. The title
    /// bar beyond the tabs inserts at that end of the strip; everywhere else
    /// a drop does nothing.
    fn wire_drop_fallbacks(&self, window_content: &gtk4::Overlay) {
        let to_strip = {
            let topbar = self.topbar.downgrade();
            let scroller = self.tab_strip.scroller.clone();
            move |x: f64, y: f64| -> Option<(f64, bool)> {
                let p = topbar.upgrade()?.compute_point(
                    &scroller,
                    &gtk4::graphene::Point::new(x as f32, y as f32),
                )?;
                let (sx, sy) = (p.x() as f64, p.y() as f64);
                let inside = sx >= 0.0
                    && sy >= 0.0
                    && sx <= scroller.width() as f64
                    && sy <= scroller.height() as f64;
                Some((sx, inside))
            }
        };
        let to_strip = Rc::new(to_strip);

        let topbar_target = drag::new_drop_target();
        let strip_m = self.tab_strip.clone();
        let to_strip_m = Rc::clone(&to_strip);
        topbar_target.connect_motion(move |_, x, y| {
            // Over the tabs themselves the strip's own target handles it.
            if let Some((sx, false)) = to_strip_m(x, y) {
                strip_m.drag_hover_at(sx);
            }
            gtk4::gdk::DragAction::MOVE
        });
        let strip_l = self.tab_strip.clone();
        topbar_target.connect_leave(move |_| strip_l.clear_drag_hover());
        let strip_d = self.tab_strip.clone();
        let to_strip_d = Rc::clone(&to_strip);
        topbar_target.connect_drop(move |_, val, x, y| match to_strip_d(x, y) {
            Some((sx, _)) => {
                strip_d.drop_at(sx, val);
                true
            }
            None => true,
        });
        self.topbar.add_css_class("zen-drop-host");
        self.topbar.add_controller(topbar_target);

        let catch_all = drag::new_drop_target();
        catch_all.connect_motion(|_, _, _| gtk4::gdk::DragAction::MOVE);
        catch_all.connect_drop(|_, _, _, _| true);
        window_content.add_css_class("zen-drop-host");
        window_content.add_controller(catch_all);
    }

    fn wire_window_events(self: &Rc<Self>) {
        drag::watch_window(&self.window);
        self.window.connect_is_active_notify(glib::clone!(#[weak(rename_to = zw)] self, move |win| {
            let active = win.is_active();
            zw.tab_strip.set_backdrop(!active);
            if !active {
                // The browser a Ctrl+click opened gets the release of Ctrl.
                zw.set_ctrl_held(false);
            }
            if let Some(pane) = zw.active_pane() {
                pane.set_window_focused(active);
                if active && !zw.any_overlay_open() {
                    pane.grab_terminal_focus();
                }
            }
        }));
    }

    /// Tells the panes on screen, as the pointer may rest on a link in one that
    /// doesn't have the keyboard.
    fn set_ctrl_held(&self, held: bool) {
        for pane in self.active_tree().iter().flat_map(|tree| tree.all_panes()) {
            pane.set_ctrl_held(held);
        }
    }

    fn wire_actions(self: &Rc<Self>) {
        let add_action = |name: &str, f: WindowAction| {
            let action = gtk4::gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(#[weak(rename_to = zw)] self, move |_, _| f(&zw)));
            self.window.add_action(&action);
        };

        // These two get the address of the link that was right-clicked.
        let add_link_action = |name: &str, f: fn(&ZenWindow, &str)| {
            let action = gtk4::gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            action.connect_activate(glib::clone!(#[weak(rename_to = zw)] self, move |_, uri| {
                if let Some(uri) = uri.and_then(|v| v.str()) {
                    f(&zw, uri);
                }
            }));
            self.window.add_action(&action);
        };
        add_link_action("open-link", |_, uri| crate::renderer::open_uri(uri));
        add_link_action("copy-link", |zw, uri| {
            zw.window.clipboard().set_text(uri);
            zw.show_hud(format!("Copied {uri}"));
        });

        add_action("new-tab", Box::new(|zw| zw.spawn_tab(None, None)));

        add_action(
            "close-tab",
            Box::new(|zw| {
                if let Some(p) = zw.tab_view.selected_page() {
                    if let Some((tree, pane)) = zw.tree_for_page(&p).and_then(|t| Some((t.clone(), t.active_pane()?))) {
                        let closing = tree.clone();
                        let closing_pane = pane.clone();
                        zw.close_pane_of(&tree, &pane, move |zw| {
                            if closing.close_pane(&closing_pane) {
                                zw.tab_view.close_page(&p);
                            }
                        });
                    } else {
                        zw.tab_view.close_page(&p);
                    }
                }
            }),
        );

        add_action(
            "split-horizontal",
            Box::new(|zw| zw.split_active(SplitOrientation::Horizontal, None)),
        );

        add_action(
            "split-vertical",
            Box::new(|zw| zw.split_active(SplitOrientation::Vertical, None)),
        );

        add_action(
            "toggle-zoom",
            Box::new(|zw| {
                if let Some(tree) = zw.active_tree() {
                    let (zoomed, idx, total) = tree.toggle_zoom();
                    if zoomed {
                        zw.show_hud(format!("Zoomed · {idx} of {total} · Ctrl+Shift+Z"));
                    }
                }
            }),
        );

        for (name, dx, dy) in [
            ("focus-left", -1, 0),
            ("focus-right", 1, 0),
            ("focus-up", 0, -1),
            ("focus-down", 0, 1),
        ] {
            add_action(
                name,
                Box::new(move |zw| {
                    if let Some(tree) = zw.active_tree() {
                        tree.focus_direction(dx, dy);
                    }
                }),
            );
        }

        for (name, dx, dy) in [
            ("resize-left", -1, 0),
            ("resize-right", 1, 0),
            ("resize-up", 0, -1),
            ("resize-down", 0, 1),
        ] {
            add_action(
                name,
                Box::new(move |zw| {
                    if let Some(tree) = zw.active_tree() {
                        tree.resize_active(dx, dy);
                    }
                }),
            );
        }

        for (name, dx, dy) in [
            ("swap-left", -1, 0),
            ("swap-right", 1, 0),
            ("swap-up", 0, -1),
            ("swap-down", 0, 1),
        ] {
            add_action(
                name,
                Box::new(move |zw| {
                    if let Some(tree) = zw.active_tree() {
                        tree.swap_direction(dx, dy);
                    }
                }),
            );
        }

        add_action(
            "break-pane-to-tab",
            Box::new(|zw| {
                let Some(page) = zw.tab_view.selected_page() else {
                    return;
                };
                let Some(tree) = zw.tree_for_page(&page) else {
                    return;
                };
                if tree.pane_count() <= 1 {
                    zw.show_hud("Tab has only 1 pane".to_string());
                    return;
                }
                let leaf_id = tree.active_id();
                let pos = zw.tab_view.page_position(&page) + 1;
                zw.drop_pane_to_new_tab(&zw.tab_view, &page, &tree, leaf_id, pos);
            }),
        );

        add_action(
            "break-pane-to-window",
            Box::new(|zw| {
                let Some(page) = zw.tab_view.selected_page() else {
                    return;
                };
                let Some(tree) = zw.tree_for_page(&page) else {
                    return;
                };
                let leaf_id = tree.active_id();
                zw.tear_out_pane_to_new_window(&zw.tab_view, &page, &tree, leaf_id);
            }),
        );

        add_action("join-tab-picker", Box::new(|zw| zw.open_join_tab_picker()));

        add_action(
            "tile-selected-tabs",
            Box::new(|zw| zw.tile_selected_tabs()),
        );

        add_action("unsplit-tab", Box::new(|zw| zw.unsplit_active_tab()));

        add_action(
            "equalize-splits",
            Box::new(|zw| {
                if let Some(tree) = zw.active_tree() {
                    tree.equalize_ratios();
                    zw.show_hud("Equalised splits".to_string());
                }
            }),
        );

        add_action(
            "rotate-split",
            Box::new(|zw| {
                if let Some(tree) = zw.active_tree() {
                    if tree.rotate_active_split() {
                        zw.show_hud("Rotated split".to_string());
                    }
                }
            }),
        );

        add_action(
            "cycle-layout",
            Box::new(|zw| {
                if let Some(tree) = zw.active_tree() {
                    let mode = tree.cycle_layout();
                    zw.show_hud(format!("Layout · {mode}"));
                }
            }),
        );

        add_action(
            "toggle-broadcast",
            Box::new(|zw| {
                if let Some(tree) = zw.active_tree() {
                    let (on, count) = tree.toggle_broadcast();
                    if count <= 1 {
                        zw.show_hud("Broadcast requires 2+ panes in tab".to_string());
                    } else if on {
                        zw.show_hud(format!("Broadcast Input: On ({count} panes) · Ctrl+Shift+I"));
                    } else {
                        zw.show_hud("Broadcast Input: Off".to_string());
                    }
                }
            }),
        );

        add_action(
            "move-tab-to-new-window",
            Box::new(|zw| zw.move_active_tab_to_new_window()),
        );

        add_action("duplicate-tab", Box::new(|zw| zw.duplicate_active_tab()));

        add_action("close-other-tabs", Box::new(|zw| zw.close_other_tabs()));

        add_action(
            "prev-prompt",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.scroll_to_prompt(-1);
                }
            }),
        );

        add_action(
            "next-prompt",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.scroll_to_prompt(1);
                }
            }),
        );

        add_action("command-palette", Box::new(|zw| zw.open_command_palette()));

        add_action("history-search", Box::new(|zw| zw.open_history_overlay()));

        add_action("docker-picker", Box::new(|zw| zw.open_docker_picker()));

        add_action(
            "find",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    zw.search_pill.open_for_pane(p);
                }
            }),
        );

        add_action("quick-select", Box::new(|zw| zw.open_quick_select()));

        add_action(
            "new-window",
            Box::new(|zw| {
                if let Some(app) = zw.window.application() {
                    app.activate();
                }
            }),
        );

        add_action(
            "copy",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.copy_selection();
                }
            }),
        );

        add_action(
            "paste",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.paste_clipboard();
                }
            }),
        );

        add_action(
            "paste-selection",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.paste_primary();
                }
            }),
        );

        add_action(
            "copy-all",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.copy_all_scrollback();
                }
            }),
        );

        add_action(
            "copy-last-output",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.copy_last_output();
                }
            }),
        );

        add_action(
            "select-last-output",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.select_last_output();
                }
            }),
        );

        add_action(
            "copy-output-here",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.copy_context_output();
                }
            }),
        );

        add_action(
            "select-output-here",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.select_context_output();
                }
            }),
        );

        add_action(
            "select-all",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.select_all();
                }
            }),
        );

        add_action(
            "clear-scrollback",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.clear_scrollback();
                }
            }),
        );

        add_action(
            "prev-tab",
            Box::new(|zw| {
                let n = zw.tab_view.n_pages();
                if n > 1 {
                    if let Some(p) = zw.tab_view.selected_page() {
                        let idx = zw.tab_view.page_position(&p);
                        let next = if idx == 0 { n - 1 } else { idx - 1 };
                        zw.tab_view.set_selected_page(&zw.tab_view.nth_page(next));
                    }
                }
            }),
        );

        add_action(
            "next-tab",
            Box::new(|zw| {
                let n = zw.tab_view.n_pages();
                if n > 1 {
                    if let Some(p) = zw.tab_view.selected_page() {
                        let idx = zw.tab_view.page_position(&p);
                        let next = (idx + 1) % n;
                        zw.tab_view.set_selected_page(&zw.tab_view.nth_page(next));
                    }
                }
            }),
        );

        add_action(
            "font-inc",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.adjust_font_size(1.0);
                }
            }),
        );
        add_action(
            "font-dec",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.adjust_font_size(-1.0);
                }
            }),
        );
        add_action(
            "font-reset",
            Box::new(|zw| {
                if let Some(p) = zw.active_pane() {
                    p.reset_font_size(zw.config.borrow().font.size);
                }
            }),
        );

        add_action(
            "shortcuts",
            Box::new(|zw| {
                if let Some(app) = zw.window.application() {
                    crate::shortcuts::show_dialog(&app, &zw.window);
                }
            }),
        );

        add_action(
            "settings",
            Box::new(|zw| {
                if let Some(cb) = &*zw.on_open_settings.borrow() {
                    cb(zw.window.clone());
                }
            }),
        );

        for i in 1..=9 {
            let name = format!("tab-{i}");
            add_action(
                &name,
                Box::new(move |zw| {
                    let n = zw.tab_view.n_pages();
                    let target = (i - 1).min(n - 1);
                    if n > 0 {
                        zw.tab_view
                            .set_selected_page(&zw.tab_view.nth_page(target));
                    }
                }),
            );
        }
    }
}
