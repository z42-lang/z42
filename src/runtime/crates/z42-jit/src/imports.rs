//! Cranelift helper symbol binding and import signature declarations.
//!
//! The engine combines local helpers with direct service pointers. Each symbol
//! bound to the JIT builder must match its declared Cranelift import signature.

use cranelift_codegen::ir::{types, AbiParam};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module as CraneliftModule};

#[allow(dead_code)]
pub(crate) struct HelperIds {
    // value
    pub const_i32: FuncId,
    pub const_i64: FuncId,
    pub const_f64: FuncId,
    pub const_bool: FuncId,
    pub const_char: FuncId,
    pub const_null: FuncId,
    pub const_str: FuncId,
    pub copy: FuncId,
    pub str_concat: FuncId,
    pub to_str: FuncId,
    pub get_bool: FuncId,
    // control
    pub throw: FuncId,
    pub install_catch: FuncId,
    pub install_local_catch: FuncId,
    pub match_catch_type: FuncId,
    pub check_safepoint_slow: FuncId,
    pub stack_overflow: FuncId,
    pub fatal_pending: FuncId,
    // arith
    pub arith: ArithImports,
    // call
    pub call: FuncId,
    pub call_append: FuncId,
    pub call_direct: FuncId,
    pub call_mta: FuncId,
    pub direct_call_post_cold: FuncId,
    pub null_locals: FuncId,
    pub builtin: FuncId,
    pub capture_direct_suspend: FuncId,
    pub native_module: FuncId,
    // array
    pub array_new: FuncId,
    pub array_new_zeroed_fast: FuncId,
    pub str_from_utf8_fast: FuncId,
    pub array_new_lit: FuncId,
    pub array_get: FuncId,
    pub array_data_opt: FuncId,
    pub array_ref_data_opt: FuncId,
    pub array_set: FuncId,
    pub array_len: FuncId,
    // object
    pub obj_new: FuncId,
    pub obj_new_ctorless_fast: FuncId,
    pub obj_new_plain_alloc_fast: FuncId,
    pub obj_new_direct: FuncId,
    pub typeof_op: FuncId,
    pub field_get: FuncId,
    pub field_set: FuncId,
    pub is_instance: FuncId,
    pub is_instance_ic: FuncId,
    pub as_cast: FuncId,
    pub as_cast_ic: FuncId,
    pub static_get: FuncId,
    pub static_set: FuncId,
    pub default_of: FuncId,
    pub method_type_arg: FuncId,
    pub load_method_witness: FuncId,
    pub method_struct_alloc: FuncId,
    pub method_default: FuncId,
    // vcall
    pub vcall: FuncId,
    pub vcall_leaf: FuncId,
    pub vcall_direct: FuncId,
    pub vcall_mta: FuncId,
    // closure
    pub load_fn: FuncId,
    pub mk_clos: FuncId,
    pub call_indirect: FuncId,
    // convert
    pub convert: FuncId,
    // structs
    pub struct_alloc: FuncId,
    pub struct_alloc_fast: FuncId,
    pub struct_copy: FuncId,
    pub struct_copy_dynamic: FuncId,
    pub struct_field_get_prim: FuncId,
    pub struct_field_get_fast: FuncId,
    pub struct_field_get_scalar: FuncId,
    pub struct_field_set_prim: FuncId,
    pub struct_field_set_fast: FuncId,
    pub struct_field_set_scalar: FuncId,
    pub load_local_addr: FuncId,
    pub load_elem_addr: FuncId,
    pub load_field_addr: FuncId,
    pub pin_ptr: FuncId,
    pub unpin_ptr: FuncId,
}

pub(crate) struct ArithImports {
    pub add: FuncId,
    pub sub: FuncId,
    pub mul: FuncId,
    pub div: FuncId,
    pub rem: FuncId,
    pub eq: FuncId,
    pub ne: FuncId,
    pub lt: FuncId,
    pub le: FuncId,
    pub gt: FuncId,
    pub ge: FuncId,
    pub and: FuncId,
    pub or: FuncId,
    pub not: FuncId,
    pub neg: FuncId,
    pub bit_and: FuncId,
    pub bit_or: FuncId,
    pub bit_xor: FuncId,
    pub bit_not: FuncId,
    pub shl: FuncId,
    pub shr: FuncId,
    pub eq_str: FuncId,
    pub str_index_of: FuncId,
    pub add_str: FuncId,
    pub to_str_u64: FuncId,
    pub add_str_u64: FuncId,
}

