//! objops 单测：错误通道（异常类 + 消息文本）与读写语义。
//!
//! 两个引擎共享对象操作的失败语义。这里校验异常类和文本，
//! 引擎间的差分测试另行覆盖指令到服务的映射。

use super::array::{array_get, array_len, array_new, array_new_lit, array_set};
use super::field::{field_get, field_set};
use super::{OpError, Throw};
use crate::object::{
    ArrayObject, FieldAccess, ObjectLayout, TypeDesc, TypeDescCold, STRUCT_LEAF_PRIM,
    TAG_I32, TAG_STR,
};
use crate::object::Value;
use crate::object::ElemType;
use crate::vm::VmContext;
use std::sync::Arc;

fn no_fid() -> u32 { panic!("frame id must not be needed here") }

/// 断言是可 catch 的异常，返回 (类, 消息)。
fn thrown(e: OpError) -> Throw {
    match e {
        OpError::Throw(t) => *t,
        other => panic!("expected a catchable exception, got {other:?}"),
    }
}

fn internal(e: OpError) -> String {
    match e {
        OpError::Internal(e) => e.to_string(),
        other => panic!("expected an internal error, got {other:?}"),
    }
}

/// `class Holder { int n; string s; }`：`n` 打包在 bytes（offset 0, 4B），`s` 是 offset 8 的引用字。
fn holder() -> Value {
    let layout = Arc::new(ObjectLayout {
        size: 16,
        field_offsets: Box::new([0, 8]),
        field_sizes:   Box::new([4, 8]),
        field_kinds:   Box::new([STRUCT_LEAF_PRIM, STRUCT_LEAF_PRIM]),
        ref_cells:     Box::new([8]),
        union_refs: Box::new([]),
        tparam_cells:  Box::new([]),
        field_access:  Box::new([
            FieldAccess::prim(0, 4, TAG_I32),
            FieldAccess::ref_word(8, TAG_STR),
        ]),
    });
    let mut field_index = crate::zpkg::NameIndex::new();
    field_index.insert("n".to_string(), 0);
    field_index.insert("s".to_string(), 1);
    let td = Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: "Holder".to_string(), base_name: None,
        fields: Vec::new(), field_index, vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold { composed_object_layout: Some(layout), ..Default::default() })),
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    Value::Object(crate::object::ObjRef::leak(crate::object::OwnedObject::new(td, 16)))
}

fn long_array(vm: &VmContext, vals: &[i64]) -> Value {
    array_new_lit(vm, vals.iter().map(|&n| Value::I64(n)), ElemType::intern("long"), None::<fn() -> u32>).unwrap()
}

// ── 字段 ─────────────────────────────────────────────────────────────────────

#[test]
fn field_roundtrip_primitive_and_reference() {
    let vm = VmContext::new();
    let h = holder();
    field_set(&vm, &h, "n", &Value::I64(7), None).unwrap();
    field_set(&vm, &h, "s", &Value::Str("hi".into()), None).unwrap();
    assert_eq!(field_get(&vm, &h, "n", None).unwrap(), Value::I64(7));
    assert!(matches!(field_get(&vm, &h, "s", None).unwrap(), Value::Str(_)));
    // 引用字段写 null 合法。
    field_set(&vm, &h, "s", &Value::Null, None).unwrap();
    assert_eq!(field_get(&vm, &h, "s", None).unwrap(), Value::Null);
    // 不存在的字段读出 Null、写入无效果（与历史行为一致）。
    assert_eq!(field_get(&vm, &h, "nope", None).unwrap(), Value::Null);
    field_set(&vm, &h, "nope", &Value::I64(1), None).unwrap();
}

#[test]
fn field_ic_hit_and_miss_agree() {
    let vm = VmContext::new();
    let ic = crate::metadata::dispatch::ic::FieldIc::default();
    let h = holder();
    field_set(&vm, &h, "n", &Value::I64(3), Some(&ic)).unwrap();
    // 第一次 miss 装 IC，第二次命中，结果相同（UNRESOLVED 类型号不入 IC，走的仍是查表路径）。
    assert_eq!(field_get(&vm, &h, "n", Some(&ic)).unwrap(), Value::I64(3));
    assert_eq!(field_get(&vm, &h, "n", Some(&ic)).unwrap(), Value::I64(3));
}

