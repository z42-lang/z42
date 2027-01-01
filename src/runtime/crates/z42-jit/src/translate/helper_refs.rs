//! On-demand Cranelift helper `FuncRef` scanning and declaration for JIT
//! function translation.

use cranelift_codegen::ir::FuncRef;
use cranelift_jit::JITModule;
use cranelift_module::Module as CraneliftModule;
use z42_rs::engine::ir::{IrAuxSite, IrBlock, IrException, IrInsn, IrTerm, IrType};

use crate::imports::HelperIds;

pub(super) const F_CONST_I32: u128 = 1 << 0;
pub(super) const F_CONST_I64: u128 = 1 << 1;
pub(super) const F_CONST_F64: u128 = 1 << 2;
pub(super) const F_CONST_BOOL: u128 = 1 << 3;
pub(super) const F_CONST_CHAR: u128 = 1 << 4;
pub(super) const F_CONST_NULL: u128 = 1 << 5;
pub(super) const F_CONST_STR: u128 = 1 << 6;
pub(super) const F_COPY: u128 = 1 << 7;
pub(super) const F_ADD: u128 = 1 << 8;
pub(super) const F_SUB: u128 = 1 << 9;
pub(super) const F_MUL: u128 = 1 << 10;
pub(super) const F_DIV: u128 = 1 << 11;
pub(super) const F_REM: u128 = 1 << 12;
pub(super) const F_EQ: u128 = 1 << 13;
pub(super) const F_NE: u128 = 1 << 14;
pub(super) const F_LT: u128 = 1 << 15;
pub(super) const F_LE: u128 = 1 << 16;
pub(super) const F_GT: u128 = 1 << 17;
pub(super) const F_GE: u128 = 1 << 18;
pub(super) const F_AND: u128 = 1 << 19;
pub(super) const F_OR: u128 = 1 << 20;
pub(super) const F_NOT: u128 = 1 << 21;
pub(super) const F_NEG: u128 = 1 << 22;
pub(super) const F_BIT_AND: u128 = 1 << 23;
pub(super) const F_BIT_OR: u128 = 1 << 24;
pub(super) const F_BIT_XOR: u128 = 1 << 25;
pub(super) const F_BIT_NOT: u128 = 1 << 26;
pub(super) const F_SHL: u128 = 1 << 27;
pub(super) const F_SHR: u128 = 1 << 28;
pub(super) const F_STR_CONCAT: u128 = 1 << 29;
pub(super) const F_TO_STR: u128 = 1 << 30;
pub(super) const F_CALL: u128 = 1 << 31;
pub(super) const F_BUILTIN: u128 = 1 << 32;
pub(super) const F_NATIVE_MODULE: u128 = 1 << 33;
pub(super) const F_ARRAY_NEW: u128 = 1 << 34;
pub(super) const F_ARRAY_NEW_LIT: u128 = 1 << 35;
pub(super) const F_ARRAY_GET: u128 = 1 << 36;
pub(super) const F_ARRAY_SET: u128 = 1 << 37;
pub(super) const F_ARRAY_LEN: u128 = 1 << 38;
pub(super) const F_OBJ_NEW: u128 = 1 << 39;
pub(super) const F_TYPEOF: u128 = 1 << 40;
pub(super) const F_FIELD_GET: u128 = 1 << 41;
pub(super) const F_FIELD_SET: u128 = 1 << 42;
pub(super) const F_VCALL: u128 = 1 << 43;
pub(super) const F_IS_INSTANCE: u128 = 1 << 44;
pub(super) const F_AS_CAST: u128 = 1 << 45;
pub(super) const F_STATIC_GET: u128 = 1 << 46;
pub(super) const F_STATIC_SET: u128 = 1 << 47;
pub(super) const F_STRUCT_ALLOC: u128 = 1 << 48;
pub(super) const F_STRUCT_COPY: u128 = 1 << 49;
pub(super) const F_STRUCT_COPY_DYN: u128 = 1 << 50;
pub(super) const F_STRUCT_GET_PRIM: u128 = 1 << 51;
pub(super) const F_STRUCT_SET_PRIM: u128 = 1 << 52;
pub(super) const F_LOAD_FN: u128 = 1 << 53;
pub(super) const F_MK_CLOS: u128 = 1 << 54;
pub(super) const F_CALL_INDIRECT: u128 = 1 << 55;
pub(super) const F_DEFAULT_OF: u128 = 1 << 56;
pub(super) const F_METHOD_TYPE_ARG: u128 = 1 << 57;
pub(super) const F_LOAD_WITNESS: u128 = 1 << 58;
pub(super) const F_METHOD_STRUCT: u128 = 1 << 59;
pub(super) const F_METHOD_DEFAULT: u128 = 1 << 60;
pub(super) const F_CONVERT: u128 = 1 << 61;
pub(super) const F_GET_BOOL: u128 = 1 << 62;
pub(super) const F_THROW: u128 = 1 << 63;
pub(super) const F_EXCEPTIONS: u128 = 1 << 64;
pub(super) const F_LOAD_LOCAL_ADDR: u128 = 1 << 65;
pub(super) const F_LOAD_ELEM_ADDR: u128 = 1 << 66;
pub(super) const F_LOAD_FIELD_ADDR: u128 = 1 << 67;
pub(super) const F_PIN_PTR: u128 = 1 << 68;
pub(super) const F_UNPIN_PTR: u128 = 1 << 69;

