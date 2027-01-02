use super::*;
use crate::metadata::{Function, Module};
use crate::object::tokens::FnId;
use crate::object::{ElemType, Value};
use crate::vm::VmContext;
use crate::zpkg::ir;
use z42_abi::component::{ComponentInterface, ComponentStatus, InterfaceId};
use z42_rs::engine::layout::VM_LAYOUT_VERSION;
use z42_rs::engine::services::{
    AbiRegBuffer, ArrayService, CodegenService, DispatchService, FrameService, ObjectService,
    StructService, TypeOpKind,
};
use z42_abi::types::{type_tag, value_tag, AbiOpaqueSpan, AbiStr, AbiValue};

#[test]
fn shared_args_preserve_order_aliases_and_receiver_on_both_storage_paths() {
    let regs = [Value::I64(17), Value::I64(23)];
    for n in [0, 1, 4, 5, 6, 16] {
        let indices: Vec<_> = [1, 0, 1].into_iter().cycle().take(n).collect();
        for receiver in [None, Some(Value::I64(42)), Some(Value::Null)] {
            with_shared_args(&regs, &indices, receiver, |args| {
                let expected: Vec<_> = receiver.into_iter().chain(indices.iter().map(|&i| regs[i as usize])).collect();
                assert_eq!(args, expected.as_slice());
                args.fill(Value::Null);
            }).unwrap();
            assert_eq!(regs, [Value::I64(17), Value::I64(23)]);
        }
        let mut invalid = indices;
        invalid.push(9);
        for receiver in [None, Some(Value::Null)] {
            let result = with_shared_args(&regs, &invalid, receiver, |_| panic!("invalid register reached callee"));
            assert_eq!(result, Err::<(), _>(9));
        }
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_shared_args() {
    use std::hint::black_box;
    let regs: Vec<_> = (0..16).map(Value::I64).collect();
    let order: Vec<u32> = (0..16).rev().collect();
    for n in [0, 1, 4, 8, 16] {
        let indices = &order[..n];
        for kind in ["direct", "virtual", "ctor"] {
            let start = std::time::Instant::now();
            for _ in 0..20000 {
                let regs = black_box(regs.as_slice());
                let indices = black_box(indices);
                match kind {
                    "direct" => with_shared_args(regs, indices, None, |args| {
                        black_box(&*args);
                    }).unwrap(),
                    "virtual" => with_shared_args(regs, indices, Some(Value::I64(42)), |args| {
                        black_box(&*args);
                    }).unwrap(),
                    _ => with_shared_args(regs, indices, Some(Value::Null), |args| {
                        black_box(&args[1..]);
                        args[0] = Value::I64(42);
                        black_box(&*args);
                    }).unwrap(),
                }
            }
            // Picoseconds per argument snapshot, excluding the actual call.
            println!("args_{kind}_{n} {}", start.elapsed().as_nanos() / 20);
        }
    }
}

#[test]
fn abi_value_matches_core_value_discriminants_and_payloads() {
    assert_eq!(val_to_abi(Value::I64(-123456789)), AbiValue::from_i64(-123456789));
    assert_eq!(val_to_abi(Value::F64(3.25)), AbiValue::from_f64(3.25));
    assert_eq!(val_to_abi(Value::Bool(true)), AbiValue::from_bool(true));
    assert_eq!(val_to_abi(Value::Bool(false)), AbiValue::from_bool(false));
    assert_eq!(val_to_abi(Value::Char('z')), AbiValue::from_char('z'));
    assert_eq!(val_to_abi(Value::Null), AbiValue::NULL);

    assert_eq!(val_to_abi(Value::FuncRef(FnId(7))).tag, value_tag::FUNC_REF);
    assert_eq!(val_to_abi(Value::PinnedView { idx: 1, frame_id: 2 }).tag, value_tag::PINNED_VIEW);
    let r_abi = val_to_abi(Value::Ref { idx: 3, frame_id: 4 });
    assert_eq!(r_abi.tag, value_tag::REF);
    assert_eq!(r_abi.payload as u32, 3);
    assert_eq!((r_abi.payload >> 32) as u32, 4);
    assert_eq!(val_to_abi(Value::StackObject { idx: 5, frame_id: 6 }).tag, value_tag::STACK_OBJECT);
    assert_eq!(val_to_abi(Value::StackArray { idx: 7, frame_id: 8 }).tag, value_tag::STACK_ARRAY);
    let sr_abi = val_to_abi(Value::StructRef { idx: 9, frame_id: 10 });
    assert_eq!(sr_abi.tag, value_tag::STRUCT_REF);
    assert_eq!(sr_abi.payload as u32, 9);
    assert_eq!((sr_abi.payload >> 32) as u32, 10);
    assert_eq!(
        val_to_abi(Value::StructRefHeap { idx: 11, frame_id: 12 }).tag,
        value_tag::STRUCT_REF_HEAP
    );

    assert!(matches!(abi_to_val(AbiValue::from_i64(99)), Value::I64(99)));
    assert!(matches!(abi_to_val(AbiValue::from_bool(true)), Value::Bool(true)));
    assert!(matches!(abi_to_val(AbiValue::from_char('A')), Value::Char('A')));
    assert!(matches!(abi_to_val(AbiValue::NULL), Value::Null));
}

#[test]
fn lookup_returns_all_six_services_and_rejects_wrong_versions() {
    let cases = [
        (FrameService::ID, FrameService::VERSION, core::mem::size_of::<FrameService>()),
        (ObjectService::ID, ObjectService::VERSION, core::mem::size_of::<ObjectService>()),
        (ArrayService::ID, ArrayService::VERSION, core::mem::size_of::<ArrayService>()),
        (StructService::ID, StructService::VERSION, core::mem::size_of::<StructService>()),
        (DispatchService::ID, DispatchService::VERSION, core::mem::size_of::<DispatchService>()),
        (CodegenService::ID, CodegenService::VERSION, core::mem::size_of::<CodegenService>()),
    ];
    for (id, version, expected_size) in cases {
        let header = lookup(id, version).expect("service must be registered");
        let h = unsafe { &*header };
        assert_eq!(h.abi_version, version);
        assert_eq!(h.struct_size as usize, expected_size);
        assert!(lookup(id, version + 1).is_none());
    }
    assert!(lookup(InterfaceId::new(0xdead_beef), 1).is_none());
}

#[test]
fn frame_array_object_and_codegen_services_round_trip_on_live_vm() {
    let ctx = VmContext::new();
    let _heap_guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let thread = (&*ctx as *const VmContext).cast();

    let func = Function::new(ir::Function {
        name: "Test.Dummy".to_string(),
        param_count: 1,
        ret_type: "i64".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: crate::zpkg::ExecMode::Interp,
        blocks: Vec::new(),
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 1,
        params_from: 0xFF,
        max_reg: 4,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    let mut module = Module::from_ir(ir::Module {
        name: "TestMod".to_string(),
        string_pool: vec!["hello".to_string(), " world".to_string()],
        classes: Default::default(),
        functions: Vec::new(),
        func_index: Default::default(),
    });
    module.functions.push(func);
    let mod_handle = (&module as *const Module).cast();
    let func_handle = (&module.functions[0] as *const Function).cast();

    // FrameService: push_frame + exception round-trip + pop_frame
    let frame_svc = unsafe { &*lookup(FrameService::ID, FrameService::VERSION).unwrap().cast::<FrameService>() };
    let mut regs = [AbiValue::from_i64(42), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let buf = AbiRegBuffer {
        ptr: regs.as_mut_ptr(),
        len: regs.len(),
        cap: regs.len(),
    };
    assert_eq!(unsafe { (frame_svc.push_frame)(thread, func_handle, &buf) }, ComponentStatus::OK);
    assert_eq!(ctx.exec().frame_stack_depth(), 1);
    assert_ne!(unsafe { (frame_svc.next_frame_id)(thread) }, 0);

    unsafe { (frame_svc.set_exception)(thread, AbiValue::from_i64(7)) };
    let mut taken = AbiValue::NULL;
    assert_eq!(unsafe { (frame_svc.take_exception)(thread, &mut taken) }, 1);
    assert_eq!(taken, AbiValue::from_i64(7));
    assert_eq!(unsafe { (frame_svc.take_exception)(thread, &mut taken) }, 0);

    unsafe { (frame_svc.pop_frame)(thread) };
    assert_eq!(ctx.exec().frame_stack_depth(), 0);

    // ObjectService: const_str + str_concat + ValueEqFallback
    let obj_svc = unsafe { &*lookup(ObjectService::ID, ObjectService::VERSION).unwrap().cast::<ObjectService>() };
    let mut s0 = AbiValue::NULL;
    let mut s1 = AbiValue::NULL;
    let mut joined = AbiValue::NULL;
    assert_eq!(unsafe { (obj_svc.const_str)(thread, mod_handle, 0, &mut s0) }, ComponentStatus::OK);
    assert_eq!(unsafe { (obj_svc.const_str)(thread, mod_handle, 1, &mut s1) }, ComponentStatus::OK);
    assert_eq!(unsafe { (obj_svc.str_concat)(thread, s0, s1, &mut joined) }, ComponentStatus::OK);
    let expected = val_to_abi(Value::Str(ctx.heap().alloc_str("hello world")));
    let mut eq_out = AbiValue::NULL;
    let mut req = z42_rs::engine::services::AbiTypeOpReq::new(TypeOpKind::ValueEqFallback);
    req.val = joined;
    req.aux_val = expected;
    assert_eq!(
        unsafe { (obj_svc.type_op)(thread, mod_handle, &req, &mut eq_out) },
        ComponentStatus::OK
    );
    assert_eq!(eq_out, AbiValue::from_bool(true));

    // ArrayService: array_new + array_set + array_get + array_len
    let arr_svc = unsafe { &*lookup(ArrayService::ID, ArrayService::VERSION).unwrap().cast::<ArrayService>() };
    let mut arr = AbiValue::NULL;
    let mut frame_id = 0u32;
    let arr_req = z42_rs::engine::services::AbiArrayNewReq {
        size_val: AbiValue::from_i64(3),
        elem_tag: type_tag::I64,
        stack_alloc: 0,
        tp_kind: 0,
        _pad: 0,
        tp_index: -1,
        frame_id_ptr: &mut frame_id,
        elem_type_raw: ElemType::empty().as_raw().cast(),
        owner: AbiStr::EMPTY,
        mta: AbiOpaqueSpan::EMPTY,
        recv0: core::ptr::null(),
    };
    assert_eq!(
        unsafe { (arr_svc.array_new)(thread, &arr_req, &mut arr) },
        ComponentStatus::OK
    );
    let mut len = 0i64;
    assert_eq!(unsafe { (arr_svc.array_len)(thread, arr, &mut len) }, ComponentStatus::OK);
    assert_eq!(len, 3);
    assert_eq!(
        unsafe { (arr_svc.array_set)(thread, arr, AbiValue::from_i64(1), AbiValue::from_i64(99)) },
        ComponentStatus::OK
    );
    let mut elem = AbiValue::NULL;
    assert_eq!(
        unsafe { (arr_svc.array_get)(thread, arr, AbiValue::from_i64(1), 0, &mut frame_id, &mut elem) },
        ComponentStatus::OK
    );
    assert_eq!(elem, AbiValue::from_i64(99));

    // CodegenService: vm_layout
    let cg_svc = unsafe { &*lookup(CodegenService::ID, CodegenService::VERSION).unwrap().cast::<CodegenService>() };
    let layout = unsafe { &*(cg_svc.vm_layout)() };
    assert_eq!(layout.abi_version, VM_LAYOUT_VERSION);
    assert_eq!(layout.value_stride, 16);
}

#[test]
fn sanitize_direct_suspend_regs_preserves_all_non_gc_scalars_and_clears_unmasked_refs() {
    let ctx = crate::vm::VmContext::new();
    let s_live = Value::Str(ctx.heap().alloc_str("rooted"));
    let s_stale = Value::Str(ctx.heap().alloc_str("stale"));
    let regs = [
        s_live,
        Value::Bool(true),
        Value::Char('z'),
        Value::I64(42),
        Value::F64(3.5),
        s_stale,
    ];
    // Only slot 0 is in jit_gc_root_mask; slots 1..=5 are unmasked.
    let out = super::frame::sanitize_direct_suspend_regs(&regs, [1u64 << 0, 0]);
    assert_eq!(out[0], s_live, "masked GC root must be preserved");
    assert_eq!(out[1], Value::Bool(true), "unmasked Bool scalar must be preserved");
    assert_eq!(out[2], Value::Char('z'), "unmasked Char scalar must be preserved");
    assert_eq!(out[3], Value::I64(42), "unmasked I64 scalar must be preserved");
    assert_eq!(out[4], Value::F64(3.5), "unmasked F64 scalar must be preserved");
    assert_eq!(out[5], Value::Null, "unmasked stale GC ref must be sanitized to Null");
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[test]
fn vm_layout_and_handle_abi_payload_match() {
    let ctx = crate::vm::VmContext::new();
    let cg_svc = unsafe {
        &*lookup(CodegenService::ID, CodegenService::VERSION)
            .unwrap()
            .cast::<CodegenService>()
    };
    let layout = unsafe { &*(cg_svc.vm_layout)() };
    assert_ne!(layout.obj_handle_addr_mask, 0);
    assert_ne!(layout.arr_handle_addr_mask, 0);
    assert_ne!(layout.str_handle_addr_mask, 0);
    assert_eq!(layout.obj_handle_addr_mask, layout.arr_handle_addr_mask);
    assert_eq!(layout.obj_handle_addr_mask, layout.str_handle_addr_mask);

    let s = ctx.heap().alloc_str("abc");
    let s_abi = val_to_abi(Value::Str(s));
    assert_eq!(s_abi.payload, s.var_ref().to_bits());
    let s_hdr = (s_abi.payload & layout.str_handle_addr_mask) as *const u8;
    let s_len = unsafe { *(s_hdr.offset(layout.str_len_offset as isize).cast::<u32>()) };
    assert_eq!(s_len, 3);

    let arr_val = ctx.heap().alloc_array_typed("int", vec![Value::I64(1), Value::I64(2)]);
    let Value::Array(arr) = arr_val else { panic!("expected Array") };
    let arr_abi = val_to_abi(arr_val);
    assert_eq!(arr_abi.payload, arr.to_tagged_bits());
    let arr_hdr = (arr_abi.payload & layout.arr_handle_addr_mask) as *const u8;
    let arr_kind =
        unsafe { *(arr_hdr.offset(layout.arr_kind_offset as isize).cast::<usize>()) } as u64;
    assert_eq!(
        (arr_kind & (layout.arr_mode_mask_bits as u64)) as u8,
        layout.arr_mode_i32
    );
}

