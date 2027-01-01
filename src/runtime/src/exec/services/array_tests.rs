//! Unit tests for `ArrayService` fast-path probes and slow-path access/error contracts.

use super::*;
use crate::object::{ElemType, Value};
use crate::vm::VmContext;
use z42_abi::component::{ComponentInterface, ComponentStatus};
use z42_rs::engine::services::ArrayService;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue};

fn arr_svc() -> &'static ArrayService {
    unsafe { &*lookup(ArrayService::ID, ArrayService::VERSION).unwrap().cast::<ArrayService>() }
}

fn stack_int_array(vm: &VmContext, frame_id: u32, elems: Vec<i64>) -> AbiValue {
    let v = crate::exec::ops::object::array_new_lit(
        vm,
        elems.into_iter().map(Value::I64),
        ElemType::intern("int"),
        Some(|| frame_id),
    )
    .unwrap();
    val_to_abi(v)
}

fn probe_packed(vm: &VmContext, val: AbiValue) -> (*const u8, i64, i64) {
    let mut regs = [val];
    let mut frame = z42_rs::engine::layout::NativeFrame {
        regs: z42_rs::engine::services::AbiRegBuffer {
            ptr: regs.as_mut_ptr(),
            len: regs.len(),
            cap: regs.len(),
        },
        ret: AbiValue::NULL,
        has_ret: 0,
        _pad: [0; 3],
        frame_id: 0,
        method_type_args: AbiOpaqueSpan::EMPTY,
    };
    let mut ptr: *const u8 = 1usize as *const u8;
    let mut len: i64 = -1;
    let mut width: i64 = -1;
    unsafe {
        (arr_svc().packed_data_frame)(
            &mut frame,
            (vm as *const VmContext).cast(),
            0,
            &mut ptr,
            &mut len,
            &mut width,
        );
    }
    (ptr, len, width)
}

#[test]
fn packed_data_on_stack_array_reports_no_fastpath() {
    let vm = VmContext::new();
    let arr = stack_int_array(&vm, 7, vec![10, 20, 30]);
    let (ptr, _len, width) = probe_packed(&vm, arr);
    assert!(ptr.is_null(), "StackArray must report null packed pointer");
    assert_eq!(width, 0, "width=0 signals inline fallback to slow path");
}

#[test]
fn packed_data_on_null_or_non_array_never_throws() {
    let vm = VmContext::new();
    for v in [AbiValue::NULL, AbiValue::from_i64(42)] {
        let (ptr, _len, width) = probe_packed(&vm, v);
        assert!(ptr.is_null());
        assert_eq!(width, 0);
        assert!(vm.exec().take_exception().is_none());
    }
}

#[test]
fn array_get_slow_path_handles_null_and_stack_array() {
    let vm = VmContext::new();
    let thread = (&*vm as *const VmContext).cast();
    let mut frame_id = 0u32;
    let mut out = AbiValue::NULL;

    let st = unsafe {
        (arr_svc().array_get)(
            thread,
            AbiValue::NULL,
            AbiValue::from_i64(0),
            0,
            &mut frame_id,
            &mut out,
        )
    };
    assert_ne!(st, ComponentStatus::OK);
    match vm.exec().take_exception() {
        Some(Value::Str(s)) => {
            assert_eq!(&*s, "Std.NullReferenceException: cannot read an element of a null array")
        }
        other => panic!("expected string exception, got {other:?}"),
    }

    let arr = stack_int_array(&vm, 9, vec![1, 2]);
    let st2 = unsafe {
        (arr_svc().array_get)(thread, arr, AbiValue::from_i64(1), 0, &mut frame_id, &mut out)
    };
    assert_eq!(st2, ComponentStatus::OK);
    assert_eq!(out, AbiValue::from_i64(2));
}

