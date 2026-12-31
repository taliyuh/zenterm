use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use zenterm_config::{
    ColorScheme, Config, ConfigManager, ContextTint, CursorStyleConfig, Density, LightCanvas,
    Osc52Policy, PaneDragModifier, PasteGuardMode, RgbColor, ThemePalette,
};

pub fn open_settings_window<F, O>(
    parent: Option<&adw::ApplicationWindow>,
    cfg_mgr: Arc<Mutex<ConfigManager>>,
    on_config_updated: F,
    on_open_in_editor: O,
) -> adw::Window
where
    F: Fn(Config) + Clone + 'static,
    O: Fn(std::path::PathBuf) + Clone + 'static,
{
    let win = adw::Window::builder()
        .title("zenterm Settings")
        .default_width(880)
        .default_height(640)
        .build();
    if let Some(p) = parent {
        win.set_transient_for(Some(p));
    }
    win.add_css_class("zen");

    let cfg = cfg_mgr.lock().unwrap().config().clone();
    let cfg_path = cfg_mgr.lock().unwrap().path().to_path_buf();

    let split = adw::NavigationSplitView::new();
    split.set_min_sidebar_width(220.0);
    split.set_max_sidebar_width(260.0);

    // Sidebar
    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_hdr = adw::HeaderBar::new();
    sidebar_hdr.set_show_end_title_buttons(false);
    sidebar_hdr.set_title_widget(Some(&gtk4::Label::new(Some("Settings"))));
    sidebar_toolbar.add_top_bar(&sidebar_hdr);

    let sidebar_list = gtk4::ListBox::new();
    sidebar_list.add_css_class("navigation-sidebar");
    let categories = [
        ("appearance", "Appearance", "applications-graphics-symbolic"),
        ("fonts", "Fonts & Text", "font-x-generic-symbolic"),
        ("tabs", "Tabs & Panes", "view-dual-symbolic"),
        ("terminal", "Terminal", "utilities-terminal-symbolic"),
        ("security", "Clipboard & Security", "security-high-symbolic"),
    ];
    for (id, title, icon_name) in categories {
        let row = gtk4::ListBoxRow::new();
        row.set_widget_name(id);
        let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        hbox.set_margin_top(8);
        hbox.set_margin_bottom(8);
        hbox.set_margin_start(8);
        hbox.set_margin_end(8);
        let ico = gtk4::Image::from_icon_name(icon_name);
        let lbl = gtk4::Label::new(Some(title));
        lbl.set_xalign(0.0);
        hbox.append(&ico);
        hbox.append(&lbl);
        row.set_child(Some(&hbox));
        sidebar_list.append(&row);
    }
    if let Some(first) = sidebar_list.row_at_index(0) {
        sidebar_list.select_row(Some(&first));
    }

    let sidebar_scroll = gtk4::ScrolledWindow::new();
    sidebar_scroll.set_vexpand(true);
    sidebar_scroll.set_child(Some(&sidebar_list));
    sidebar_toolbar.set_content(Some(&sidebar_scroll));

    let footer_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    footer_box.set_margin_top(6);
    footer_box.set_margin_bottom(6);
    footer_box.set_margin_start(6);
    footer_box.set_margin_end(6);

    let sync_lbl = gtk4::Label::new(Some("● Synced · config.toml"));
    sync_lbl.add_css_class("zen-palette-sub");
    sync_lbl.set_xalign(0.0);
    sync_lbl.set_margin_start(16);

    let open_cfg_btn = gtk4::Button::with_label("Open config.toml");
    let open_cb = on_open_in_editor.clone();
    let cfg_path_btn = cfg_path.clone();
    open_cfg_btn.connect_clicked(move |_| {
        open_cb(cfg_path_btn.clone());
    });

    footer_box.append(&sync_lbl);
    footer_box.append(&open_cfg_btn);
    sidebar_toolbar.add_bottom_bar(&footer_box);

    let sidebar_page = adw::NavigationPage::new(&sidebar_toolbar, "Settings");

    // Content stack
    let content_toolbar = adw::ToolbarView::new();
    let content_hdr = adw::HeaderBar::new();
    content_toolbar.add_top_bar(&content_hdr);

    let stack = gtk4::Stack::new();
    stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
    stack.set_transition_duration(140);

    let apply_edit = {
        let mgr = Arc::clone(&cfg_mgr);
        let on_upd = on_config_updated.clone();
        move |segs: &[&str], val: toml_edit::Item| {
            let updated = {
                let mut g = mgr.lock().unwrap();
                if g.set_toml_value(segs, val).is_ok() {
                    Some(g.config().clone())
                } else {
                    None
                }
            };
            if let Some(new_cfg) = updated {
                on_upd(new_cfg);
            }
        }
    };

    stack.add_named(&build_appearance_page(&cfg, apply_edit.clone()), Some("appearance"));
    stack.add_named(&build_fonts_page(&cfg, apply_edit.clone()), Some("fonts"));
    stack.add_named(&build_tabs_page(&cfg, apply_edit.clone()), Some("tabs"));
    stack.add_named(&build_terminal_page(&cfg, apply_edit.clone()), Some("terminal"));
    stack.add_named(&build_security_page(&cfg, apply_edit), Some("security"));

    let stack_c = stack.clone();
    let content_page = adw::NavigationPage::new(&content_toolbar, categories[0].1);
    let content_page_c = content_page.clone();
    sidebar_list.connect_row_selected(move |_, row| {
        if let Some(r) = row {
            stack_c.set_visible_child_name(&r.widget_name());
            if let Some((_, title, _)) = categories.get(r.index() as usize) {
                content_page_c.set_title(title);
            }
        }
    });

    content_toolbar.set_content(Some(&stack));

    split.set_sidebar(Some(&sidebar_page));
    split.set_content(Some(&content_page));
    win.set_content(Some(&split));

    let key = gtk4::EventControllerKey::new();
    let win_w = win.downgrade();
    key.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gtk4::gdk::Key::Escape {
            if let Some(w) = win_w.upgrade() {
                w.close();
            }
            return gtk4::glib::Propagation::Stop;
        }
        gtk4::glib::Propagation::Proceed
    });
    win.add_controller(key);

    win.present();
    win
}

