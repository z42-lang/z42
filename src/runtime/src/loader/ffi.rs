//! Native final-link registration, independent of host sessions and error state.
use std::ffi::{c_char, CStr};
use z42_abi::module::{OK, ERROR};
use super::{linked_modules::NativeModuleEntry, NativeOrigin};

unsafe fn register(name: *const c_char, entry: Option<NativeModuleEntry>, origin: NativeOrigin) -> u32 {
    let Some(entry) = entry else { return ERROR; };
    if name.is_null() { return ERROR; }
    let Ok(name) = (unsafe { CStr::from_ptr(name) }).to_str() else { return ERROR; };
    match std::panic::catch_unwind(|| unsafe {
        match origin {
            NativeOrigin::StaticLink => super::linked_modules::register_static_module(name, entry),
            NativeOrigin::SharedLink => super::linked_modules::register_shared_module(name, entry),
            NativeOrigin::RuntimeLoad => unreachable!(),
        }
    }) {
        Ok(Ok(())) => OK,
        _ => ERROR,
    }
}
/// # Safety
/// Name is NUL-terminated UTF-8; entry, its descriptor, and callbacks are trusted and process-lifetime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_native_register_static(name: *const c_char, entry: Option<NativeModuleEntry>) -> u32 {
    unsafe { register(name, entry, NativeOrigin::StaticLink) }
}
/// # Safety
/// Same contract as static registration; code is supplied by a shared-library link.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_native_register_shared(name: *const c_char, entry: Option<NativeModuleEntry>) -> u32 {
    unsafe { register(name, entry, NativeOrigin::SharedLink) }
}

#[cfg(test)]
#[path = "ffi_tests.rs"]
mod tests;
