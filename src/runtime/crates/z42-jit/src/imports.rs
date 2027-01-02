//! Cranelift runtime-helper signature declarations for both online `JITModule` (`Linkage::Import`)
//! and offline AOT `ObjectModule` (`Linkage::Local` indirect-call trampolines over `__z42_aot_helpers`).

use cranelift_codegen::ir::{types, AbiParam, InstBuilder, MemFlagsData, Signature};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module as CraneliftModule};

use z42_rs::engine::native::helpers::{HELPER_COUNT, HELPER_NAMES};

pub struct HelperIds {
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
    // structs & ref/pin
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

pub struct ArithImports {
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

/// Build the canonical 98-entry `(symbol_name, Signature)` array in exact [`HELPER_NAMES`] order.
pub fn build_helper_specs<M: CraneliftModule>(
    module: &M,
) -> [(&'static str, Signature); HELPER_COUNT] {
    let ptr = module.target_config().pointer_type();
    let i8t = types::I8;
    let i32t = types::I32;
    let i64t = types::I64;
    let f64t = types::F64;

    macro_rules! spec {
        ($name:expr, [$($p:expr),*], [$($r:expr),*]) => {{
            let mut sig = module.make_signature();
            $(sig.params.push(AbiParam::new($p));)*
            $(sig.returns.push(AbiParam::new($r));)*
            ($name, sig)
        }};
    }

    let specs = [
        // value (0..12)
        spec!("jit_const_i32", [ptr, ptr, i32t, i32t], []),
        spec!("jit_const_i64", [ptr, ptr, i32t, i64t], []),
        spec!("jit_const_f64", [ptr, ptr, i32t, f64t], []),
        spec!("jit_const_bool", [ptr, ptr, i32t, i8t], []),
        spec!("jit_const_char", [ptr, ptr, i32t, i32t], []),
        spec!("jit_const_null", [ptr, ptr, i32t], []),
        spec!("jit_const_str", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_copy", [ptr, ptr, i32t, i32t], []),
        spec!("jit_str_concat", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_to_str", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_to_str_u64", [ptr, ptr, ptr], [i8t]),
        spec!("jit_get_bool", [ptr, ptr, i32t], [i8t]),
        // control (12..19)
        spec!("jit_throw", [ptr, ptr, i32t, i32t], []),
        spec!("jit_install_catch", [ptr, ptr, i32t], []),
        spec!("jit_install_local_catch", [ptr, ptr, i32t], []),
        spec!("jit_match_catch_type", [ptr, ptr, ptr, i64t, ptr], [i8t]),
        spec!("jit_check_safepoint_slow", [ptr, ptr, i32t], []),
        spec!("jit_stack_overflow", [ptr, ptr], []),
        spec!("jit_fatal_pending", [ptr, ptr], [i8t]),
        // arith (19..44)
        spec!("jit_add", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_sub", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_mul", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_div", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_rem", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_eq", [ptr, ptr, i32t, i32t, i32t], []),
        spec!("jit_ne", [ptr, ptr, i32t, i32t, i32t], []),
        spec!("jit_lt", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_le", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_gt", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_ge", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_and", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_or", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_not", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_neg", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_bit_and", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_bit_or", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_bit_xor", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_bit_not", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_shl", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_shr", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_eq_str", [ptr, ptr, ptr], [i8t]),
        spec!("jit_str_index_of", [ptr, i32t, ptr, i32t], [i64t]),
        spec!("jit_add_str", [ptr, ptr, ptr, ptr], [i8t]),
        spec!("jit_add_str_u64", [ptr, ptr, ptr, ptr, i8t], [i8t]),
        // call (44..53)
        spec!("jit_call", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t], [i8t]),
        spec!("jit_call_append", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, ptr], [i8t]),
        spec!("jit_call_direct", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr], [i8t]),
        spec!("jit_call_mta", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, i64t], [i8t]),
        spec!("jit_direct_call_post_cold", [ptr, ptr, i32t, ptr, i32t, ptr, i8t], [i8t]),
        spec!("jit_null_locals", [ptr, ptr, ptr], []),
        spec!("jit_builtin", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t], [i8t]),
        spec!("jit_capture_direct_suspend", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_native_module", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, ptr, i64t, i32t], [i8t]),
        // array (53..62)
        spec!("jit_array_new", [ptr, ptr, i32t, i32t, i8t, ptr, i32t, i8t, ptr, i64t], [i8t]),
        spec!("jit_array_new_zeroed_fast", [ptr, i64t, ptr, i8t, ptr, ptr], [i8t]),
        spec!("jit_str_from_utf8_fast", [ptr, i64t, i64t, i64t, ptr], [i8t]),
        spec!("jit_array_new_lit", [ptr, ptr, i32t, ptr, i64t, ptr], [i8t]),
        spec!("jit_array_get", [ptr, ptr, i32t, i32t, i32t, i8t], [i8t]),
        spec!("jit_array_data_opt", [ptr, ptr, i32t, ptr, ptr, ptr], []),
        spec!("jit_array_ref_data_opt", [ptr, ptr, i32t, ptr, ptr, ptr], []),
        spec!("jit_array_set", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_array_len", [ptr, ptr, i32t, i32t], [i8t]),
        // object (62..81)
        spec!("jit_obj_new", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, ptr, i64t, ptr, ptr, i8t], [i8t]),
        spec!("jit_obj_new_ctorless_fast", [ptr, ptr, ptr], [i8t]),
        spec!("jit_obj_new_plain_alloc_fast", [ptr, ptr, ptr], [i8t]),
        spec!("jit_obj_new_direct", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, ptr, i64t, ptr, ptr, i8t, ptr], [i8t]),
        spec!("jit_typeof", [ptr, ptr, i32t, ptr, i64t, ptr, i64t], []),
        spec!("jit_default_of", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_method_type_arg", [ptr, ptr, i32t, i32t], []),
        spec!("jit_load_method_witness", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_method_struct_alloc", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_method_default", [ptr, ptr, i32t, i32t], []),
        spec!("jit_convert", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_field_get", [ptr, ptr, i32t, i32t, ptr, i64t, ptr], [i8t]),
        spec!("jit_field_set", [ptr, ptr, i32t, ptr, i64t, i32t, ptr], [i8t]),
        spec!("jit_is_instance", [ptr, ptr, i32t, i32t, ptr, i64t, ptr], []),
        spec!("jit_is_instance_ic", [ptr, ptr, i32t, ptr, i64t, ptr, ptr], [i8t]),
        spec!("jit_as_cast_checked", [ptr, ptr, i32t, i32t, ptr, i64t, ptr], [i8t]),
        spec!("jit_as_cast_ic", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, ptr], [i8t]),
        spec!("jit_static_get", [ptr, ptr, i32t, i32t, ptr, i64t], [i32t]),
        spec!("jit_static_set", [ptr, ptr, i32t, i32t, ptr, i64t], [i32t]),
        // vcall (81..85)
        spec!("jit_vcall", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t], [i8t]),
        spec!("jit_vcall_leaf", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr], [i8t]),
        spec!("jit_vcall_direct", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, ptr, ptr, ptr], [i8t]),
        spec!("jit_vcall_mta", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, ptr, i32t, ptr, i64t], [i8t]),
        // closure (85..88)
        spec!("jit_load_fn", [ptr, ptr, i32t, ptr, i64t, ptr], [i8t]),
        spec!("jit_mk_clos", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, ptr, i64t], [i8t]),
        spec!("jit_call_indirect", [ptr, ptr, i32t, i32t, ptr, i64t, i32t], [i8t]),
        // struct & ref/pin (88..103)
        spec!("jit_struct_alloc", [ptr, ptr, i32t, ptr, i64t, i32t, ptr], []),
        spec!("jit_struct_alloc_fast", [ptr, ptr, i32t, ptr], [i8t]),
        spec!("jit_struct_copy", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_struct_copy_dynamic", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_struct_field_get_prim", [ptr, ptr, i32t, i32t, ptr, i64t, ptr, i64t, i8t, ptr], [i8t]),
        spec!("jit_struct_field_get_fast", [ptr, ptr, i32t, i32t, i8t, ptr], [i8t]),
        spec!("jit_struct_field_get_scalar", [ptr, ptr, i32t, i8t, ptr, ptr], [i8t]),
        spec!("jit_struct_field_set_prim", [ptr, ptr, i32t, ptr, i64t, ptr, i64t, i8t, ptr, i32t], [i8t]),
        spec!("jit_struct_field_set_fast", [ptr, ptr, i32t, i32t, i8t, ptr], [i8t]),
        spec!("jit_struct_field_set_scalar", [ptr, ptr, i32t, i64t, i8t, ptr], [i8t]),
        spec!("jit_load_local_addr", [ptr, ptr, i32t, i32t], [i8t]),
        spec!("jit_load_elem_addr", [ptr, ptr, i32t, i32t, i32t, i32t], [i8t]),
        spec!("jit_load_field_addr", [ptr, ptr, i32t, i32t, ptr, i64t, i32t], [i8t]),
        spec!("jit_pin_ptr", [ptr, ptr, i32t, i32t, i32t], [i8t]),
        spec!("jit_unpin_ptr", [ptr, ptr, i32t, i32t], [i8t]),
    ];
    debug_assert!(
        specs.iter().zip(HELPER_NAMES).all(|((n, _), expected)| *n == expected),
        "build_helper_specs out of sync with HELPER_NAMES"
    );
    specs
}

