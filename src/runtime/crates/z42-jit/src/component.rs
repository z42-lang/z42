//! Pure C ABI component entry point (`z42_jit_init`) exposing [`JitCompilerApi`].

use core::ffi::c_void;
use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, IdSpan, InstanceHandle,
    InterfaceId, InterfaceRef, InterfaceSpan, InterfaceSpec, JitCompilerApi, JitCompilerHandle,
    ServiceLocator, VmHandle, CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, JIT_COMPONENT,
};
use z42_abi::layout::{HelperSymbolSpan, VmLayout, VM_LAYOUT_VERSION};
use z42_abi::services::CodegenService;
use z42_abi::ir::{IrCompilerConfig, IrFunction, IR_VERSION};

use crate::compiler::LazyCompiler;

unsafe extern "C" fn create_compiler(
    context: InstanceHandle,
    config: IrCompilerConfig,
    out_compiler: *mut JitCompilerHandle,
) -> ComponentStatus {
    if out_compiler.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_compiler = core::ptr::null_mut(); }
    // The locator supplies an immutable, header-checked table for this VM.
    let Some(service) = (unsafe { context.cast::<CodegenService>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let layout = unsafe { (service.vm_layout)() };
    if layout.is_null() {
        return ComponentStatus::UNAVAILABLE;
    }
    // Inspect the prefix before copying the complete layout.
    if unsafe { (*layout).abi_version } != VM_LAYOUT_VERSION
        || unsafe { (*layout).struct_size } as usize != core::mem::size_of::<VmLayout>()
    {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let mut symbols = HelperSymbolSpan::EMPTY;
    let status = unsafe { (service.helper_symbols)(&mut symbols) };
    if status != ComponentStatus::OK {
        return status;
    }
    if symbols.len == 0 || symbols.data.is_null()
        || symbols.len > isize::MAX as usize / core::mem::size_of::<z42_abi::layout::HelperSymbol>()
    {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let sym_slice = unsafe { core::slice::from_raw_parts(symbols.data, symbols.len) };
    match LazyCompiler::setup(unsafe { *layout }, sym_slice, config) {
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
    func: *const IrFunction,
    osr_entry: i32,
    out_code_ptr: *mut *const u8,
) -> ComponentStatus {
    if compiler.is_null() || func.is_null() || out_code_ptr.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_code_ptr = core::ptr::null(); }
    let func_ref = unsafe { &*func };
    if func_ref.abi_version != IR_VERSION
        || func_ref.struct_size as usize != core::mem::size_of::<IrFunction>()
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
    runtime: *const ServiceLocator,
    vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = core::ptr::null_mut(); }
    if runtime.is_null() || vm.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let header = unsafe { &(*runtime).header };
    if header.version != COMPONENT_ABI_VERSION || header.size < core::mem::size_of::<ServiceLocator>() as u32 {
        return ComponentStatus::UNAVAILABLE;
    }
    let mut service = InterfaceRef::NONE;
    let status = unsafe { ((*runtime).get_service)(vm, CodegenService::ID, CodegenService::VERSION, &mut service) };
    if status != ComponentStatus::OK {
        return status;
    }
    let Some(header) = (unsafe { service.api.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if header.version != CodegenService::VERSION || header.size as usize != core::mem::size_of::<CodegenService>() {
        return ComponentStatus::UNAVAILABLE;
    }
    // Borrow the Core table, never the short-lived locator or a process-global VM.
    unsafe { *out = service.api.cast_mut().cast(); }
    ComponentStatus::OK
}

unsafe extern "C" fn destroy_vm(_state: InstanceHandle) {}

unsafe extern "C" fn query(
    state: InstanceHandle,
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
            context: state,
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

        for version in [1, 3, JitCompilerApi::VERSION + 1] {
            let st_bad = unsafe { query(core::ptr::null_mut(), JitCompilerApi::ID, version, &mut iface) };
            assert_eq!(st_bad, ComponentStatus::UNAVAILABLE);
            assert!(iface.api.is_null());
        }
    }

    #[test]
    fn create_rejects_missing_context_and_clears_output() {
        let mut handle: JitCompilerHandle = core::ptr::dangling_mut();
        let st = unsafe {
            create_compiler(core::ptr::null_mut(), IrCompilerConfig::default(), &mut handle)
        };
        assert_eq!(st, ComponentStatus::INVALID_ARGUMENT);
        assert!(handle.is_null());
    }

    #[test]
    fn vm_rejects_wrong_or_truncated_codegen_table_before_binding() {
        unsafe extern "C" fn get(
            vm: VmHandle, id: InterfaceId, version: u32, out: *mut InterfaceRef,
        ) -> ComponentStatus {
            if id != CodegenService::ID || version != CodegenService::VERSION {
                return ComponentStatus::ERROR;
            }
            unsafe { (*out).api = vm.cast(); }
            ComponentStatus::OK
        }
        unsafe extern "C" fn peer(
            _: VmHandle, _: z42_abi::component::ComponentId, _: InterfaceId, _: u32, _: *mut InterfaceRef,
        ) -> ComponentStatus { ComponentStatus::UNAVAILABLE }
        let locator = ServiceLocator {
            header: ApiHeader::of::<ServiceLocator>(COMPONENT_ABI_VERSION),
            get_service: get, query_component: peer,
        };
        for mut header in [
            ApiHeader::of::<CodegenService>(CodegenService::VERSION + 1),
            ApiHeader::of::<ApiHeader>(CodegenService::VERSION),
        ] {
            let mut state = core::ptr::dangling_mut();
            let status = unsafe { create_vm(&locator, core::ptr::from_mut(&mut header).cast(), &mut state) };
            assert_eq!(status, ComponentStatus::UNAVAILABLE);
            assert!(state.is_null());
        }
    }
}