/// Pre-scan opcodes so we only declare helper `FuncRef`s actually reachable in this function,
/// avoiding ~70 unused Cranelift `Signature` heap allocations per compiled function.
pub(super) fn scan_needed_helpers(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    reg_types: &[IrType],
    aux_sites: &[IrAuxSite],
    exceptions: &[IrException],
) -> (u128, bool) {
    let mut need: u128 = 0;
    if !exceptions.is_empty() {
        need |= F_EXCEPTIONS;
    }
    for b in blocks {
        match b.terminator {
            IrTerm::BrCond { cond, .. } => {
                if reg_types.get(cond as usize).copied() != Some(IrType::Bool) {
                    need |= F_GET_BOOL;
                }
            }
            IrTerm::Throw { .. } => need |= F_THROW | F_EXCEPTIONS,
            _ => {}
        }
    }
    let mut has_async_builtin = false;
    for ins in insns {
        if let IrInsn::Builtin { site, .. } = *ins {
            if let Some(IrAuxSite::Builtin { name, .. }) = aux_sites.get(site as usize) {
                let s = unsafe { name.as_str() };
                if matches!(s, "__async_suspend" | "__await_task" | "__sync_await") {
                    has_async_builtin = true;
                }
            }
        }
        need |= match *ins {
            IrInsn::ConstI32 { .. } => F_CONST_I32,
            IrInsn::ConstI64 { .. } => F_CONST_I64,
            IrInsn::ConstF64 { .. } => F_CONST_F64,
            IrInsn::ConstBool { .. } => F_CONST_BOOL,
            IrInsn::ConstChar { .. } => F_CONST_CHAR,
            IrInsn::ConstNull { .. } => F_CONST_NULL,
            IrInsn::ConstStr { .. } => F_CONST_STR,
            IrInsn::Copy { .. } => F_COPY,
            IrInsn::Add { .. } => F_ADD,
            IrInsn::Sub { .. } => F_SUB,
            IrInsn::Mul { .. } => F_MUL,
            IrInsn::Div { .. } => F_DIV,
            IrInsn::Rem { .. } => F_REM,
            IrInsn::Eq { .. } => F_EQ,
            IrInsn::Ne { .. } => F_NE,
            IrInsn::Lt { .. } => F_LT,
            IrInsn::Le { .. } => F_LE,
            IrInsn::Gt { .. } => F_GT,
            IrInsn::Ge { .. } => F_GE,
            IrInsn::And { .. } => F_AND,
            IrInsn::Or { .. } => F_OR,
            IrInsn::Not { .. } => F_NOT,
            IrInsn::Neg { .. } => F_NEG,
            IrInsn::BitAnd { .. } => F_BIT_AND,
            IrInsn::BitOr { .. } => F_BIT_OR,
            IrInsn::BitXor { .. } => F_BIT_XOR,
            IrInsn::BitNot { .. } => F_BIT_NOT,
            IrInsn::Shl { .. } => F_SHL,
            IrInsn::Shr { .. } => F_SHR,
            IrInsn::StrConcat { .. } => F_STR_CONCAT,
            IrInsn::ToStr { .. } => F_TO_STR,
            IrInsn::Call { .. } => F_CALL,
            IrInsn::Builtin { .. } => F_BUILTIN | F_COPY,
            IrInsn::CallNative { .. } => F_NATIVE_MODULE,
            IrInsn::ArrayNew { .. } => F_ARRAY_NEW,
            IrInsn::ArrayNewLit { .. } => F_ARRAY_NEW_LIT,
            IrInsn::ArrayGet { .. } => F_ARRAY_GET,
            IrInsn::ArraySet { .. } => F_ARRAY_SET,
            IrInsn::ArrayLen { .. } => F_ARRAY_LEN,
            IrInsn::ObjNew { .. } => F_OBJ_NEW,
            IrInsn::Typeof { .. } => F_TYPEOF,
            IrInsn::FieldGet { .. } => F_FIELD_GET,
            IrInsn::FieldSet { .. } => F_FIELD_SET,
            IrInsn::VCall { .. } => F_VCALL,
            IrInsn::IsInstance { .. } => F_IS_INSTANCE,
            IrInsn::AsCast { .. } => F_AS_CAST,
            IrInsn::StaticGet { .. } => F_STATIC_GET,
            IrInsn::StaticSet { .. } => F_STATIC_SET,
            IrInsn::StructAlloc { .. } => F_STRUCT_ALLOC,
            IrInsn::StructCopy { .. } => F_STRUCT_COPY,
            IrInsn::StructCopyDynamic { .. } => F_STRUCT_COPY_DYN,
            IrInsn::StructFieldGetPrim { .. } => F_STRUCT_GET_PRIM,
            IrInsn::StructFieldSetPrim { .. } => F_STRUCT_SET_PRIM,
            IrInsn::LoadFn { .. } => F_LOAD_FN,
            IrInsn::MkClos { .. } => F_MK_CLOS,
            IrInsn::CallIndirect { .. } => F_CALL_INDIRECT,
            IrInsn::DefaultOf { .. } => F_DEFAULT_OF,
            IrInsn::MethodTypeArg { .. } => F_METHOD_TYPE_ARG,
            IrInsn::LoadMethodWitness { .. } => F_LOAD_WITNESS,
            IrInsn::MethodStructAlloc { .. } => F_METHOD_STRUCT,
            IrInsn::MethodDefault { .. } => F_METHOD_DEFAULT,
            IrInsn::Convert { .. } => F_CONVERT,
            IrInsn::LoadLocalAddr { .. } => F_LOAD_LOCAL_ADDR,
            IrInsn::LoadElemAddr { .. } => F_LOAD_ELEM_ADDR,
            IrInsn::LoadFieldAddr { .. } => F_LOAD_FIELD_ADDR,
            IrInsn::PinPtr { .. } => F_PIN_PTR,
            IrInsn::UnpinPtr { .. } => F_UNPIN_PTR,
            _ => 0,
        };
    }
    (need, has_async_builtin)
}

