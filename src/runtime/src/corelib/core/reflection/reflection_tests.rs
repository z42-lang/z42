//! Unit tests for reflection builtins. These cover the lenient / no-handle
//! paths that don't require z42.core to be loaded. End-to-end enumeration of
//! real fields/methods into populated `FieldInfo`/`MethodInfo` objects is
//! covered by the z42 `[Test]` + golden tests (they run with z42.core present).

use super::generics::class_type_arg_name;
use super::*;
use crate::{
    zpkg::NameIndex,
    object::{NativeData, TypeDesc, Value},
    object::tokens::TypeId,
};
use crate::vm::VmContext;
use std::sync::Arc;

fn ctx() -> std::pin::Pin<Box<VmContext>> {
    VmContext::new()
}

pub(super) fn bare_td(name: &str) -> Arc<TypeDesc> {
    td_with_flags(name, 0)
}

fn td_with_flags(name: &str, class_flags: u8) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags,
        visibility: 0,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    })
}

/// complete-class-access-control: a TypeDesc carrying a given name + visibility byte
/// (nested ⟺ name contains '+'). class_flags = 0.
fn td_with_visibility(name: &str, visibility: u8) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags: 0,
        visibility,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    })
}

/// A `Std.Type`-like object carrying a `TypeHandle` to `td`.
fn type_obj(ctx: &VmContext, td: Arc<TypeDesc>) -> Value {
    let shell = bare_td("Std.Type");
    ctx.heap()
        .alloc_object(shell, Vec::new(), NativeData::TypeHandle(crate::object::ReflectedTypeHandle::declaration(td)))
}

pub(super) fn array_len(v: &Value) -> usize {
    match v {
        Value::Array(a) => a.borrow().len(),
        _ => panic!("expected Value::Array"),
    }
}

#[test]
fn type_handle_extracts_arc_for_typehandle_object() {
    let c = ctx();
    let t = type_obj(&c, bare_td("Demo.Point"));
    assert!(type_handle(&[t]).is_some());
}

#[test]
fn make_generic_type_preserves_same_named_definition_handles() {
    use crate::object::{FieldSlot, TypeDescCold};

    let c = ctx();
    let mut shell = bare_td("Std.Type");
    let shape = Arc::get_mut(&mut shell).unwrap();
    for (i, name) in ["__fullName", "__typeArgs"].iter().enumerate() {
        shape.field_index.insert((*name).to_string(), i);
        shape.fields.push(FieldSlot {
            name: (*name).into(),
            type_tag: "object".into(),
            visibility: 0,
        });
    }
    let definition = |id| {
        let mut td = bare_td("Plugin.Box");
        let desc = Arc::get_mut(&mut td).unwrap();
        desc.id = TypeId(id);
        desc.cold = Some(Box::new(TypeDescCold {
            type_params: vec!["T".into()].into_boxed_slice(),
            ..Default::default()
        }));
        c.heap().alloc_object(
            shell.clone(),
            vec![Value::Str("Plugin.Box".into()), Value::Null],
            NativeData::TypeHandle(crate::object::ReflectedTypeHandle::declaration(td)),
        )
    };
    let left = definition(1);
    let right = definition(2);
    let int = c.heap().alloc_object(
        shell,
        vec![Value::Str("Std.Int32".into()), Value::Null],
        NativeData::TypeHandle(crate::object::ReflectedTypeHandle::declaration(bare_td("Std.Int32"))),
    );
    let args = c.heap().alloc_array(vec![int]);
    let first = type_make_generic(&c, &left, &args).unwrap();
    let second = type_make_generic(&c, &right, &args).unwrap();
    let repeated = type_make_generic(&c, &right, &args).unwrap();

    assert_eq!(type_handle_of(&first).unwrap().id, TypeId(1));
    assert_eq!(type_handle_of(&second).unwrap().id, TypeId(2));
    assert_ne!(reflected_type_key(&first), reflected_type_key(&second));
    assert_eq!(reflected_type_key(&second), reflected_type_key(&repeated));
}

#[test]
fn type_handle_none_for_primitive_plain_object_and_empty() {
    let c = ctx();
    assert!(type_handle(&[Value::I64(1)]).is_none());
    let plain = c
        .heap()
        .alloc_object(bare_td("Demo.X"), Vec::new(), NativeData::None);
    assert!(type_handle(&[plain]).is_none());
    assert!(type_handle(&[]).is_none());
}

