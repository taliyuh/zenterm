//! Turns key presses and mouse events into the bytes a terminal app expects:
//! the classic encoding, xterm's modifyOtherKeys and the kitty keyboard protocol.

use crate::types::{KeyAction, KeyInput, Modifiers, MouseAction, MouseButton, MouseMode, TermKey};
use alacritty_terminal::term::TermMode;

/// What the running app asked for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct KeyModes {
    pub term: TermMode,
    pub modify_other_keys: u8,
}

impl KeyModes {
    fn has(self, mode: TermMode) -> bool {
        self.term.contains(mode)
    }
}

pub(crate) fn encode(input: &KeyInput, modes: KeyModes) -> Option<Vec<u8>> {
    if modes.term.intersects(TermMode::KITTY_KEYBOARD_PROTOCOL) {
        return encode_kitty(input, modes);
    }
    if input.action == KeyAction::Release {
        return None;
    }
    if modes.modify_other_keys > 0 {
        if let Some(seq) = encode_modify_other_keys(input, modes.modify_other_keys) {
            return Some(seq);
        }
    }
    encode_legacy(input, modes)
}

/// 1 + a bit for each modifier, as every CSI key encoding counts them.
fn mod_param(mods: Modifiers) -> u8 {
    1 + u8::from(mods.shift) + u8::from(mods.alt) * 2 + u8::from(mods.ctrl) * 4
}

/// The control character Ctrl+`ch` stands for.
fn ctrl_byte(ch: char) -> Option<u8> {
    Some(match ch.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        '@' | ' ' | '2' | '`' => 0x00,
        '[' | '3' | '{' => 0x1B,
        '\\' | '4' | '|' => 0x1C,
        ']' | '5' | '}' => 0x1D,
        '^' | '6' | '~' => 0x1E,
        '_' | '7' | '/' | '-' => 0x1F,
        '?' | '8' => 0x7F,
        _ => return None,
    })
}

/// The character a shortcut is about: in a non-Latin layout, the Latin letter
/// on the same key.
fn shortcut_char(input: &KeyInput, ch: char) -> char {
    if ch.is_ascii() {
        ch
    } else {
        input.base_layout.filter(char::is_ascii).unwrap_or(ch)
    }
}

fn encode_legacy(input: &KeyInput, modes: KeyModes) -> Option<Vec<u8>> {
    let mods = input.mods;
    let m = mod_param(mods);
    let with_alt = |bytes: &[u8]| {
        let mut v = Vec::with_capacity(bytes.len() + 1);
        if mods.alt {
            v.push(0x1B);
        }
        v.extend_from_slice(bytes);
        v
    };
    Some(match input.key {
        TermKey::Char(ch) | TermKey::Keypad(ch) => {
            if mods.ctrl {
                if let Some(b) = ctrl_byte(shortcut_char(input, ch)) {
                    return Some(with_alt(&[b]));
                }
            }
            let ch = if mods.alt { shortcut_char(input, ch) } else { ch };
            with_alt(ch.encode_utf8(&mut [0; 4]).as_bytes())
        }
        _ if is_new_line(input) => new_line(modes).to_vec(),
        TermKey::Enter | TermKey::KeypadEnter => with_alt(b"\r"),
        TermKey::BackTab => b"\x1b[Z".to_vec(),
        TermKey::Tab if mods.shift => b"\x1b[Z".to_vec(),
        TermKey::Tab => with_alt(b"\t"),
        TermKey::Backspace if mods.ctrl => with_alt(b"\x08"),
        TermKey::Backspace => with_alt(b"\x7f"),
        TermKey::Escape => with_alt(b"\x1b"),
        TermKey::Special(_) => return None,
        _ => {
            let (code, last) = functional(&input.key)?;
            let ss3 = m == 1
                && match input.key {
                    TermKey::F(_) => code == 1,
                    _ => code == 1 && modes.has(TermMode::APP_CURSOR),
                };
            match (code, m) {
                _ if ss3 => vec![0x1B, b'O', last],
                (1, 1) => vec![0x1B, b'[', last],
                (_, 1) => format!("\x1b[{code}{}", last as char).into_bytes(),
                _ => format!("\x1b[{code};{m}{}", last as char).into_bytes(),
            }
        }
    })
}

