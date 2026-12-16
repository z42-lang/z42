#[path = "../../../crates/z42-abi/src/module.rs"]
mod abi;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

static DROPS: AtomicU64 = AtomicU64::new(0);
unsafe extern "C" fn create() -> *mut c_void { Box::into_raw(Box::new(AtomicI64::new(0))).cast() }
unsafe extern "C" fn destroy(state: *mut c_void) {
    drop(unsafe { Box::from_raw(state.cast::<AtomicI64>()) });
    DROPS.fetch_add(1, Ordering::SeqCst);
}
unsafe extern "C" fn count(call: *mut abi::Z42NativeCall) -> abi::Z42NativeStatus {
    let call_ref = unsafe { &*call };
    let count = unsafe { &*call_ref.state.cast::<AtomicI64>() }.fetch_add(1, Ordering::SeqCst) + 1;
    let result = abi::Z42NativeValue::scalar(abi::Z42_NATIVE_VALUE_I64, count as u64);
    unsafe { ((*call_ref.host).return_value)(call, &result) }
}
static FUNCTIONS: &[abi::Z42NativeFunction] = &[abi::Z42NativeFunction {
    name: abi::Z42NativeText::new("__fixture_native_count"), parameters: abi::Z42NativeParameters::new(&[]),
    result: abi::Z42_NATIVE_VALUE_I64, flags: 0, invoke: Some(count),
}];
static MODULE: abi::Z42NativeModule = abi::Z42NativeModule {
    abi_version: if cfg!(broken) { 999 } else { abi::Z42_NATIVE_MODULE_ABI_VERSION },
    struct_size: std::mem::size_of::<abi::Z42NativeModule>() as u32,
    name: abi::Z42NativeText::new("z42_fixture"), functions: FUNCTIONS.as_ptr(), function_count: FUNCTIONS.len(),
    create_state: Some(create), destroy_state: Some(destroy),
};
#[no_mangle]
pub extern "C" fn z42_fixture_module() -> *const abi::Z42NativeModule { &MODULE }
#[no_mangle]
pub extern "C" fn z42_fixture_drop_count() -> u64 { DROPS.load(Ordering::SeqCst) }
