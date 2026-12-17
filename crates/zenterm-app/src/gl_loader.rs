use libloading::Library;
use std::ffi::{c_void, CString};
use std::sync::OnceLock;

struct GlProcLoader {
    libs: Vec<Library>,
    egl_get_proc: Option<unsafe extern "C" fn(*const i8) -> *const c_void>,
}

unsafe impl Send for GlProcLoader {}
unsafe impl Sync for GlProcLoader {}

static LOADER: OnceLock<GlProcLoader> = OnceLock::new();

fn loader() -> &'static GlProcLoader {
    LOADER.get_or_init(|| {
        let mut libs = Vec::new();
        for name in ["libepoxy.so.0", "libEGL.so.1", "libGL.so.1", "libGLESv2.so.2"] {
            if let Ok(lib) = unsafe { Library::new(name) } {
                libs.push(lib);
            }
        }
        let mut egl_get_proc = None;
        for lib in &libs {
            if let Ok(sym) = unsafe {
                lib.get::<unsafe extern "C" fn(*const i8) -> *const c_void>(b"eglGetProcAddress\0")
            } {
                egl_get_proc = Some(*sym);
                break;
            }
        }
        GlProcLoader { libs, egl_get_proc }
    })
}

pub unsafe fn create_glow_context() -> glow::Context {
    let ldr = loader();
    glow::Context::from_loader_function(|name| {
        let Ok(cstr) = CString::new(name) else {
            return std::ptr::null();
        };
        for lib in &ldr.libs {
            if let Ok(sym) = lib.get::<*const c_void>(cstr.as_bytes_with_nul()) {
                return *sym;
            }
        }
        if let Some(get_proc) = ldr.egl_get_proc {
            let ptr = get_proc(cstr.as_ptr());
            if !ptr.is_null() {
                return ptr;
            }
        }
        std::ptr::null()
    })
}
