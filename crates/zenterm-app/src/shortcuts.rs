//! Keyboard shortcuts: one table that the key bindings, the command palette and the
//! "Keyboard Shortcuts" window all read, plus what the user's config changes in it.

use gtk4::gdk::{Key, ModifierType};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use zenterm_config::KeybindingsConfig;

type Row = (&'static str, &'static str, &'static [&'static str]);

/// Title of a group, then its (action, description, default keys).
const GROUPS: &[(&str, &[Row])] = &[
    ("Tabs and Windows", &[
        ("new-tab", "New tab", &["<Ctrl><Shift>t"]),
        ("new-window", "New window", &["<Ctrl><Shift>n"]),
        ("close-tab", "Close pane or tab", &["<Ctrl><Shift>w"]),
        ("prev-tab", "Previous tab", &["<Ctrl>Page_Up"]),
        ("next-tab", "Next tab", &["<Ctrl>Page_Down"]),
        ("docker-picker", "Attach to a container", &["<Ctrl><Shift>d"]),
        ("command-palette", "Command palette", &["<Ctrl><Shift>p"]),
        ("settings", "Settings", &["<Ctrl>comma"]),
        ("shortcuts", "Keyboard shortcuts", &["<Ctrl>question", "<Ctrl><Shift>slash"]),
    ]),
    ("Splits", &[
        ("split-horizontal", "Split right", &["<Ctrl><Shift>e"]),
        ("split-vertical", "Split down", &["<Ctrl><Shift>o"]),
        ("toggle-zoom", "Zoom pane", &["<Ctrl><Shift>z"]),
        ("focus-left", "Focus pane on the left", &["<Alt>Left"]),
        ("focus-right", "Focus pane on the right", &["<Alt>Right"]),
        ("focus-up", "Focus pane above", &["<Alt>Up"]),
        ("focus-down", "Focus pane below", &["<Alt>Down"]),
        ("resize-left", "Move split edge left", &["<Ctrl><Alt>Left"]),
        ("resize-right", "Move split edge right", &["<Ctrl><Alt>Right"]),
        ("resize-up", "Move split edge up", &["<Ctrl><Alt>Up"]),
        ("resize-down", "Move split edge down", &["<Ctrl><Alt>Down"]),
        ("swap-left", "Swap with pane on the left", &["<Alt><Shift>Left"]),
        ("swap-right", "Swap with pane on the right", &["<Alt><Shift>Right"]),
        ("swap-up", "Swap with pane above", &["<Alt><Shift>Up"]),
        ("swap-down", "Swap with pane below", &["<Alt><Shift>Down"]),
        ("equalize-splits", "Equalise splits", &["<Ctrl><Shift>0", "<Ctrl>parenright"]),
        ("rotate-split", "Rotate split", &["<Ctrl><Shift>k"]),
        ("cycle-layout", "Next layout", &["<Ctrl><Shift>l"]),
        ("break-pane-to-tab", "Move pane to a new tab", &["<Ctrl><Shift>b"]),
        ("join-tab-picker", "Join a tab into this split", &["<Ctrl><Shift>j"]),
        ("tile-selected-tabs", "Tile tabs", &["<Ctrl><Shift>g"]),
        ("toggle-broadcast", "Type in all panes of the tab", &["<Ctrl><Shift>i"]),
    ]),
    ("Text and History", &[
        ("copy", "Copy", &["<Ctrl><Shift>c"]),
        ("paste", "Paste", &["<Ctrl><Shift>v"]),
        ("copy-last-output", "Copy last command and output", &["<Ctrl><Shift>y"]),
        ("copy-all", "Copy all scrollback", &["<Ctrl><Shift>a"]),
        ("clear-scrollback", "Clear scrollback", &[]),
        ("find", "Find", &["<Ctrl><Shift>f"]),
        ("quick-select", "Pick a link, path or hash", &["<Ctrl><Shift>space"]),
        ("history-search", "Command history", &["<Ctrl><Shift>r"]),
        ("prev-prompt", "Previous prompt", &["<Ctrl><Shift>Up"]),
        ("next-prompt", "Next prompt", &["<Ctrl><Shift>Down"]),
        ("font-inc", "Larger text", &["<Ctrl>equal", "<Ctrl>plus", "<Ctrl><Shift>equal", "<Ctrl>KP_Add"]),
        ("font-dec", "Smaller text", &["<Ctrl>minus", "<Ctrl>KP_Subtract"]),
        ("font-reset", "Normal text size", &["<Ctrl>0", "<Ctrl>KP_0"]),
    ]),
];

const TABS: &[Row] = &[
    ("tab-1", "", &["<Ctrl>1"]),
    ("tab-2", "", &["<Ctrl>2"]),
    ("tab-3", "", &["<Ctrl>3"]),
    ("tab-4", "", &["<Ctrl>4"]),
    ("tab-5", "", &["<Ctrl>5"]),
    ("tab-6", "", &["<Ctrl>6"]),
    ("tab-7", "", &["<Ctrl>7"]),
    ("tab-8", "", &["<Ctrl>8"]),
    ("tab-9", "", &["<Ctrl>9"]),
];