fn wrap_pref_page(page: &adw::PreferencesPage) -> gtk4::ScrolledWindow {
    let sc = gtk4::ScrolledWindow::new();
    sc.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    sc.set_child(Some(page));
    sc
}

/// Sample terminal lines in the colours the terminal itself uses.
fn preview_markup(theme: &ThemePalette) -> String {
    let ansi = |i: usize| theme.ansi.colors[i].to_hex();
    let sel = theme.selection_bg;
    let selection = theme
        .canvas
        .mix(RgbColor::new(sel.r, sel.g, sel.b), sel.a)
        .to_hex();
    format!(
        "<span font_family='monospace' line_height='1.2' foreground='{fg}'>\
         <b><span foreground='{blue}'>~/ws/zenterm</span></b> <span foreground='{grey}'>main</span> \
         <span foreground='{green}'>❯</span> cargo test --workspace\n\
         <span foreground='{green}'>test result: ok.</span> 20 passed; 0 failed  \
         <span background='{selection}'>selection</span>\n\
         <span foreground='{yellow}'>warning:</span> none  ·  \
         <span background='{hit_bg}' foreground='{hit_fg}'>search hit</span>  ·  \
         <span foreground='{container}'>ros-humble</span></span>",
        fg = theme.fg.to_hex(),
        blue = ansi(4),
        grey = ansi(8),
        green = ansi(2),
        yellow = ansi(3),
        hit_bg = theme.search_current_bg.to_hex(),
        hit_fg = theme.search_current_fg.to_hex(),
        container = theme.container.text.to_hex(),
    )
}

