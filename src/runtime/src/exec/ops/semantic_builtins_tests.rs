use super::typed;
use crate::object::Value;

#[test]
fn semantic_builtin_table_owns_expected_compiler_intrinsics() {
    let names: Vec<&str> = typed::DESCS.iter().map(|d| d.name).collect();
    for expected in [
        "__project_interface",
        "__box_prim",
        "__box_struct",
        "__box_imported_struct",
        "__adapt_imported_struct",
        "__struct_field_receiver",
        "__struct_copy_region",
        "__value_type_equals",
        "__struct_hash_code",
        "__struct_eq",
        "__struct_eq_same_type",
        "__async_suspend",
        "__sync_await",
        "__sync_task",
        "__ref_load",
        "__ref_load_struct",
        "__ref_store",
        "__inline_array_get",
        "__inline_array_set",
        "__inline_array_addr",
        "__array_zero",
    ] {
        assert!(
            names.contains(&expected),
            "missing compiler semantic builtin `{expected}` in exec::ops::semantic_builtins"
        );
    }
    assert_eq!(names.len(), 21);
}

#[test]
fn async_suspend_passes_value_through_unchanged() {
    assert_eq!(typed::async_suspend(&Value::I64(42)), Value::I64(42));
    assert_eq!(typed::async_suspend(&Value::Null), Value::Null);
}