pub(super) struct DeclaredHelpers {
    pub(super) hr_check_safepoint_slow: FuncRef,
    pub(super) hr_stack_overflow: FuncRef,
    pub(super) hr_null_locals: Option<FuncRef>,
    pub(super) hr_const_i32: FuncRef,
    pub(super) hr_const_i64: FuncRef,
    pub(super) hr_const_f64: FuncRef,
    pub(super) hr_const_bool: FuncRef,
    pub(super) hr_const_char: FuncRef,
    pub(super) hr_const_null: FuncRef,
    pub(super) hr_const_str: FuncRef,
    pub(super) hr_copy: FuncRef,
    pub(super) hr_add: FuncRef,
    pub(super) hr_sub: FuncRef,
    pub(super) hr_mul: FuncRef,
    pub(super) hr_div: FuncRef,
    pub(super) hr_rem: FuncRef,
    pub(super) hr_eq: FuncRef,
    pub(super) hr_ne: FuncRef,
    pub(super) hr_lt: FuncRef,
    pub(super) hr_le: FuncRef,
    pub(super) hr_gt: FuncRef,
    pub(super) hr_ge: FuncRef,
    pub(super) hr_and: FuncRef,
    pub(super) hr_or: FuncRef,
    pub(super) hr_not: FuncRef,
    pub(super) hr_neg: FuncRef,
    pub(super) hr_bit_and: FuncRef,
    pub(super) hr_bit_or: FuncRef,
    pub(super) hr_bit_xor: FuncRef,
    pub(super) hr_bit_not: FuncRef,
    pub(super) hr_shl: FuncRef,
    pub(super) hr_shr: FuncRef,
    pub(super) hr_eq_str: FuncRef,
    pub(super) hr_str_index_of: FuncRef,
    pub(super) hr_add_str: FuncRef,
    pub(super) hr_to_str_u64: FuncRef,
    pub(super) hr_add_str_u64: FuncRef,
    pub(super) hr_str_concat: FuncRef,
    pub(super) hr_to_str: FuncRef,
    pub(super) hr_call: FuncRef,
    pub(super) hr_call_append: FuncRef,
    pub(super) hr_call_direct: FuncRef,
    pub(super) hr_call_mta: FuncRef,
    pub(super) hr_direct_call_post_cold: FuncRef,
    pub(super) hr_builtin: FuncRef,
    pub(super) hr_capture_direct_suspend: FuncRef,
    pub(super) hr_native_module: FuncRef,
    pub(super) hr_array_new: FuncRef,
    pub(super) hr_array_new_zeroed_fast: FuncRef,
    pub(super) hr_str_from_utf8_fast: FuncRef,
    pub(super) hr_array_new_lit: FuncRef,
    pub(super) hr_array_get: FuncRef,
    pub(super) hr_array_data_opt: FuncRef,
    pub(super) hr_array_ref_data: FuncRef,
    pub(super) hr_array_set: FuncRef,
    pub(super) hr_array_len: FuncRef,
    pub(super) hr_obj_new: FuncRef,
    pub(super) hr_obj_new_ctorless_fast: FuncRef,
    pub(super) hr_obj_new_plain_alloc_fast: FuncRef,
    pub(super) hr_obj_new_direct: FuncRef,
    pub(super) hr_typeof: FuncRef,
    pub(super) hr_field_get: FuncRef,
    pub(super) hr_field_set: FuncRef,
    pub(super) hr_vcall: FuncRef,
    pub(super) hr_vcall_leaf: FuncRef,
    pub(super) hr_vcall_direct: FuncRef,
    pub(super) hr_vcall_mta: FuncRef,
    pub(super) hr_is_instance: FuncRef,
    pub(super) hr_is_instance_ic: FuncRef,
    pub(super) hr_as_cast: FuncRef,
    pub(super) hr_as_cast_ic: FuncRef,
    pub(super) hr_static_get: FuncRef,
    pub(super) hr_static_set: FuncRef,
    pub(super) hr_struct_alloc: FuncRef,
    pub(super) hr_struct_alloc_fast: FuncRef,
    pub(super) hr_struct_copy: FuncRef,
    pub(super) hr_struct_copy_dynamic: FuncRef,
    pub(super) hr_struct_field_get_prim: FuncRef,
    pub(super) hr_struct_field_get_fast: FuncRef,
    pub(super) hr_struct_field_get_scalar: FuncRef,
    pub(super) hr_struct_field_set_prim: FuncRef,
    pub(super) hr_struct_field_set_fast: FuncRef,
    pub(super) hr_struct_field_set_scalar: FuncRef,
    pub(super) hr_load_local_addr: FuncRef,
    pub(super) hr_load_elem_addr: FuncRef,
    pub(super) hr_load_field_addr: FuncRef,
    pub(super) hr_pin_ptr: FuncRef,
    pub(super) hr_unpin_ptr: FuncRef,
    pub(super) hr_get_bool: FuncRef,
    pub(super) hr_throw: FuncRef,
    pub(super) hr_install_catch: FuncRef,
    pub(super) hr_install_local_catch: FuncRef,
    pub(super) hr_match_catch_type: FuncRef,
    pub(super) hr_fatal_pending: FuncRef,
    pub(super) hr_load_fn: FuncRef,
    pub(super) hr_mk_clos: FuncRef,
    pub(super) hr_call_indirect: FuncRef,
    pub(super) hr_default_of: FuncRef,
    pub(super) hr_method_type_arg: FuncRef,
    pub(super) hr_load_method_witness: FuncRef,
    pub(super) hr_method_struct_alloc: FuncRef,
    pub(super) hr_method_default: FuncRef,
    pub(super) hr_convert: FuncRef,
}