pub(crate) fn is_new_line(input: &KeyInput) -> bool {
    matches!(input.key, TermKey::Enter | TermKey::KeypadEnter) && input.mods.ctrl && !input.mods.alt
}

/// Ctrl+Enter: a new line in what is being typed, without sending it.
/// Shells run the command on a bare LF too, but keep a pasted line break as
/// text. Full-screen programs get LF (Ctrl+J), as a paste means other things
/// there, e.g. in vim's normal mode.
pub(crate) fn new_line(modes: KeyModes) -> &'static [u8] {
    if modes.has(TermMode::BRACKETED_PASTE) && !modes.has(TermMode::ALT_SCREEN) {
        b"\x1b[200~\r\x1b[201~"
    } else {
        b"\n"
    }
}

/// Number and final byte of the keys that keep their CSI form everywhere.
fn functional(key: &TermKey) -> Option<(u32, u8)> {
    Some(match key {
        TermKey::Up => (1, b'A'),
        TermKey::Down => (1, b'B'),
        TermKey::Right => (1, b'C'),
        TermKey::Left => (1, b'D'),
        TermKey::Home => (1, b'H'),
        TermKey::End => (1, b'F'),
        TermKey::Insert => (2, b'~'),
        TermKey::Delete => (3, b'~'),
        TermKey::PageUp => (5, b'~'),
        TermKey::PageDown => (6, b'~'),
        TermKey::F(n @ 1..=4) => (1, b'P' + n - 1),
        TermKey::F(n @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][*n as usize - 5];
            (code, b'~')
        }
        _ => return None,
    })
}

/// xterm's modifyOtherKeys: tells apart keys the classic encoding can't, such as
/// Shift+Enter (level 1), or every key pressed with a modifier (level 2).
fn encode_modify_other_keys(input: &KeyInput, level: u8) -> Option<Vec<u8>> {
    let mods = input.mods;
    let m = mod_param(mods);
    if m == 1 {
        return None;
    }
    let code = match input.key {
        TermKey::Enter | TermKey::KeypadEnter => 13,
        TermKey::Tab | TermKey::BackTab if mods.ctrl || mods.alt || level >= 2 => 9,
        TermKey::Backspace if level >= 2 => 127,
        TermKey::Escape if level >= 2 => 27,
        TermKey::Char(ch) if mods.ctrl || mods.alt => {
            let classic = if mods.ctrl { ctrl_byte(ch).is_some() && !mods.shift } else { true };
            if level < 2 && classic {
                return None;
            }
            shortcut_char(input, ch) as u32
        }
        _ => return None,
    };
    Some(format!("\x1b[27;{m};{code}~").into_bytes())
}

