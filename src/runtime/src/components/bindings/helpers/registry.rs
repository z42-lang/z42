//! Bind VM services to the backend's typed helper contract.
use super::{arith, array, call, closure, control, object, object_field, struct_ops, value, vcall};
use crate::vm::VmContext;
use crate::object::Value;
use z42_jit::client::helpers::{Callbacks, Services};

impl Services for VmContext {
    type TypeKeyCell = crate::object::tokens::TypeKeyCell;
    type TypeArgsInfo = crate::object::TypeArgsInfo;
    type StructTypeCell = crate::object::StructTypeCell;
    type ElemTypeInfo = crate::object::ElemTypeInfo;
    type ObjNewSite = crate::metadata::dispatch::ObjNewSite;
    type FieldIC = crate::metadata::dispatch::FieldIC;
    type VCallIC = crate::metadata::dispatch::VCallIC;

    fn integer(value: i64) -> Value { Value::I64(value) }
    fn float(value: f64) -> Value { Value::F64(value) }
    fn boolean(value: bool) -> Value { Value::Bool(value) }
    fn character(value: char) -> Value { Value::Char(value) }

    const CALLBACKS: Callbacks<Self> = Callbacks {
        jit_const_str: value::jit_const_str,
        jit_str_concat: value::jit_str_concat,
        jit_to_str: value::jit_to_str,
        jit_get_bool: value::jit_get_bool,
        jit_throw: control::jit_throw,
        jit_install_catch: control::jit_install_catch,
        jit_install_local_catch: control::jit_install_local_catch,
        jit_match_catch_type: control::jit_match_catch_type,
        jit_check_safepoint_slow: control::jit_check_safepoint_slow,
        jit_stack_overflow: control::jit_stack_overflow,
        jit_fatal_pending: control::jit_fatal_pending,
        jit_call: call::jit_call,
        jit_call_mta: call::jit_call_mta,
        jit_builtin: z42_jit::client::invoke::jit_builtin,
        jit_native_module: z42_jit::client::invoke::jit_native_module,
        jit_array_new: array::jit_array_new,
        jit_array_new_lit: array::jit_array_new_lit,
        jit_array_get: array::jit_array_get,
        jit_array_data_opt: array::jit_array_data_opt,
        jit_array_ref_data_opt: array::jit_array_ref_data_opt,
        jit_array_set: array::jit_array_set,
        jit_array_len: array::jit_array_len,
        jit_obj_new: object::jit_obj_new,
        jit_typeof: object::jit_typeof,
        jit_default_of: object::jit_default_of,
        jit_method_type_arg: object::jit_method_type_arg,
        jit_load_method_witness: object::jit_load_method_witness,
        jit_method_struct_alloc: struct_ops::jit_method_struct_alloc,
        jit_method_default: object::jit_method_default,
        jit_convert: object::jit_convert,
        jit_field_get: object_field::jit_field_get,
        jit_field_set: object_field::jit_field_set,
        jit_is_instance: object::jit_is_instance,
        jit_as_cast_checked: object::jit_as_cast_checked,
        jit_static_get: object::jit_static_get,
        jit_static_set: object::jit_static_set,
        jit_vcall: vcall::jit_vcall,
        jit_vcall_mta: vcall::jit_vcall_mta,
        jit_load_fn: closure::jit_load_fn,
        jit_mk_clos: closure::jit_mk_clos,
        jit_call_indirect: closure::jit_call_indirect,
        jit_struct_alloc: struct_ops::jit_struct_alloc,
        jit_struct_copy: struct_ops::jit_struct_copy,
        jit_struct_copy_dynamic: struct_ops::jit_struct_copy_dynamic,
        jit_struct_field_get_prim: struct_ops::jit_struct_field_get_prim,
        jit_struct_field_set_prim: struct_ops::jit_struct_field_set_prim,
        jit_add: arith::jit_add,
        jit_sub: arith::jit_sub,
        jit_mul: arith::jit_mul,
        jit_div: arith::jit_div,
        jit_rem: arith::jit_rem,
        jit_eq: arith::jit_eq,
        jit_ne: arith::jit_ne,
        jit_lt: arith::jit_lt,
        jit_le: arith::jit_le,
        jit_gt: arith::jit_gt,
        jit_ge: arith::jit_ge,
        jit_and: arith::jit_and,
        jit_or: arith::jit_or,
        jit_not: arith::jit_not,
        jit_neg: arith::jit_neg,
        jit_bit_and: arith::jit_bit_and,
        jit_bit_or: arith::jit_bit_or,
        jit_bit_xor: arith::jit_bit_xor,
        jit_bit_not: arith::jit_bit_not,
        jit_shl: arith::jit_shl,
        jit_shr: arith::jit_shr,
        jit_eq_str: arith::jit_eq_str,
        jit_add_str: arith::jit_add_str,
        jit_to_str_u64: value::jit_to_str_u64,
        jit_add_str_u64: arith::jit_add_str_u64,
    };
}
