//! Headless performance benchmark for zenterm's VT + render pipeline.
//!
//! Renders with the real `TerminalRenderer` into an offscreen framebuffer on a
//! surfaceless EGL context (GPU-backed), so frame timings include GL uploads.
//!
//! Run: cargo run --release -p zenterm-render --example bench
//! (needs a GPU with surfaceless EGL, e.g. Mesa)
use glow::HasContext;
use std::cell::RefCell;
use std::ffi::{c_void, CString};
use std::rc::Rc;
use std::time::{Duration, Instant};
use zenterm_config::{
    AppearanceConfig, CursorStyleConfig, FontConfig, PasteConfig, SecurityConfig, ThemePalette,
};
use zenterm_render::{FontEngine, PaneRenderState, TerminalRenderer};
use zenterm_vt::{RenderSnapshot, SearchQuery, TerminalSession};

const VIEW_W: i32 = 1600;
const VIEW_H: i32 = 1000;
const SCALE: f64 = 1.0;

// ---- variant shim: how a pane obtains its font engine ----------------------
mod fonts;
use fonts::acquire_fonts;

// ---- EGL surfaceless context ----------------------------------------------
type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglContext = *mut c_void;

struct Egl {
    _lib: libloading::Library,
    gl: glow::Context,
}

unsafe fn egl_context() -> Egl {
    let lib = libloading::Library::new("libEGL.so.1").expect("libEGL.so.1");
    let get_proc: libloading::Symbol<unsafe extern "C" fn(*const i8) -> *const c_void> =
        lib.get(b"eglGetProcAddress\0").unwrap();
    let get_proc = *get_proc;
    let get_platform_display: libloading::Symbol<
        unsafe extern "C" fn(u32, *mut c_void, *const isize) -> EglDisplay,
    > = lib.get(b"eglGetPlatformDisplay\0").unwrap();
    let initialize: libloading::Symbol<unsafe extern "C" fn(EglDisplay, *mut i32, *mut i32) -> u32> =
        lib.get(b"eglInitialize\0").unwrap();
    let bind_api: libloading::Symbol<unsafe extern "C" fn(u32) -> u32> =
        lib.get(b"eglBindAPI\0").unwrap();
    let choose_config: libloading::Symbol<
        unsafe extern "C" fn(EglDisplay, *const i32, *mut EglConfig, i32, *mut i32) -> u32,
    > = lib.get(b"eglChooseConfig\0").unwrap();
    let create_context: libloading::Symbol<
        unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const i32) -> EglContext,
    > = lib.get(b"eglCreateContext\0").unwrap();
    let make_current: libloading::Symbol<
        unsafe extern "C" fn(EglDisplay, *mut c_void, *mut c_void, EglContext) -> u32,
    > = lib.get(b"eglMakeCurrent\0").unwrap();

    const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;
    let dpy = get_platform_display(EGL_PLATFORM_SURFACELESS_MESA, std::ptr::null_mut(), std::ptr::null());
    assert!(!dpy.is_null(), "no surfaceless EGL display");
    let (mut maj, mut min) = (0, 0);
    assert_eq!(initialize(dpy, &mut maj, &mut min), 1, "eglInitialize");
    assert_eq!(bind_api(0x30A2), 1, "eglBindAPI(OpenGL)");
    let cfg_attribs = [0x3040, 0x0008, 0x3033, 0, 0x3038]; // RENDERABLE=GL, SURFACE_TYPE=0, NONE
    let mut cfg: EglConfig = std::ptr::null_mut();
    let mut n = 0;
    assert_eq!(choose_config(dpy, cfg_attribs.as_ptr(), &mut cfg, 1, &mut n), 1);
    assert!(n > 0, "no EGL config");
    let ctx_attribs = [0x3098, 3, 0x30FB, 3, 0x30FD, 1, 0x3038];
    let ctx = create_context(dpy, cfg, std::ptr::null_mut(), ctx_attribs.as_ptr());
    assert!(!ctx.is_null(), "eglCreateContext");
    assert_eq!(make_current(dpy, std::ptr::null_mut(), std::ptr::null_mut(), ctx), 1);

    let gl = glow::Context::from_loader_function(|name| {
        let c = CString::new(name).unwrap();
        get_proc(c.as_ptr())
    });
    let fbo = gl.create_framebuffer().unwrap();
    let rb = gl.create_renderbuffer().unwrap();
    gl.bind_renderbuffer(glow::RENDERBUFFER, Some(rb));
    gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, VIEW_W, VIEW_H);
    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
    gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(rb));
    assert_eq!(gl.check_framebuffer_status(glow::FRAMEBUFFER), glow::FRAMEBUFFER_COMPLETE);
    Egl { _lib: lib, gl }
}

// ---- fixtures ---------------------------------------------------------------
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[(self.next() % xs.len() as u64) as usize]
    }
}