fn encode_kitty(input: &KeyInput, modes: KeyModes) -> Option<Vec<u8>> {
    let report_all = modes.has(TermMode::REPORT_ALL_KEYS_AS_ESC);
    let events = modes.has(TermMode::REPORT_EVENT_TYPES);
    let disambiguate = report_all || modes.has(TermMode::DISAMBIGUATE_ESC_CODES);
    let mods = input.mods;
    if input.action == KeyAction::Release && !events {
        return None;
    }

    let text = match input.key {
        TermKey::Char(c) | TermKey::Keypad(c) if !mods.ctrl && !mods.alt && !mods.logo => Some(c),
        _ => None,
    };
    let plain = mod_param(mods) == 1 && !mods.logo;
    if !report_all {
        // Keys that type text send just that. Enter, Tab and Backspace do too, so
        // that a shell stays usable after an app that forgot to turn this off.
        match input.key {
            TermKey::Special(_) => return None,
            _ if text.is_some() && input.action != KeyAction::Release => {
                return text.map(|c| c.to_string().into_bytes());
            }
            TermKey::Enter | TermKey::Tab | TermKey::Backspace | TermKey::KeypadEnter if plain => {
                return (input.action != KeyAction::Release)
                    .then(|| encode_legacy(input, modes))
                    .flatten();
            }
            _ if !disambiguate && input.action == KeyAction::Press => {
                return encode_legacy(input, modes);
            }
            _ => {}
        }
    }

    let mut m = mod_param(mods) + u8::from(mods.logo) * 8;
    if input.key == TermKey::BackTab && !mods.shift {
        m += 1;
    }
    if report_all {
        m += u8::from(mods.caps_lock) * 64;
        m += u8::from(mods.num_lock) * 128;
    }
    let action = match input.action {
        KeyAction::Press => 1,
        KeyAction::Repeat => 2,
        KeyAction::Release => 3,
    };
    let event = events && action != 1;
    let suffix = match (m, event) {
        (1, false) => String::new(),
        (_, false) => format!(";{m}"),
        _ => format!(";{m}:{action}"),
    };

    if let Some((code, last)) = functional(&input.key) {
        // F3 would look like a cursor position report.
        let (code, last) = if input.key == TermKey::F(3) { (13, b'~') } else { (code, last) };
        let arrow = code == 1 && !matches!(input.key, TermKey::F(_));
        return Some(match (code, suffix.is_empty()) {
            (1, true) if arrow && modes.has(TermMode::APP_CURSOR) => vec![0x1B, b'O', last],
            (1, true) => vec![0x1B, b'[', last],
            _ => format!("\x1b[{code}{suffix}{}", last as char).into_bytes(),
        });
    }

    let mut code = match input.key {
        TermKey::Escape => "27".to_string(),
        TermKey::Enter => "13".to_string(),
        TermKey::Tab | TermKey::BackTab => "9".to_string(),
        TermKey::Backspace => "127".to_string(),
        TermKey::KeypadEnter => "57414".to_string(),
        TermKey::Special(code) => code.to_string(),
        TermKey::Keypad(c) => keypad_code(c).unwrap_or(c as u32).to_string(),
        TermKey::Char(c) => {
            let lower = c.to_lowercase().next().unwrap_or(c);
            (input.unshifted.unwrap_or(lower) as u32).to_string()
        }
        _ => return None,
    };
    if let (true, TermKey::Char(c)) = (modes.has(TermMode::REPORT_ALTERNATE_KEYS), &input.key) {
        let key = input.unshifted.unwrap_or(*c);
        let shifted = (mods.shift && *c != key).then_some(*c);
        let base = input.base_layout.filter(|b| *b != key);
        match (shifted, base) {
            (Some(s), Some(b)) => code += &format!(":{}:{}", s as u32, b as u32),
            (Some(s), None) => code += &format!(":{}", s as u32),
            (None, Some(b)) => code += &format!("::{}", b as u32),
            (None, None) => {}
        }
    }
    let typed = text.filter(|_| {
        report_all && modes.has(TermMode::REPORT_ASSOCIATED_TEXT) && action != 3
    });
    Some(match typed {
        Some(c) if suffix.is_empty() => format!("\x1b[{code};;{}u", c as u32),
        Some(c) => format!("\x1b[{code}{suffix};{}u", c as u32),
        None => format!("\x1b[{code}{suffix}u"),
    }
    .into_bytes())
}

fn keypad_code(c: char) -> Option<u32> {
    Some(match c {
        '0'..='9' => 57399 + (c as u32 - '0' as u32),
        '.' | ',' => 57409,
        '/' => 57410,
        '*' => 57411,
        '-' => 57412,
        '+' => 57413,
        '=' => 57415,
        _ => return None,
    })
}

pub(crate) fn mouse_mode(term: TermMode) -> MouseMode {
    if term.contains(TermMode::MOUSE_MOTION) {
        MouseMode::Motion
    } else if term.contains(TermMode::MOUSE_DRAG) {
        MouseMode::Drags
    } else if term.contains(TermMode::MOUSE_REPORT_CLICK) {
        MouseMode::Clicks
    } else {
        MouseMode::Off
    }
}

