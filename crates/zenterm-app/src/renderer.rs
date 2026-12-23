//! Which renderer GTK draws the windows with.
//!
//! GTK's default, Vulkan, never frees the picture of a `GLArea` that was
//! closed or resized (seen in 4.22): several MiB for every closed tab and for
//! every step of resizing a window. Its OpenGL renderer frees them, and draws
//! the terminal with less CPU because it uses the picture as it is.

use gtk4::gio;
use gtk4::prelude::*;
use std::sync::OnceLock;

/// GTK reads its renderer from this variable; there is no other way to set it.
const VAR: &str = "GSK_RENDERER";
static PICKED: OnceLock<()> = OnceLock::new();

/// Picks OpenGL, unless the user chose a renderer. Call this first in `main`,
/// while there is only one thread.
pub fn pick() {
    if std::env::var_os(VAR).is_none() {
        std::env::set_var(VAR, "gl");
        let _ = PICKED.set(());
    }
}

/// The variable `pick` set, which programs started here must not inherit.
pub fn own_var() -> Option<&'static str> {
    PICKED.get().map(|()| VAR)
}

/// Opens `uri` in the user's default app for it.
pub fn open_uri(uri: &str) {
    let context = gio::AppLaunchContext::new();
    if let Some(var) = own_var() {
        context.unsetenv(var);
    }
    let _ = gio::AppInfo::launch_default_for_uri(uri, Some(&context));
}
