//! The small icon that says which program a pane runs.
//!
//! Program icons are Nerd Font characters. Without such a font they would show as boxes with
//! hex digits, so a symbolic icon of the desktop's icon theme takes their place.

use gtk4::prelude::*;

/// What a pane shows when nothing better is known about its program.
pub const TERMINAL: &str = "\u{f489}";
pub const CONTAINER: &str = "\u{f0868}";

#[derive(Clone)]
pub struct ProgramIcon {
    root: gtk4::Box,
    glyph: gtk4::Label,
    symbol: gtk4::Image,
}

impl ProgramIcon {
    pub fn new(icon: &str) -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        root.set_size_request(16, -1);
        root.set_valign(gtk4::Align::Center);
        let glyph = gtk4::Label::new(None);
        glyph.set_hexpand(true);
        let symbol = gtk4::Image::new();
        symbol.set_pixel_size(14);
        symbol.set_hexpand(true);
        // The children fill the icon's width, but the icon itself must not grow.
        root.set_hexpand(false);
        root.append(&glyph);
        root.append(&symbol);
        let this = Self { root, glyph, symbol };
        this.show(icon);
        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn set(&self, icon: &str) {
        if self.glyph.text() != icon {
            self.show(icon);
        }
    }

    fn show(&self, icon: &str) {
        self.glyph.set_text(icon);
        let drawable = self.glyph.layout().unknown_glyphs_count() == 0;
        self.glyph.set_visible(drawable);
        self.symbol.set_visible(!drawable);
        if !drawable {
            self.symbol.set_icon_name(Some(symbol_name(icon)));
        }
    }
}

fn symbol_name(icon: &str) -> &'static str {
    match icon {
        "\u{e6ae}" => "text-editor-symbolic",
        "\u{f08c0}" => "network-server-symbolic",
        CONTAINER => "package-x-generic-symbolic",
        _ => "utilities-terminal-symbolic",
    }
}
