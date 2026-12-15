//! Exhaustive bytecode dispatch. Recursive calls stay outside the large leaf
//! match in debug builds to bound stack use on small host threads.
use z42_zpkg::ir::*;

/// VM representation of scalar bytecode literals.
pub trait Literal {
    fn integer(value: i64) -> Self;
    fn float(value: f64) -> Self;
    fn boolean(value: bool) -> Self;
    fn character(value: char) -> Self;
    fn null() -> Self;
}

pub trait Operations {
    type Output;
    fn const_str(&mut self, dst: Reg, idx: u32) -> Self::Output;
    type Value: Literal;
    fn store(&mut self, dst: Reg, value: Self::Value) -> Self::Output;
    fn copy(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn add(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn sub(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn mul(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn div(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn rem(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn compare(&mut self, dst: Reg, a: Reg, b: Reg, op: CmpOp) -> Self::Output;
    fn and(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn or(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn not(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn neg(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn bit_and(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn bit_or(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn bit_xor(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn bit_not(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn shl(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn shr(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn str_concat(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output;
    fn to_str(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn load_local_addr(&mut self, dst: Reg, slot: Reg) -> Self::Output;
    fn load_elem_addr(&mut self, dst: Reg, arr: Reg, idx: Reg) -> Self::Output;
    fn load_field_addr(&mut self, insn: &LoadFieldAddrInsn) -> Self::Output;
    fn default_of(&mut self, dst: Reg, param_index: u8) -> Self::Output;
    fn method_type_arg(&mut self, dst: Reg, param_index: u8) -> Self::Output;
    fn load_method_witness(&mut self, dst: Reg, slot: u16) -> Self::Output;
    fn method_struct_alloc(&mut self, dst: Reg, param_index: u16) -> Self::Output;
    fn method_default(&mut self, dst: Reg, param_index: u8) -> Self::Output;
    fn convert(&mut self, dst: Reg, src: Reg, to_tag: u8) -> Self::Output;
    fn call(&mut self, insn: &CallInsn) -> Self::Output;
    fn builtin(&mut self, insn: &BuiltinInsn) -> Self::Output;
    fn load_fn(&mut self, insn: &LoadFnInsn) -> Self::Output;
    fn call_indirect(&mut self, dst: Reg, callee: Reg, args: &[Reg]) -> Self::Output;
    fn mk_clos(&mut self, insn: &MkClosInsn) -> Self::Output;
    fn array_new(&mut self, insn: &ArrayNewInsn) -> Self::Output;
    fn array_new_lit(&mut self, insn: &ArrayNewLitInsn) -> Self::Output;
    fn array_get(&mut self, dst: Reg, arr: Reg, idx: Reg) -> Self::Output;
    fn array_set(&mut self, arr: Reg, idx: Reg, val: Reg) -> Self::Output;
    fn array_len(&mut self, dst: Reg, arr: Reg) -> Self::Output;
    fn obj_new(&mut self, insn: &ObjNewInsn) -> Self::Output;
    fn type_of(&mut self, insn: &TypeofInsn) -> Self::Output;
    fn field_get(&mut self, insn: &FieldGetInsn) -> Self::Output;
    fn field_set(&mut self, insn: &FieldSetInsn) -> Self::Output;
    fn vcall(&mut self, insn: &VCallInsn) -> Self::Output;
    fn is_instance(&mut self, insn: &IsInstanceInsn) -> Self::Output;
    fn as_cast(&mut self, insn: &AsCastInsn) -> Self::Output;
    fn static_get(&mut self, insn: &StaticGetInsn) -> Self::Output;
    fn static_set(&mut self, insn: &StaticSetInsn) -> Self::Output;
    fn module_call(&mut self, insn: &CallNativeInsn) -> Self::Output;
    fn call_native(&mut self, insn: &CallNativeInsn) -> Self::Output;
    fn call_native_vtable(&mut self, vtable_slot: u16) -> Self::Output;
    fn pin_ptr(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn unpin_ptr(&mut self, pinned: Reg) -> Self::Output;
    fn struct_alloc(&mut self, insn: &StructAllocInsn) -> Self::Output;
    fn struct_copy(&mut self, dst: Reg, src: Reg, size: u32) -> Self::Output;
    fn struct_copy_dynamic(&mut self, dst: Reg, src: Reg) -> Self::Output;
    fn struct_field_get_prim(&mut self, insn: &StructFieldGetInsn) -> Self::Output;
    fn struct_field_set_prim(&mut self, insn: &StructFieldSetInsn) -> Self::Output;
}

#[cfg(debug_assertions)]
#[inline(always)]
pub fn execute<H: Operations>(host: &mut H, instruction: &Instruction) -> H::Output {
    match instruction {
        Instruction::Call(insn) => host.call(insn),
        Instruction::Builtin(insn) => host.builtin(insn),
        Instruction::CallIndirect { dst, callee, args } => host.call_indirect(*dst, *callee, args),
        Instruction::ObjNew(insn) => host.obj_new(insn),
        Instruction::VCall(insn) => host.vcall(insn),
        _ => execute_all(host, instruction),
    }
}

#[cfg_attr(debug_assertions, inline(never))]
#[cfg_attr(not(debug_assertions), inline(always))]
pub fn execute_all<H: Operations>(host: &mut H, instruction: &Instruction) -> H::Output {
    match instruction {
        Instruction::ConstStr { dst, idx } => host.const_str(*dst, *idx),
        Instruction::ConstI32 { dst, val } => host.store(*dst, H::Value::integer(i64::from(*val))),
        Instruction::ConstI64 { dst, val } => host.store(*dst, H::Value::integer(*val)),
        Instruction::ConstF64 { dst, val } => host.store(*dst, H::Value::float(*val)),
        Instruction::ConstBool { dst, val } => host.store(*dst, H::Value::boolean(*val)),
        Instruction::ConstChar { dst, val } => host.store(*dst, H::Value::character(*val)),
        Instruction::ConstNull { dst } => host.store(*dst, H::Value::null()),
        Instruction::Copy { dst, src } => host.copy(*dst, *src),
        Instruction::Add { dst, a, b } => host.add(*dst, *a, *b),
        Instruction::Sub { dst, a, b } => host.sub(*dst, *a, *b),
        Instruction::Mul { dst, a, b } => host.mul(*dst, *a, *b),
        Instruction::Div { dst, a, b } => host.div(*dst, *a, *b),
        Instruction::Rem { dst, a, b } => host.rem(*dst, *a, *b),
        Instruction::Eq { dst, a, b } => host.compare(*dst, *a, *b, CmpOp::Eq),
        Instruction::Ne { dst, a, b } => host.compare(*dst, *a, *b, CmpOp::Ne),
        Instruction::Lt { dst, a, b } => host.compare(*dst, *a, *b, CmpOp::Lt),
        Instruction::Le { dst, a, b } => host.compare(*dst, *a, *b, CmpOp::Le),
        Instruction::Gt { dst, a, b } => host.compare(*dst, *a, *b, CmpOp::Gt),
        Instruction::Ge { dst, a, b } => host.compare(*dst, *a, *b, CmpOp::Ge),
        Instruction::And { dst, a, b } => host.and(*dst, *a, *b),
        Instruction::Or { dst, a, b } => host.or(*dst, *a, *b),
        Instruction::Not { dst, src } => host.not(*dst, *src),
        Instruction::Neg { dst, src } => host.neg(*dst, *src),
        Instruction::BitAnd { dst, a, b } => host.bit_and(*dst, *a, *b),
        Instruction::BitOr { dst, a, b } => host.bit_or(*dst, *a, *b),
        Instruction::BitXor { dst, a, b } => host.bit_xor(*dst, *a, *b),
        Instruction::BitNot { dst, src } => host.bit_not(*dst, *src),
        Instruction::Shl { dst, a, b } => host.shl(*dst, *a, *b),
        Instruction::Shr { dst, a, b } => host.shr(*dst, *a, *b),
        Instruction::StrConcat { dst, a, b } => host.str_concat(*dst, *a, *b),
        Instruction::ToStr { dst, src } => host.to_str(*dst, *src),
        Instruction::LoadLocalAddr { dst, slot } => host.load_local_addr(*dst, *slot),
        Instruction::LoadElemAddr { dst, arr, idx } => host.load_elem_addr(*dst, *arr, *idx),
        Instruction::LoadFieldAddr(insn) => host.load_field_addr(insn),
        Instruction::DefaultOf { dst, param_index } => host.default_of(*dst, *param_index),
        Instruction::MethodTypeArg { dst, param_index } => host.method_type_arg(*dst, *param_index),
        Instruction::LoadMethodWitness { dst, slot } => host.load_method_witness(*dst, *slot),
        Instruction::MethodStructAlloc { dst, param_index } => host.method_struct_alloc(*dst, *param_index),
        Instruction::MethodDefault { dst, param_index } => host.method_default(*dst, *param_index),
        Instruction::Convert { dst, src, to_tag } => host.convert(*dst, *src, *to_tag),
        Instruction::LoadFn(insn) => host.load_fn(insn),
        Instruction::MkClos(insn) => host.mk_clos(insn),
        Instruction::ArrayNew(insn) => host.array_new(insn),
        Instruction::ArrayNewLit(insn) => host.array_new_lit(insn),
        Instruction::ArrayGet { dst, arr, idx } => host.array_get(*dst, *arr, *idx),
        Instruction::ArraySet { arr, idx, val } => host.array_set(*arr, *idx, *val),
        Instruction::ArrayLen { dst, arr } => host.array_len(*dst, *arr),
        Instruction::Typeof(insn) => host.type_of(insn),
        Instruction::FieldGet(insn) => host.field_get(insn),
        Instruction::FieldSet(insn) => host.field_set(insn),
        Instruction::IsInstance(insn) => host.is_instance(insn),
        Instruction::AsCast(insn) => host.as_cast(insn),
        Instruction::StaticGet(insn) => host.static_get(insn),
        Instruction::StaticSet(insn) => host.static_set(insn),
        // Qualified modules (including static Wasm providers) are independent of FFI.
        Instruction::CallNative(insn) if insn.type_name.is_empty() => host.module_call(insn),
        Instruction::CallNative(insn) => host.call_native(insn),
        Instruction::CallNativeVtable { vtable_slot, .. } => host.call_native_vtable(*vtable_slot),
        Instruction::PinPtr { dst, src } => host.pin_ptr(*dst, *src),
        Instruction::UnpinPtr { pinned } => host.unpin_ptr(*pinned),
        Instruction::StructAlloc(insn) => host.struct_alloc(insn),
        Instruction::StructCopy { dst, src, size } => host.struct_copy(*dst, *src, *size),
        Instruction::StructCopyDynamic { dst, src } => host.struct_copy_dynamic(*dst, *src),
        Instruction::StructFieldGetPrim(insn) => host.struct_field_get_prim(insn),
        Instruction::StructFieldSetPrim(insn) => host.struct_field_set_prim(insn),
        Instruction::Call(insn) => host.call(insn),
        Instruction::Builtin(insn) => host.builtin(insn),
        Instruction::CallIndirect { dst, callee, args } => host.call_indirect(*dst, *callee, args),
        Instruction::ObjNew(insn) => host.obj_new(insn),
        Instruction::VCall(insn) => host.vcall(insn),
    }
}

// Release keeps the entire opcode set in one jump table.
#[cfg(not(debug_assertions))]
pub use execute_all as execute;