#[test]
fn member_builtins_return_empty_for_non_type_arg() {
    let c = ctx();
    assert_eq!(array_len(&type_fields(&c, &Value::I64(7)).unwrap()), 0);
    assert_eq!(array_len(&type_methods(&c, &Value::I64(7)).unwrap()), 0);
    assert_eq!(
        array_len(&type_generic_args(&c, &Value::I64(7))),
        0
    );
}

#[test]
fn type_base_null_for_non_type_arg() {
    let c = ctx();
    assert_eq!(type_base(&c, &Value::I64(7)), Value::Null);
}

#[test]
fn type_fields_empty_for_handle_with_no_fields() {
    // TypeHandle present but zero fields → empty array, and crucially no
    // FieldInfo class lookup (so it works without z42.core loaded).
    let c = ctx();
    let t = type_obj(&c, bare_td("Demo.Empty"));
    assert_eq!(array_len(&type_fields(&c, &t).unwrap()), 0);
}

#[test]
fn type_properties_empty_for_non_type_arg_and_no_accessors() {
    // Lenient: non-Type arg → empty.
    let c = ctx();
    assert_eq!(
        array_len(&type_properties(&c, &Value::I64(7)).unwrap()),
        0
    );
    // Handle present but no methods → no get_/set_ → empty. Crucially no
    // PropertyInfo alloc, so this works without z42.core loaded.
    let t = type_obj(&c, bare_td("Demo.Empty"));
    assert_eq!(array_len(&type_properties(&c, &t).unwrap()), 0);
}

#[test]
fn type_properties_ignores_non_accessor_methods() {
    // A method that isn't `get_` / `set_` must not become a property (and the
    // empty result needs no PropertyInfo class).
    let c = ctx();
    let td = Arc::new(TypeDesc {
        name: "Demo.WithMethod".to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: vec![("Foo".to_string(), "Demo.WithMethod.Foo".to_string())],
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    });
    let t = type_obj(&c, td);
    assert_eq!(array_len(&type_properties(&c, &t).unwrap()), 0);
}

#[test]
fn type_flags_decode_abstract_and_sealed() {
    use crate::zpkg::ir::{CLASS_FLAG_ABSTRACT, CLASS_FLAG_SEALED};
    let c = ctx();
    // Abstract-only class.
    let ta = type_obj(&c, td_with_flags("Demo.Shape", CLASS_FLAG_ABSTRACT));
    assert!(type_is_abstract(&ta));
    assert!(!type_is_sealed(&ta));
    // Sealed-only class.
    let ts = type_obj(&c, td_with_flags("Demo.Token", CLASS_FLAG_SEALED));
    assert!(!type_is_abstract(&ts));
    assert!(type_is_sealed(&ts));
    // Plain class (flags = 0).
    let tp = type_obj(&c, bare_td("Demo.Plain"));
    assert!(!type_is_abstract(&tp));
    assert!(!type_is_sealed(&tp));
}

#[test]
fn static_fields_accessor_reads_cold() {
    use crate::zpkg::ir::FieldDesc;
    use crate::object::TypeDesc;
    // No cold box → empty.
    assert!(bare_td("Demo.Plain").static_fields().is_empty());
    // Cold box with one static field → accessor returns it.
    let mut td = TypeDesc {
        name: "Demo.Cfg".to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    };
    td.cold_mut().static_fields = Box::new([FieldDesc {
        name: "count".to_string(),
        type_tag: "int".to_string(),
        attributes: Box::new([]),
        visibility: 0,
    }]);
    assert_eq!(td.static_fields().len(), 1);
    assert_eq!(td.static_fields()[0].name, "count");
}

#[test]
fn member_attributes_without_a_declaration_are_empty() {
    let c = ctx();
    assert_eq!(array_len(&member_attributes(&c, &Value::Null).unwrap()), 0);
}

