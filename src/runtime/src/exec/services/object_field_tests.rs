//! Unit tests for `ObjectService::field_get` and `ObjectService::field_set`.

use super::*;
use crate::object::{
    FieldAccess, ObjectLayout, TypeDesc, TypeDescCold, Value, STRUCT_LEAF_PRIM, TAG_I32, TAG_STR,
};
use crate::vm::VmContext;
use std::sync::Arc;
use z42_abi::component::{ComponentInterface, ComponentStatus};
use z42_rs::engine::services::ObjectService;
use z42_abi::types::{AbiStr, AbiValue};

fn obj_svc() -> &'static ObjectService {
    unsafe { &*lookup(ObjectService::ID, ObjectService::VERSION).unwrap().cast::<ObjectService>() }
}

fn holder() -> Value {
    let layout = Arc::new(ObjectLayout {
        size: 16,
        field_offsets: Box::new([0, 8]),
        field_sizes: Box::new([4, 8]),
        field_kinds: Box::new([STRUCT_LEAF_PRIM, STRUCT_LEAF_PRIM]),
        ref_cells: Box::new([8]),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: Box::new([
            FieldAccess::prim(0, 4, TAG_I32),
            FieldAccess::ref_word(8, TAG_STR),
        ]),
    });
    let mut field_index = crate::zpkg::NameIndex::new();
    field_index.insert("n".to_string(), 0);
    field_index.insert("s".to_string(), 1);
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "Holder".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            composed_object_layout: Some(layout),
            ..Default::default()
        })),
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    Value::Object(crate::object::ObjRef::leak(crate::object::OwnedObject::new(td, 16)))
}

fn read_n(v: &Value) -> Value {
    match v {
        Value::Object(rc) => rc.borrow().field_value(0),
        _ => unreachable!("holder() creates heap object"),
    }
}

fn field_set(vm: &VmContext, obj: &Value, name: &str, val: Value) -> ComponentStatus {
    unsafe {
        (obj_svc().field_set)(
            (vm as *const VmContext).cast(),
            core::ptr::null(),
            core::ptr::null(),
            val_to_abi(*obj),
            AbiStr::from_str(name),
            val_to_abi(val),
        )
    }
}

#[test]
fn null_into_primitive_field_raises_instead_of_silently_doing_nothing() {
    let vm = VmContext::new();
    let h = holder();
    assert_eq!(field_set(&vm, &h, "n", Value::I64(7)), ComponentStatus::OK);
    assert!(matches!(read_n(&h), Value::I64(7)));

    assert_ne!(field_set(&vm, &h, "n", Value::Null), ComponentStatus::OK);
    assert!(vm.exec().take_exception().is_some());
    assert!(matches!(read_n(&h), Value::I64(7)), "field must keep previous value on error");
}

#[test]
fn null_into_reference_field_stays_legal() {
    let vm = VmContext::new();
    let h = holder();
    assert_eq!(field_set(&vm, &h, "s", Value::Str("hi".into())), ComponentStatus::OK);
    assert_eq!(field_set(&vm, &h, "s", Value::Null), ComponentStatus::OK);
    assert!(vm.exec().take_exception().is_none());
}

#[test]
fn type_mismatch_into_primitive_field_also_raises() {
    let vm = VmContext::new();
    let h = holder();
    assert_ne!(field_set(&vm, &h, "n", Value::Str("not a number".into())), ComponentStatus::OK);
    assert!(vm.exec().take_exception().is_some());
}

#[test]
fn null_receiver_field_get_raises_the_shared_text() {
    let vm = VmContext::new();
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (obj_svc().field_get)(
            (&*vm as *const VmContext).cast(),
            core::ptr::null(),
            core::ptr::null(),
            AbiValue::NULL,
            AbiStr::from_str("n"),
            &mut out,
        )
    };
    assert_ne!(st, ComponentStatus::OK);
    match vm.exec().take_exception() {
        Some(Value::Str(s)) => {
            assert_eq!(&*s, "Std.NullReferenceException: cannot read field `n` of a null reference")
        }
        other => panic!("expected string exception, got {other:?}"),
    }
}