fn ids_from_array(ids: &[FuncId; HELPER_COUNT]) -> HelperIds {
    HelperIds {
        const_i32: ids[0],
        const_i64: ids[1],
        const_f64: ids[2],
        const_bool: ids[3],
        const_char: ids[4],
        const_null: ids[5],
        const_str: ids[6],
        copy: ids[7],
        str_concat: ids[8],
        to_str: ids[9],
        get_bool: ids[11],
        throw: ids[12],
        install_catch: ids[13],
        install_local_catch: ids[14],
        match_catch_type: ids[15],
        check_safepoint_slow: ids[16],
        stack_overflow: ids[17],
        fatal_pending: ids[18],
        arith: ArithImports {
            add: ids[19],
            sub: ids[20],
            mul: ids[21],
            div: ids[22],
            rem: ids[23],
            eq: ids[24],
            ne: ids[25],
            lt: ids[26],
            le: ids[27],
            gt: ids[28],
            ge: ids[29],
            and: ids[30],
            or: ids[31],
            not: ids[32],
            neg: ids[33],
            bit_and: ids[34],
            bit_or: ids[35],
            bit_xor: ids[36],
            bit_not: ids[37],
            shl: ids[38],
            shr: ids[39],
            eq_str: ids[40],
            str_index_of: ids[41],
            add_str: ids[42],
            to_str_u64: ids[10],
            add_str_u64: ids[43],
        },
        call: ids[44],
        call_append: ids[45],
        call_direct: ids[46],
        call_mta: ids[47],
        direct_call_post_cold: ids[48],
        null_locals: ids[49],
        builtin: ids[50],
        capture_direct_suspend: ids[51],
        native_module: ids[52],
        array_new: ids[53],
        array_new_zeroed_fast: ids[54],
        str_from_utf8_fast: ids[55],
        array_new_lit: ids[56],
        array_get: ids[57],
        array_data_opt: ids[58],
        array_ref_data_opt: ids[59],
        array_set: ids[60],
        array_len: ids[61],
        obj_new: ids[62],
        obj_new_ctorless_fast: ids[63],
        obj_new_plain_alloc_fast: ids[64],
        obj_new_direct: ids[65],
        typeof_op: ids[66],
        default_of: ids[67],
        method_type_arg: ids[68],
        load_method_witness: ids[69],
        method_struct_alloc: ids[70],
        method_default: ids[71],
        convert: ids[72],
        field_get: ids[73],
        field_set: ids[74],
        is_instance: ids[75],
        is_instance_ic: ids[76],
        as_cast: ids[77],
        as_cast_ic: ids[78],
        static_get: ids[79],
        static_set: ids[80],
        vcall: ids[81],
        vcall_leaf: ids[82],
        vcall_direct: ids[83],
        vcall_mta: ids[84],
        load_fn: ids[85],
        mk_clos: ids[86],
        call_indirect: ids[87],
        struct_alloc: ids[88],
        struct_alloc_fast: ids[89],
        struct_copy: ids[90],
        struct_copy_dynamic: ids[91],
        struct_field_get_prim: ids[92],
        struct_field_get_fast: ids[93],
        struct_field_get_scalar: ids[94],
        struct_field_set_prim: ids[95],
        struct_field_set_fast: ids[96],
        struct_field_set_scalar: ids[97],
        load_local_addr: ids[98],
        load_elem_addr: ids[99],
        load_field_addr: ids[100],
        pin_ptr: ids[101],
        unpin_ptr: ids[102],
    }
}