/// Keys the terminal handles itself, only where they mean something.
const IN_TERMINAL: &[(&str, &str)] = &[
    ("New line without running the command", "<Ctrl>Return"),
    ("Up or down a line in a multi-line command", "<Ctrl>Up <Ctrl>Down"),
    ("Accept the suggestion", "Right"),
    ("Command history, at a prompt", "<Ctrl>r"),
    ("Scroll by a page", "<Shift>Page_Up <Shift>Page_Down"),
    ("Scroll to the top or the bottom", "<Shift>Home <Shift>End"),
    ("Paste the selected text", "<Shift>Insert"),
];

/// Names that configs may use besides the action's own.
const ALIASES: &[(&str, &str)] = &[
    ("close-pane-or-tab", "close-tab"),
    ("copy-all-scrollback", "copy-all"),
    ("container-picker", "docker-picker"),
    ("scroll-to-prev-prompt", "prev-prompt"),
    ("scroll-to-next-prompt", "next-prompt"),
    ("increase-font-size", "font-inc"),
    ("decrease-font-size", "font-dec"),
    ("reset-font-size", "font-reset"),
    ("focus-pane-left", "focus-left"),
    ("focus-pane-right", "focus-right"),
    ("focus-pane-up", "focus-up"),
    ("focus-pane-down", "focus-down"),
    ("resize-pane-left", "resize-left"),
    ("resize-pane-right", "resize-right"),
    ("resize-pane-up", "resize-up"),
    ("resize-pane-down", "resize-down"),
];

fn rows() -> impl Iterator<Item = &'static Row> {
    GROUPS.iter().flat_map(|(_, rows)| rows.iter()).chain(TABS)
}

/// The action a config entry names: `Some(None)` for "nothing", `None` if there is no such action.
fn action_named(name: &str) -> Option<Option<&'static str>> {
    let name = name.trim().to_lowercase().replace('_', "-");
    if name.is_empty() || name == "none" {
        return Some(None);
    }
    let name = name.replace("activate-tab-", "tab-");
    let name = ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name.as_str(), |(_, action)| action);
    rows().find(|(action, ..)| *action == name).map(|(action, ..)| Some(*action))
}

/// Turns "Ctrl+Shift+PageUp" into GTK's "<Ctrl><Shift>Page_Up".
fn to_accel(keys: &str) -> String {
    let keys = keys.trim();
    // The last part is the key, which may itself be "+".
    let (mods, key) = match keys.strip_suffix("++") {
        Some(mods) => (mods, "plus"),
        None => keys.rsplit_once('+').unwrap_or(("", keys)),
    };
    let mut accel: String = mods.split('+').filter(|m| !m.trim().is_empty()).map(|m| format!("<{}>", m.trim())).collect();
    let key = key.trim();
    let named = match key.to_lowercase().as_str() {
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "enter" => "Return",
        "esc" => "Escape",
        "=" => "equal",
        "-" => "minus",
        "," => "comma",
        "." => "period",
        "/" => "slash",
        ";" => "semicolon",
        "`" => "grave",
        "\\" => "backslash",
        "[" => "bracketleft",
        "]" => "bracketright",
        "space" => "space",
        "equal" => "equal",
        "minus" => "minus",
        "plus" => "plus",
        "comma" => "comma",
        "tab" => "Tab",
        _ => "",
    };
    match named {
        "" if key.chars().count() == 1 => accel.push_str(&key.to_lowercase()),
        "" => accel.push_str(key),
        named => accel.push_str(named),
    }
    accel
}

/// Reads an accelerator. GTK's own parser would do, but needs a display, which tests don't have.
fn parse(accel: &str) -> Option<(Key, ModifierType)> {
    let mut mods = ModifierType::empty();
    let mut rest = accel;
    while let Some((modifier, after)) = rest.strip_prefix('<').and_then(|r| r.split_once('>')) {
        mods |= match modifier.to_lowercase().as_str() {
            "ctrl" | "control" => ModifierType::CONTROL_MASK,
            "shift" => ModifierType::SHIFT_MASK,
            "alt" => ModifierType::ALT_MASK,
            "super" | "meta" => ModifierType::SUPER_MASK,
            _ => return None,
        };
        rest = after;
    }
    Some((Key::from_name(rest)?, mods))
}