/// Bind a slice of [`z42_rs::engine::layout::HelperSymbol`] descriptors into a Cranelift `JITBuilder`.
pub(crate) fn register_symbol_span(builder: &mut JITBuilder, symbols: &[z42_rs::engine::layout::HelperSymbol]) {
    for sym in symbols {
        // SAFETY: entries come from Core's `helper_symbols()` (static UTF-8 names & function pointers).
        if let Some(name) = unsafe { sym.name() } {
            builder.symbol(name, sym.addr.cast::<u8>());
        }
    }
}

/// Declare every runtime helper's Cranelift `Signature` against `jit`.
pub(crate) fn declare_imports(jit: &mut JITModule) -> Result<HelperIds, String> {
    let ptr = jit.target_config().pointer_type();
    let i8t = types::I8;
    let i32t = types::I32;
    let i64t = types::I64;
    let f64t = types::F64;

    macro_rules! decl {
        ($name:expr, [$($p:expr),*], [$($r:expr),*]) => {{
            let mut sig = jit.make_signature();
            $(sig.params.push(AbiParam::new($p));)*
            $(sig.returns.push(AbiParam::new($r));)*
            jit.declare_function($name, Linkage::Import, &sig)
                .map_err(|e| format!("declare {}: {e}", $name))?
        }};
    }

    Ok(HelperIds {
        const_i32: decl!("jit_const_i32", [ptr, ptr, i32t, i32t], []),
        const_i64: decl!("jit_const_i64", [ptr, ptr, i32t, i64t], []),
        const_f64: decl!("jit_const_f64", [ptr, ptr, i32t, f64t], []),
        const_bool: decl!("jit_const_bool", [ptr, ptr, i32t, i8t], []),
        const_char: decl!("jit_const_char", [ptr, ptr, i32t, i32t], []),
        const_null: decl!("jit_const_null", [ptr, ptr, i32t], []),
        const_str: decl!("jit_const_str", [ptr, ptr, i32t, i32t], [i8t]),
        copy: decl!("jit_copy", [ptr, ptr, i32t, i32t], []),
        arith: declare_arith(jit)?,
        str_concat: decl!("jit_str_concat", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        to_str: decl!("jit_to_str", [ptr, ptr, i32t, i32t], [i8t]),
        call: decl!("jit_call", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t], [i8t]),
        call_append: decl!("jit_call_append", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, ptr], [i8t]),
        call_direct: decl!("jit_call_direct", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr], [i8t]),
        call_mta: decl!("jit_call_mta", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, i64t], [i8t]),
        direct_call_post_cold: decl!("jit_direct_call_post_cold", [ptr, ptr, types::I32, ptr, types::I32, ptr, types::I8], [types::I8]),
        null_locals: decl!("jit_null_locals", [ptr, ptr, ptr], []),
        builtin: decl!("jit_builtin", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t], [i8t]),
        capture_direct_suspend: decl!("jit_capture_direct_suspend", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        native_module: decl!("jit_native_module", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, ptr, i64t, i32t], [i8t]),
        array_new: decl!("jit_array_new", [ptr, ptr, i32t, i32t, i8t, ptr, i32t, i8t, ptr, i64t], [i8t]),
        array_new_zeroed_fast: decl!("jit_array_new_zeroed_fast", [ptr, i64t, ptr, i8t, ptr, ptr], [i8t]),
        str_from_utf8_fast: decl!("jit_str_from_utf8_fast", [ptr, i64t, i64t, i64t, ptr], [i8t]),
        array_new_lit: decl!("jit_array_new_lit", [ptr, ptr, i32t, ptr, i64t, ptr], [i8t]),
        array_get: decl!("jit_array_get", [ptr, ptr, i32t, i32t, i32t, i8t], [i8t]),
        array_data_opt: decl!("jit_array_data_opt", [ptr, ptr, i32t, ptr, ptr, ptr], []),
        array_ref_data_opt: decl!("jit_array_ref_data_opt", [ptr, ptr, i32t, ptr, ptr, ptr], []),
        array_set: decl!("jit_array_set", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        array_len: decl!("jit_array_len", [ptr, ptr, i32t, i32t], [i8t]),
        obj_new: decl!("jit_obj_new", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, ptr, i64t, ptr, ptr, i8t], [i8t]),
        obj_new_ctorless_fast: decl!("jit_obj_new_ctorless_fast", [ptr, ptr, ptr], [i8t]),
        obj_new_plain_alloc_fast: decl!("jit_obj_new_plain_alloc_fast", [ptr, ptr, ptr], [i8t]),
        obj_new_direct: decl!("jit_obj_new_direct", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, ptr, i64t, ptr, ptr, i8t, ptr], [i8t]),
        typeof_op: decl!("jit_typeof", [ptr, ptr, i32t, ptr, i64t, ptr, i64t], []),
        field_get: decl!("jit_field_get", [ptr, ptr, i32t, i32t, ptr, i64t, ptr], [i8t]),
        field_set: decl!("jit_field_set", [ptr, ptr, i32t, ptr, i64t, i32t, ptr], [i8t]),
        vcall: decl!("jit_vcall", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t], [i8t]),
        vcall_leaf: decl!("jit_vcall_leaf", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr], [i8t]),
        vcall_direct: decl!("jit_vcall_direct", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, ptr, ptr, ptr], [i8t]),
        vcall_mta: decl!("jit_vcall_mta", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, i64t], [i8t]),
        is_instance: decl!("jit_is_instance", [ptr, ptr, i32t, i32t, ptr, i64t, ptr], []),
        is_instance_ic: decl!("jit_is_instance_ic", [ptr, ptr, i32t, ptr, i64t, ptr, ptr], [i8t]),
        as_cast: decl!("jit_as_cast_checked", [ptr, ptr, i32t, i32t, ptr, i64t, ptr], [i8t]),
        as_cast_ic: decl!("jit_as_cast_ic", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, ptr], [i8t]),
        static_get: decl!("jit_static_get", [ptr, ptr, i32t, i32t, ptr, i64t], [i32t]),
        static_set: decl!("jit_static_set", [ptr, ptr, i32t, i32t, ptr, i64t], [i32t]),
        get_bool: decl!("jit_get_bool", [ptr, ptr, i32t], [i8t]),
        throw: decl!("jit_throw", [ptr, ptr, i32t, i32t], []),
        install_catch: decl!("jit_install_catch", [ptr, ptr, i32t], []),
        install_local_catch: decl!("jit_install_local_catch", [ptr, ptr, i32t], []),
        match_catch_type: decl!("jit_match_catch_type", [ptr, ptr, ptr, i64t, ptr], [i8t]),
        check_safepoint_slow: decl!("jit_check_safepoint_slow", [ptr, ptr, i32t], []),
        stack_overflow: decl!("jit_stack_overflow", [ptr, ptr], []),
        fatal_pending: decl!("jit_fatal_pending", [ptr, ptr], [i8t]),
        load_fn: decl!("jit_load_fn", [ptr, ptr, i32t, ptr, i64t, ptr], [i8t]),
        mk_clos: decl!("jit_mk_clos", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, ptr, i64t], [i8t]),
        call_indirect: decl!("jit_call_indirect", [ptr, ptr, i32t, i32t, ptr, i64t, i32t], [i8t]),
        default_of: decl!("jit_default_of", [ptr, ptr, i32t, i32t], [i8t]),
        method_type_arg: decl!("jit_method_type_arg", [ptr, ptr, i32t, i32t], []),
        load_method_witness: decl!("jit_load_method_witness", [ptr, ptr, i32t, i32t], [i8t]),
        method_struct_alloc: decl!("jit_method_struct_alloc", [ptr, ptr, i32t, i32t], [i8t]),
        method_default: decl!("jit_method_default", [ptr, ptr, i32t, i32t], []),
        convert: decl!("jit_convert", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        struct_alloc: decl!("jit_struct_alloc", [ptr, ptr, i32t, ptr, i64t, i32t, ptr], []),
        struct_alloc_fast: decl!("jit_struct_alloc_fast", [ptr, ptr, i32t, ptr], [i8t]),
        struct_copy: decl!("jit_struct_copy", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        struct_copy_dynamic: decl!("jit_struct_copy_dynamic", [ptr, ptr, i32t, i32t], [i8t]),
        struct_field_get_prim: decl!("jit_struct_field_get_prim", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, i8t, ptr], [i8t]),
        struct_field_get_fast: decl!("jit_struct_field_get_fast", [ptr, ptr, i32t, i32t, i8t, ptr], [i8t]),
        struct_field_get_scalar: decl!("jit_struct_field_get_scalar", [ptr, ptr, i32t, i8t, ptr, ptr], [i8t]),
        struct_field_set_prim: decl!("jit_struct_field_set_prim", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, i8t, ptr, i32t], [i8t]),
        struct_field_set_fast: decl!("jit_struct_field_set_fast", [ptr, ptr, i32t, i32t, i8t, ptr], [i8t]),
        struct_field_set_scalar: decl!("jit_struct_field_set_scalar", [ptr, ptr, i32t, i64t, i8t, ptr], [i8t]),
        load_local_addr: decl!("jit_load_local_addr", [ptr, ptr, i32t, i32t], [i8t]),
        load_elem_addr: decl!("jit_load_elem_addr", [ptr, ptr, i32t, i32t, i32t, i32t], [i8t]),
        load_field_addr: decl!("jit_load_field_addr", [ptr, ptr, i32t, i32t, ptr, i64t, i32t], [i8t]),
        pin_ptr: decl!("jit_pin_ptr", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        unpin_ptr: decl!("jit_unpin_ptr", [ptr, ptr, i32t, i32t], [i8t]),
    })
}