fn build_appearance_page<F>(cfg: &Config, apply_edit: F) -> gtk4::ScrolledWindow
where
    F: Fn(&[&str], toml_edit::Item) + Clone + 'static,
{
    let page = adw::PreferencesPage::new();

    // Live terminal preview card
    let preview_group = adw::PreferencesGroup::new();
    preview_group.set_title("Preview");
    let card = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    card.add_css_class("zen-pane-card");
    card.set_margin_bottom(8);
    let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    inner.set_margin_top(14);
    inner.set_margin_bottom(14);
    inner.set_margin_start(16);
    inner.set_margin_end(16);

    let lines = gtk4::Label::new(None);
    lines.set_xalign(0.0);
    // Without a minimum width this page is as wide as the others.
    lines.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    let appearance = cfg.appearance.clone();
    let lines_w = lines.downgrade();
    let paint = move |style: &adw::StyleManager| {
        if let Some(lines) = lines_w.upgrade() {
            let theme = if style.is_dark() {
                ThemePalette::dark(&appearance)
            } else {
                ThemePalette::light(&appearance)
            };
            lines.set_markup(&preview_markup(&theme));
        }
    };
    let style = adw::StyleManager::default();
    paint(&style);
    let on_dark = RefCell::new(Some(style.connect_dark_notify(paint)));
    lines.connect_destroy(move |_| {
        if let Some(id) = on_dark.take() {
            adw::StyleManager::default().disconnect(id);
        }
    });
    inner.append(&lines);
    card.append(&inner);
    preview_group.add(&card);
    page.add(&preview_group);

    let grp = adw::PreferencesGroup::new();
    grp.set_title("Theme &amp; Frame");

    let scheme_row = make_combo(
        "Colour Scheme",
        "Follow GNOME appearance or force dark/light",
        &["System", "Dark", "Light"],
        match cfg.appearance.color_scheme {
            ColorScheme::System => 0,
            ColorScheme::Dark => 1,
            ColorScheme::Light => 2,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = match idx {
                    1 => "dark",
                    2 => "light",
                    _ => "system",
                };
                ae(&["appearance", "color_scheme"], toml_edit::value(v));
            }
        },
    );
    grp.add(&scheme_row);

    let light_row = make_combo(
        "Light Mode Canvas",
        "Soft (#FCFCFC) reduces glare over long sessions",
        &["Soft (#FCFCFC)", "Crisp (#FFFFFF)"],
        match cfg.appearance.light_canvas {
            LightCanvas::Soft => 0,
            LightCanvas::Crisp => 1,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = if idx == 1 { "crisp" } else { "soft" };
                ae(&["appearance", "light_canvas"], toml_edit::value(v));
            }
        },
    );
    grp.add(&light_row);

    let tint_row = make_combo(
        "Context Frame Tint",
        "Subtly tint window shell for Docker, SSH, and root",
        &["Off", "Subtle (4%)", "Strong (7%)"],
        match cfg.appearance.context_tint {
            ContextTint::Off => 0,
            ContextTint::Subtle => 1,
            ContextTint::Strong => 2,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = match idx {
                    0 => "off",
                    2 => "strong",
                    _ => "subtle",
                };
                ae(&["appearance", "context_tint"], toml_edit::value(v));
            }
        },
    );
    grp.add(&tint_row);

    let density_row = make_combo(
        "Density",
        "Frame gutter and top bar spacing",
        &["Comfortable", "Compact"],
        match cfg.appearance.density {
            Density::Comfortable => 0,
            Density::Compact => 1,
        },
        move |idx| {
            let v = if idx == 1 { "compact" } else { "comfortable" };
            apply_edit(&["appearance", "density"], toml_edit::value(v));
        },
    );
    grp.add(&density_row);

    page.add(&grp);
    wrap_pref_page(&page)
}

fn build_fonts_page<F>(cfg: &Config, apply_edit: F) -> gtk4::ScrolledWindow
where
    F: Fn(&[&str], toml_edit::Item) + Clone + 'static,
{
    let page = adw::PreferencesPage::new();
    let grp = adw::PreferencesGroup::new();
    grp.set_title("Typography");

    let fam_row = adw::EntryRow::new();
    fam_row.set_title("Primary Font Family");
    fam_row.set_text(&cfg.font.family);
    fam_row.set_show_apply_button(true);
    {
        let ae = apply_edit.clone();
        fam_row.connect_apply(move |r| {
            ae(&["font", "family"], toml_edit::value(r.text().as_str()));
        });
    }
    grp.add(&fam_row);

    grp.add(&make_spin(
        "Font Size (pt)",
        8.0,
        32.0,
        0.5,
        cfg.font.size as f64,
        1,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["font", "size"], toml_edit::value(v))
        },
    ));

    grp.add(&make_spin(
        "Line Height",
        1.0,
        1.6,
        0.05,
        cfg.font.line_height as f64,
        2,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["font", "line_height"], toml_edit::value(v))
        },
    ));

    grp.add(&make_spin(
        "Dark Mode Weight",
        300.0,
        700.0,
        50.0,
        cfg.font.weight_dark as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["font", "weight_dark"], toml_edit::value(v as i64))
        },
    ));

    grp.add(&make_spin(
        "Light Mode Weight",
        300.0,
        700.0,
        50.0,
        cfg.font.weight_light as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["font", "weight_light"], toml_edit::value(v as i64))
        },
    ));

    grp.add(&make_switch(
        "Programming Ligatures",
        "Enable calt, clig, and liga OpenType features",
        cfg.font.ligatures,
        move |on| apply_edit(&["font", "ligatures"], toml_edit::value(on)),
    ));

    page.add(&grp);
    wrap_pref_page(&page)
}