#[test]
fn null_receiver_throws_null_reference() {
    let vm = VmContext::new();
    let t = thrown(field_get(&vm, &Value::Null, "n", None).unwrap_err());
    assert_eq!(t.class, "Std.NullReferenceException");
    assert_eq!(t.msg, "cannot read field `n` of a null reference");
    let t = thrown(field_set(&vm, &Value::Null, "n", &Value::I64(1), None).unwrap_err());
    assert_eq!(t.class, "Std.NullReferenceException");
    assert_eq!(t.msg, "cannot write field `n` of a null reference");
    // `.Length` 落到 FieldGet：接收者为 null 时同样是 NRE（不知道它本该是 string 还是数组）。
    let t = thrown(field_get(&vm, &Value::Null, "Length", None).unwrap_err());
    assert_eq!(t.msg, "cannot read field `Length` of a null reference");
}

#[test]
fn rejected_primitive_store_throws_and_keeps_the_old_value() {
    let vm = VmContext::new();
    let h = holder();
    field_set(&vm, &h, "n", &Value::I64(7), None).unwrap();
    let t = thrown(field_set(&vm, &h, "n", &Value::Null, None).unwrap_err());
    assert_eq!(t.class, "Std.NullReferenceException");
    assert_eq!(t.msg, "cannot store null into primitive field `n`");
    let t = thrown(field_set(&vm, &h, "n", &Value::Str("x".into()), None).unwrap_err());
    assert_eq!(t.class, "Std.InvalidCastException");
    assert_eq!(t.msg, "cannot store string into primitive field `n`");
    assert_eq!(field_get(&vm, &h, "n", None).unwrap(), Value::I64(7), "失败的写入不得改动字段");
}

#[test]
fn length_pseudo_fields_and_unknown_fields() {
    let vm = VmContext::new();
    assert_eq!(field_get(&vm, &Value::Str("héllo".into()), "Length", None).unwrap(), Value::I64(5));
    assert_eq!(field_get(&vm, &Value::Str("héllo".into()), "ByteLength", None).unwrap(), Value::I64(6));
    let a = long_array(&vm, &[1, 2, 3]);
    assert_eq!(field_get(&vm, &a, "Length", None).unwrap(), Value::I64(3));
    assert_eq!(field_get(&vm, &a, "Count", None).unwrap(), Value::I64(3));
    assert_eq!(internal(field_get(&vm, &Value::Str("s".into()), "Foo", None).unwrap_err()),
        "string has no field `Foo`");
    assert_eq!(internal(field_get(&vm, &a, "Foo", None).unwrap_err()), "array has no field `Foo`");
    assert_eq!(internal(field_get(&vm, &Value::I64(1), "x", None).unwrap_err()),
        "FieldGet: expected object, got I64(1) (field `x`)");
    assert_eq!(internal(field_set(&vm, &Value::I64(1), "x", &Value::Null, None).unwrap_err()),
        "FieldSet: expected object, got I64(1) (field `x`)");
}

#[test]
fn stack_object_fields_go_through_the_arena() {
    let vm = VmContext::new();
    let Value::Object(rc) = holder() else { unreachable!() };
    let td = rc.clone_type_desc();
    let so = vm.exec().alloc_stack_object(5, crate::object::OwnedObject::new(td, 16));
    field_set(&vm, &so, "n", &Value::I64(9), None).unwrap();
    assert_eq!(field_get(&vm, &so, "n", None).unwrap(), Value::I64(9));
    // 栈对象同样拒收错类型的基元写入。
    assert_eq!(thrown(field_set(&vm, &so, "n", &Value::Null, None).unwrap_err()).class,
        "Std.NullReferenceException");
}

// ── 数组 ─────────────────────────────────────────────────────────────────────