impl DeclaredHelpers {
    pub(super) fn declare(
        jit: &mut JITModule,
        cl_func: &mut cranelift_codegen::ir::Function,
        helper_ids: &HelperIds,
        need: u128,
        enable_direct_call_ic: bool,
        need_null_helper: bool,
    ) -> Self {
        // Sentinel placeholder for helpers unreachable in this function (must stay < u32::MAX,
        // which Cranelift reserves as the PackedOption None tag).
        let unused_ref = FuncRef::from_u32(u32::MAX - 1);
        macro_rules! imp {
            ($id:expr) => {
                jit.declare_func_in_func($id, cl_func)
            };
        }
        macro_rules! imp_if {
            ($mask:expr, $id:expr) => {
                if (need & ($mask)) != 0 {
                    jit.declare_func_in_func($id, cl_func)
                } else {
                    unused_ref
                }
            };
        }

        let hr_check_safepoint_slow = imp!(helper_ids.check_safepoint_slow);
        let hr_stack_overflow = imp!(helper_ids.stack_overflow);
        let hr_null_locals = if need_null_helper {
            Some(imp!(helper_ids.null_locals))
        } else {
            None
        };

        Self {
            hr_check_safepoint_slow,
            hr_stack_overflow,
            hr_null_locals,
            hr_const_i32: imp_if!(F_CONST_I32, helper_ids.const_i32),
            hr_const_i64: imp_if!(F_CONST_I64, helper_ids.const_i64),
            hr_const_f64: imp_if!(F_CONST_F64, helper_ids.const_f64),
            hr_const_bool: imp_if!(F_CONST_BOOL, helper_ids.const_bool),
            hr_const_char: imp_if!(F_CONST_CHAR, helper_ids.const_char),
            hr_const_null: imp_if!(F_CONST_NULL, helper_ids.const_null),
            hr_const_str: imp_if!(F_CONST_STR, helper_ids.const_str),
            hr_copy: imp_if!(F_COPY, helper_ids.copy),
            hr_add: imp_if!(F_ADD, helper_ids.arith.add),
            hr_sub: imp_if!(F_SUB, helper_ids.arith.sub),
            hr_mul: imp_if!(F_MUL, helper_ids.arith.mul),
            hr_div: imp_if!(F_DIV, helper_ids.arith.div),
            hr_rem: imp_if!(F_REM, helper_ids.arith.rem),
            hr_eq: imp_if!(F_EQ, helper_ids.arith.eq),
            hr_ne: imp_if!(F_NE, helper_ids.arith.ne),
            hr_lt: imp_if!(F_LT, helper_ids.arith.lt),
            hr_le: imp_if!(F_LE, helper_ids.arith.le),
            hr_gt: imp_if!(F_GT, helper_ids.arith.gt),
            hr_ge: imp_if!(F_GE, helper_ids.arith.ge),
            hr_and: imp_if!(F_AND, helper_ids.arith.and),
            hr_or: imp_if!(F_OR, helper_ids.arith.or),
            hr_not: imp_if!(F_NOT, helper_ids.arith.not),
            hr_neg: imp_if!(F_NEG, helper_ids.arith.neg),
            hr_bit_and: imp_if!(F_BIT_AND, helper_ids.arith.bit_and),
            hr_bit_or: imp_if!(F_BIT_OR, helper_ids.arith.bit_or),
            hr_bit_xor: imp_if!(F_BIT_XOR, helper_ids.arith.bit_xor),
            hr_bit_not: imp_if!(F_BIT_NOT, helper_ids.arith.bit_not),
            hr_shl: imp_if!(F_SHL, helper_ids.arith.shl),
            hr_shr: imp_if!(F_SHR, helper_ids.arith.shr),
            hr_eq_str: imp_if!(F_EQ | F_NE, helper_ids.arith.eq_str),
            hr_str_index_of: imp_if!(F_CALL | F_VCALL, helper_ids.arith.str_index_of),
            hr_add_str: imp_if!(F_ADD, helper_ids.arith.add_str),
            hr_to_str_u64: imp_if!(F_TO_STR, helper_ids.arith.to_str_u64),
            hr_add_str_u64: imp_if!(F_ADD, helper_ids.arith.add_str_u64),
            hr_str_concat: imp_if!(F_STR_CONCAT, helper_ids.str_concat),
            hr_to_str: imp_if!(F_TO_STR, helper_ids.to_str),
            hr_call: imp_if!(F_CALL, helper_ids.call),
            hr_call_append: imp_if!(F_CALL, helper_ids.call_append),
            hr_call_direct: if enable_direct_call_ic {
                imp!(helper_ids.call_direct)
            } else {
                hr_stack_overflow
            },
            hr_call_mta: imp_if!(F_CALL, helper_ids.call_mta),
            hr_direct_call_post_cold: if enable_direct_call_ic {
                imp!(helper_ids.direct_call_post_cold)
            } else {
                hr_stack_overflow
            },
            hr_builtin: imp_if!(F_BUILTIN, helper_ids.builtin),
            hr_capture_direct_suspend: imp_if!(
                F_CALL | F_VCALL | F_CALL_INDIRECT | F_BUILTIN,
                helper_ids.capture_direct_suspend
            ),
            hr_native_module: imp_if!(F_NATIVE_MODULE, helper_ids.native_module),
            hr_array_new: imp_if!(F_ARRAY_NEW, helper_ids.array_new),
            hr_array_new_zeroed_fast: imp_if!(F_ARRAY_NEW, helper_ids.array_new_zeroed_fast),
            hr_str_from_utf8_fast: imp_if!(F_CALL, helper_ids.str_from_utf8_fast),
            hr_array_new_lit: imp_if!(F_ARRAY_NEW_LIT, helper_ids.array_new_lit),
            hr_array_get: imp_if!(F_ARRAY_GET, helper_ids.array_get),
            hr_array_data_opt: imp_if!(F_ARRAY_GET | F_ARRAY_SET, helper_ids.array_data_opt),
            hr_array_ref_data: imp_if!(F_ARRAY_GET, helper_ids.array_ref_data_opt),
            hr_array_set: imp_if!(F_ARRAY_SET, helper_ids.array_set),
            hr_array_len: imp_if!(F_ARRAY_LEN, helper_ids.array_len),
            hr_obj_new: imp_if!(F_OBJ_NEW, helper_ids.obj_new),
            hr_obj_new_ctorless_fast: imp_if!(F_OBJ_NEW, helper_ids.obj_new_ctorless_fast),
            hr_obj_new_plain_alloc_fast: if enable_direct_call_ic && (need & F_OBJ_NEW) != 0 {
                imp!(helper_ids.obj_new_plain_alloc_fast)
            } else {
                hr_stack_overflow
            },
            hr_obj_new_direct: if enable_direct_call_ic && (need & F_OBJ_NEW) != 0 {
                imp!(helper_ids.obj_new_direct)
            } else {
                hr_stack_overflow
            },
            hr_typeof: imp_if!(F_TYPEOF, helper_ids.typeof_op),
            hr_field_get: imp_if!(F_FIELD_GET, helper_ids.field_get),
            hr_field_set: imp_if!(F_FIELD_SET, helper_ids.field_set),
            hr_vcall: imp_if!(F_VCALL, helper_ids.vcall),
            hr_vcall_leaf: imp_if!(F_VCALL, helper_ids.vcall_leaf),
            hr_vcall_direct: if enable_direct_call_ic && (need & F_VCALL) != 0 {
                imp!(helper_ids.vcall_direct)
            } else {
                hr_stack_overflow
            },
            hr_vcall_mta: imp_if!(F_VCALL, helper_ids.vcall_mta),
            hr_is_instance: imp_if!(F_IS_INSTANCE, helper_ids.is_instance),
            hr_is_instance_ic: imp_if!(F_IS_INSTANCE, helper_ids.is_instance_ic),
            hr_as_cast: imp_if!(F_AS_CAST, helper_ids.as_cast),
            hr_as_cast_ic: imp_if!(F_AS_CAST, helper_ids.as_cast_ic),
            hr_static_get: imp_if!(F_STATIC_GET, helper_ids.static_get),
            hr_static_set: imp_if!(F_STATIC_SET, helper_ids.static_set),
            hr_struct_alloc: imp_if!(F_STRUCT_ALLOC, helper_ids.struct_alloc),
            hr_struct_alloc_fast: imp_if!(F_STRUCT_ALLOC, helper_ids.struct_alloc_fast),
            hr_struct_copy: imp_if!(F_STRUCT_COPY, helper_ids.struct_copy),
            hr_struct_copy_dynamic: imp_if!(F_STRUCT_COPY_DYN, helper_ids.struct_copy_dynamic),
            hr_struct_field_get_prim: imp_if!(
                F_STRUCT_GET_PRIM,
                helper_ids.struct_field_get_prim
            ),
            hr_struct_field_get_fast: imp_if!(
                F_STRUCT_GET_PRIM,
                helper_ids.struct_field_get_fast
            ),
            hr_struct_field_get_scalar: imp_if!(
                F_STRUCT_GET_PRIM,
                helper_ids.struct_field_get_scalar
            ),
            hr_struct_field_set_prim: imp_if!(
                F_STRUCT_SET_PRIM,
                helper_ids.struct_field_set_prim
            ),
            hr_struct_field_set_fast: imp_if!(
                F_STRUCT_SET_PRIM,
                helper_ids.struct_field_set_fast
            ),
            hr_struct_field_set_scalar: imp_if!(
                F_STRUCT_SET_PRIM,
                helper_ids.struct_field_set_scalar
            ),
            hr_load_local_addr: imp_if!(F_LOAD_LOCAL_ADDR, helper_ids.load_local_addr),
            hr_load_elem_addr: imp_if!(F_LOAD_ELEM_ADDR, helper_ids.load_elem_addr),
            hr_load_field_addr: imp_if!(F_LOAD_FIELD_ADDR, helper_ids.load_field_addr),
            hr_pin_ptr: imp_if!(F_PIN_PTR, helper_ids.pin_ptr),
            hr_unpin_ptr: imp_if!(F_UNPIN_PTR, helper_ids.unpin_ptr),
            hr_get_bool: imp_if!(F_GET_BOOL, helper_ids.get_bool),
            hr_throw: imp_if!(F_THROW, helper_ids.throw),
            hr_install_catch: imp_if!(F_EXCEPTIONS, helper_ids.install_catch),
            hr_install_local_catch: imp_if!(F_EXCEPTIONS, helper_ids.install_local_catch),
            hr_match_catch_type: imp_if!(F_EXCEPTIONS, helper_ids.match_catch_type),
            hr_fatal_pending: imp_if!(F_EXCEPTIONS, helper_ids.fatal_pending),
            hr_load_fn: imp_if!(F_LOAD_FN, helper_ids.load_fn),
            hr_mk_clos: imp_if!(F_MK_CLOS, helper_ids.mk_clos),
            hr_call_indirect: imp_if!(F_CALL_INDIRECT, helper_ids.call_indirect),
            hr_default_of: imp_if!(F_DEFAULT_OF, helper_ids.default_of),
            hr_method_type_arg: imp_if!(F_METHOD_TYPE_ARG, helper_ids.method_type_arg),
            hr_load_method_witness: imp_if!(F_LOAD_WITNESS, helper_ids.load_method_witness),
            hr_method_struct_alloc: imp_if!(F_METHOD_STRUCT, helper_ids.method_struct_alloc),
            hr_method_default: imp_if!(F_METHOD_DEFAULT, helper_ids.method_default),
            hr_convert: imp_if!(F_CONVERT, helper_ids.convert),
        }
    }
}
