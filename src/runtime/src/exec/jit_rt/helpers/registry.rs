//! Core-side JIT runtime helper symbol table (`jit_*` → [`z42_abi::layout::HelperSymbol`]).
//!
//! Passed by value as a [`z42_abi::layout::HelperSymbolSpan`] to `z42-jit` on
//! `JitCompilerApi::create` so Cranelift's `JITBuilder` binds every helper
//! directly to its in-process `extern "C"` function pointer without global
//! symbol exports or Rust ABI coupling.

use core::ffi::c_void;
use z42_abi::layout::HelperSymbol;

use super::{arith, array, call, closure, control, object, object_field, struct_ops, value, vcall};

/// Return the full table of runtime helper symbols (`jit_*`) as pure C ABI
/// [`HelperSymbol`] descriptors.
pub(crate) fn helper_symbols() -> Vec<HelperSymbol> {
    let mut out = Vec::with_capacity(80);
    macro_rules! sym {
        ($name:expr, $fn:expr) => {
            out.push(HelperSymbol::new($name, $fn as *const c_void));
        };
    }
    // value
    sym!("jit_const_i32", value::jit_const_i32);
    sym!("jit_const_i64", value::jit_const_i64);
    sym!("jit_const_f64", value::jit_const_f64);
    sym!("jit_const_bool", value::jit_const_bool);
    sym!("jit_const_char", value::jit_const_char);
    sym!("jit_const_null", value::jit_const_null);
    sym!("jit_const_str", value::jit_const_str);
    sym!("jit_copy", value::jit_copy);
    sym!("jit_str_concat", value::jit_str_concat);
    sym!("jit_to_str", value::jit_to_str);
    sym!("jit_get_bool", value::jit_get_bool);
    // control
    sym!("jit_throw", control::jit_throw);
    sym!("jit_install_catch", control::jit_install_catch);
    sym!("jit_install_local_catch", control::jit_install_local_catch);
    sym!("jit_match_catch_type", control::jit_match_catch_type);
    sym!("jit_check_safepoint_slow", control::jit_check_safepoint_slow);
    sym!("jit_stack_overflow", control::jit_stack_overflow);
    sym!("jit_fatal_pending", control::jit_fatal_pending);
    push_helper_symbols_arith(&mut out);
    // call
    sym!("jit_call", call::jit_call);
    sym!("jit_call_mta", call::jit_call_mta);
    sym!("jit_builtin", call::jit_builtin);
    sym!("jit_native_module", call::jit_native_module);
    // array
    sym!("jit_array_new", array::jit_array_new);
    sym!("jit_array_new_lit", array::jit_array_new_lit);
    sym!("jit_array_get", array::jit_array_get);
    sym!("jit_array_data_opt", array::jit_array_data_opt);
    sym!("jit_array_ref_data_opt", array::jit_array_ref_data_opt);
    sym!("jit_array_set", array::jit_array_set);
    sym!("jit_array_len", array::jit_array_len);
    // object
    sym!("jit_obj_new", object::jit_obj_new);
    sym!("jit_typeof", object::jit_typeof);
    sym!("jit_default_of", object::jit_default_of);
    sym!("jit_method_type_arg", object::jit_method_type_arg);
    sym!("jit_load_method_witness", object::jit_load_method_witness);
    sym!("jit_method_struct_alloc", struct_ops::jit_method_struct_alloc);
    sym!("jit_method_default", object::jit_method_default);
    sym!("jit_convert", object::jit_convert);
    sym!("jit_field_get", object_field::jit_field_get);
    sym!("jit_field_set", object_field::jit_field_set);
    sym!("jit_is_instance", object::jit_is_instance);
    sym!("jit_as_cast_checked", object::jit_as_cast_checked);
    sym!("jit_static_get", object::jit_static_get);
    sym!("jit_static_set", object::jit_static_set);
    // vcall
    sym!("jit_vcall", vcall::jit_vcall);
    sym!("jit_vcall_mta", vcall::jit_vcall_mta);
    // closure
    sym!("jit_load_fn", closure::jit_load_fn);
    sym!("jit_mk_clos", closure::jit_mk_clos);
    sym!("jit_call_indirect", closure::jit_call_indirect);
    // struct value-type helpers
    sym!("jit_struct_alloc", struct_ops::jit_struct_alloc);
    sym!("jit_struct_copy", struct_ops::jit_struct_copy);
    sym!("jit_struct_copy_dynamic", struct_ops::jit_struct_copy_dynamic);
    sym!("jit_struct_field_get_prim", struct_ops::jit_struct_field_get_prim);
    sym!("jit_struct_field_set_prim", struct_ops::jit_struct_field_set_prim);
    out
}

fn push_helper_symbols_arith(out: &mut Vec<HelperSymbol>) {
    macro_rules! sym {
        ($name:expr, $fn:expr) => {
            out.push(HelperSymbol::new($name, $fn as *const c_void));
        };
    }
    sym!("jit_add", arith::jit_add);
    sym!("jit_sub", arith::jit_sub);
    sym!("jit_mul", arith::jit_mul);
    sym!("jit_div", arith::jit_div);
    sym!("jit_rem", arith::jit_rem);
    sym!("jit_eq", arith::jit_eq);
    sym!("jit_ne", arith::jit_ne);
    sym!("jit_lt", arith::jit_lt);
    sym!("jit_le", arith::jit_le);
    sym!("jit_gt", arith::jit_gt);
    sym!("jit_ge", arith::jit_ge);
    sym!("jit_and", arith::jit_and);
    sym!("jit_or", arith::jit_or);
    sym!("jit_not", arith::jit_not);
    sym!("jit_neg", arith::jit_neg);
    sym!("jit_bit_and", arith::jit_bit_and);
    sym!("jit_bit_or", arith::jit_bit_or);
    sym!("jit_bit_xor", arith::jit_bit_xor);
    sym!("jit_bit_not", arith::jit_bit_not);
    sym!("jit_shl", arith::jit_shl);
    sym!("jit_shr", arith::jit_shr);
    sym!("jit_eq_str", arith::jit_eq_str);
    sym!("jit_add_str", arith::jit_add_str);
    sym!("jit_to_str_u64", value::jit_to_str_u64);
    sym!("jit_add_str_u64", arith::jit_add_str_u64);
}
