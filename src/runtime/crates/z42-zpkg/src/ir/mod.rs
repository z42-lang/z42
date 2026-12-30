//! Decoded instructions, signatures, function bodies and module records.

pub mod reg_type;
mod exec_mode;
pub use exec_mode::ExecMode;

mod module;
mod class;
mod function;
mod insn;
mod instruction;
mod union_layout;

pub use class::{
    AttributeRef, ClassDesc, ConstraintBundle, FieldDesc, FuncSigDescriptor, IfaceMethodSig,
    ObjectLayoutDesc, StructFieldEntry, StructLayoutDesc, CLASS_FLAGS2_HAS_IFACE_SLOTS,
    CLASS_FLAGS2_HAS_STRUCT_FIELD_TABLE, CLASS_FLAGS2_HAS_UNION_LAYOUT, CLASS_FLAG_ABSTRACT,
    CLASS_FLAG_DELEGATE, CLASS_FLAG_ENUM, CLASS_FLAG_HAS_INLINE_STRUCT, CLASS_FLAG_INTERFACE,
    CLASS_FLAG_RECORD, CLASS_FLAG_SEALED, CLASS_FLAG_STRUCT, METHOD_FLAG_ABSTRACT,
    METHOD_FLAG_AGGRESSIVE_INLINING, METHOD_FLAG_NO_INLINING, METHOD_FLAG_NO_OPTIMIZATION,
    METHOD_FLAG_SEALED, METHOD_FLAG_SHARED_FLOAT_STRUCT_EQUALS, METHOD_FLAG_SRET,
    METHOD_FLAG_VIRTUAL,
};
pub use function::{physical_param_count, BasicBlock, ExceptionEntry, Function, FunctionCold};
pub use insn::{
    ArrayNewInsn, ArrayNewLitInsn, AsCastInsn, BuiltinInsn, CallInsn, CallNativeInsn,
    FieldGetInsn, FieldSetInsn, IsInstanceInsn, LoadFieldAddrInsn, LoadFnInsn, MkClosInsn,
    ObjNewInsn, Reg, StaticGetInsn, StaticSetInsn, StructAllocInsn, StructFieldGetInsn,
    StructFieldSetInsn, TypeofInsn, VCallInsn,
};
pub use instruction::{BranchTargets, CmpOp, Instruction, Terminator};
pub use module::Module;
pub use union_layout::{UnionLayoutDesc, UnionLayoutEntry, UnionLayoutNode};

#[cfg(test)]
#[path = "ir_tests.rs"]
mod tests;
