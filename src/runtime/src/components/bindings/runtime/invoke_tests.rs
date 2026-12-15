use super::*;
use crate::{exec::frames::VmFrame, zpkg::ir};

unsafe extern "C" fn return_first(frame: *mut JitFrame<'_>, _: *const VmContext) -> u8 {
    // SAFETY: enter_compiled passes a live frame with at least one register.
    let frame = unsafe { &mut *frame };
    frame.ret = unsafe { *frame.regs_ptr };
    frame.has_ret = 1;
    0
}

unsafe extern "C" fn throw_first(frame: *mut JitFrame<'_>, vm: *const VmContext) -> u8 {
    // SAFETY: enter_compiled passes a live context and a frame with a first register.
    let (frame, vm) = unsafe { (&*frame, &*vm) };
    vm.exec().set_exception(unsafe { *frame.regs_ptr });
    1
}

#[test]
fn osr_registers_are_recycled_after_return_and_throw() {
    let vm = VmContext::new();
    let function = test_function();
    let parent_regs = vec![Value::I64(42)];
    crate::exec::push_frame(&vm, VmFrame::new(&function, &parent_regs));

    let cases: [(JitFn<VmContext>, bool); 2] = [(return_first, false), (throw_first, true)];
    for (entry, throws) in cases {
        let frame = JitFrame::from_interp_regs(&vm, &parent_regs, 3);
        let buffer = frame.regs.as_ptr();
        assert_ne!(buffer, parent_regs.as_ptr());
        assert_eq!(frame.regs, [Value::I64(42), Value::Null, Value::Null, Value::Null]);
        // SAFETY: the test entry has the JitFn ABI, and the frame, function and
        // context remain live on the driving thread throughout the call.
        let outcome = unsafe { enter_compiled(&*vm, entry as *const u8, &function, frame) };
        if throws {
            assert!(matches!(outcome, NativeOutcome::Threw));
            assert_eq!(vm.exec().take_exception(), Some(Value::I64(42)));
        } else {
            assert!(matches!(outcome, NativeOutcome::Returned(Some(Value::I64(42)))));
        }
        assert_eq!(vm.exec().frame_stack_depth(), 1);
        assert_eq!(parent_regs, [Value::I64(42)]);

        let recycled = vm.exec().take_registers(4);
        assert_eq!(recycled.as_ptr(), buffer);
        assert_eq!(recycled, [Value::Null; 4]);
        vm.exec().recycle_registers(recycled);
    }

    vm.exec().pop_frame();
}

fn test_function() -> Function {
    Function::new(ir::Function {
        name: "osr".into(),
        param_count: 0,
        ret_type: "long".into(),
        exec_mode: ir::ExecMode::Jit,
        blocks: Vec::new(),
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 3,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: None,
    })
}

#[test]
fn prepared_entry_counts_only_valid_calls_and_restores_osr_identity() {
    use crate::exec::args::CallArgs;
    let vm = VmContext::new();
    let function = test_function();
    let mut entry = FnEntry {
        ptr: return_first as JitFn<VmContext> as *const u8,
        max_reg: 3, func: &function, owner_init: function.owner_init.clone(), forward: None,
    };
    let mut hits = 0;
    let types = ["Demo.Type".to_owned()];
    // SAFETY: both test entries have JitFn ABI and function stays live.
    unsafe {
        let bad = CallArgs::Registers { regs: &[], indices: &[1] };
        assert!(entry.invoke(&*vm, vm.exec(), bad, &types, || hits += 1).is_err());
        assert_eq!(hits, 0);
        let args = CallArgs::Values(&[Value::I64(42)]);
        let outcome = entry.invoke(&*vm, vm.exec(), args, &types, || hits += 1).unwrap();
        assert!(matches!(outcome, crate::exec::outcome::ExecOutcome::Returned(Some(Value::I64(42)))));
        assert_eq!(hits, 1);
        entry.ptr = observe_osr as JitFn<VmContext> as *const u8;
        let outcome = entry.resume(&*vm, &[Value::I64(42)], 17, &types);
        assert!(matches!(outcome, NativeOutcome::Returned(Some(Value::I64(17)))));
    }
    assert_eq!(vm.exec().frame_stack_depth(), 0);
}

unsafe extern "C" fn observe_osr(frame: *mut JitFrame<'_>, _: *const VmContext) -> u8 {
    // SAFETY: the test caller supplies a live frame with one argument.
    let frame = unsafe { &mut *frame };
    if frame.method_type_args == ["Demo.Type"] && frame.regs[0] == Value::I64(42) {
        frame.ret = Value::I64(frame.frame_id.into());
        frame.has_ret = 1;
    }
    0
}
