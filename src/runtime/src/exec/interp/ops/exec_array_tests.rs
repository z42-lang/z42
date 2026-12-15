//! Unit tests for fix-generic-array-value-zero-init (方案 C): `array_new` resolving a
//! generic type-param element to a concrete type via `frame.method_type_args` /
//! receiver `type_args`, so value-type slots get the type's zero instead of Null.
use super::*;
use crate::metadata::Module;
use crate::object::Value;
use crate::vm::VmContext;

fn empty_module() -> Module {
    Module::new(crate::zpkg::image::ModuleData {
        name: "test".to_owned(),
        string_pool: vec![],
        classes: vec![],
        func_index: rustc_hash::FxHashMap::default(),
    }, vec![], rustc_hash::FxHashMap::default())
}

// TAG_UNKNOWN (0x00): what codegen emits for an erased generic-param element.
const TAG_UNKNOWN: u8 = 0x00;

/// kind=1 (method-level) + method_type_args=["int"] → unwritten slots are I64(0),
/// not Null. This is the core of the bug fix.
#[test]
fn method_level_generic_int_array_zero_inits() {
    let ctx = VmContext::new();
    let module = empty_module();
    let mut frame = Frame::new(ctx.exec(), &[], 8);
    frame.set(0, Value::I64(3)); // reg0 = size
    let method_type_args = ["int".to_string()];
    frame.method_type_args = &method_type_args;

    // new T[3] where T is method-level type param #0 (kind=1).
    let thrown = array_new(&ctx, &module, &mut frame, 1, 0, TAG_UNKNOWN, crate::object::ElemType::intern("T"), false, 1, 0, None).unwrap();
    assert!(thrown.is_none(), "no OOM expected");

    frame.set(2, Value::I64(0)); // idx reg
    array_get(&ctx, &module, &mut frame, 3, 1, 2, false).unwrap();
    assert!(
        matches!(frame.get(3).unwrap(), Value::I64(0)),
        "unwritten int slot must be I64(0), got {:?}",
        frame.get(3)
    );
}

/// kind=1 resolving to a reference type (string) → slots stay Null (no regression).
#[test]
fn method_level_generic_ref_array_stays_null() {
    let ctx = VmContext::new();
    let module = empty_module();
    let mut frame = Frame::new(ctx.exec(), &[], 8);
    frame.set(0, Value::I64(2));
    let method_type_args = ["string".to_string()];
    frame.method_type_args = &method_type_args;

    array_new(&ctx, &module, &mut frame, 1, 0, TAG_UNKNOWN, crate::object::ElemType::intern("T"), false, 1, 0, None).unwrap();
    frame.set(2, Value::I64(0));
    array_get(&ctx, &module, &mut frame, 3, 1, 2, false).unwrap();
    assert!(matches!(frame.get(3).unwrap(), Value::Null), "string element default is Null");
}

/// kind=0 (non-generic) keeps the original default_value_for_tag path unchanged:
/// an Unknown tag with no resolution yields Null (pre-fix behavior preserved).
#[test]
fn non_generic_unknown_tag_unchanged() {
    let ctx = VmContext::new();
    let module = empty_module();
    let mut frame = Frame::new(ctx.exec(), &[], 8);
    frame.set(0, Value::I64(2));
    // kind=0, index=-1: no generic resolution, no method_type_args consulted.
    array_new(&ctx, &module, &mut frame, 1, 0, TAG_UNKNOWN, crate::object::ElemType::intern("T"), false, 0, -1, None).unwrap();
    frame.set(2, Value::I64(0));
    array_get(&ctx, &module, &mut frame, 3, 1, 2, false).unwrap();
    assert!(matches!(frame.get(3).unwrap(), Value::Null), "kind=0 Unknown tag → Null (unchanged)");
}

/// kind=1 but out-of-range index / empty method_type_args → graceful Null (no panic).
#[test]
fn method_level_oob_index_graceful_null() {
    let ctx = VmContext::new();
    let module = empty_module();
    let mut frame = Frame::new(ctx.exec(), &[], 8);
    frame.set(0, Value::I64(1));
    // method_type_args empty, but kind=1 index=0 → get(0) is None → falls back to tag.
    array_new(&ctx, &module, &mut frame, 1, 0, TAG_UNKNOWN, crate::object::ElemType::intern("T"), false, 1, 0, None).unwrap();
    frame.set(2, Value::I64(0));
    array_get(&ctx, &module, &mut frame, 3, 1, 2, false).unwrap();
    assert!(matches!(frame.get(3).unwrap(), Value::Null), "OOB type-arg → Null, no panic");
}

/// 适配层映射（P1-3 / objops）：没有 stdlib 时 interp 把可 catch 的异常折成内部错误，文本
/// = `<类名>: <消息>`——与 JIT 适配层退化出的字符串异常逐字相同（见 `jit/helpers/array_tests.rs`
/// 的 `array_get_slow_path_handles_null_and_stack_array`）。
#[test]
fn null_array_read_maps_to_the_shared_text() {
    let ctx = VmContext::new();
    let module = empty_module();
    let mut frame = Frame::new(ctx.exec(), &[], 8);
    frame.set(0, Value::Null);
    frame.set(1, Value::I64(0));
    let err = array_get(&ctx, &module, &mut frame, 2, 0, 1, false).unwrap_err();
    assert_eq!(err.to_string(), "Std.NullReferenceException: cannot read an element of a null array");
}

#[test]
fn invalid_array_operands_fail_before_managed_checks() {
    let vm = VmContext::new();
    let module = empty_module();
    let mut frame = Frame::new(vm.exec(), &[], 3);
    frame.set(0, Value::I64(42));
    for result in [
        array_new_lit(&vm, &module, &mut frame, 0, &[0, 99, 98], ElemType::intern("int"), false),
        array_get(&vm, &module, &mut frame, 0, 1, 99, false),
        array_set(&vm, &module, &mut frame, 98, 97, 99),
        array_len(&vm, &module, &mut frame, 0, 99),
    ] {
        assert_eq!(result.unwrap_err().to_string(), "undefined register %99");
    }
    assert!(matches!(frame.get(0), Ok(Value::I64(42))));
}