#[test]
fn literal_alias_and_managed_index_failure_allow_subsequent_read() {
    let vm = VmContext::new();
    let thread = (&*vm as *const VmContext).cast();
    let regs = [AbiValue::from_i64(42), AbiValue::from_i64(1), AbiValue::from_i64(7)];
    let elems = [0u32];
    let mut arr = AbiValue::NULL;
    let mut frame_id = 0u32;
    let lit_req = z42_rs::engine::services::AbiArrayNewLitReq {
        regs_ptr: regs.as_ptr(),
        regs_len: regs.len(),
        elems_ptr: elems.as_ptr(),
        elems_len: elems.len(),
        stack_alloc: 0,
        _pad: [0; 7],
        frame_id_ptr: &mut frame_id,
        elem_type_raw: ElemType::intern("int").as_raw().cast(),
        mta: AbiOpaqueSpan::EMPTY,
        recv0: core::ptr::null(),
    };
    let st = unsafe { (arr_svc().array_new_lit)(thread, &lit_req, &mut arr) };
    assert_eq!(st, ComponentStatus::OK);

    let st_set = unsafe {
        (arr_svc().array_set)(thread, arr, AbiValue::from_i64(1), AbiValue::from_i64(7))
    };
    assert_ne!(st_set, ComponentStatus::OK);
    assert!(!crate::exec::stack_guard::is_fatal(&vm));
    assert!(vm.exec().take_exception().is_some());

    let mut out = AbiValue::NULL;
    let st_get = unsafe {
        (arr_svc().array_get)(thread, arr, AbiValue::from_i64(0), 0, &mut frame_id, &mut out)
    };
    assert_eq!(st_get, ComponentStatus::OK);
    assert_eq!(out, AbiValue::from_i64(42));
}

#[test]
fn array_new_invalid_size_raises_managed_exception() {
    let vm = VmContext::new();
    let thread = (&*vm as *const VmContext).cast();
    let mut frame_id = 0u32;
    let mut out = AbiValue::NULL;
    let req = z42_rs::engine::services::AbiArrayNewReq {
        size_val: AbiValue::from_i64(-1),
        elem_tag: 0,
        stack_alloc: 0,
        tp_kind: 0,
        _pad: 0,
        tp_index: -1,
        frame_id_ptr: &mut frame_id,
        elem_type_raw: ElemType::intern("int").as_raw().cast(),
        owner: AbiStr::EMPTY,
        mta: AbiOpaqueSpan::EMPTY,
        recv0: core::ptr::null(),
    };
    let st = unsafe { (arr_svc().array_new)(thread, &req, &mut out) };
    assert_ne!(st, ComponentStatus::OK);
    assert!(vm.exec().take_exception().is_some());
}

#[test]
fn array_set_ref_fast_stores_reference_and_rejects_packed_or_oob() {
    let vm = VmContext::new();
    let thread = (&*vm as *const VmContext).cast();
    let mut frame_id = 0u32;

    let mut ref_arr = AbiValue::NULL;
    let ref_req = z42_rs::engine::services::AbiArrayNewReq {
        size_val: AbiValue::from_i64(2),
        elem_tag: z42_abi::types::type_tag::STR,
        stack_alloc: 0,
        tp_kind: 0,
        _pad: 0,
        tp_index: -1,
        frame_id_ptr: &mut frame_id,
        elem_type_raw: ElemType::intern("string").as_raw().cast(),
        owner: AbiStr::EMPTY,
        mta: AbiOpaqueSpan::EMPTY,
        recv0: core::ptr::null(),
    };
    assert_eq!(
        unsafe { (arr_svc().array_new)(thread, &ref_req, &mut ref_arr) },
        ComponentStatus::OK
    );

    let s = val_to_abi(Value::Str(vm.heap().alloc_str("hello")));
    assert_eq!(
        unsafe { (arr_svc().array_set_ref_fast)(thread, ref_arr.payload, 1, s) },
        0
    );
    let mut read_back = AbiValue::NULL;
    assert_eq!(
        unsafe {
            (arr_svc().array_get)(
                thread,
                ref_arr,
                AbiValue::from_i64(1),
                0,
                &mut frame_id,
                &mut read_back,
            )
        },
        ComponentStatus::OK
    );
    assert_eq!(read_back, s);

    // Out-of-bounds reports `1` without raising a managed exception (caller delegates to slow path).
    assert_eq!(
        unsafe { (arr_svc().array_set_ref_fast)(thread, ref_arr.payload, 2, s) },
        1
    );
    assert!(vm.exec().take_exception().is_none());

    // Packed primitive array reports `1` without mutating elements.
    let mut int_arr = AbiValue::NULL;
    let int_req = z42_rs::engine::services::AbiArrayNewReq {
        elem_tag: z42_abi::types::type_tag::I32,
        elem_type_raw: ElemType::intern("int").as_raw().cast(),
        ..ref_req
    };
    assert_eq!(
        unsafe { (arr_svc().array_new)(thread, &int_req, &mut int_arr) },
        ComponentStatus::OK
    );
    assert_eq!(
        unsafe { (arr_svc().array_set_ref_fast)(thread, int_arr.payload, 0, AbiValue::from_i64(9)) },
        1
    );
}