#[test]
fn field_attributes_accessor_reads_cold() {
    use crate::zpkg::ir::AttributeRef;
    use crate::object::TypeDesc;
    // No cold → empty.
    assert!(bare_td("Demo.Plain").field_attributes().is_empty());
    // Cold with one field's attrs → accessor finds it by name.
    let mut td = TypeDesc {
        name: "Demo.C".to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    };
    td.cold_mut().field_attributes = Box::new([(
        "x".into(),
        Box::new([AttributeRef {
            type_name: "Demo.A".to_string(),
            factory_func: "__attr$fld$C$x$0".to_string(),
        }]) as Box<[_]>,
    )]);
    let fa = td.field_attributes();
    assert_eq!(fa.len(), 1);
    assert_eq!(fa[0].0.as_ref(), "x");
    assert_eq!(fa[0].1.len(), 1);
}

#[test]
fn type_fields_empty_for_non_type_arg_with_static() {
    // builtin_type_fields stays lenient for a non-Type arg even after the
    // static-field merge (no handle → empty, never bail).
    let c = ctx();
    assert_eq!(array_len(&type_fields(&c, &Value::I64(7)).unwrap()), 0);
}

#[test]
fn type_flags_false_for_handle_less() {
    // Non-Type arg / no handle → false, never bail (lenient).
    let _c = ctx();
    assert!(!type_is_abstract(&Value::I64(7)));
    assert!(!type_is_sealed(&Value::Null));
    assert!(!type_is_value_type(&Value::I64(7)));
    assert!(!type_is_record(&Value::Null));
}

#[test]
fn type_flags_decode_struct_and_record() {
    use crate::zpkg::ir::{CLASS_FLAG_RECORD, CLASS_FLAG_STRUCT};
    let c = ctx();
    // Struct-only.
    let tv = type_obj(&c, td_with_flags("Demo.Point", CLASS_FLAG_STRUCT));
    assert!(type_is_value_type(&tv.clone()));
    assert!(!type_is_record(&tv));
    // Record-only.
    let tr = type_obj(&c, td_with_flags("Demo.Pair", CLASS_FLAG_RECORD));
    assert!(!type_is_value_type(&tr.clone()));
    assert!(type_is_record(&tr));
    // Plain class (flags 0).
    let tp = type_obj(&c, bare_td("Demo.Plain"));
    assert!(!type_is_value_type(&tp.clone()));
    assert!(!type_is_record(&tp));
}

#[test]
fn member_builtins_are_lenient_with_handle_but_no_core() {
    // With a handle but z42.core absent, methods/base/generics must not error
    // (they degrade — base resolves to a null Std.Type, etc.).
    let c = ctx();
    let t = type_obj(&c, bare_td("Demo.Foo"));
    { let _ = type_methods(&c, &t); }
    let _ = type_generic_args(&c, &t);
    let _ = type_base(&c, &t);
}

#[test]
fn type_visibility_decode_top_level_and_nested() {
    let c = ctx();
    // The single `__type_visibility` builtin returns the raw declaration byte
    // (0=public/1=private/2=protected/3=internal); z42 `Type.Visibility` wraps it in
    // the `TypeVisibility` enum. Top-level vs nested is the orthogonal `__type_is_nested`
    // axis (name carries '+'). Callers combine both to reconstruct C#'s IsPublic /
    // IsNestedPrivate / … distinctions.

    // Top-level public (no '+', vis=0).
    let pub_top = type_obj(&c, td_with_visibility("Demo.PubTop", 0));
    assert_eq!(type_visibility(&pub_top), 0);
    assert!(!type_is_nested(&pub_top));

    // Top-level internal (no '+', vis=3).
    let int_top = type_obj(&c, td_with_visibility("Demo.IntTop", 3));
    assert_eq!(type_visibility(&int_top.clone()), 3);
    assert!(!type_is_nested(&int_top));

    // Nested public / private / protected(family) / internal(assembly) — name has '+'.
    let n_pub = type_obj(&c, td_with_visibility("Demo.Outer+NPub", 0));
    assert_eq!(type_visibility(&n_pub.clone()), 0);
    assert!(type_is_nested(&n_pub));

    let n_priv = type_obj(&c, td_with_visibility("Demo.Outer+NPriv", 1));
    assert_eq!(type_visibility(&n_priv.clone()), 1);
    assert!(type_is_nested(&n_priv));

    let n_fam = type_obj(&c, td_with_visibility("Demo.Outer+NFam", 2));
    assert_eq!(type_visibility(&n_fam), 2);

    let n_asm = type_obj(&c, td_with_visibility("Demo.Outer+NAsm", 3));
    assert_eq!(type_visibility(&n_asm), 3);
}