#[test]
fn array_roundtrip_heap_and_stack() {
    let vm = VmContext::new();
    let a = long_array(&vm, &[10, 20, 30]);
    array_set(&vm, &a, &Value::I64(1), &Value::I64(21)).unwrap();
    assert_eq!(array_get(&vm, &a, &Value::I64(1), false, no_fid).unwrap(), Value::I64(21));
    assert_eq!(array_len(&vm, &a).unwrap(), 3);

    let s = array_new(&vm, &Value::I64(2), 0, ElemType::intern("long"), false, None, None, Some(|| 4u32)).unwrap();
    assert!(matches!(s, Value::StackArray { frame_id: 4, .. }));
    array_set(&vm, &s, &Value::I64(0), &Value::I64(5)).unwrap();
    assert_eq!(array_get(&vm, &s, &Value::I64(0), false, no_fid).unwrap(), Value::I64(5));
    assert_eq!(array_len(&vm, &s).unwrap(), 2);
}

#[test]
fn stack_and_heap_arrays_keep_the_same_integer_width() {
    let vm = VmContext::new();
    for (name, input, expected) in [
        ("int", i32::MAX as i64 + 1, i32::MIN as i64),
        ("int", i32::MIN as i64 - 1, i32::MAX as i64),
        ("byte", -1, 255),
        ("byte", 256, 0),
        ("uint", 4294967295, 4294967295),
        ("long", i64::MAX, i64::MAX),
    ] {
        let elem = ElemType::intern(name);
        let values = [Value::I64(input), Value::I64(0)];
        let heap = array_new_lit(&vm, values.into_iter(), elem, None::<fn() -> u32>).unwrap();
        let stack = array_new_lit(&vm, values.into_iter(), elem, Some(|| 3)).unwrap();
        assert!(matches!(stack, Value::StackArray { .. }));
        for a in [heap, stack] {
            array_set(&vm, &a, &Value::I64(1), &Value::I64(input)).unwrap();
            for i in 0..2 {
                let value = array_get(&vm, &a, &Value::I64(i), false, no_fid).unwrap();
                assert_eq!(value, Value::I64(expected), "{name} [{i}]");
            }
        }
    }
}

#[test]
fn null_array_throws_null_reference() {
    let vm = VmContext::new();
    let n = Value::Null;
    let cases = [
        (array_get(&vm, &n, &Value::I64(0), false, no_fid).map(|_| ()).unwrap_err(), "cannot read an element of a null array"),
        (array_set(&vm, &n, &Value::I64(0), &Value::I64(1)).unwrap_err(), "cannot write an element of a null array"),
        (array_len(&vm, &n).map(|_| ()).unwrap_err(), "cannot read the length of a null array"),
    ];
    for (e, msg) in cases {
        let t = thrown(e);
        assert_eq!(t.class, "Std.NullReferenceException");
        assert_eq!(t.msg, msg);
    }
}

#[test]
fn null_check_comes_before_the_index_check() {
    let vm = VmContext::new();
    let t = thrown(array_get(&vm, &Value::Null, &Value::I64(-1), false, no_fid).unwrap_err());
    assert_eq!(t.class, "Std.NullReferenceException");
}

#[test]
fn out_of_range_index_throws_index_out_of_range() {
    let vm = VmContext::new();
    for a in [long_array(&vm, &[1, 2, 3]), array_new(&vm, &Value::I64(3), 0, ElemType::intern("long"), false, None, None, Some(|| 2u32)).unwrap()] {
        for (i, msg) in [(3, "index 3 is out of range for an array of length 3"),
                         (-1, "index -1 is out of range for an array of length 3")] {
            let t = thrown(array_get(&vm, &a, &Value::I64(i), false, no_fid).unwrap_err());
            assert_eq!((t.class, t.msg.as_str()), ("Std.IndexOutOfRangeException", msg));
            let t = thrown(array_set(&vm, &a, &Value::I64(i), &Value::I64(0)).unwrap_err());
            assert_eq!((t.class, t.msg.as_str()), ("Std.IndexOutOfRangeException", msg));
        }
    }
    let a = long_array(&vm, &[1]);
    assert_eq!(internal(array_get(&vm, &a, &Value::Str("0".into()), false, no_fid).unwrap_err()),
        "ArrayGet: array index must be an integer, got Str(\"0\")");
    assert_eq!(internal(array_len(&vm, &Value::I64(0)).unwrap_err()), "ArrayLen: expected array, got I64(0)");
}