/// `button` is the one held down for a motion, or `None`. `col` and `row` count from 0.
pub(crate) fn encode_mouse(
    term: TermMode,
    button: MouseButton,
    action: MouseAction,
    col: usize,
    row: usize,
    mods: Modifiers,
) -> Option<Vec<u8>> {
    let wanted = match (mouse_mode(term), action) {
        (MouseMode::Off, _) => false,
        (_, MouseAction::Press | MouseAction::Release) => true,
        (MouseMode::Drags, MouseAction::Motion) => button != MouseButton::None,
        (mode, MouseAction::Motion) => mode == MouseMode::Motion,
    };
    let wheel = matches!(
        button,
        MouseButton::WheelUp | MouseButton::WheelDown | MouseButton::WheelLeft | MouseButton::WheelRight
    );
    if !wanted || (wheel && action != MouseAction::Press) {
        return None;
    }
    let sgr = term.contains(TermMode::SGR_MOUSE);
    let mut code = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
        MouseButton::WheelLeft => 66,
        MouseButton::WheelRight => 67,
        MouseButton::Back => 128,
        MouseButton::Forward => 129,
    };
    if action == MouseAction::Release && !sgr {
        code = 3;
    }
    code += u32::from(mods.shift) * 4 + u32::from(mods.alt) * 8 + u32::from(mods.ctrl) * 16;
    if action == MouseAction::Motion {
        code += 32;
    }

    if sgr {
        let last = if action == MouseAction::Release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{};{}{last}", col + 1, row + 1).into_bytes());
    }
    let utf8 = term.contains(TermMode::UTF8_MOUSE);
    let mut out = b"\x1b[M".to_vec();
    for v in [code, col as u32 + 1, row as u32 + 1] {
        let v = v + 32;
        if utf8 && v < 2048 {
            out.extend_from_slice(char::from_u32(v)?.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            // The classic form has no way to say "further right than this".
            out.push(u8::try_from(v).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers =
        Modifiers { shift: false, ctrl: false, alt: false, logo: false, caps_lock: false, num_lock: false };
    const SHIFT: Modifiers = Modifiers { shift: true, ..NONE };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };
    const ALT: Modifiers = Modifiers { alt: true, ..NONE };

    fn key(key: TermKey, mods: Modifiers) -> KeyInput {
        KeyInput::new(key, mods)
    }

    fn enc(input: &KeyInput, term: TermMode, modify_other_keys: u8) -> String {
        let bytes = encode(input, KeyModes { term, modify_other_keys });
        bytes.map_or("-".into(), |b| String::from_utf8(b).unwrap().replace('\x1b', "^"))
    }

    #[test]
    fn classic_keys() {
        let legacy = |k, m| enc(&key(k, m), TermMode::empty(), 0);
        for (ch, byte) in [
            ('a', 1), ('Z', 26), (' ', 0), ('@', 0), ('2', 0), ('3', 27), ('[', 27), ('\\', 28), ('4', 28),
            (']', 29), ('^', 30), ('6', 30), ('_', 31), ('/', 31), ('7', 31), ('-', 31), ('?', 127), ('8', 127),
        ] {
            assert_eq!(encode(&key(TermKey::Char(ch), CTRL), KeyModes { term: TermMode::empty(), modify_other_keys: 0 }), Some(vec![byte]), "Ctrl+{ch}");
        }
        assert_eq!(legacy(TermKey::Char('1'), CTRL), "1");
        assert_eq!(legacy(TermKey::Char('b'), ALT), "^b");
        assert_eq!(legacy(TermKey::Char('é'), NONE), "é");
        assert_eq!(legacy(TermKey::Keypad('5'), NONE), "5");
        assert_eq!(legacy(TermKey::KeypadEnter, NONE), "\r");
        assert_eq!(legacy(TermKey::KeypadEnter, CTRL), "\n");
        assert_eq!(legacy(TermKey::Tab, SHIFT), "^[Z");
        assert_eq!(legacy(TermKey::Escape, ALT), "^^");
        assert_eq!(legacy(TermKey::Up, NONE), "^[A");
        assert_eq!(enc(&key(TermKey::Up, NONE), TermMode::APP_CURSOR, 0), "^OA");
        assert_eq!(enc(&key(TermKey::Up, CTRL), TermMode::APP_CURSOR, 0), "^[1;5A");
        assert_eq!(legacy(TermKey::F(1), NONE), "^OP");
        assert_eq!(legacy(TermKey::F(4), SHIFT), "^[1;2S");
        assert_eq!(legacy(TermKey::F(5), NONE), "^[15~");
        assert_eq!(legacy(TermKey::F(12), CTRL), "^[24;5~");
        assert_eq!(legacy(TermKey::Delete, NONE), "^[3~");
        assert_eq!(legacy(TermKey::PageUp, SHIFT), "^[5;2~");
        assert_eq!(legacy(TermKey::Special(57441), SHIFT), "-");
    }

    #[test]
    fn shortcuts_work_in_a_cyrillic_layout() {
        let mut k = key(TermKey::Char('с'), CTRL);
        k.base_layout = Some('c');
        assert_eq!(enc(&k, TermMode::empty(), 0), "\x03");
        k.unshifted = Some('с');
        assert_eq!(enc(&k, TermMode::DISAMBIGUATE_ESC_CODES, 0), "^[1089;5u");
        let all = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALTERNATE_KEYS;
        assert_eq!(enc(&k, all, 0), "^[1089::99;5u");
    }

    #[test]
    fn modify_other_keys() {
        assert_eq!(enc(&key(TermKey::Enter, SHIFT), TermMode::empty(), 1), "^[27;2;13~");
        assert_eq!(enc(&key(TermKey::Enter, NONE), TermMode::empty(), 2), "\r");
        assert_eq!(enc(&key(TermKey::Enter, CTRL), TermMode::empty(), 1), "^[27;5;13~");
        assert_eq!(enc(&key(TermKey::Char('a'), CTRL), TermMode::empty(), 1), "\x01");
        assert_eq!(enc(&key(TermKey::Char('a'), CTRL), TermMode::empty(), 2), "^[27;5;97~");
        assert_eq!(enc(&key(TermKey::Char('A'), SHIFT), TermMode::empty(), 2), "A");
        assert_eq!(enc(&key(TermKey::Tab, SHIFT), TermMode::empty(), 1), "^[Z");
        assert_eq!(enc(&key(TermKey::Up, CTRL), TermMode::empty(), 2), "^[1;5A");
    }

    #[test]
    fn kitty_disambiguates_only_what_is_ambiguous() {
        let k = |k, m| enc(&key(k, m), TermMode::DISAMBIGUATE_ESC_CODES, 2);
        assert_eq!(k(TermKey::Char('a'), NONE), "a");
        assert_eq!(k(TermKey::Char('A'), SHIFT), "A");
        assert_eq!(k(TermKey::Char('c'), CTRL), "^[99;5u");
        assert_eq!(k(TermKey::Char('C'), Modifiers { shift: true, ..CTRL }), "^[99;6u");
        assert_eq!(k(TermKey::Char('b'), ALT), "^[98;3u");
        assert_eq!(k(TermKey::Escape, NONE), "^[27u");
        assert_eq!(k(TermKey::Enter, NONE), "\r");
        assert_eq!(k(TermKey::Enter, SHIFT), "^[13;2u");
        assert_eq!(k(TermKey::Enter, CTRL), "^[13;5u");
        assert_eq!(k(TermKey::Backspace, NONE), "\x7f");
        assert_eq!(k(TermKey::Tab, SHIFT), "^[9;2u");
        assert_eq!(k(TermKey::BackTab, NONE), "^[9;2u");
        assert_eq!(k(TermKey::Up, NONE), "^[A");
        assert_eq!(k(TermKey::Up, CTRL), "^[1;5A");
        assert_eq!(k(TermKey::F(1), NONE), "^[P");
        assert_eq!(k(TermKey::F(3), NONE), "^[13~");
        assert_eq!(k(TermKey::F(3), CTRL), "^[13;5~");
        assert_eq!(k(TermKey::Special(57441), SHIFT), "-");
        // A lock key must not turn arrows into something apps don't know.
        assert_eq!(k(TermKey::Up, Modifiers { num_lock: true, ..NONE }), "^[A");
    }

    #[test]
    fn kitty_events_and_all_keys() {
        let events = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_EVENT_TYPES;
        let mut up = key(TermKey::Up, NONE);
        up.action = KeyAction::Release;
        assert_eq!(enc(&up, events, 0), "^[1;1:3A");
        assert_eq!(enc(&up, TermMode::DISAMBIGUATE_ESC_CODES, 0), "-");
        up.action = KeyAction::Repeat;
        assert_eq!(enc(&up, events, 0), "^[1;1:2A");
        let mut enter = key(TermKey::Enter, NONE);
        enter.action = KeyAction::Release;
        assert_eq!(enc(&enter, events, 0), "-");

        let all = events | TermMode::REPORT_ALL_KEYS_AS_ESC;
        assert_eq!(enc(&enter, all, 0), "^[13;1:3u");
        assert_eq!(enc(&key(TermKey::Char('a'), NONE), all, 0), "^[97u");
        assert_eq!(enc(&key(TermKey::Special(57441), SHIFT), all, 0), "^[57441;2u");
        assert_eq!(enc(&key(TermKey::Keypad('5'), NONE), all, 0), "^[57404u");
        let text = all | TermMode::REPORT_ASSOCIATED_TEXT | TermMode::REPORT_ALTERNATE_KEYS;
        let mut a = key(TermKey::Char('A'), SHIFT);
        a.unshifted = Some('a');
        assert_eq!(enc(&a, text, 0), "^[97:65;2;65u");
        assert_eq!(enc(&key(TermKey::Char('a'), NONE), text, 0), "^[97;;97u");
    }

    #[test]
    fn mouse_reports() {
        let m = |term, b, a, c, r, mods| encode_mouse(term, b, a, c, r, mods).map(|v| String::from_utf8_lossy(&v).replace('\x1b', "^"));
        let sgr = TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(m(sgr, MouseButton::Left, MouseAction::Press, 4, 2, NONE).unwrap(), "^[<0;5;3M");
        assert_eq!(m(sgr, MouseButton::Left, MouseAction::Release, 4, 2, NONE).unwrap(), "^[<0;5;3m");
        assert_eq!(m(sgr, MouseButton::WheelDown, MouseAction::Press, 0, 0, CTRL).unwrap(), "^[<81;1;1M");
        assert_eq!(m(sgr, MouseButton::Left, MouseAction::Motion, 0, 0, NONE), None);
        let drag = TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
        assert_eq!(m(drag, MouseButton::Left, MouseAction::Motion, 9, 9, NONE).unwrap(), "^[<32;10;10M");
        assert_eq!(m(drag, MouseButton::None, MouseAction::Motion, 9, 9, NONE), None);
        let motion = TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE;
        assert_eq!(m(motion, MouseButton::None, MouseAction::Motion, 9, 9, NONE).unwrap(), "^[<35;10;10M");
        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(m(x10, MouseButton::Right, MouseAction::Press, 0, 0, NONE).unwrap(), "^[M\"!!");
        assert_eq!(m(x10, MouseButton::Right, MouseAction::Release, 0, 0, NONE).unwrap(), "^[M#!!");
        assert_eq!(m(x10, MouseButton::Left, MouseAction::Press, 300, 0, NONE), None);
        assert!(m(x10 | TermMode::UTF8_MOUSE, MouseButton::Left, MouseAction::Press, 300, 0, NONE).is_some());
        assert_eq!(m(TermMode::empty(), MouseButton::Left, MouseAction::Press, 0, 0, NONE), None);
    }
}