#[test]
fn type_visibility_handle_less_is_public() {
    let _c = ctx();
    // No TYPE handle (primitive / array) → visibility defaults to Public (0):
    // primitives behave as public top-level types (mirrors C#).
    let none = Value::I64(1);
    assert_eq!(type_visibility(&none.clone()), 0);
    assert!(!type_is_nested(&none));
}

#[test]
fn primitive_fqn_maps_both_vocabularies() {
    // fix-type-reflection-names: both the field-slot keyword (`int`) and the
    // function-signature tag (`i32`) map to the one FQ wrapper name, so reflection
    // resolves `typeof(int)` to the real `Std.Int32` handle (≡ `(5).GetType()`).
    // (End-to-end handle resolution + generic FullName composition need z42.core →
    // covered by the `types/primitive_type_identity` + `types/generic_fullname` goldens.)
    assert_eq!(primitive_fqn("int"), Some("Std.Int32"));
    assert_eq!(primitive_fqn("i32"), Some("Std.Int32"));
    assert_eq!(primitive_fqn("long"), Some("Std.Int64"));
    assert_eq!(primitive_fqn("i64"), Some("Std.Int64"));
    assert_eq!(primitive_fqn("double"), Some("Std.Double"));
    assert_eq!(primitive_fqn("f64"), Some("Std.Double"));
    assert_eq!(primitive_fqn("float"), Some("Std.Single"));
    assert_eq!(primitive_fqn("f32"), Some("Std.Single"));
    assert_eq!(primitive_fqn("bool"), Some("Std.Boolean"));
    assert_eq!(primitive_fqn("char"), Some("Std.Char"));
    assert_eq!(primitive_fqn("string"), Some("Std.String"));
    assert_eq!(primitive_fqn("str"), Some("Std.String"));
    assert_eq!(primitive_fqn("sbyte"), Some("Std.SByte"));
    assert_eq!(primitive_fqn("byte"), Some("Std.Byte"));
    assert_eq!(primitive_fqn("short"), Some("Std.Int16"));
    assert_eq!(primitive_fqn("ushort"), Some("Std.UInt16"));
    assert_eq!(primitive_fqn("uint"), Some("Std.UInt32"));
    assert_eq!(primitive_fqn("ulong"), Some("Std.UInt64"));
    assert_eq!(primitive_fqn("nint"), Some("Std.IntPtr"));
    assert_eq!(primitive_fqn("nuint"), Some("Std.UIntPtr"));
    // `object` is a built-in spelling too (`typeof(object)` ≡ `new object().GetType()`), and
    // the FQN is its own canonical form.
    assert_eq!(primitive_fqn("object"), Some("Std.Object"));
    assert_eq!(primitive_fqn("Std.Int32"), Some("Std.Int32"));
    // Non-built-in names pass through (resolved as classes earlier).
    assert_eq!(primitive_fqn("Demo.Point"), None);
    assert_eq!(primitive_fqn("List"), None);
}

// ── fix-class-level-typeof: 类级 typeof(T) 的名字选择 ────────────────────────
//
// 断言的是 `class_type_arg_name`（选名）而非 builtin 的返回值：`build_type_ex` 在
// 没有 z42.core 的单测环境里一律退化成 `Value::Null`，拿返回值对比等于 Null == Null
// —— 一道恒不响的门。选名这一半两侧都有判别力。

/// 带 per-instance type_args 的对象（镜像 `ObjNew` 的填充动作）。
fn obj_with_type_args(ctx: &VmContext, name: &str, targs: &[&str]) -> Value {
    let td = bare_td(name);
    let mut obj = crate::object::OwnedObject::of_type(td.clone());
    let names: Vec<String> = targs.iter().map(|s| s.to_string()).collect();
    obj.set_type_args(crate::object::TypeArgs::intern(&names));
    ctx.heap().alloc_script_object(obj)
}

#[test]
fn class_type_arg_name_picks_bound_arg_by_index() {
    let c = ctx();
    let o = obj_with_type_args(&c, "Demo.Pair", &["Std.Int32", "Std.String"]);
    assert_eq!(class_type_arg_name(&o, 0).as_deref(), Some("Std.Int32"));
    assert_eq!(class_type_arg_name(&o, 1).as_deref(), Some("Std.String"));
}