fn build_tabs_page<F>(cfg: &Config, apply_edit: F) -> gtk4::ScrolledWindow
where
    F: Fn(&[&str], toml_edit::Item) + Clone + 'static,
{
    let page = adw::PreferencesPage::new();
    let grp = adw::PreferencesGroup::new();
    grp.set_title("Tabs &amp; Splits");

    grp.add(&make_switch(
        "Save Tabs Between Sessions",
        "Reopen tabs, splits, and working directories on launch",
        cfg.tabs.restore_session,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["tabs", "restore_session"], toml_edit::value(on))
        },
    ));

    grp.add(&make_switch(
        "Ask Before Closing Running Programs",
        "When you close a pane, tab, or window in which something still runs",
        cfg.tabs.confirm_close,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["tabs", "confirm_close"], toml_edit::value(on))
        },
    ));

    grp.add(&make_spin(
        "Tab Minimum Width (px)",
        100.0,
        220.0,
        4.0,
        cfg.tabs.min_width as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["tabs", "min_width"], toml_edit::value(v as i64))
        },
    ));
    grp.add(&make_spin(
        "Tab Maximum Width (px)",
        160.0,
        320.0,
        4.0,
        cfg.tabs.max_width as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["tabs", "max_width"], toml_edit::value(v as i64))
        },
    ));
    grp.add(&make_spin(
        "Spinner Delay (ms)",
        0.0,
        5000.0,
        100.0,
        cfg.tabs.spinner_delay_ms as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["tabs", "spinner_delay_ms"], toml_edit::value(v as i64))
        },
    ));
    grp.add(&make_spin(
        "Completion Dot After (s)",
        1.0,
        120.0,
        1.0,
        cfg.tabs.done_after_s as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["tabs", "done_after_s"], toml_edit::value(v as i64))
        },
    ));
    grp.add(&make_spin(
        "Quiet Long-Running Spinner After (min)",
        1.0,
        60.0,
        1.0,
        cfg.tabs.quiet_after_min as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["tabs", "quiet_after_min"], toml_edit::value(v as i64))
        },
    ));
    grp.add(&make_spin(
        "Inactive Pane Dimming",
        0.0,
        0.70,
        0.05,
        cfg.panes.inactive_dim as f64,
        2,
        move |v| apply_edit(&["panes", "inactive_dim"], toml_edit::value(v)),
    ));

    page.add(&grp);
    wrap_pref_page(&page)
}

fn build_terminal_page<F>(cfg: &Config, apply_edit: F) -> gtk4::ScrolledWindow
where
    F: Fn(&[&str], toml_edit::Item) + Clone + 'static,
{
    let page = adw::PreferencesPage::new();
    let grp = adw::PreferencesGroup::new();
    grp.set_title("Terminal Behaviour");

    grp.add(&make_combo(
        "Cursor Style",
        "Default cursor shape when not overridden by apps",
        &["Bar", "Block", "Underline"],
        match cfg.terminal.cursor_style {
            CursorStyleConfig::Bar => 0,
            CursorStyleConfig::Block => 1,
            CursorStyleConfig::Underline => 2,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = match idx {
                    1 => "block",
                    2 => "underline",
                    _ => "bar",
                };
                ae(&["terminal", "cursor_style"], toml_edit::value(v));
            }
        },
    ));

    grp.add(&make_switch(
        "Cursor Blink",
        "Stops blinking automatically after 10s idle",
        cfg.terminal.cursor_blink,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["terminal", "cursor_blink"], toml_edit::value(on))
        },
    ));

    grp.add(&make_switch(
        "Visual Bell",
        "Subtle inner edge pulse inside focused pane",
        cfg.terminal.visual_bell,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["terminal", "visual_bell"], toml_edit::value(on))
        },
    ));

    grp.add(&make_switch(
        "Auto Shell Integration",
        "Zero-edit OSC 7 CWD &amp; OSC 133 prompt integration for bash/zsh/fish",
        cfg.terminal.auto_shell_integration,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["terminal", "auto_shell_integration"], toml_edit::value(on))
        },
    ));

    grp.add(&make_switch(
        "Inline Command Suggestions",
        "Show dimmed history ghost text at the prompt (→ to accept)",
        cfg.terminal.inline_suggestions,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["terminal", "inline_suggestions"], toml_edit::value(on))
        },
    ));

    grp.add(&make_combo(
        "Pane Drag Key",
        "Hold while dragging in a terminal to move its pane instead of selecting",
        &["Alt", "Ctrl+Shift", "Super", "Off (handle only)"],
        match cfg.terminal.pane_drag_modifier {
            PaneDragModifier::Alt => 0,
            PaneDragModifier::CtrlShift => 1,
            PaneDragModifier::Super => 2,
            PaneDragModifier::Off => 3,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = match idx {
                    1 => "ctrl_shift",
                    2 => "super",
                    3 => "off",
                    _ => "alt",
                };
                ae(&["terminal", "pane_drag_modifier"], toml_edit::value(v));
            }
        },
    ));

    grp.add(&make_spin(
        "Scrollback Lines",
        1000.0,
        200_000.0,
        1000.0,
        cfg.terminal.scrollback_lines as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["terminal", "scrollback_lines"], toml_edit::value(v as i64))
        },
    ));

    grp.add(&make_spin(
        "Horizontal Padding (px)",
        4.0,
        48.0,
        2.0,
        cfg.terminal.padding_x as f64,
        0,
        {
            let ae = apply_edit.clone();
            move |v| ae(&["terminal", "padding_x"], toml_edit::value(v as i64))
        },
    ));

    grp.add(&make_spin(
        "Vertical Padding (px)",
        4.0,
        48.0,
        2.0,
        cfg.terminal.padding_y as f64,
        0,
        move |v| apply_edit(&["terminal", "padding_y"], toml_edit::value(v as i64)),
    ));

    page.add(&grp);
    wrap_pref_page(&page)
}