/// Declare every runtime helper as `Linkage::Import` (for online `JITModule`).
pub fn declare_imports<M: CraneliftModule>(module: &mut M) -> Result<HelperIds, String> {
    let specs = build_helper_specs(module);
    let mut ids = [FuncId::from_u32(0); HELPER_COUNT];
    for (idx, (name, sig)) in specs.iter().enumerate() {
        ids[idx] = module
            .declare_function(name, Linkage::Import, sig)
            .map_err(|e| format!("declare {name}: {e}"))?;
    }
    Ok(ids_from_array(&ids))
}

/// Declare a `Linkage::Local` writable helper-pointer table (`__z42_aot_helpers`) and emit
/// 98 `Linkage::Local` indirect-call trampoline functions inside `module` (for offline `ObjectModule`),
/// producing an object file with zero undefined external symbols.
pub fn declare_aot_trampolines<M: CraneliftModule>(
    module: &mut M,
    codegen_ctx: &mut Context,
    fb_ctx: &mut FunctionBuilderContext,
) -> Result<(HelperIds, DataId), String> {
    let ptr = module.target_config().pointer_type();
    let ptr_bytes = ptr.bytes() as usize;
    let table_bytes = HELPER_COUNT * ptr_bytes;

    let helpers_data = module
        .declare_data("__z42_aot_helpers", Linkage::Local, true, false)
        .map_err(|e| format!("declare __z42_aot_helpers: {e}"))?;
    let mut desc = DataDescription::new();
    desc.define_zeroinit(table_bytes);
    desc.set_align(ptr_bytes as u64);
    module
        .define_data(helpers_data, &desc)
        .map_err(|e| format!("define __z42_aot_helpers: {e}"))?;

    let specs = build_helper_specs(module);
    let mut ids = [FuncId::from_u32(0); HELPER_COUNT];

    for (idx, (name, sig)) in specs.into_iter().enumerate() {
        let stub_name = format!("__z42_aot_h_{idx}");
        let func_id = module
            .declare_function(&stub_name, Linkage::Local, &sig)
            .map_err(|e| format!("declare {stub_name} ({name}): {e}"))?;

        codegen_ctx.func.signature = sig.clone();
        {
            let gv = module.declare_data_in_func(helpers_data, &mut codegen_ctx.func);
            let mut builder = FunctionBuilder::new(&mut codegen_ctx.func, fb_ctx);
            let blk = builder.create_block();
            builder.append_block_params_for_function_params(blk);
            builder.switch_to_block(blk);
            builder.seal_block(blk);

            let tbl_addr = builder.ins().symbol_value(ptr, gv);
            let byte_offset = (idx * ptr_bytes) as i32;
            let fn_ptr =
                builder
                    .ins()
                    .load(ptr, MemFlagsData::trusted(), tbl_addr, byte_offset);
            let sig_ref = builder.import_signature(sig);
            let args: Vec<cranelift_codegen::ir::Value> =
                builder.block_params(blk).to_vec();
            let call = builder.ins().call_indirect(sig_ref, fn_ptr, &args);
            let results: Vec<cranelift_codegen::ir::Value> =
                builder.inst_results(call).to_vec();
            builder.ins().return_(&results);
            builder.finalize(module.target_config());
        }
        module
            .define_function(func_id, codegen_ctx)
            .map_err(|e| format!("define {stub_name} ({name}): {e}"))?;
        module.clear_context(codegen_ctx);
        ids[idx] = func_id;
    }

    Ok((ids_from_array(&ids), helpers_data))
}

#[cfg(test)]
#[path = "imports_tests.rs"]
mod tests;
