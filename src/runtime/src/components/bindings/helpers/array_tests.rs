//! fix-jit-array-data-stackarray: unit tests for the JIT array-data fast-path helpers.
//!
//! 驱动 `extern "C"` helper 直接传一个 `VmContext`（没装 JIT——本组 helper
//! 只碰 `stack_arena`，不碰 JIT 的 module），手法同 `struct_ops_tests.rs`。
//!
//! **为什么不用 e2e golden**：触发这个缺陷要三者同时成立——数组不逃逸（栈分配）、
//! 元素是基元（JIT 走内联快路）、循环够热到 **OSR** 在解释器已建好 StackArray 之后接手。
//! 第三条在 golden 里不可靠：解释器起跑不计数 tier-up（见 `add-jit-tierup-counting`，
//! 旋钮默认关），实测写出来的 e2e 用例在**有 bug 的 VM 下照样全绿**——等于没测。
//! 直接打 helper 才是确定性的。

use super::*;
use crate::components::bindings::runtime::frame::JitFrame;
use crate::object::Value;
use crate::vm::VmContext;

/// 在 ctx 的栈 arena 里放一个 `int[]`，返回对应的 `Value::StackArray` 句柄。
fn stack_int_array(vm: &VmContext, frame_id: u32, elems: Vec<i64>) -> Value {
    crate::exec::ops::object::array_new_lit(
        vm, elems.into_iter().map(Value::I64), crate::object::ElemType::intern("int"),
        Some(|| frame_id),
    ).unwrap()
}

fn data(frame: &mut JitFrame, ctx: &VmContext) -> (*const Value, i64, i64) {
    let mut ptr: *const Value = 1usize as *const Value;   // 预置非 null，确保 helper 确实写了
    let mut len: i64 = -1;
    let mut width: i64 = -1;
    unsafe { jit_array_data_opt(frame, ctx, 0, &mut ptr, &mut len, &mut width) };
    (ptr, len, width)
}

/// 回归：栈上数组进打包快路必须**报「无快路」而非抛异常**（width 0 ⇒ 内联回落 `jit_array_get`，
/// 由慢路按 arena 解析）。实测曾表现为「解释器能跑、一 tier-up 就崩」：
/// `ArrayGet: expected array, got StackArray`。
#[test]
fn array_data_on_stack_array_reports_no_fastpath() {
    let vm = VmContext::new();
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 4, &[]);
    frame.regs[0] = stack_int_array(&vm, 7, vec![10, 20, 30]);
    let (ptr, _, width) = data(&mut frame, ctx);
    assert!(ptr.is_null(), "无 packed 快路 → ptr 必须是 null");
    assert_eq!(width, 0, "width=0 是内联回落慢路 jit_array_get 的信号（见 jit/translate/array.rs）");
}

/// 非数组 / null 同样只报「无快路」、不抛：异常统一由慢路 helper（objops）在真实访问点给出，
/// 文本与 interp 相同。此前这里自带一条 `ArrayGet: expected array, got Null`（ArraySet 也报 ArrayGet）。
#[test]
fn array_data_on_null_or_non_array_never_throws() {
    let vm = VmContext::new();
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 4, &[]);
    for v in [Value::Null, Value::I64(42)] {
        frame.regs[0] = v;
        let (ptr, _, width) = data(&mut frame, ctx);
        assert!(ptr.is_null());
        assert_eq!(width, 0);
        assert!(crate::components::bindings::helpers::take_exception(&vm).is_none(), "快路取数不得置异常");
    }
}

