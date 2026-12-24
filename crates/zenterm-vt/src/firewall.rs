use crate::types::{ProgressState, PromptMark, PromptRedraw, TermControl, VtEvent};
use base64::Engine;
use std::path::PathBuf;
use url::Url;
use zenterm_config::{Osc52Policy, SecurityConfig};

const MAX_CSI_LEN: usize = 4096;
const MAX_OSC_LEN: usize = 2 * 1024 * 1024;
const MAX_DCS_APC_LEN: usize = 16 * 1024 * 1024;
const MAX_OSC52_DECODED_BYTES: usize = 1024 * 1024;
const MAX_TITLE_CHARS: usize = 256;
const MAX_NOTIFICATION_CHARS: usize = 512;
/// The terminal library panics once 4096 keyboard modes are stacked.
const MAX_KEYBOARD_MODES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
    Dcs,
    DcsEscape,
    Apc,
    ApcEscape,
}

#[derive(Debug)]
pub struct SecurityAndExtensionFilter {
    state: State,
    buf: Vec<u8>,
    utf8_remaining: u8,
    security: SecurityConfig,
    local_hostname: String,
    keyboard_modes: usize,
}

#[inline]
fn has_zero_byte(x: u64) -> bool {
    x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080 != 0
}

/// True when every byte in `w` is printable ASCII (`0x20..=0x7E`).
#[inline]
fn all_printable_ascii_word(w: u64) -> bool {
    // No high bit (>= 0x80), no byte < 0x20, and no 0x7F.
    let low_or_high = (w & 0x8080_8080_8080_8080)
        | (w.wrapping_sub(0x2020_2020_2020_2020) & !w & 0x8080_8080_8080_8080);
    low_or_high == 0 && !has_zero_byte(w ^ 0x7F7F_7F7F_7F7F_7F7F)
}

/// Length of the leading run of bytes that pass through the ground state
/// unchanged and emit no events: printable ASCII, TAB/LF/CR/BS, and whole
/// UTF-8 sequences (whose continuation bytes may look like C1 controls).
fn plain_run_len(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        while i + 8 <= bytes.len() {
            let w = u64::from_ne_bytes(bytes[i..i + 8].try_into().unwrap());
            if all_printable_ascii_word(w) {
                i += 8;
            } else {
                break;
            }
        }
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        if (0x20..0x7F).contains(&b) || matches!(b, b'\n' | b'\r' | b'\t' | 0x08) {
            i += 1;
            continue;
        }
        let need = utf8_lead_len(b) as usize;
        if need == 0 || i + need >= bytes.len() {
            // Not a UTF-8 lead, or a sequence split across reads: let the
            // state machine handle it so continuation tracking stays exact.
            break;
        }
        if bytes[i + 1..=i + need].iter().all(|c| (0x80..=0xBF).contains(c)) {
            i += need + 1;
        } else {
            break;
        }
    }
    i
}

fn utf8_lead_len(b: u8) -> u8 {
    match b {
        0xC2..=0xDF => 1,
        0xE0..=0xEF => 2,
        0xF0..=0xF4 => 3,
        _ => 0,
    }
}

impl SecurityAndExtensionFilter {
    pub fn new(security: SecurityConfig) -> Self {
        let local_hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        Self {
            state: State::Ground,
            buf: Vec::with_capacity(256),
            utf8_remaining: 0,
            security,
            local_hostname,
            keyboard_modes: 0,
        }
    }

    /// Call when the terminal's stack of keyboard modes has been emptied.
    pub fn forget_keyboard_modes(&mut self) {
        self.keyboard_modes = 0;
    }

    pub fn update_security(&mut self, security: SecurityConfig) {
        self.security = security;
    }

    pub fn process(&mut self, input: &[u8]) -> (Vec<u8>, Vec<VtEvent>) {
        let (out, positioned) = self.process_with_offsets(input);
        let events = positioned.into_iter().map(|(_, ev)| ev).collect();
        (out, events)
    }

