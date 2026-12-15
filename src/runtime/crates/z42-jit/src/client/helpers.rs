//! The native code helper ABI. The compiler only receives the instantiated
//! C entry points. The VM supplies typed Rust services at link time.
use super::frame::{Host, JitFrame};
use z42_abi::jit::JitSymbol;
use std::ffi::c_void;

pub trait Services: Host + Sized {
    type TypeKeyCell;
    type TypeArgsInfo;
    type StructTypeCell;
    type ElemTypeInfo;
    type ObjNewSite;
    type FieldIC;
    type VCallIC;

    fn integer(value: i64) -> Self::Value;
    fn float(value: f64) -> Self::Value;
    fn boolean(value: bool) -> Self::Value;
    fn character(value: char) -> Self::Value;
    const CALLBACKS: Callbacks<Self>;
}

// A single declaration defines the Rust service type, the entry ABI and
// its symbol. Changing any argument requires updating the host binding.
macro_rules! helpers {
    ($host:ident; $($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)+) => {
        pub struct Callbacks<$host: Services> {
            $(pub $name: unsafe fn($($ty),*) $(-> $ret)?,)+
        }

        $(unsafe extern "C" fn $name<$host: Services>($($arg: $ty),*) $(-> $ret)? {
            // SAFETY: generated callers supply the live VM, its frame, and
            // site operands valid for the duration of this call.
            unsafe { ($host::CALLBACKS.$name)($($arg),*) }
        })+

        pub fn symbols<$host: Services>() -> Vec<JitSymbol> {
            vec![
                JitSymbol::new("jit_const_i32", jit_const_i32::<$host> as *const c_void),
                JitSymbol::new("jit_const_i64", jit_const_i64::<$host> as *const c_void),
                JitSymbol::new("jit_const_f64", jit_const_f64::<$host> as *const c_void),
                JitSymbol::new("jit_const_bool", jit_const_bool::<$host> as *const c_void),
                JitSymbol::new("jit_const_char", jit_const_char::<$host> as *const c_void),
                JitSymbol::new("jit_const_null", jit_const_null::<$host> as *const c_void),
                JitSymbol::new("jit_copy", jit_copy::<$host> as *const c_void),
                $(JitSymbol::new(stringify!($name), $name::<$host> as *const c_void),)+
            ]
        }
    };
}