fn build_security_page<F>(cfg: &Config, apply_edit: F) -> gtk4::ScrolledWindow
where
    F: Fn(&[&str], toml_edit::Item) + Clone + 'static,
{
    let page = adw::PreferencesPage::new();
    let grp = adw::PreferencesGroup::new();
    grp.set_title("Clipboard &amp; Escape Sequence Hardening");

    grp.add(&make_combo(
        "Safe Paste Guard",
        "Confirm pastes containing control chars, escape breakouts, or unbracketed newlines",
        &["Off", "Smart (Recommended)", "Always"],
        match cfg.paste.guard {
            PasteGuardMode::Off => 0,
            PasteGuardMode::Smart => 1,
            PasteGuardMode::Always => 2,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = match idx {
                    0 => "off",
                    2 => "always",
                    _ => "smart",
                };
                ae(&["paste", "guard"], toml_edit::value(v));
            }
        },
    ));

    grp.add(&make_combo(
        "OSC 52 Clipboard Policy",
        "Reads (?) are always blocked for security",
        &["Deny All", "Write Only (Recommended)", "Allow"],
        match cfg.security.osc52 {
            Osc52Policy::Deny => 0,
            Osc52Policy::WriteOnly => 1,
            Osc52Policy::Allow => 2,
        },
        {
            let ae = apply_edit.clone();
            move |idx| {
                let v = match idx {
                    0 => "deny",
                    2 => "allow",
                    _ => "write_only",
                };
                ae(&["security", "osc52"], toml_edit::value(v));
            }
        },
    ));

    grp.add(&make_switch(
        "Block Window Title Queries",
        "Programs can't read the title back, which could type text into the shell",
        cfg.security.block_window_queries,
        {
            let ae = apply_edit.clone();
            move |on| ae(&["security", "block_window_queries"], toml_edit::value(on))
        },
    ));

    grp.add(&make_switch(
        "Sanitise Window Titles",
        "Strips control characters and Unicode BiDi overrides from OSC 0/2",
        cfg.security.sanitize_titles,
        move |on| apply_edit(&["security", "sanitize_titles"], toml_edit::value(on)),
    ));

    page.add(&grp);
    wrap_pref_page(&page)
}

fn make_combo<F: Fn(u32) + 'static>(
    title: &str,
    subtitle: &str,
    options: &[&str],
    initial: u32,
    on_changed: F,
) -> adw::ComboRow {
    let model = gtk4::StringList::new(options);
    let row = adw::ComboRow::new();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_model(Some(&model));
    row.set_selected(initial);
    row.connect_selected_notify(move |r| on_changed(r.selected()));
    row
}

fn make_switch<F: Fn(bool) + 'static>(
    title: &str,
    subtitle: &str,
    initial: bool,
    on_changed: F,
) -> adw::SwitchRow {
    let row = adw::SwitchRow::new();
    row.set_title(title);
    row.set_subtitle(subtitle);
    row.set_active(initial);
    row.connect_active_notify(move |r| on_changed(r.is_active()));
    row
}

fn make_spin<F: Fn(f64) + 'static>(
    title: &str,
    min: f64,
    max: f64,
    step: f64,
    initial: f64,
    digits: u32,
    on_changed: F,
) -> adw::SpinRow {
    let adj = gtk4::Adjustment::new(initial, min, max, step, step * 5.0, 0.0);
    let row = adw::SpinRow::new(Some(&adj), step, digits);
    row.set_title(title);
    row.connect_value_notify(move |r| on_changed(r.value()));
    row
}