#[test]
fn negative_array_size_throws_overflow() {
    let vm = VmContext::new();
    let t = thrown(array_new(&vm, &Value::I64(-2), 0, ElemType::intern("long"), false, None, None, None::<fn() -> u32>).unwrap_err());
    assert_eq!(t.class, "Std.OverflowException");
    assert_eq!(t.msg, "array size cannot be negative (got -2)");
    assert_eq!(internal(array_new(&vm, &Value::Null, 0, ElemType::intern("long"), false, None, None, None::<fn() -> u32>).unwrap_err()),
        "ArrayNew: array size must be an integer, got Null");
}

#[test]
fn packed_data_never_throws() {
    let vm = VmContext::new();
    let a = array_new(&vm, &Value::I64(4), crate::object::TAG_I64, ElemType::intern("long"), false, None, None, None::<fn() -> u32>).unwrap();
    let (ptr, len, width) = crate::object::packed_array_data(&a);
    assert!(!ptr.is_null());
    assert_eq!((len, width), (4, 8));
    for v in [Value::Null, Value::I64(1), Value::Str("s".into())] {
        assert_eq!(crate::object::packed_array_data(&v).2, 0, "非打包数组 → 宽度 0（无快路）");
    }
    let boxed = Value::Array(ArrayObject::leaked(vec![Value::Null]));
    assert_eq!(crate::object::packed_array_data(&boxed).2, 0);
}

// ── 物化 ─────────────────────────────────────────────────────────────────────

/// 没有 stdlib（模块缺异常类）时两个引擎拿到同一条 `<类名>: <消息>` 文本：
/// interp 作内部错误返回，JIT 作字符串异常。
#[test]
fn materialization_without_stdlib_is_one_text() {
    let vm = VmContext::new();
    let e = OpError::null_field_read("x");
    assert_eq!(e.into_exception(&vm, None).unwrap_err().to_string(),
        "Std.NullReferenceException: cannot read field `x` of a null reference");
    assert_eq!(OpError::index_out_of_range(5, 2).into_anyhow().to_string(),
        "Std.IndexOutOfRangeException: index 5 is out of range for an array of length 2");
}

// ── 调用的 null 接收者 ─────────────────────────────────────────────────────────

/// `VCall` 的方法名带编译器附加的重载键 / 特化后缀，消息里只留源码名；访问器报成属性读写。
#[test]
fn null_call_names_the_source_member() {
    let t = thrown(OpError::null_call("Speak"));
    assert_eq!(t.class, "Std.NullReferenceException");
    assert_eq!(t.msg, "cannot call method `Speak` on a null reference");
    assert_eq!(thrown(OpError::null_call("Substring$2$int$int")).msg,
        "cannot call method `Substring` on a null reference");
    assert_eq!(thrown(OpError::null_call("Second:P2")).msg,
        "cannot call method `Second` on a null reference");
    assert_eq!(thrown(OpError::null_call("get_Length")).msg,
        "cannot read property `Length` of a null reference");
    assert_eq!(thrown(OpError::null_call("set_Name")).msg,
        "cannot write property `Name` of a null reference");
}

/// builtin 经 `anyhow` 抛出的 `Throw` 原样取得回来（引擎据此按类构造），文本与 `into_anyhow` 同一条。
#[test]
fn builtin_error_keeps_the_throw() {
    let e = OpError::null_call("CharAt").into_builtin_error();
    assert_eq!(e.to_string(), "Std.NullReferenceException: cannot call method `CharAt` on a null reference");
    let t = e.downcast::<Throw>().expect("typed throw survives anyhow");
    assert_eq!(t.class, "Std.NullReferenceException");
    // 内部错误照旧是内部错误。
    assert!(OpError::internal("boom".into()).into_builtin_error().downcast::<Throw>().is_err());
}