#[test]
fn class_type_arg_name_none_for_out_of_range_index() {
    let c = ctx();
    let o = obj_with_type_args(&c, "Demo.Box", &["Std.Int32"]);
    assert_eq!(class_type_arg_name(&o, 1), None);
    assert_eq!(class_type_arg_name(&o, 9), None);
}

#[test]
fn class_type_arg_name_none_for_empty_type_args() {
    // `class Derived : Box<int> { }` 的实例：非泛型类，type_args 为空 ⇒ 占位降级。
    let c = ctx();
    let o = obj_with_type_args(&c, "Demo.Derived", &[]);
    assert_eq!(class_type_arg_name(&o, 0), None);
}

#[test]
fn class_type_arg_name_none_for_non_object_receiver() {
    // 🔴 静态语境的 reg0 可能是任意实参（含基元）——必须一律降级，绝不猜。
    assert_eq!(class_type_arg_name(&Value::I64(7), 0), None);
    assert_eq!(class_type_arg_name(&Value::Null, 0), None);
    assert_eq!(class_type_arg_name(&Value::Null, 0), None);
}

#[test]
fn class_type_arg_name_none_for_bad_index_arg() {
    let c = ctx();
    let o = obj_with_type_args(&c, "Demo.Box", &["Std.Int32"]);
    // typed 化(批次 5)后「负数 / 缺失 / 非整数下标」由签名在编译期排除,
    // 剩下的是真正的越界下标:不得被当成 0 悄悄放过。
    assert_eq!(class_type_arg_name(&o, usize::MAX), None);
}

#[cfg(feature = "interp")]
#[test]
fn synchronous_reflection_rejects_only_the_suspended_outcome() {
    use super::invoke::synchronous_result;
    let ctx = ctx();
    let object = type_obj(&ctx, bare_td("T.Owner"));
    let _pin = ctx.heap().pin_all([object]);
    let Value::Object(original) = object else { panic!() };
    for site in ["constructor", "attribute factory"] {
        crate::tasks::async_cont::push_yield_sentinel(&ctx).unwrap();
        let error = synchronous_result(&ctx, ExecOutcome::Suspended, site).unwrap_err();
        assert!(error.to_string().contains(&format!("{site} cannot suspend")));
        assert!(!ctx.exec().has_async_cont());
        let thrown = synchronous_result(&ctx, ExecOutcome::Thrown(object), site);
        assert!(matches!(thrown, Err(BuiltinError::Thrown(Value::Object(v)))
            if crate::object::ObjRef::ptr_eq(&original, &v)));
        assert!(matches!(synchronous_result(&ctx, ExecOutcome::Returned(None), site), Ok(Value::Null)));
    }
}

