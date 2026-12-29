use super::{is_allowed_native_mem_builtin, is_allowed_private_array_elem, is_host_stdlib_symbol};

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

#[test]
fn private_array_elem_allows_only_empty_or_scalars() {
    assert!(is_allowed_private_array_elem(""));
    assert!(is_allowed_private_array_elem("int"));
    assert!(is_allowed_private_array_elem("Std.Int64"));
    assert!(is_allowed_private_array_elem("string"));
    assert!(!is_allowed_private_array_elem("Demo.HostType"));
    assert!(!is_allowed_private_array_elem("object"));
}

#[test]
fn host_stdlib_symbol_admits_unshadowed_std_only() {
    let module = crate::metadata::Module::new(
        crate::zpkg::image::ModuleData {
            name: "plugin".to_string(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index: rustc_hash::FxHashMap::default(),
        },
        Vec::new(),
        Default::default(),
    );
    assert!(is_host_stdlib_symbol(&module, "Std.Math.Abs$1$int"));
    assert!(is_host_stdlib_symbol(&module, "Std.Collections.List<int>"));
    assert!(is_host_stdlib_symbol(&module, "Std.String.Empty"));
    assert!(!is_host_stdlib_symbol(&module, "Demo.HostClass"));
    assert!(!is_host_stdlib_symbol(&module, "HostHelper.Run$0"));
}