#[test]
fn array_new_zeroed_fast_tlab_and_strict_oom_fallback() {
    let vm = VmContext::new();
    let thread = (&*vm as *const VmContext).cast();
    let cache = std::sync::atomic::AtomicPtr::<core::ffi::c_void>::new(core::ptr::null_mut());
    let et = ElemType::intern("int").as_raw().cast::<core::ffi::c_void>();
    let mut out = AbiValue::NULL;

    // First call resolves and caches ArrayDesc, second hits armed TLAB fast path.
    for _ in 0..2 {
        let rc = unsafe {
            (arr_svc().array_new_zeroed_fast)(
                thread,
                4,
                et,
                z42_abi::types::type_tag::I32,
                (&cache as *const std::sync::atomic::AtomicPtr<core::ffi::c_void>).cast(),
                &mut out,
            )
        };
        assert_eq!(rc, 0);
        let Value::Array(arr) = abi_to_val(out) else {
            panic!("expected Array from array_new_zeroed_fast");
        };
        assert_eq!(arr.borrow().len(), 4);
        assert_eq!(arr.borrow().get(0), Some(Value::I64(0)));
        assert_eq!(arr.borrow().get(3), Some(Value::I64(0)));
    }
    assert!(!cache.load(std::sync::atomic::Ordering::Acquire).is_null());

    // Strict OOM disables TLAB fast path and falls back cleanly.
    vm.heap().set_strict_oom(true);
    vm.heap().set_max_heap_bytes(Some(1));
    let rc_oom = unsafe {
        (arr_svc().array_new_zeroed_fast)(
            thread,
            4,
            et,
            z42_abi::types::type_tag::I32,
            (&cache as *const std::sync::atomic::AtomicPtr<core::ffi::c_void>).cast(),
            &mut out,
        )
    };
    assert_eq!(rc_oom, 1);
}

#[test]
fn str_from_utf8_fast_ascii_utf8_and_invalid_bytes() {
    let vm = VmContext::new();
    let thread = (&*vm as *const VmContext).cast();
    let mut raw: Vec<u8> = b"row\n0".to_vec();
    raw.extend_from_slice("你好世界".as_bytes());
    raw.extend_from_slice(&[b'x'; 300]);
    raw.extend_from_slice(&[0xFF, 0xFE]);

    let byte_desc = ElemType::intern("byte").array_desc(crate::object::ArrayMode::Bytes, 0);
    let arr_val = vm.heap().alloc_array_with(byte_desc, raw.len(), None, &mut |a| {
        assert!(a.write_byte_range(0, &raw));
    });
    let abi_arr = val_to_abi(arr_val);
    let mut out = AbiValue::NULL;

    // Empty slice
    assert_eq!(
        unsafe { (arr_svc().str_from_utf8_fast)(thread, abi_arr.payload, 0, 0, &mut out) },
        0
    );
    assert!(matches!(abi_to_val(out), Value::Str(s) if &*s == ""));

    // Short ASCII slice (MaybeUninit + alloc_str_tlab_fast)
    assert_eq!(
        unsafe { (arr_svc().str_from_utf8_fast)(thread, abi_arr.payload, 0, 5, &mut out) },
        0
    );
    match abi_to_val(out) {
        Value::Str(s) => {
            assert_eq!(&*s, "row\n0");
            assert!(s.is_ascii());
        }
        other => panic!("expected ASCII Str, got {other:?}"),
    }

    // Short non-ASCII UTF-8 slice
    assert_eq!(
        unsafe { (arr_svc().str_from_utf8_fast)(thread, abi_arr.payload, 5, 12, &mut out) },
        0
    );
    match abi_to_val(out) {
        Value::Str(s) => {
            assert_eq!(&*s, "你好世界");
            assert!(!s.is_ascii());
        }
        other => panic!("expected UTF-8 Str, got {other:?}"),
    }

    // Long ASCII slice (> 256 bytes)
    assert_eq!(
        unsafe { (arr_svc().str_from_utf8_fast)(thread, abi_arr.payload, 17, 300, &mut out) },
        0
    );
    match abi_to_val(out) {
        Value::Str(s) => {
            assert_eq!(s.len(), 300);
            assert!(s.is_ascii());
        }
        other => panic!("expected long ASCII Str, got {other:?}"),
    }

    // Invalid UTF-8 rejects with rc = 1
    assert_eq!(
        unsafe { (arr_svc().str_from_utf8_fast)(thread, abi_arr.payload, 317, 2, &mut out) },
        1
    );
}