/// 慢路：null 数组读 → 置异常、返回 1；栈数组读走 arena 拿到正确元素。
#[test]
fn array_get_slow_path_handles_null_and_stack_array() {
    let vm = VmContext::new();
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 4, &[]);
    frame.regs[0] = Value::Null;
    frame.regs[1] = Value::I64(0);
    assert_eq!(unsafe { jit_array_get(&mut frame, ctx, 2, 0, 1, 0) }, 1);
    // 无 stdlib ⇒ 退化成字符串异常，文本 = `<类名>: <消息>`，与 interp 的内部错误文本同一条。
    match crate::components::bindings::helpers::take_exception(&vm) {
        Some(Value::Str(s)) => assert_eq!(&*s,
            "Std.NullReferenceException: cannot read an element of a null array"),
        other => panic!("expected a string exception, got {other:?}"),
    }

    frame.regs[0] = stack_int_array(&vm, 9, vec![1, 2]);
    frame.regs[1] = Value::I64(1);
    assert_eq!(unsafe { jit_array_get(&mut frame, ctx, 2, 0, 1, 0) }, 0);
    assert!(matches!(frame.regs[2], Value::I64(2)));
}

#[test]
fn invalid_array_operands_are_fatal_before_managed_checks() {
    let et = ElemType::intern("int").as_raw();
    let elems = [0, 99, 98];
    for case in 0..7 {
        let vm = VmContext::new();
        let mut frame = JitFrame::new(&vm, 3, &[Value::I64(42)]);
        // SAFETY: the interned type, frame and literal slice stay live across the call.
        let status = unsafe {
            match case {
                0 => jit_array_new(&mut frame, &*vm, 0, 99, 0, et, -1, 0, std::ptr::null(), 0),
                1 => jit_array_new_lit(&mut frame, &*vm, 0, elems.as_ptr(), elems.len(), et),
                2 => jit_array_get(&mut frame, &*vm, 0, 1, 99, 0),
                3 => jit_array_set(&mut frame, &*vm, 98, 97, 99),
                4 => jit_array_len(&mut frame, &*vm, 0, 99),
                5 => jit_array_get(&mut frame, &*vm, 99, 1, 0, 0),
                _ => jit_array_new_lit(&mut frame, &*vm, 99, elems.as_ptr(), 1, et),
            }
        };
        assert_eq!(status, 1);
        assert!(crate::exec::stack_guard::is_fatal(&vm));
        assert!(matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains("undefined register %99")));
        assert!(matches!(frame.regs[0], Value::I64(42)));
    }
}

#[test]
fn speculative_array_probes_do_not_raise_for_missing_registers() {
    let vm = VmContext::new();
    let mut frame = JitFrame::new(&vm, 1, &[]);
    let (mut len, mut width) = (-1, -1);
    let mut packed = std::ptr::dangling();
    let mut refs = std::ptr::dangling();
    // SAFETY: each output points to a distinct live local.
    unsafe {
        jit_array_data_opt(&mut frame, &*vm, 99, &mut packed, &mut len, &mut width);
        assert_eq!((packed, len, width), (std::ptr::null(), 0, 0));
        (len, width) = (-1, -1);
        jit_array_ref_data_opt(&mut frame, &*vm, 99, &mut refs, &mut len, &mut width);
        assert_eq!((refs, len, width), (std::ptr::null(), 0, 0));
    }
    assert!(!crate::exec::stack_guard::is_fatal(&vm));
    assert!(vm.exec().take_exception().is_none());
}

#[test]
fn literal_alias_and_managed_index_failure_allow_subsequent_read() {
    let vm = VmContext::new();
    let mut frame = JitFrame::new(&vm, 3, &[Value::I64(42), Value::I64(1), Value::I64(7)]);
    let elems = [0];
    // SAFETY: the register list and interned type outlive the literal construction.
    unsafe {
        assert_eq!(jit_array_new_lit(
            &mut frame, &*vm, 0, elems.as_ptr(), elems.len(), ElemType::intern("int").as_raw(),
        ), 0);
        assert_eq!(jit_array_set(&mut frame, &*vm, 0, 1, 2), 1);
        assert!(!crate::exec::stack_guard::is_fatal(&vm));
        assert!(vm.exec().take_exception().is_some());
        frame.regs[1] = Value::I64(0);
        assert_eq!(jit_array_get(&mut frame, &*vm, 0, 0, 1, 0), 0);
        assert!(matches!(frame.regs[0], Value::I64(42)));
    }
}
