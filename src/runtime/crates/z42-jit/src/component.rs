//! Pure C ABI component entry point (`z42_jit_init`) exposing [`JitCompilerApi`].

use core::ffi::c_void;
use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, IdSpan, InstanceHandle,
    InterfaceId, InterfaceRef, InterfaceSpan, InterfaceSpec, JitCompilerApi, JitCompilerHandle,
    RuntimeApi, VmHandle, CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, JIT_COMPONENT,
};
use z42_abi::jit::{JitSymbolSpan, JitVmLayout, JIT_VM_LAYOUT_VERSION};
use z42_abi::jit_ir::{JitCompilerConfig, JitFunctionIr, JIT_IR_VERSION};

use crate::compiler::LazyCompiler;

unsafe extern "C" fn create_compiler(
    layout: *const JitVmLayout,
    symbols: JitSymbolSpan,
    config: JitCompilerConfig,
    out_compiler: *mut JitCompilerHandle,
) -> ComponentStatus {
    if layout.is_null() || out_compiler.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    if symbols.len > 0 && symbols.data.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_compiler = core::ptr::null_mut(); }
    let layout = unsafe { *layout };
    if layout.abi_version != JIT_VM_LAYOUT_VERSION
        || layout.struct_size as usize != core::mem::size_of::<JitVmLayout>()
    {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let sym_slice = if symbols.len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(symbols.data, symbols.len) }
    };
    match LazyCompiler::setup(layout, sym_slice, config) {
        Ok(compiler) => {
            let raw = Box::into_raw(Box::new(compiler)).cast::<c_void>();
            unsafe { *out_compiler = raw; }
            ComponentStatus::OK
        }
        Err(_) => ComponentStatus::ERROR,
    }
}

unsafe extern "C" fn compile_function(
    compiler: JitCompilerHandle,
    func: *const JitFunctionIr,
    osr_entry: i32,
    out_code_ptr: *mut *const u8,
) -> ComponentStatus {
    if compiler.is_null() || func.is_null() || out_code_ptr.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_code_ptr = core::ptr::null(); }
    let func_ref = unsafe { &*func };
    if func_ref.abi_version != JIT_IR_VERSION
        || func_ref.struct_size as usize != core::mem::size_of::<JitFunctionIr>()
    {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let osr = if osr_entry < 0 {
        None
    } else {
        Some(osr_entry as usize)
    };
    let compiler_ref = unsafe { &mut *compiler.cast::<LazyCompiler>() };
    match compiler_ref.compile_fn(func_ref, osr) {
        Ok(ptr) => {
            unsafe { *out_code_ptr = ptr; }
            ComponentStatus::OK
        }
        Err(_) => ComponentStatus::ERROR,
    }
}

unsafe extern "C" fn destroy_compiler(compiler: JitCompilerHandle) {
    if !compiler.is_null() {
        unsafe { drop(Box::from_raw(compiler.cast::<LazyCompiler>())); }
    }
}

static API: JitCompilerApi = JitCompilerApi {
    header: ApiHeader::of::<JitCompilerApi>(JitCompilerApi::VERSION),
    create: create_compiler,
    compile_function,
    destroy: destroy_compiler,
};

unsafe extern "C" fn create_vm(
    runtime: *const RuntimeApi,
    _vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if runtime.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = core::ptr::null_mut(); }
    ComponentStatus::OK
}

unsafe extern "C" fn destroy_vm(_state: InstanceHandle) {}

unsafe extern "C" fn query(
    _state: InstanceHandle,
    id: InterfaceId,
    version: u32,
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = InterfaceRef::NONE; }
    if id != JitCompilerApi::ID || version != JitCompilerApi::VERSION {
        return ComponentStatus::UNAVAILABLE;
    }
    unsafe {
        *out = InterfaceRef {
            api: &API.header,
            context: core::ptr::null_mut(),
        };
    }
    ComponentStatus::OK
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<JitCompilerApi>()];

static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: JIT_COMPONENT,
    dependencies: IdSpan::EMPTY,
    interfaces: InterfaceSpan {
        data: INTERFACES.as_ptr(),
        len: 1,
    },
    create_vm: Some(create_vm),
    destroy_vm: Some(destroy_vm),
    query_interface: Some(query),
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_jit_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_advertises_cabi_build_id_and_jit_compiler_api() {
        let desc = unsafe { &*z42_jit_init() };
        assert_eq!(desc.build_id, CABI_COMPONENT_BUILD_ID);
        assert_eq!(desc.id, JIT_COMPONENT);
        assert_eq!(desc.interfaces.len, 1);
        let iface = unsafe { *desc.interfaces.data };
        assert_eq!(iface.id, JitCompilerApi::ID);
        assert_eq!(iface.version, JitCompilerApi::VERSION);
    }

    #[test]
    fn query_returns_jit_compiler_api_and_rejects_mismatched_version() {
        let mut iface = InterfaceRef::NONE;
        let st = unsafe { query(core::ptr::null_mut(), JitCompilerApi::ID, JitCompilerApi::VERSION, &mut iface) };
        assert_eq!(st, ComponentStatus::OK);
        assert!(!iface.api.is_null());

        for version in [1, JitCompilerApi::VERSION + 1] {
            let st_bad = unsafe { query(core::ptr::null_mut(), JitCompilerApi::ID, version, &mut iface) };
            assert_eq!(st_bad, ComponentStatus::UNAVAILABLE);
            assert!(iface.api.is_null());
        }
    }

    #[test]
    fn create_rejects_null_and_wrong_layout_version() {
        let mut handle: JitCompilerHandle = core::ptr::null_mut();
        let st = unsafe {
            create_compiler(core::ptr::null(), JitSymbolSpan::EMPTY, JitCompilerConfig::default(), &mut handle)
        };
        assert_eq!(st, ComponentStatus::INVALID_ARGUMENT);
    }
}