    pub fn process_with_offsets(&mut self, input: &[u8]) -> (Vec<u8>, Vec<(usize, VtEvent)>) {
        let mut events = Vec::new();
        let mut scratch = Vec::new();
        let out = self.process_with_offsets_into(input, &mut scratch, &mut events).to_vec();
        (out, events)
    }

    /// Zero-copy fast path: returns a slice into `input` when all bytes pass
    /// through unmodified, or a slice into `scratch_out` otherwise.
    pub fn process_with_offsets_into<'a>(
        &mut self,
        input: &'a [u8],
        scratch_out: &'a mut Vec<u8>,
        events: &mut Vec<(usize, VtEvent)>,
    ) -> &'a [u8] {
        events.clear();
        let mut copied = false;
        let mut local_events = Vec::new();
        let mut i = 0;

        while i < input.len() {
            // Fast path: in ground state, pass runs of plain bytes and harmless
            // CSI sequences through untouched without copying.
            if self.state == State::Ground && self.utf8_remaining == 0 {
                let run = plain_run_len(&input[i..]);
                if run > 0 {
                    if copied {
                        scratch_out.extend_from_slice(&input[i..i + run]);
                    }
                    i += run;
                    continue;
                }
                if input[i] == 0x1B && i + 2 < input.len() && input[i + 1] == b'[' {
                    let max_end = (i + 2 + MAX_CSI_LEN).min(input.len());
                    let mut j = i + 2;
                    while j < max_end && (0x20..=0x3F).contains(&input[j]) {
                        j += 1;
                    }
                    if j < max_end && (0x40..=0x7E).contains(&input[j]) {
                        if !csi_needs_attention(&input[i + 2..=j]) {
                            if copied {
                                scratch_out.extend_from_slice(&input[i..=j]);
                            }
                            i = j + 1;
                            continue;
                        }
                    }
                }
            }

            if !copied {
                scratch_out.clear();
                scratch_out.extend_from_slice(&input[..i]);
                copied = true;
            }

            let b = input[i];
            i += 1;
            local_events.clear();
            let out_before = scratch_out.len();
            let is_utf8_cont = match self.state {
                State::Ground | State::Osc | State::Dcs | State::Apc => {
                    if self.utf8_remaining > 0 && (0x80..=0xBF).contains(&b) {
                        self.utf8_remaining -= 1;
                        true
                    } else {
                        self.utf8_remaining = 0;
                        false
                    }
                }
                _ => {
                    self.utf8_remaining = 0;
                    false
                }
            };

            match self.state {
                State::Ground if is_utf8_cont => scratch_out.push(b),
                State::Ground => match b {
                    0x1B => {
                        self.state = State::Escape;
                    }
                    0x9B => {
                        self.buf.clear();
                        self.state = State::Csi;
                    }
                    0x9D => {
                        self.buf.clear();
                        self.state = State::Osc;
                    }
                    0x90 => {
                        self.buf.clear();
                        self.state = State::Dcs;
                    }
                    0x9F => {
                        self.buf.clear();
                        self.state = State::Apc;
                    }
                    0x07 => {
                        local_events.push(VtEvent::Bell);
                        scratch_out.push(b);
                    }
                    _ => {
                        self.utf8_remaining = utf8_lead_len(b);
                        scratch_out.push(b);
                    }
                },
                State::Escape => match b {
                    b'[' => {
                        self.buf.clear();
                        self.state = State::Csi;
                    }
                    b']' => {
                        self.buf.clear();
                        self.state = State::Osc;
                    }
                    b'P' => {
                        self.buf.clear();
                        self.state = State::Dcs;
                    }
                    b'_' => {
                        self.buf.clear();
                        self.state = State::Apc;
                    }
                    // SOS and PM strings: nothing uses them, and their text
                    // must not be taken for output.
                    b'X' | b'^' => {
                        self.buf.clear();
                        self.buf.push(b);
                        self.state = State::Apc;
                    }
                    0x1B => {
                        scratch_out.push(0x1B);
                    }
                    _ => {
                        scratch_out.push(0x1B);
                        scratch_out.push(b);
                        self.state = State::Ground;
                        if b == b'c' {
                            self.keyboard_modes = 0;
                            local_events.push(VtEvent::Control(TermControl::FullReset));
                        }
                    }
                },
                State::Csi => {
                    if b == 0x18 || b == 0x1A {
                        self.buf.clear();
                        self.state = State::Ground;
                        scratch_out.push(b);
                    } else if b == 0x1B {
                        scratch_out.extend_from_slice(b"\x1b[");
                        scratch_out.extend_from_slice(&self.buf);
                        self.buf.clear();
                        self.state = State::Escape;
                    } else if self.buf.len() >= MAX_CSI_LEN {
                        self.buf.clear();
                        self.state = State::Ground;
                        local_events.push(VtEvent::SecurityBlocked(
                            "Oversized CSI sequence dropped".to_string(),
                        ));
                    } else {
                        self.buf.push(b);
                        if (0x40..=0x7E).contains(&b) {
                            Self::handle_csi_buf(
                                &self.security,
                                &self.buf,
                                &mut self.keyboard_modes,
                                scratch_out,
                                &mut local_events,
                            );
                            self.buf.clear();
                            self.state = State::Ground;
                        }
                    }
                }
                State::Osc if is_utf8_cont => {
                    self.push_payload_byte(b, MAX_OSC_LEN, "OSC", &mut local_events);
                }
                State::Osc => match b {
                    0x07 | 0x9C => {
                        Self::handle_osc_buf(&self.security, &self.local_hostname, &self.buf, b"\x07", scratch_out, &mut local_events);
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    0x1B => {
                        self.state = State::OscEscape;
                    }
                    0x18 | 0x1A => {
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    _ => {
                        self.utf8_remaining = utf8_lead_len(b);
                        self.push_payload_byte(b, MAX_OSC_LEN, "OSC", &mut local_events);
                    }
                },
                State::OscEscape => match b {
                    b'\\' => {
                        Self::handle_osc_buf(&self.security, &self.local_hostname, &self.buf, b"\x1b\\", scratch_out, &mut local_events);
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    0x1B => {}
                    _ => {
                        self.buf.clear();
                        self.state = State::Escape;
                        i -= 1;
                        continue;
                    }
                },
                State::Dcs if is_utf8_cont => {
                    self.push_payload_byte(b, MAX_DCS_APC_LEN, "DCS", &mut local_events);
                }
                State::Dcs => match b {
                    0x9C => {
                        Self::handle_dcs_buf(&self.buf, scratch_out, &mut local_events);
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    0x1B => {
                        self.state = State::DcsEscape;
                    }
                    0x18 | 0x1A => {
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    _ => {
                        self.utf8_remaining = utf8_lead_len(b);
                        self.push_payload_byte(b, MAX_DCS_APC_LEN, "DCS", &mut local_events);
                    }
                },
                State::DcsEscape => match b {
                    b'\\' => {
                        Self::handle_dcs_buf(&self.buf, scratch_out, &mut local_events);
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    // Any other escape sequence cuts the string short.
                    _ => {
                        self.buf.clear();
                        self.state = State::Escape;
                        i -= 1;
                        continue;
                    }
                },
                State::Apc if is_utf8_cont => {
                    self.push_payload_byte(b, MAX_DCS_APC_LEN, "APC", &mut local_events);
                }
                State::Apc => match b {
                    0x9C => {
                        Self::handle_apc_buf(&self.buf, &mut local_events);
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    0x1B => {
                        self.state = State::ApcEscape;
                    }
                    0x18 | 0x1A => {
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    _ => {
                        self.utf8_remaining = utf8_lead_len(b);
                        self.push_payload_byte(b, MAX_DCS_APC_LEN, "APC", &mut local_events);
                    }
                },
                State::ApcEscape => match b {
                    b'\\' => {
                        Self::handle_apc_buf(&self.buf, &mut local_events);
                        self.buf.clear();
                        self.state = State::Ground;
                    }
                    // Any other escape sequence cuts the string short.
                    _ => {
                        self.buf.clear();
                        self.state = State::Escape;
                        i -= 1;
                        continue;
                    }
                },
            }

            let off = scratch_out.len();
            for ev in local_events.drain(..) {
                // The main screen has to be looked at before it is hidden.
                let before = ev == VtEvent::Control(TermControl::AltScreenEnter);
                events.push((if before { out_before } else { off }, ev));
            }
        }

        if copied {
            scratch_out.as_slice()
        } else {
            input
        }
    }

    fn push_payload_byte(
        &mut self,
        b: u8,
        max_len: usize,
        kind: &str,
        local_events: &mut Vec<VtEvent>,
    ) {
        if self.buf.len() < max_len {
            self.buf.push(b);
        } else {
            self.buf.clear();
            self.state = State::Ground;
            self.utf8_remaining = 0;
            local_events.push(VtEvent::SecurityBlocked(format!(
                "Oversized {kind} sequence dropped"
            )));
        }
    }

    fn handle_csi_buf(
        security: &SecurityConfig,
        buf: &[u8],
        keyboard_modes: &mut usize,
        out: &mut Vec<u8>,
        events: &mut Vec<VtEvent>,
    ) {
        let mut control = |c| events.push(VtEvent::Control(c));
        let pass = |out: &mut Vec<u8>| {
            out.extend_from_slice(b"\x1b[");
            out.extend_from_slice(buf);
        };
        if !csi_needs_attention(buf) {
            return pass(out);
        }
        let (&last, body) = buf.split_last().expect("a CSI ends in its final byte");
        let text = String::from_utf8_lossy(body);
        match (body.first().copied(), last) {
            // Reports of the window title let output type into the shell.
            // Sizes are harmless: apps can read them from the PTY too.
            (_, b't') => {
                let first = text.split(';').next().unwrap_or("");
                match first {
                    "16" => control(TermControl::QueryCellSize),
                    "20" | "21" if security.block_window_queries => {
                        events.push(VtEvent::SecurityBlocked(format!(
                            "Blocked XTWINOPS CSI {text}t query"
                        )));
                    }
                    _ => pass(out),
                }
            }
            (Some(b'?'), b'h' | b'l') => {
                let on = last == b'h';
                let mut modes: Vec<&str> = Vec::new();
                for mode in text[1..].split(';') {
                    match mode {
                        "2026" => control(if on { TermControl::SyncBegin } else { TermControl::SyncEnd }),
                        "2031" => control(TermControl::ColorSchemeUpdates(on)),
                        "47" | "1047" | "1049" => {
                            control(if on { TermControl::AltScreenEnter } else { TermControl::AltScreenLeave });
                            modes.push("1049");
                        }
                        _ => modes.push(mode),
                    }
                }
                if !modes.is_empty() {
                    out.extend_from_slice(b"\x1b[?");
                    out.extend_from_slice(modes.join(";").as_bytes());
                    out.push(last);
                }
            }
            (Some(b'?'), b'n') if text == "?996" => control(TermControl::QueryColorScheme),
            (Some(b'?'), b'p') if matches!(&*text, "?2026$" | "?2031$") => {
                control(TermControl::QueryMode(text[1..text.len() - 1].parse().unwrap_or(0)));
            }
            (Some(b'>'), b'q') => control(TermControl::QueryVersion),
            (Some(b'>'), b'm') => {
                let mut parts = text[1..].split(';');
                match parts.next() {
                    Some("4") => {
                        let level = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
                        control(TermControl::ModifyOtherKeys(level));
                    }
                    Some("") => control(TermControl::ModifyOtherKeys(0)),
                    _ => {}
                }
            }
            (Some(b'?'), b'm') if text == "?4" => control(TermControl::QueryModifyOtherKeys),
            (Some(b'>'), b'u') => {
                if *keyboard_modes < MAX_KEYBOARD_MODES {
                    *keyboard_modes += 1;
                    pass(out);
                }
            }
            (Some(b'<'), b'u') => {
                let n = text[1..].parse::<usize>().unwrap_or(1).max(1);
                *keyboard_modes = keyboard_modes.saturating_sub(n);
                pass(out);
            }
            // Soft reset (DECSTR), which the terminal library doesn't know:
            // everything it resets, without moving the cursor.
            (Some(b'!'), b'p') => {
                out.extend_from_slice(b"\x1b[0m\x0f\x1b(B\x1b[4l\x1b[?1;6l\x1b[?7;25h\x1b7\x1b[r\x1b8");
            }
            _ => pass(out),
        }
    }

    fn handle_osc_buf(
        security: &SecurityConfig,
        local_hostname: &str,
        buf: &[u8],
        end: &[u8],
        out: &mut Vec<u8>,
        events: &mut Vec<VtEvent>,
    ) {
        let raw = String::from_utf8_lossy(buf);
        let Some((code_str, payload)) = raw.split_once(';') else {
            // Bare OSC without ';' — pass through if harmless
            out.extend_from_slice(b"\x1b]");
            out.extend_from_slice(buf);
            out.extend_from_slice(end);
            return;
        };

        match code_str {
            "0" | "2" => {
                let clean = if security.sanitize_titles {
                    sanitize_title(payload)
                } else {
                    payload.chars().take(MAX_TITLE_CHARS).collect()
                };
                events.push(VtEvent::TitleChanged(if clean.is_empty() {
                    None
                } else {
                    Some(clean.clone())
                }));
                out.extend_from_slice(b"\x1b]");
                out.extend_from_slice(code_str.as_bytes());
                out.push(b';');
                out.extend_from_slice(clean.as_bytes());
                out.extend_from_slice(end);
            }
            "7" => {
                if let Some(path) = parse_osc7_path(local_hostname, payload) {
                    events.push(VtEvent::CwdChanged(path));
                }
            }
            "8" => {
                if let Some((params, uri)) = payload.split_once(';') {
                    if uri.is_empty() {
                        events.push(VtEvent::HyperlinkEnd);
                        out.extend_from_slice(b"\x1b]8;;\x07");
                    } else if is_allowed_url_scheme(security, uri) {
                        let id = params.split(':').find_map(|kv| kv.strip_prefix("id=")).map(str::to_string);
                        events.push(VtEvent::HyperlinkStart {
                            id,
                            uri: uri.to_string(),
                        });
                        out.extend_from_slice(b"\x1b]8;");
                        out.extend_from_slice(params.as_bytes());
                        out.push(b';');
                        out.extend_from_slice(uri.as_bytes());
                        out.extend_from_slice(end);
                    } else {
                        events.push(VtEvent::SecurityBlocked(format!(
                            "Blocked OSC 8 disallowed URL scheme: {uri}"
                        )));
                    }
                }
            }
            "9" => {
                if let Some(rest) = payload.strip_prefix("4;") {
                    if let Some(progress) = parse_osc9_progress(rest) {
                        events.push(VtEvent::Progress(progress));
                    }
                } else if !is_conemu_command(payload) {
                    push_notification(None, payload, events);
                }
            }
            "777" => {
                if let Some(rest) = payload.strip_prefix("notify;") {
                    let (title, body) = rest.split_once(';').unwrap_or(("", rest));
                    push_notification(Some(title), body, events);
                }
            }
            "99" => {
                // Only the plain form of kitty's notifications: one piece of text.
                if let Some((params, body)) = payload.split_once(';') {
                    let param = |key: &str| params.split(':').find_map(|p| p.strip_prefix(key));
                    let kind = param("p=").unwrap_or("title");
                    if param("e=") != Some("1") && matches!(kind, "title" | "body") {
                        push_notification(None, body, events);
                    }
                }
            }
            "52" => {
                handle_osc52(security, payload, events);
            }
            "133" => {
                if let Some(mark) = parse_osc133(payload) {
                    if mark == PromptMark::CommandExecuted {
                        let cmd = payload.split(';').find_map(|p| p.strip_prefix("cmdline_url="));
                        if let Some(cmd) = cmd.and_then(percent_decode) {
                            events.push(VtEvent::CommandLine(cmd));
                        }
                    }
                    if mark == PromptMark::CommandInputStart {
                        let on = payload.split(';').any(|p| p == "lines=shell");
                        events.push(VtEvent::Control(TermControl::ShellMovesLines(on)));
                    }
                    events.push(VtEvent::PromptMark(mark));
                }
            }
            _ => {
                out.extend_from_slice(b"\x1b]");
                out.extend_from_slice(buf);
                out.extend_from_slice(end);
            }
        }
    }

    fn handle_dcs_buf(buf: &[u8], out: &mut Vec<u8>, events: &mut Vec<VtEvent>) {
        if buf.starts_with(b"$q") || buf.contains(&b'|') && buf.starts_with(b"1;1|") {
            events.push(VtEvent::SecurityBlocked(
                "Blocked DECRQSS/DECUDK DCS sequence".to_string(),
            ));
            return;
        }
        // Check for Sixel: parameters (digits and `;`) followed by `q`
        if is_sixel_dcs(buf) {
            events.push(VtEvent::SixelPayload(buf.to_vec()));
            return;
        }
        // Check for general DECRQSS pattern `<digits>$q`
        if let Some(pos) = buf.windows(2).position(|w| w == b"$q") {
            if buf[..pos].iter().all(|c| c.is_ascii_digit() || *c == b';') {
                events.push(VtEvent::SecurityBlocked(
                    "Blocked DECRQSS DCS query".to_string(),
                ));
                return;
            }
        }
        out.extend_from_slice(b"\x1bP");
        out.extend_from_slice(buf);
        out.extend_from_slice(b"\x1b\\");
    }

    fn handle_apc_buf(buf: &[u8], events: &mut Vec<VtEvent>) {
        if let Some(payload) = buf.strip_prefix(b"G") {
            events.push(VtEvent::KittyGraphicsChunk(payload.to_vec()));
        }
    }
}

/// Whether a CSI sequence (parameters and final byte) is one the filter answers,
/// blocks or rewrites. The common ones (colours, cursor moves) are not.
#[inline]
fn csi_needs_attention(buf: &[u8]) -> bool {
    matches!(buf[0], b'>' | b'<' | b'!')
        || buf[buf.len() - 1] == b't'
        || (buf[0] == b'?' && private_mode_needs_attention(buf))
}

fn private_mode_needs_attention(buf: &[u8]) -> bool {
    let (last, body) = (buf[buf.len() - 1], &buf[1..buf.len() - 1]);
    match last {
        b'h' | b'l' => body
            .split(|&b| b == b';')
            .any(|m| matches!(m, b"2026" | b"2031" | b"47" | b"1047" | b"1049")),
        b'n' => body == b"996",
        b'p' => matches!(body, b"2026$" | b"2031$"),
        b'm' => body == b"4",
        _ => false,
    }
}

/// ConEmu uses OSC 9 followed by a number for its own commands.
fn is_conemu_command(payload: &str) -> bool {
    let digits = payload.bytes().take_while(u8::is_ascii_digit).count();
    (1..=2).contains(&digits) && matches!(payload.as_bytes().get(digits), None | Some(b';'))
}

fn push_notification(title: Option<&str>, body: &str, events: &mut Vec<VtEvent>) {
    let clean = |s: &str| -> String {
        let s = s.replace(['\n', '\r', '\t'], " ");
        sanitize_title(&s).chars().take(MAX_NOTIFICATION_CHARS).collect()
    };
    let title = title.map(clean).filter(|t| !t.trim().is_empty());
    let body = clean(body);
    if title.is_some() || !body.trim().is_empty() {
        events.push(VtEvent::Notification { title, body });
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn handle_osc52(security: &SecurityConfig, payload: &str, events: &mut Vec<VtEvent>) {
    let Some((_selection, data)) = payload.split_once(';') else {
        return;
    };
    if data == "?" {
        events.push(VtEvent::SecurityBlocked(
            "Blocked OSC 52 clipboard read query".to_string(),
        ));
        return;
    }
    match security.osc52 {
        Osc52Policy::Deny => {
            events.push(VtEvent::SecurityBlocked(
                "Blocked OSC 52 clipboard write (policy = deny)".to_string(),
            ));
        }
        Osc52Policy::WriteOnly | Osc52Policy::Allow => {
            if data.len() > (MAX_OSC52_DECODED_BYTES * 4) / 3 + 4 {
                events.push(VtEvent::SecurityBlocked(
                    "Blocked oversized OSC 52 clipboard payload".to_string(),
                ));
                return;
            }
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(data.trim()) {
                if decoded.len() <= MAX_OSC52_DECODED_BYTES {
                    if let Ok(text) = String::from_utf8(decoded) {
                        events.push(VtEvent::ClipboardWrite(text));
                    }
                } else {
                    events.push(VtEvent::SecurityBlocked(
                        "Blocked oversized OSC 52 decoded payload".to_string(),
                    ));
                }
            }
        }
    }
}

fn parse_osc7_path(local_hostname: &str, payload: &str) -> Option<PathBuf> {
    let url = Url::parse(payload.trim()).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    if let Some(host) = url.host_str() {
        if !host.is_empty() && host != "localhost" && host != local_hostname {
            return None;
        }
    }
    // (The library's own conversion refuses any host name but "localhost".)
    percent_decode(url.path()).map(PathBuf::from)
}

fn is_allowed_url_scheme(security: &SecurityConfig, uri: &str) -> bool {
    let Ok(url) = Url::parse(uri.trim()) else {
        return false;
    };
    let scheme = url.scheme().to_ascii_lowercase();
    security
        .allowed_url_schemes
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&scheme))
}

pub fn sanitize_title(raw: &str) -> String {
    raw.chars()
        .filter(|&c| {
            !c.is_control()
                && !('\u{202A}'..='\u{202E}').contains(&c)
                && !('\u{2066}'..='\u{2069}').contains(&c)
        })
        .take(MAX_TITLE_CHARS)
        .collect()
}

fn parse_osc133(payload: &str) -> Option<PromptMark> {
    let mut parts = payload.split(';');
    let kind = parts.next()?;
    let continuation = matches!(kind, "A" | "B" | "P") && payload.split(';').any(|p| p == "k=s");
    match kind {
        "A" | "P" if continuation => Some(PromptMark::ContinuationStart),
        "B" if continuation => Some(PromptMark::ContinuationEnd),
        "A" => Some(PromptMark::PromptStart(match payload.split(';').find_map(|p| p.strip_prefix("redraw=")) {
            Some("0") => PromptRedraw::Nothing,
            Some("last") => PromptRedraw::LastLine,
            _ => PromptRedraw::All,
        })),
        "B" => Some(PromptMark::CommandInputStart),
        "C" => Some(PromptMark::CommandExecuted),
        "D" => {
            let exit_code = parts.next().and_then(|s| s.parse::<i32>().ok());
            Some(PromptMark::CommandFinished { exit_code })
        }
        _ => None,
    }
}

fn parse_osc9_progress(rest: &str) -> Option<ProgressState> {
    let mut parts = rest.split(';');
    let state = parts.next()?.parse::<u8>().ok()?;
    let pct = parts
        .next()
        .and_then(|s| s.parse::<u8>().ok())
        .map(|v| v.min(100));
    match state {
        0 => Some(ProgressState::Hidden),
        1 => Some(ProgressState::Normal(pct.unwrap_or(0))),
        2 => Some(ProgressState::Error(pct.unwrap_or(0))),
        3 => Some(ProgressState::Indeterminate),
        4 => Some(ProgressState::Paused(pct.unwrap_or(0))),
        _ => None,
    }
}

fn is_sixel_dcs(buf: &[u8]) -> bool {
    for &b in buf {
        if b == b'q' {
            return true;
        }
        if !(b.is_ascii_digit() || b == b';') {
            return false;
        }
    }
    false
}