fn entry_struct_call() -> (std::pin::Pin<Box<VmContext>>, crate::metadata::Function) {
    use crate::object::{StructFieldLayout, StructTypeLayout, TypeDescCold};
    use crate::zpkg::ir::{BasicBlock, Terminator, CLASS_FLAG_STRUCT, METHOD_FLAG_SRET};
    let mut module = crate::metadata::Module::new(crate::zpkg::image::ModuleData {
        name: "test".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![], Default::default());
    let mut td = td_with_flags("Entry.Point", CLASS_FLAG_STRUCT);
    Arc::make_mut(&mut td).fields.push(crate::object::FieldSlot {
        name: "X".into(), type_tag: "int".into(), visibility: 0,
    });
    Arc::make_mut(&mut td).field_index.insert("X".to_string(), 0);
    Arc::make_mut(&mut td).cold = Some(Box::new(TypeDescCold {
        struct_layout: Some(Arc::new(StructTypeLayout {
            size: 4, ref_offsets: Box::new([]), ref_kinds: Box::new([]),
            fields: Box::new([StructFieldLayout { offset: 0, size: 4, kind: 0 }]),
            union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        })),
        ..Default::default()
    }));
    module.type_registry.insert(td.name.clone(), td);
    let mut function = crate::exec::stack::stack_tests::test_function("Make", &[], vec![]);
    function.ret_type = "Entry.Point".into();
    function.method_flags = METHOD_FLAG_SRET;
    function.blocks.push(BasicBlock {
        label: "entry".into(), instructions: vec![], terminator: Terminator::Ret { reg: None },
    });
    (VmContext::with_module(module), function)
}

#[test]
fn erased_struct_result_via_reflection_keeps_entry_identity() {
    let (ctx, function) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let before = ctx.exec().struct_arena_mark();
    let result = invoke_function(&ctx, &function, &[], &[]).unwrap();
    assert_eq!(ctx.exec().struct_arena_mark(), before);
    let Value::BoxedStruct(object) = result else { panic!("missing reflected result") };
    assert!(std::ptr::eq(object.type_desc(), ctx.module().unwrap().type_registry["Entry.Point"].as_ref()));
}

#[test]
fn erased_struct_result_can_be_updated_through_reflection() {
    let (ctx, _) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let base = exec::ops::box_struct_blob(&ctx, "Entry.Point", &[0; 4], &[]).unwrap();
    let Value::BoxedStruct(object) = base else { panic!("missing box") };
    super::accessors::boxed_struct_field_set(&ctx, &base, &object, "X", &Value::I64(42)).unwrap();
    assert_eq!(exec::ops::boxed_struct_field_get(&ctx, &object, "X").unwrap(), Value::I64(42));
}

#[test]
fn erased_struct_result_via_delegate_keeps_caller_identity() {
    let (ctx, function) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let module = ctx.module().unwrap();
    let outcome = exec::indirect_return::invoke(&ctx, module, &function, 0, 1, vec![]).unwrap();
    let ExecOutcome::Returned(Some(Value::BoxedStruct(object))) = outcome else { panic!("missing delegate result") };
    assert!(std::ptr::eq(object.type_desc(), module.type_registry["Entry.Point"].as_ref()));
}

#[test]
fn erased_struct_result_releases_only_its_own_slot_on_every_exit() {
    let (ctx, function) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let module = ctx.module().unwrap();
    let owner = ctx.exec().next_frame_id();
    let outer = exec::ops::structs::struct_alloc_val(&ctx, owner, "Entry.Point", 4);
    let before = ctx.exec().struct_arena_mark();
    for mode in 0..4 {
        let result = exec::indirect_return::with_boxed_return(
            &ctx, module, &function, ctx.exec().next_frame_id(), "test", |slot| match mode {
                0 => Ok(ExecOutcome::Thrown(Value::I64(7))),
                1 => Ok(ExecOutcome::Suspended),
                2 => Err(anyhow::anyhow!("call failed")),
                _ => Ok(ExecOutcome::Returned(Some(slot))),
            },
        );
        assert_eq!(ctx.exec().struct_arena_mark(), before);
        match mode {
            0 => assert!(matches!(result, Ok(ExecOutcome::Thrown(Value::I64(7))))),
            1 => assert!(matches!(result, Ok(ExecOutcome::Suspended))),
            2 => assert_eq!(result.unwrap_err().to_string(), "call failed"),
            _ => assert!(matches!(result, Ok(ExecOutcome::Returned(Some(Value::BoxedStruct(_)))))),
        }
    }
    let Value::StructRef { idx, frame_id } = outer else { panic!("missing outer slot") };
    assert!(exec::ops::structs::box_struct_slot(&ctx, idx, frame_id).is_ok());
}

#[test]
fn erased_struct_result_prefers_the_callers_same_named_declaration() {
    let (ctx, function) = entry_struct_call();
    let (caller, _) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let module = caller.module().unwrap();
    let outcome = exec::indirect_return::invoke(&ctx, module, &function, 0, 1, vec![]).unwrap();
    let ExecOutcome::Returned(Some(Value::BoxedStruct(object))) = outcome else { panic!("missing result") };
    assert!(std::ptr::eq(object.type_desc(), module.type_registry["Entry.Point"].as_ref()));
}

#[test]
fn erased_delegate_reclaims_argument_copies() {
    use crate::zpkg::ir::{BasicBlock, Terminator};
    let (ctx, _) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let module = ctx.module().unwrap();
    let owner = ctx.exec().next_frame_id();
    let boxed = exec::ops::box_struct_blob(&ctx, "Entry.Point", &[42, 0, 0, 0], &[]).unwrap();
    let _root = ctx.heap().pin_all([boxed]);
    let before = ctx.exec().struct_arena_mark();
    let mut function = crate::exec::stack::stack_tests::test_function("Consume", &["Entry.Point"], vec![]);
    function.blocks.push(BasicBlock {
        label: "entry".into(), instructions: vec![], terminator: Terminator::Ret { reg: None },
    });
    for _ in 0..3 {
        let result = exec::indirect_return::invoke(&ctx, module, &function, 0, owner, vec![boxed]).unwrap();
        assert!(matches!(result, ExecOutcome::Returned(None)));
        assert_eq!(ctx.exec().struct_arena_mark(), before);
    }
    function.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
    function.ret_type = "object".into();
    let missing = Value::StructRef { idx: before as u32, frame_id: owner };
    assert!(exec::indirect_return::invoke(&ctx, module, &function, 0, owner, vec![boxed, missing]).is_err());
    assert_eq!(ctx.exec().struct_arena_mark(), before);
    let result = exec::indirect_return::invoke(&ctx, module, &function, 0, owner, vec![boxed]).unwrap();
    let ExecOutcome::Returned(Some(Value::BoxedStruct(copy))) = result else { panic!("missing copy") };
    assert_eq!(exec::ops::boxed_struct_field_get(&ctx, &copy, "X").unwrap(), Value::I64(42));
    assert_eq!(ctx.exec().struct_arena_mark(), before);
}

#[cfg(feature = "interp")]
#[test]
fn erased_await_reclaims_return_copy_even_on_error() {
    let (ctx, _) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let owner = ctx.exec().next_frame_id();
    let outer = exec::ops::structs::struct_alloc_val(&ctx, owner, "Entry.Point", 4);
    let boxed = exec::ops::box_struct_blob(&ctx, "Entry.Point", &[42, 0, 0, 0], &[]).unwrap();
    let _root = ctx.heap().pin_all([boxed]);
    let before = ctx.exec().struct_arena_mark();
    let deliver = |slot: &Value| crate::tasks::async_cont::deliver_sync_await_result(&ctx, slot, ExecOutcome::Returned(Some(boxed)));
    assert!(deliver(&Value::StructRef { idx: 0, frame_id: owner + 1 }).is_err());
    assert!(deliver(&Value::StructRef { idx: before as u32, frame_id: owner }).is_err());
    assert_eq!(ctx.exec().struct_arena_mark(), before);
    let Value::StructRef { idx, frame_id } = deliver(&outer).unwrap() else { panic!("missing slot") };
    assert_eq!((idx, frame_id), (0, owner));
    let Value::BoxedStruct(copy) = exec::ops::structs::box_struct_slot(&ctx, idx, frame_id).unwrap()
        else { panic!("missing copy") };
    assert_eq!(exec::ops::boxed_struct_field_get(&ctx, &copy, "X").unwrap(), Value::I64(42));
    assert_eq!(ctx.exec().struct_arena_mark(), before);
}

#[test]
fn erased_delegate_reclaims_destination_copy() {
    use crate::zpkg::ir::{BasicBlock, Terminator};
    let (ctx, _) = entry_struct_call();
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let module = ctx.module().unwrap();
    let owner = ctx.exec().next_frame_id();
    let outer = exec::ops::structs::struct_alloc_val(&ctx, owner, "Entry.Point", 4);
    let boxed = exec::ops::box_struct_blob(&ctx, "Entry.Point", &[42, 0, 0, 0], &[]).unwrap();
    let _root = ctx.heap().pin_all([boxed]);
    let before = ctx.exec().struct_arena_mark();
    let mut identity = crate::exec::stack::stack_tests::test_function("Identity", &["?"], vec![]);
    identity.ret_type = "object".into();
    identity.blocks.push(BasicBlock {
        label: "entry".into(), instructions: vec![], terminator: Terminator::Ret { reg: Some(0) },
    });
    let result = exec::indirect_return::invoke(&ctx, module, &identity, 0, owner, vec![boxed, outer]).unwrap();
    assert!(matches!(result, ExecOutcome::Returned(None)));
    assert_eq!(ctx.exec().struct_arena_mark(), before);
    let Value::StructRef { idx, frame_id } = outer else { panic!("missing caller slot") };
    let Value::BoxedStruct(object) = exec::ops::structs::box_struct_slot(&ctx, idx, frame_id).unwrap()
        else { panic!("missing box") };
    assert_eq!(exec::ops::boxed_struct_field_get(&ctx, &object, "X").unwrap(), Value::I64(42));
}
