//! Register only the components selected for this final WebAssembly module.
#![no_std]
use core::ffi::c_void;

type Entry = unsafe extern "C" fn() -> *const c_void;
#[repr(C)]
#[cfg(any(interp, profiler, debugger))]
struct ComponentId([u8; 16]);

extern "C" {
    fn z42_web_set_clock(now: unsafe extern "C" fn() -> f64);
    fn z42_web_set_random(fill: unsafe extern "C" fn(*mut u8, usize) -> i32);
    fn z42_compression_module() -> *const c_void;
    fn z42_native_register_static(name: *const u8, entry: Entry) -> u32;
    #[cfg(interp)]
    fn z42_interp_init() -> *const c_void;
    #[cfg(profiler)]
    fn z42_profiler_init() -> *const c_void;
    #[cfg(debugger)]
    fn z42_debugger_init() -> *const c_void;
    #[cfg(any(interp, profiler, debugger))]
    fn z42_component_register_static(id: ComponentId, init: Entry) -> u32;
}

#[link(wasm_import_module = "z42")]
extern "C" {
    fn wall_ms() -> f64;
    fn random_fill(data: *mut u8, len: usize) -> i32;
}

#[no_mangle]
pub extern "C" fn z42_web_init() -> u32 {
    // SAFETY: Each linked archive provides a process-lifetime entry point.
    unsafe {
        z42_web_set_clock(wall_ms);
        z42_web_set_random(random_fill);
        #[cfg(interp)]
        if z42_component_register_static(ComponentId(*b"z42.interp.v1\0\0\0"), z42_interp_init) != 0 {
            return 1;
        }
        #[cfg(profiler)]
        if z42_component_register_static(ComponentId(*b"z42.profiler.v1\0"), z42_profiler_init) != 0 {
            return 1;
        }
        #[cfg(debugger)]
        if z42_component_register_static(ComponentId(*b"z42.debugger.v1\0"), z42_debugger_init) != 0 {
            return 1;
        }
        z42_native_register_static(b"z42_compression\0".as_ptr(), z42_compression_module)
    }
}
