//! A compiler handle owned by one VM. Only the provider links a code generator.
//! The caller controls the provider lease and the lifetime of VM metadata.
pub mod lowering;
pub mod frame;
pub mod helpers;
pub mod invoke;
pub mod osr;
pub mod unsupported;
mod slot;
pub mod engine;
pub use slot::{Compilation, JitSlot, Slots};

use std::{ffi::c_void, ptr::NonNull};
use z42_abi::component::{ComponentStatus, JitCompilerApi};
use z42_abi::jit::{JitSymbol, JitSymbolSpan, JitVmLayout};
use z42_abi::jit_ir::{JitCompilerConfig, JitFunctionIr};

pub struct Compiler {
    api: JitCompilerApi,
    handle: NonNull<c_void>,
}

// SAFETY: construction requires a transferable handle. Compilation and
// destruction both require exclusive access. The handle is never exposed.
unsafe impl Send for Compiler {}

impl Compiler {
    /// # Safety
    /// Keep the validated provider loaded until after this compiler drops.
    /// Its handle must be transferable between threads and the layout and
    /// helper addresses must describe the VM that will execute the code.
    pub unsafe fn create(
        api: JitCompilerApi, layout: &JitVmLayout, symbols: &[JitSymbol], config: JitCompilerConfig,
    ) -> Result<Self, ComponentStatus> {
        let mut raw = std::ptr::null_mut();
        let status = unsafe { (api.create)(layout, JitSymbolSpan::from_slice(symbols), config, &mut raw) };
        if status != ComponentStatus::OK { return Err(status); }
        let handle = NonNull::new(raw).ok_or(ComponentStatus::ERROR)?;
        Ok(Self { api, handle })
    }

    /// # Safety
    /// The IR must contain valid borrowed spans for the duration of this
    /// call. The code may only run while its compiler and VM remain alive.
    pub unsafe fn compile(
        &mut self, ir: &JitFunctionIr, osr: Option<usize>,
    ) -> Result<*const u8, ComponentStatus> {
        let entry = match osr {
            Some(k) => i32::try_from(k).map_err(|_| ComponentStatus::INVALID_ARGUMENT)?,
            None => -1,
        };
        let mut code = std::ptr::null();
        let status = unsafe { (self.api.compile_function)(self.handle.as_ptr(), ir, entry, &mut code) };
        if status != ComponentStatus::OK { return Err(status); }
        if code.is_null() { return Err(ComponentStatus::ERROR); }
        Ok(code)
    }
}

impl Drop for Compiler {
    fn drop(&mut self) {
        // SAFETY: successful creation gave us the unique, non-null handle.
        unsafe { (self.api.destroy)(self.handle.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use z42_abi::component::{ApiHeader, ComponentInterface, JitCompilerHandle};

    static DROPS: AtomicUsize = AtomicUsize::new(0);
    static COMPILES: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn create(
        _: *const JitVmLayout, _: JitSymbolSpan, cfg: JitCompilerConfig, out: *mut JitCompilerHandle,
    ) -> ComponentStatus {
        if cfg.profile != 0 {
            unsafe { *out = NonNull::<u8>::dangling().as_ptr().cast() };
        }
        ComponentStatus::OK
    }

    unsafe extern "C" fn compile(
        _: JitCompilerHandle, _: *const JitFunctionIr, entry: i32, out: *mut *const u8,
    ) -> ComponentStatus {
        COMPILES.fetch_add(1, Relaxed);
        if entry == -1 {
            unsafe { *out = NonNull::<u8>::dangling().as_ptr() };
        }
        ComponentStatus::OK
    }

    unsafe extern "C" fn destroy(_: JitCompilerHandle) {
        DROPS.fetch_add(1, Relaxed);
    }

    #[test]
    fn invalid_outputs_never_publish_code_or_destroy_an_unowned_handle() {
        let api = JitCompilerApi {
            header: ApiHeader::of::<JitCompilerApi>(JitCompilerApi::VERSION),
            create, compile_function: compile, destroy,
        };
        // SAFETY: both wire records contain only integers and raw pointers.
        // This mock reads no layout or IR fields and never runs generated code.
        let layout: JitVmLayout = unsafe { std::mem::zeroed() };
        let ir: JitFunctionIr = unsafe { std::mem::zeroed() };
        let mut cfg = JitCompilerConfig::default();
        assert!(unsafe { Compiler::create(api, &layout, &[], cfg) }.is_err());
        assert_eq!(DROPS.load(Relaxed), 0);
        cfg.profile = 1;
        let mut client = unsafe { Compiler::create(api, &layout, &[], cfg) }.unwrap();
        assert!(unsafe { client.compile(&ir, None) }.is_ok());
        assert!(unsafe { client.compile(&ir, Some(0)) }.is_err());
        assert!(unsafe { client.compile(&ir, Some(usize::MAX)) }.is_err());
        assert_eq!(COMPILES.load(Relaxed), 2);
        std::thread::spawn(move || drop(client)).join().unwrap();
        assert_eq!(DROPS.load(Relaxed), 1);
    }
}