/// Every action with the keys that trigger it, and what is wrong in the config.
fn resolve(config: &KeybindingsConfig) -> (Vec<(&'static str, Vec<String>)>, Vec<String>) {
    let mut all: Vec<(&str, Vec<String>)> =
        rows().map(|(action, _, keys)| (*action, keys.iter().map(|k| (*k).to_string()).collect())).collect();
    let mut problems = Vec::new();
    for (keys, name) in &config.bindings {
        let accel = to_accel(keys);
        let Some(wanted) = parse(&accel) else {
            problems.push(format!("Unknown keys in config: {keys}"));
            continue;
        };
        let Some(action) = action_named(name) else {
            problems.push(format!("Unknown action in config: {name}"));
            continue;
        };
        for (other, accels) in &mut all {
            let same = |a: &String| parse(a) == Some(wanted);
            if Some(*other) != action {
                accels.retain(|a| !same(a));
            } else if !accels.iter().any(same) {
                // The user's own choice is the one to show.
                accels.insert(0, accel.clone());
            }
        }
    }
    (all, problems)
}

/// Binds the keys, with the changes the config makes. Returns what is wrong in the config.
pub fn apply(app: &adw::Application, config: &KeybindingsConfig) -> Vec<String> {
    let (all, problems) = resolve(config);
    for (action, accels) in all {
        let accels: Vec<&str> = accels.iter().map(String::as_str).collect();
        app.set_accels_for_action(&format!("win.{action}"), &accels);
    }
    problems
}

/// The keys of an action in words, such as "Ctrl+Shift+T"; empty if it has none.
pub fn label(app: &gtk4::Application, action: &str) -> String {
    let accels = app.accels_for_action(&format!("win.{action}"));
    let Some((key, mods)) = accels.first().and_then(|a| parse(a)) else {
        return String::new();
    };
    let mut out = String::new();
    for (modifier, name) in [
        (ModifierType::CONTROL_MASK, "Ctrl+"),
        (ModifierType::ALT_MASK, "Alt+"),
        (ModifierType::SHIFT_MASK, "Shift+"),
        (ModifierType::SUPER_MASK, "Super+"),
    ] {
        if mods.contains(modifier) {
            out.push_str(name);
        }
    }
    out + &gtk4::accelerator_get_label(key, ModifierType::empty())
}

/// The window that lists all shortcuts.
pub fn show_dialog(app: &gtk4::Application, parent: &impl IsA<gtk4::Widget>) {
    let dialog = adw::ShortcutsDialog::new();
    let section = adw::ShortcutsSection::new(Some("In the Terminal"));
    for (title, keys) in IN_TERMINAL {
        section.add(adw::ShortcutsItem::new(title, keys));
    }
    dialog.add(section);
    for (title, rows) in GROUPS {
        let section = adw::ShortcutsSection::new(Some(title));
        for (action, what, _) in *rows {
            // One combination each: the others are the same keys on other keyboards.
            if let Some(accel) = app.accels_for_action(&format!("win.{action}")).first() {
                section.add(adw::ShortcutsItem::new(what, accel));
            }
        }
        if *title == "Tabs and Windows" {
            section.add(adw::ShortcutsItem::new("Go to tab 1 to 9", "<Ctrl>1...9"));
        }
        dialog.add(section);
    }
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys_of(config: &[(&str, &str)], action: &str) -> Vec<String> {
        let mut c = KeybindingsConfig::default();
        c.bindings.extend(config.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        resolve(&c).0.into_iter().find(|(a, _)| *a == action).unwrap().1
    }

    #[test]
    fn no_two_actions_share_keys() {
        let mut seen = std::collections::HashMap::new();
        for (action, _, keys) in rows() {
            for k in *keys {
                let parsed = parse(k).unwrap_or_else(|| panic!("{k}"));
                assert_eq!(seen.insert(parsed, action), None, "{k}");
            }
        }
    }

    #[test]
    fn config_adds_moves_and_removes_keys() {
        assert_eq!(keys_of(&[], "new-tab"), ["<Ctrl><Shift>t"]);
        assert_eq!(keys_of(&[("Ctrl+T", "new_tab")], "new-tab"), ["<Ctrl>t", "<Ctrl><Shift>t"]);
        assert_eq!(keys_of(&[("Ctrl+Shift+T", "none")], "new-tab"), [""; 0]);
        let moved = [("Ctrl+Shift+T", "split_vertical")];
        assert_eq!(keys_of(&moved, "new-tab"), [""; 0]);
        assert_eq!(keys_of(&moved, "split-vertical"), ["<Ctrl><Shift>t", "<Ctrl><Shift>o"]);
        assert_eq!(keys_of(&[("Ctrl+PageUp", "activate_tab_3")], "tab-3")[0], "<Ctrl>Page_Up");
    }

    #[test]
    fn mistakes_in_the_config_are_reported() {
        let mut c = KeybindingsConfig::default();
        c.bindings.insert("Ctrl+Nonsense".into(), "new_tab".into());
        c.bindings.insert("Ctrl+J".into(), "make_coffee".into());
        assert_eq!(resolve(&c).1.len(), 2);
    }

    #[test]
    fn key_names_people_write_are_understood() {
        for (written, accel) in [
            ("Ctrl++", "<Ctrl>plus"),
            ("Ctrl+=", "<Ctrl>equal"),
            ("Alt+Enter", "<Alt>Return"),
            ("F11", "F11"),
            ("ctrl+shift+PageDown", "<ctrl><shift>Page_Down"),
        ] {
            assert_eq!(to_accel(written), accel);
            assert!(parse(accel).is_some(), "{accel}");
        }
    }
}