helpers! { H;
    jit_const_str(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, idx: u32) -> u8;
    jit_str_concat(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_to_str(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32) -> u8;
    jit_get_bool(frame: *mut JitFrame<'_, H>, ctx: *const H, reg: u32) -> u8;
    jit_throw(frame: *mut JitFrame<'_, H>, ctx: *const H, reg: u32, throw_offset: u32);
    jit_install_catch(frame: *mut JitFrame<'_, H>, ctx: *const H, catch_reg: u32);
    jit_install_local_catch(frame: *mut JitFrame<'_, H>, ctx: *const H, catch_reg: u32);
    jit_match_catch_type(frame: *mut JitFrame<'_, H>, ctx: *const H, target_ptr: *const u8, target_len: i64, key: *const H::TypeKeyCell) -> i8;
    jit_check_safepoint_slow(_frame: *mut JitFrame<'_, H>, ctx: *const H);
    jit_stack_overflow(_frame: *mut JitFrame<'_, H>, ctx: *const H);
    jit_fatal_pending(_frame: *mut JitFrame<'_, H>, ctx: *const H) -> i8;
    jit_call(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, method_id: u32, fn_name_ptr: *const u8, fn_name_len: usize, args_ptr: *const u32, argc: usize, ic_ptr: *const std::sync::atomic::AtomicU32, caller_offset: u32) -> u8;
    jit_call_mta(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, method_id: u32, fn_name_ptr: *const u8, fn_name_len: usize, args_ptr: *const u32, argc: usize, ic_ptr: *const std::sync::atomic::AtomicU32, caller_offset: u32, mta_ptr: *const String, mta_len: usize) -> u8;
    jit_builtin(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, builtin_id: u32, name_ptr: *const u8, name_len: usize, args_ptr: *const u32, argc: usize) -> u8;
    jit_native_module(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, module_ptr: *const u8, module_len: usize, name_ptr: *const u8, name_len: usize, args_ptr: *const u32, argc: usize) -> u8;
    jit_array_new(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, size: u32, elem_tag: u8, et: *const H::ElemTypeInfo, tp_index: i32, tp_kind: u8, owner_ptr: *const u8, owner_len: usize) -> u8;
    jit_array_new_lit(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, elems_ptr: *const u32, elem_cnt: usize, et: *const H::ElemTypeInfo) -> u8;
    jit_array_get(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, arr: u32, idx: u32, erased: u8) -> u8;
    jit_array_data_opt(frame: *mut JitFrame<'_, H>, _ctx: *const H, arr: u32, out_ptr: *mut *const H::Value, out_len: *mut i64, out_width: *mut i64);
    jit_array_ref_data_opt(frame: *mut JitFrame<'_, H>, _ctx: *const H, arr: u32, out_ptr: *mut *const u8, out_len: *mut i64, out_stride: *mut i64);
    jit_array_set(frame: *mut JitFrame<'_, H>, ctx: *const H, arr: u32, idx: u32, val: u32) -> u8;
    jit_array_len(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, arr: u32) -> u8;
    jit_obj_new(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, cls_name_ptr: *const u8, cls_name_len: usize, ctor_name_ptr: *const u8, ctor_name_len: usize, args_ptr: *const u32, argc: usize, type_args: *const H::TypeArgsInfo, site_ptr: *const H::ObjNewSite, ctor_known: u8) -> u8;
    jit_typeof(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, type_name_ptr: *const u8, type_name_len: usize, type_args_ptr: *const String, type_args_count: usize);
    jit_default_of(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, param_index: u32) -> u8;
    jit_method_type_arg(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, param_index: u32);
    jit_load_method_witness(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, slot: u32) -> u8;
    jit_method_struct_alloc(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, param_index: u32) -> u8;
    jit_method_default(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, param_index: u32);
    jit_convert(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32, to_tag: u32) -> u8;
    jit_field_get(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, obj: u32, field_name_ptr: *const u8, field_name_len: usize, ic_ptr: *const H::FieldIC) -> u8;
    jit_field_set(frame: *mut JitFrame<'_, H>, ctx: *const H, obj: u32, field_name_ptr: *const u8, field_name_len: usize, val: u32, ic_ptr: *const H::FieldIC) -> u8;
    jit_is_instance(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, obj: u32, cls_ptr: *const u8, cls_len: usize, key: *const H::TypeKeyCell);
    jit_as_cast_checked(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, obj: u32, cls_ptr: *const u8, cls_len: usize, key: *const H::TypeKeyCell) -> u8;
    jit_static_get(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, field_id: u32, field_ptr: *const u8, field_len: usize) -> i32;
    jit_static_set(frame: *mut JitFrame<'_, H>, ctx: *const H, field_id: u32, val: u32, field_ptr: *const u8, field_len: usize) -> i32;
    jit_vcall(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, obj: u32, method_ptr: *const u8, method_len: usize, args_ptr: *const u32, argc: usize, ic_ptr: *const H::VCallIC, caller_offset: u32) -> u8;
    jit_vcall_mta(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, obj: u32, method_ptr: *const u8, method_len: usize, args_ptr: *const u32, argc: usize, ic_ptr: *const H::VCallIC, caller_offset: u32, mta_ptr: *const String, mta_len: usize) -> u8;
    jit_load_fn(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, name_ptr: *const u8, name_len: usize, tok: *const std::sync::atomic::AtomicU32) -> u8;
    jit_mk_clos(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, baked: u32, name_ptr: *const u8, name_len: usize, tok: *const std::sync::atomic::AtomicU32, caps_ptr: *const u32, caps_len: usize) -> u8;
    jit_call_indirect(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, callee: u32, args_ptr: *const u32, args_len: usize, caller_offset: u32) -> u8;
    jit_struct_alloc(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, type_ptr: *const u8, type_len: usize, size: u32, site: *const H::StructTypeCell);
    jit_struct_copy(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32, size: u32) -> u8;
    jit_struct_copy_dynamic(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32) -> u8;
    jit_struct_field_get_prim(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, base: u32, root_ptr: *const u8, root_len: u64, path_ptr: *const u16, path_len: u64, kind: u8) -> u8;
    jit_struct_field_set_prim(frame: *mut JitFrame<'_, H>, ctx: *const H, base: u32, root_ptr: *const u8, root_len: u64, path_ptr: *const u16, path_len: u64, kind: u8, val: u32) -> u8;
    jit_add(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_sub(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_mul(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_div(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_rem(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_eq(frame: *mut JitFrame<'_, H>, _ctx: *const H, dst: u32, a: u32, b: u32);
    jit_ne(frame: *mut JitFrame<'_, H>, _ctx: *const H, dst: u32, a: u32, b: u32);
    jit_lt(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_le(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_gt(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_ge(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_and(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_or(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_not(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32) -> u8;
    jit_neg(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32) -> u8;
    jit_bit_and(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_bit_or(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_bit_xor(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_bit_not(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, src: u32) -> u8;
    jit_shl(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_shr(frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, a: u32, b: u32) -> u8;
    jit_eq_str(pa: *const H::Value, pb: *const H::Value) -> u8;
    jit_add_str(ctx: *const H, pa: *const H::Value, pb: *const H::Value, pdst: *mut H::Value) -> u8;
    jit_to_str_u64(ctx: *const H, psrc: *const H::Value, pdst: *mut H::Value) -> u8;
    jit_add_str_u64(ctx: *const H, pu64: *const H::Value, pstr: *const H::Value, pdst: *mut H::Value, u64_first: u8) -> u8;
}

// SAFETY for the leaf entries below: the caller owns the active frame
// and passes validated register indices. Source and destination may alias.
unsafe extern "C" fn jit_const_i32<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32, val: i32,
) {
    (&mut (*frame).regs)[dst as usize] = H::integer(val as i64);
}

unsafe extern "C" fn jit_const_i64<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32, val: i64,
) {
    (&mut (*frame).regs)[dst as usize] = H::integer(val);
}

unsafe extern "C" fn jit_const_f64<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32, val: f64,
) {
    (&mut (*frame).regs)[dst as usize] = H::float(val);
}

unsafe extern "C" fn jit_const_bool<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32, val: u8,
) {
    (&mut (*frame).regs)[dst as usize] = H::boolean(val != 0);
}

unsafe extern "C" fn jit_const_char<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32, val: i32,
) {
    (&mut (*frame).regs)[dst as usize] = H::character(char::from_u32(val as u32).unwrap_or('\0'));
}

unsafe extern "C" fn jit_const_null<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32,
) {
    (&mut (*frame).regs)[dst as usize] = H::null();
}

unsafe extern "C" fn jit_copy<H: Services>(
    frame: *mut JitFrame<'_, H>, _ctx: *const H,
    dst: u32, src: u32,
) {
    let v = (&(*frame).regs)[src as usize];
    (&mut (*frame).regs)[dst as usize] = v;
}
