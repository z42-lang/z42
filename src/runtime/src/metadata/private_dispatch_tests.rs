use super::is_allowed_native_mem_builtin;

#[test]
fn native_mem_builtins_match_exact_arities() {
    assert!(is_allowed_native_mem_builtin("__native_read_u32", 2));
    assert!(!is_allowed_native_mem_builtin("__native_read_u32", 1));
    assert!(is_allowed_native_mem_builtin("__native_write_i64", 3));
    assert!(!is_allowed_native_mem_builtin("__native_write_i64", 2));
    assert!(is_allowed_native_mem_builtin("__native_read_struct_into", 3));
    assert!(is_allowed_native_mem_builtin("__native_write_struct", 3));
    assert!(is_allowed_native_mem_builtin("__native_marshal_get_handle", 1));
    assert!(is_allowed_native_mem_builtin("__native_marshal_has_handle", 1));
    assert!(is_allowed_native_mem_builtin("__native_marshal_set_handle", 2));
    assert!(!is_allowed_native_mem_builtin("__native_mem_alloc_zeroed", 1));
    assert!(!is_allowed_native_mem_builtin("__type_get_type", 1));
}
