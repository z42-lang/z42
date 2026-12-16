use super::*;
use crate::metadata::{Function, Module};
use crate::object::tokens::FnId;
use crate::object::{ElemType, Value};
use crate::vm::VmContext;
use crate::zpkg::ir;
use z42_abi::component::{ComponentInterface, ComponentStatus, InterfaceId};
use z42_abi::layout::VM_LAYOUT_VERSION;
use z42_abi::services::{
    AbiRegBuffer, ArrayService, CodegenService, DispatchService, FrameService, ObjectService,
    StructService, TypeOpKind,
};
use z42_abi::types::{type_tag, value_tag, AbiCallArgs, AbiOpaqueSpan, AbiStr, AbiValue};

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
        ret_type: "i64".to_string(),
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
        frame_meta: None,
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

    // FrameService: prepare_regs + push_frame + exception round-trip + pop_frame + recycle_regs
    let frame_svc = unsafe { &*lookup(FrameService::ID, FrameService::VERSION).unwrap().cast::<FrameService>() };
    let arg_vals = [AbiValue::from_i64(42)];
    let call_args = AbiCallArgs::values(arg_vals.as_ptr(), arg_vals.len());
    let mut buf = AbiRegBuffer::EMPTY;
    assert_eq!(
        unsafe { (frame_svc.prepare_regs)(thread, 4, &call_args, &mut buf) },
        ComponentStatus::OK
    );
    assert_eq!(buf.len, 4);
    unsafe {
        assert_eq!(*buf.ptr, AbiValue::from_i64(42));
        assert_eq!(*buf.ptr.add(1), AbiValue::NULL);
    }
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
    unsafe { (frame_svc.recycle_regs)(thread, buf) };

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
    assert_eq!(
        unsafe {
            (obj_svc.type_op)(
                thread,
                mod_handle,
                TypeOpKind::ValueEqFallback,
                core::ptr::null(),
                joined,
                expected,
                AbiStr::EMPTY,
                AbiOpaqueSpan::EMPTY,
                AbiOpaqueSpan::EMPTY,
                core::ptr::null(),
                core::ptr::null_mut(),
                0,
                &mut eq_out,
            )
        },
        ComponentStatus::OK
    );
    assert_eq!(eq_out, AbiValue::from_bool(true));

    // ArrayService: array_new + array_set + array_get + array_len
    let arr_svc = unsafe { &*lookup(ArrayService::ID, ArrayService::VERSION).unwrap().cast::<ArrayService>() };
    let mut arr = AbiValue::NULL;
    let mut frame_id = 0u32;
    assert_eq!(
        unsafe {
            (arr_svc.array_new)(
                thread,
                AbiValue::from_i64(3),
                type_tag::I64,
                0,
                &mut frame_id,
                ElemType::empty().as_raw().cast(),
                -1,
                0,
                AbiStr::EMPTY,
                AbiOpaqueSpan::EMPTY,
                core::ptr::null(),
                &mut arr,
            )
        },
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