const WORDS: &[&str] = &[
    "fn", "let", "mut", "self", "=>", "->", "!=", "==", "<=", "match", "impl", "pub", "struct",
    "error", "warn", "info", "Vec<u8>", "Option", "Some(x)", "None", "return", "{", "}", "&&",
    "||", "0x1F", "12345", "\"string\"", "// comment", "::", "async", "await", "trait",
];
const COLORS: &[&str] = &["31", "32", "33", "34", "35", "36", "1;37", "38;5;208", "38;2;120;200;255", "0"];

fn code_line(rng: &mut Rng, width: usize) -> String {
    let mut s = String::new();
    let mut visible = 0;
    while visible + 12 < width {
        let w = rng.pick(WORDS);
        let c = rng.pick(COLORS);
        s.push_str(&format!("\x1b[{c}m{w}\x1b[0m "));
        visible += w.chars().count() + 1;
    }
    s.push_str("│ ─┼─ ✓\r\n");
    s
}

fn make_session(cols: u16, rows: u16, scrollback: usize) -> TerminalSession {
    TerminalSession::new(cols, rows, scrollback, SecurityConfig::default(), PasteConfig::default())
}

fn render_state<'a>() -> PaneRenderState<'a> {
    PaneRenderState {
        is_focused: true,
        window_focused: true,
        cursor_blink_visible: true,
        cursor_style_override: CursorStyleConfig::default(),
        inactive_dim: 0.0,
        padding_x: 8,
        padding_y: 8,
        hovered_link: None,
        ctrl_held: false,
        quick_select: None,
        ghost_text: None,
    }
}

fn rss_kib() -> u64 {
    let s = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: u64 = s.split_whitespace().nth(1).unwrap().parse().unwrap();
    pages * 4
}

/// Writes the current framebuffer as a binary PPM when ZENTERM_BENCH_DUMP is set,
/// so frames from two builds can be compared pixel-for-pixel.
fn dump_frame(gl: &glow::Context, name: &str) {
    let Ok(dir) = std::env::var("ZENTERM_BENCH_DUMP") else {
        return;
    };
    let mut px = vec![0u8; (VIEW_W * VIEW_H * 4) as usize];
    unsafe {
        gl.finish();
        gl.read_pixels(0, 0, VIEW_W, VIEW_H, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut px)));
    }
    let mut out = format!("P6\n{VIEW_W} {VIEW_H}\n255\n").into_bytes();
    for p in px.chunks_exact(4) {
        out.extend_from_slice(&p[..3]);
    }
    std::fs::write(format!("{dir}/{name}.ppm"), out).unwrap();
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn report(name: &str, value: f64, unit: &str) {
    println!("{name:<38} {value:>12.3} {unit}");
}

struct Pane {
    session: TerminalSession,
    fonts: Rc<RefCell<FontEngine>>,
    renderer: TerminalRenderer,
    snapshot: RenderSnapshot,
    snap_valid: bool,
}

impl Pane {
    unsafe fn frame(&mut self, gl: &glow::Context, theme: &ThemePalette, search: Option<&[zenterm_vt::SearchMatch]>) {
        if !self.snap_valid || self.session.is_dirty() || search.is_some() {
            self.session.snapshot_into(&mut self.snapshot, theme, search, Some(0));
            self.session.clear_dirty();
            self.snap_valid = true;
        }
        let mut fonts = self.fonts.borrow_mut();
        self.renderer
            .render(gl, &mut fonts, &self.snapshot, (VIEW_W, VIEW_H), SCALE, theme, render_state());
    }
}

fn time_frames<F: FnMut(usize)>(gl: &glow::Context, n: usize, mut f: F) -> f64 {
    // warm-up
    for i in 0..5 {
        f(i);
    }
    unsafe { gl.finish() };
    let t = Instant::now();
    for i in 0..n {
        f(i + 5);
        unsafe { gl.finish() };
    }
    ms(t.elapsed()) / n as f64
}

