//! Draws glyphs with Cairo. It knows the colour fonts made of gradients (COLRv1,
//! the default emoji of some systems), which swash doesn't. GTK has it loaded.

use std::ffi::{c_char, c_int, c_void, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

type Ptr = *mut c_void;

#[repr(C)]
struct Glyph {
    index: std::ffi::c_ulong,
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default)]
struct Extents {
    x_bearing: f64,
    y_bearing: f64,
    width: f64,
    height: f64,
    x_advance: f64,
    y_advance: f64,
}

struct Api {
    _cairo: libloading::Library,
    _fontconfig: libloading::Library,
    pattern_create: unsafe extern "C" fn() -> Ptr,
    pattern_destroy: unsafe extern "C" fn(Ptr),
    pattern_add_string: unsafe extern "C" fn(Ptr, *const c_char, *const c_char) -> c_int,
    pattern_add_integer: unsafe extern "C" fn(Ptr, *const c_char, c_int) -> c_int,
    face_for_pattern: unsafe extern "C" fn(Ptr) -> Ptr,
    face_destroy: unsafe extern "C" fn(Ptr),
    surface_create: unsafe extern "C" fn(c_int, c_int, c_int) -> Ptr,
    surface_flush: unsafe extern "C" fn(Ptr),
    surface_data: unsafe extern "C" fn(Ptr) -> *const u8,
    surface_stride: unsafe extern "C" fn(Ptr) -> c_int,
    surface_destroy: unsafe extern "C" fn(Ptr),
    create: unsafe extern "C" fn(Ptr) -> Ptr,
    destroy: unsafe extern "C" fn(Ptr),
    set_font_face: unsafe extern "C" fn(Ptr, Ptr),
    set_font_size: unsafe extern "C" fn(Ptr, f64),
    glyph_extents: unsafe extern "C" fn(Ptr, *const Glyph, c_int, *mut Extents),
    show_glyphs: unsafe extern "C" fn(Ptr, *const Glyph, c_int),
}

// SAFETY: only function pointers and the libraries they live in.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    // SAFETY: the signatures are those of the libraries' stable C interfaces.
    let load = || unsafe {
        let fc = libloading::Library::new("libfontconfig.so.1").ok()?;
        let cairo = libloading::Library::new("libcairo.so.2").ok()?;
        Some(Api {
            pattern_create: *fc.get(b"FcPatternCreate\0").ok()?,
            pattern_destroy: *fc.get(b"FcPatternDestroy\0").ok()?,
            pattern_add_string: *fc.get(b"FcPatternAddString\0").ok()?,
            pattern_add_integer: *fc.get(b"FcPatternAddInteger\0").ok()?,
            face_for_pattern: *cairo.get(b"cairo_ft_font_face_create_for_pattern\0").ok()?,
            face_destroy: *cairo.get(b"cairo_font_face_destroy\0").ok()?,
            surface_create: *cairo.get(b"cairo_image_surface_create\0").ok()?,
            surface_flush: *cairo.get(b"cairo_surface_flush\0").ok()?,
            surface_data: *cairo.get(b"cairo_image_surface_get_data\0").ok()?,
            surface_stride: *cairo.get(b"cairo_image_surface_get_stride\0").ok()?,
            surface_destroy: *cairo.get(b"cairo_surface_destroy\0").ok()?,
            create: *cairo.get(b"cairo_create\0").ok()?,
            destroy: *cairo.get(b"cairo_destroy\0").ok()?,
            set_font_face: *cairo.get(b"cairo_set_font_face\0").ok()?,
            set_font_size: *cairo.get(b"cairo_set_font_size\0").ok()?,
            glyph_extents: *cairo.get(b"cairo_glyph_extents\0").ok()?,
            show_glyphs: *cairo.get(b"cairo_show_glyphs\0").ok()?,
            _cairo: cairo,
            _fontconfig: fc,
        })
    };
    API.get_or_init(load).as_ref()
}

/// A glyph in the middle of a `w` by `h` picture (RGBA), as large as fits.
pub fn render(font: &Path, face_index: u32, glyph_id: u16, w: u32, h: u32) -> Option<Vec<u8>> {
    let api = api()?;
    let file = CString::new(font.as_os_str().as_bytes()).ok()?;
    // SAFETY: every object is made here, checked by Cairo itself (its functions
    // accept objects in an error state) and released once.
    unsafe {
        let pattern = (api.pattern_create)();
        (api.pattern_add_string)(pattern, c"file".as_ptr(), file.as_ptr());
        (api.pattern_add_integer)(pattern, c"index".as_ptr(), face_index as c_int);
        let face = (api.face_for_pattern)(pattern);
        (api.pattern_destroy)(pattern);

        const ARGB32: c_int = 0;
        let surface = (api.surface_create)(ARGB32, w as c_int, h as c_int);
        let cr = (api.create)(surface);
        (api.set_font_face)(cr, face);

        let mut glyph = Glyph { index: glyph_id.into(), x: 0.0, y: 0.0 };
        let mut size = Extents::default();
        let try_size = 100.0;
        (api.set_font_size)(cr, try_size);
        (api.glyph_extents)(cr, &glyph, 1, &mut size);
        let drawn = size.width > 0.0 && size.height > 0.0;
        if drawn {
            let scale = (f64::from(w) / size.width).min(f64::from(h) / size.height);
            (api.set_font_size)(cr, try_size * scale);
            glyph.x = (f64::from(w) - size.width * scale) / 2.0 - size.x_bearing * scale;
            glyph.y = (f64::from(h) - size.height * scale) / 2.0 - size.y_bearing * scale;
            (api.show_glyphs)(cr, &glyph, 1);
        }
        (api.surface_flush)(surface);

        let data = (api.surface_data)(surface);
        let stride = (api.surface_stride)(surface) as usize;
        let mut out = Vec::new();
        if drawn && !data.is_null() {
            out.reserve((w * h * 4) as usize);
            for y in 0..h as usize {
                let row = std::slice::from_raw_parts(data.add(y * stride).cast::<u32>(), w as usize);
                for argb in row {
                    let [a, r, g, b] = argb.to_be_bytes();
                    // Cairo's colours are already multiplied by their alpha.
                    let plain = |v: u8| (u32::from(v) * 255 / u32::from(a).max(1)).min(255) as u8;
                    out.extend([plain(r), plain(g), plain(b), a]);
                }
            }
        }
        (api.destroy)(cr);
        (api.surface_destroy)(surface);
        (api.face_destroy)(face);
        Some(out)
    }
}