fn declare_arith(jit: &mut JITModule) -> Result<ArithImports, String> {
    let ptr = jit.target_config().pointer_type();
    let i8t = types::I8;
    let i32t = types::I32;
    macro_rules! decl {
        ($name:expr, [$($p:expr),*], [$($r:expr),*]) => {{
            let mut sig = jit.make_signature();
            $(sig.params.push(AbiParam::new($p));)*
            $(sig.returns.push(AbiParam::new($r));)*
            jit.declare_function($name, Linkage::Import, &sig)
                .map_err(|e| format!("declare {}: {e}", $name))?
        }};
    }
    Ok(ArithImports {
        add: decl!("jit_add", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        sub: decl!("jit_sub", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        mul: decl!("jit_mul", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        div: decl!("jit_div", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        rem: decl!("jit_rem", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        eq: decl!("jit_eq", [ptr, ptr, i32t, i32t, i32t], []),
        ne: decl!("jit_ne", [ptr, ptr, i32t, i32t, i32t], []),
        lt: decl!("jit_lt", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        le: decl!("jit_le", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        gt: decl!("jit_gt", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        ge: decl!("jit_ge", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        and: decl!("jit_and", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        or: decl!("jit_or", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        not: decl!("jit_not", [ptr, ptr, i32t, i32t], [i8t]),
        neg: decl!("jit_neg", [ptr, ptr, i32t, i32t], [i8t]),
        bit_and: decl!("jit_bit_and", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        bit_or: decl!("jit_bit_or", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        bit_xor: decl!("jit_bit_xor", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        bit_not: decl!("jit_bit_not", [ptr, ptr, i32t, i32t], [i8t]),
        shl: decl!("jit_shl", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        shr: decl!("jit_shr", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        eq_str: decl!("jit_eq_str", [ptr, ptr, ptr], [i8t]),
        str_index_of: decl!("jit_str_index_of", [ptr, i32t, ptr, i32t], [types::I64]),
        add_str: decl!("jit_add_str", [ptr, ptr, ptr, ptr], [i8t]),
        to_str_u64: decl!("jit_to_str_u64", [ptr, ptr, ptr], [i8t]),
        add_str_u64: decl!("jit_add_str_u64", [ptr, ptr, ptr, ptr, i8t], [i8t]),
    })
}