fn main() {
    let theme = ThemePalette::dark(&AppearanceConfig::default());
    let font_cfg = FontConfig::default();
    let egl = unsafe { egl_context() };
    let gl = &egl.gl;

    println!("== zenterm bench ({}x{} px, scale {SCALE}) ==", VIEW_W, VIEW_H);

    // 1. Per-pane font engine cost (time + resident memory), 8 panes.
    let rss0 = rss_kib();
    let mut engines = Vec::new();
    let t = Instant::now();
    engines.push(acquire_fonts(font_cfg.clone(), SCALE, true));
    let first = ms(t.elapsed());
    let t = Instant::now();
    for _ in 1..8 {
        engines.push(acquire_fonts(font_cfg.clone(), SCALE, true));
    }
    let next = ms(t.elapsed()) / 7.0;
    // Render one frame in each pane so atlases are populated as in real use.
    let metrics = engines[0].borrow().metrics();
    let cols = ((VIEW_W - 16) / metrics.cell_width as i32) as u16;
    let rows = ((VIEW_H - 16) / metrics.cell_height as i32) as u16;
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut panes: Vec<Pane> = engines
        .iter()
        .map(|f| {
            let mut s = make_session(cols, rows, 30_000);
            for _ in 0..rows {
                s.feed(code_line(&mut rng, cols as usize).as_bytes());
            }
            Pane {
                session: s,
                fonts: Rc::clone(f),
                renderer: unsafe { TerminalRenderer::new(gl).unwrap() },
                snapshot: RenderSnapshot::default(),
                snap_valid: false,
            }
        })
        .collect();
    for p in &mut panes {
        unsafe { p.frame(gl, &theme, None) };
    }
    unsafe { gl.finish() };
    let rss8 = rss_kib();
    report("pane fonts init: first pane", first, "ms");
    report("pane fonts init: each next pane", next, "ms");
    report("RSS for 8 panes (fonts+atlas+grid)", (rss8 - rss0) as f64 / 1024.0, "MiB");
    println!("   grid {cols}x{rows}");

    let mut pane = panes.remove(0);
    drop(panes);
    drop(engines);

    // 2. Idle redraw (cursor blink): nothing changed, full frame.
    let v = time_frames(gl, 300, |_| unsafe { pane.frame(gl, &theme, None) });
    report("frame: idle redraw (blink)", v, "ms/frame");
    dump_frame(gl, "idle");

    // 3. Tailing output: one new coloured line per frame.
    let mut rng2 = Rng(42);
    let v = time_frames(gl, 300, |_| unsafe {
        pane.session.feed(code_line(&mut rng2, cols as usize).as_bytes());
        pane.frame(gl, &theme, None)
    });
    report("frame: tail 1 new line/frame", v, "ms/frame");
    dump_frame(gl, "tail");

    // 4. Glyph churn: 12 never-seen emoji per frame (atlas inserts + uploads).
    let mut cp = 0x1F300u32;
    let v = time_frames(gl, 60, |_| unsafe {
        let mut line = String::new();
        for _ in 0..12 {
            if let Some(c) = char::from_u32(cp) {
                line.push(c);
            }
            cp += 1;
        }
        line.push_str("\r\n");
        pane.session.feed(line.as_bytes());
        pane.frame(gl, &theme, None)
    });
    report("frame: glyph churn (12 new emoji)", v, "ms/frame");
    dump_frame(gl, "emoji");

    // 5. Search: 30k-line scrollback.
    let mut big = make_session(cols, rows, 30_000);
    let mut rng3 = Rng(7);
    for _ in 0..30_000 {
        big.feed(code_line(&mut rng3, cols as usize).as_bytes());
    }
    let q = SearchQuery { pattern: "error".into(), case_sensitive: false, regex: false, whole_word: false };
    let t = Instant::now();
    let mut matches = Vec::new();
    for _ in 0..5 {
        matches = big.search(&q).unwrap();
    }
    report("search 30k lines (\"error\")", ms(t.elapsed()) / 5.0, "ms");
    println!("   {} matches", matches.len());

    // 6. Frame with active search highlights.
    let mut search_pane = Pane {
        session: big,
        fonts: acquire_fonts(font_cfg.clone(), SCALE, true),
        renderer: unsafe { TerminalRenderer::new(gl).unwrap() },
        snapshot: RenderSnapshot::default(),
        snap_valid: false,
    };
    let v = time_frames(gl, 100, |_| unsafe { search_pane.frame(gl, &theme, Some(&matches)) });
    report("frame: with search highlights", v, "ms/frame");
    dump_frame(gl, "search");

    // 7. Snapshot alone (reusing RenderSnapshot buffer).
    let mut reusable_snap = RenderSnapshot::default();
    let t = Instant::now();
    for _ in 0..300 {
        pane.session.snapshot_into(&mut reusable_snap, &theme, None, None);
        std::hint::black_box(&reusable_snap);
    }
    report("snapshot() alone", ms(t.elapsed()) / 300.0, "ms");

    // 8. VT throughput: 64 MiB of coloured log output, 32 KiB chunks.
    let mut rng4 = Rng(99);
    let mut blob = Vec::new();
    while blob.len() < 4 << 20 {
        blob.extend_from_slice(code_line(&mut rng4, 160).as_bytes());
    }
    let mut s = make_session(cols, rows, 10_000);
    let t = Instant::now();
    let mut total = 0usize;
    for _ in 0..16 {
        for chunk in blob.chunks(32 * 1024) {
            std::hint::black_box(s.feed(chunk));
            total += chunk.len();
        }
    }
    let secs = t.elapsed().as_secs_f64();
    report("VT throughput (feed, coloured log)", total as f64 / secs / (1 << 20) as f64, "MiB/s");

    // 9. Plain ASCII throughput (e.g. cat of a text file).
    let line = "2026-12-17T20:47:01Z INFO server: request handled path=/api/v1/items status=200 dur=3ms\r\n";
    let plain: Vec<u8> = line.as_bytes().iter().copied().cycle().take(4 << 20).collect();
    let t = Instant::now();
    let mut total = 0usize;
    for _ in 0..16 {
        for chunk in plain.chunks(32 * 1024) {
            std::hint::black_box(s.feed(chunk));
            total += chunk.len();
        }
    }
    let secs = t.elapsed().as_secs_f64();
    report("VT throughput (feed, plain ASCII)", total as f64 / secs / (1 << 20) as f64, "MiB/s");
}