#[test]
fn generic_reference_type_param_arrays_pack_as_ref_mode() {
    use crate::object::{ArrayMode, TypeArgs, TypeDesc};
    use std::sync::Arc;

    let vm = VmContext::new();
    let user_class = Arc::new(TypeDesc {
        name: "Demo.Node".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        class_flags: 0,
        visibility: 0,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    let user_enum = Arc::new(TypeDesc {
        name: "Demo.Color".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        class_flags: crate::zpkg::ir::CLASS_FLAG_ENUM,
        visibility: 0,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    let list_td = Arc::new(TypeDesc {
        name: "Std.Collections.List".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        class_flags: 0,
        visibility: 0,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    vm.loader().install_lazy_loader(None, 0);
    if let Some(loader) = vm.core().loader().lazy_loader.write().as_mut() {
        loader.insert_type(user_class.name.clone(), user_class);
        loader.insert_type(user_enum.name.clone(), user_enum);
        loader.insert_type(list_td.name.clone(), Arc::clone(&list_td));
    }

    for (arg_name, expected_mode, expected_payload) in [
        ("string", ArrayMode::Ref, 32),
        ("object", ArrayMode::Ref, 32),
        ("int[]", ArrayMode::Ref, 32),
        ("Demo.Node", ArrayMode::Ref, 32),
        ("Demo.Color", ArrayMode::Mixed, 64),
    ] {
        let inst = vm.heap().alloc_instance(
            Arc::clone(&list_td),
            TypeArgs::intern(&[arg_name.to_string()]),
        );
        let (tp_elem, bound) = super::array::class_type_param_array_args(&vm, Some(&inst), 0, None);
        let arr_val = array_new(
            &vm,
            &Value::I64(4),
            0,
            ElemType::intern("T"),
            true,
            tp_elem,
            bound,
            None::<fn() -> u32>,
        )
        .unwrap();
        let Value::Array(arr) = arr_val else { panic!("expected heap array for {arg_name}") };
        assert_eq!(arr.borrow().mode(), expected_mode, "wrong mode for List<{arg_name}>");
        assert_eq!(arr.var_ref().payload_size(), expected_payload, "wrong payload size for List<{arg_name}>");
    }
}

#[test]
fn large_non_escaping_arrays_bypass_stack_arena_for_packed_heap() {
    let vm = VmContext::new();
    let prim_cap = super::array::MAX_STACK_PRIM_ARRAY_BYTES / 4; // 1024 i32s = 4096 B
    const TAG_I32: u8 = 0x04;
    let small = array_new(&vm, &Value::I64(prim_cap as i64), TAG_I32, ElemType::intern("int"), false, None, None, Some(|| 1u32)).unwrap();
    assert!(matches!(small, Value::StackArray { .. }));
    let large = array_new(&vm, &Value::I64((prim_cap + 1) as i64), TAG_I32, ElemType::intern("int"), false, None, None, Some(|| 1u32)).unwrap();
    assert!(matches!(large, Value::Array(_)));

    let ref_cap = super::array::MAX_STACK_ARRAY_LEN;
    let small_ref = array_new(&vm, &Value::I64(ref_cap as i64), 0, ElemType::intern("object"), false, None, None, Some(|| 1u32)).unwrap();
    assert!(matches!(small_ref, Value::StackArray { .. }));
    let large_ref = array_new(&vm, &Value::I64((ref_cap + 1) as i64), 0, ElemType::intern("object"), false, None, None, Some(|| 1u32)).unwrap();
    assert!(matches!(large_ref, Value::Array(_)));

    let small_lit = array_new_lit(&vm, (0..prim_cap).map(|i| Value::I64(i as i64)), ElemType::intern("int"), Some(|| 1u32)).unwrap();
    assert!(matches!(small_lit, Value::StackArray { .. }));
    let large_lit = array_new_lit(&vm, (0..(prim_cap + 1)).map(|i| Value::I64(i as i64)), ElemType::intern("int"), Some(|| 1u32)).unwrap();
    assert!(matches!(large_lit, Value::Array(_)));
}
