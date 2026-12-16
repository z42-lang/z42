//! Per-function prescans: 2B cache participation + 2C promotable-reg residency.

use super::*;
use z42_abi::ir::{IrBlock, IrInsn, IrType, IrTerm};

/// Does this instruction participate in the block-local integer-scalar cache?
pub(super) fn instr_uses_int_cache(rt: &[IrType], instr: &IrInsn) -> bool {
    match *instr {
        IrInsn::Add { dst, a, b }
        | IrInsn::Sub { dst, a, b }
        | IrInsn::Mul { dst, a, b }
        | IrInsn::BitAnd { dst, a, b }
        | IrInsn::BitOr { dst, a, b }
        | IrInsn::BitXor { dst, a, b }
        | IrInsn::Shl { dst, a, b }
        | IrInsn::Shr { dst, a, b } => is_int_typed(rt, dst, a, b),

        IrInsn::Eq { a, b, .. }
        | IrInsn::Ne { a, b, .. }
        | IrInsn::Lt { a, b, .. }
        | IrInsn::Le { a, b, .. }
        | IrInsn::Gt { a, b, .. }
        | IrInsn::Ge { a, b, .. } => is_int_cmp(rt, a, b),

        IrInsn::Neg { dst, src } | IrInsn::BitNot { dst, src } => {
            is_int_typed_unary(rt, dst, src)
        }

        IrInsn::Convert { src, to_tag, .. } => {
            let src_ty = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
            (src_ty.is_integer() || src_ty == IrType::F64) && (0x02..=0x09).contains(&to_tag)
        }

        IrInsn::Copy { dst, src } => {
            let dt = rt.get(dst as usize).copied().unwrap_or(IrType::Unknown);
            let st = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
            dt.is_integer() && st.is_integer()
        }

        _ => false,
    }
}

/// Compute which integer / F64 registers can be promoted to Cranelift `Variable`s.
/// Async suspend points (`__async_suspend` slow path and `__await_task`) materialize
/// promoted registers into `frame.regs` before continuation capture.
pub(super) fn compute_promotable_regs(
    rt: &[IrType],
    max_reg: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    enable: bool,
) -> Vec<bool> {
    let n = rt.len().max(max_reg + 1);
    let mut ok = vec![false; n];
    if !enable {
        return ok;
    }
    for r in 0..n {
        let t = rt.get(r).copied().unwrap_or(IrType::Unknown);
        ok[r] = t.is_integer() || t == IrType::F64;
    }
    let mut disq: Vec<u32> = Vec::new();
    use IrInsn as I;
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        for instr in &insns[start..end] {
            match *instr {
                I::ConstI32 { .. } | I::ConstI64 { .. } | I::ConstF64 { .. } => {}
                I::Add { dst, a, b } | I::Sub { dst, a, b } | I::Mul { dst, a, b } => {
                    if !(is_int_typed(rt, dst, a, b) || is_f64_typed(rt, dst, a, b)) {
                        disq.push(dst);
                        disq.push(a);
                        disq.push(b);
                    }
                }
                I::BitAnd { dst, a, b }
                | I::BitOr { dst, a, b }
                | I::BitXor { dst, a, b }
                | I::Shl { dst, a, b }
                | I::Shr { dst, a, b } => {
                    if !is_int_typed(rt, dst, a, b) {
                        disq.push(dst);
                        disq.push(a);
                        disq.push(b);
                    }
                }
                I::Div { dst, a, b } => {
                    if !is_f64_typed(rt, dst, a, b) {
                        disq.push(dst);
                        disq.push(a);
                        disq.push(b);
                    }
                }
                I::Neg { dst, src } => {
                    if !(is_int_typed_unary(rt, dst, src) || is_f64_typed_unary(rt, dst, src)) {
                        disq.push(dst);
                        disq.push(src);
                    }
                }
                I::BitNot { dst, src } => {
                    if !is_int_typed_unary(rt, dst, src) {
                        disq.push(dst);
                        disq.push(src);
                    }
                }
                I::Eq { a, b, .. }
                | I::Ne { a, b, .. }
                | I::Lt { a, b, .. }
                | I::Le { a, b, .. }
                | I::Gt { a, b, .. }
                | I::Ge { a, b, .. } => {
                    if !(is_int_cmp(rt, a, b) || is_f64_cmp(rt, a, b)) {
                        disq.push(a);
                        disq.push(b);
                    }
                }
                I::Convert { dst, src, to_tag } => {
                    let src_ty = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
                    let to_int = (0x02..=0x09).contains(&to_tag);
                    if src_ty.is_integer() && to_int {
                        // int -> int: both routed
                    } else if src_ty == IrType::F64 && to_int {
                        disq.push(src);
                    } else {
                        disq.push(dst);
                        disq.push(src);
                    }
                }

                // Non-routed (memory-backed)
                I::ConstStr { dst, .. }
                | I::ConstBool { dst, .. }
                | I::ConstChar { dst, .. }
                | I::ConstNull { dst }
                | I::DefaultOf { dst, .. }
                | I::MethodTypeArg { dst, .. }
                | I::MethodDefault { dst, .. }
                | I::LoadMethodWitness { dst, .. }
                | I::MethodStructAlloc { dst, .. }
                | I::Typeof { dst, .. }
                | I::LoadFn { dst, .. }
                | I::StaticGet { dst, .. }
                | I::StructAlloc { dst, .. } => disq.push(dst),

                I::Copy { dst, src } => {
                    let dt = rt.get(dst as usize).copied().unwrap_or(IrType::Unknown);
                    let st = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
                    if !((dt.is_integer() && st.is_integer())
                        || (dt == IrType::F64 && st == IrType::F64))
                    {
                        disq.push(dst);
                        disq.push(src);
                    }
                }

                I::Not { dst, src }
                | I::ToStr { dst, src }
                | I::StructCopy { dst, src, .. }
                | I::StructCopyDynamic { dst, src } => {
                    disq.push(dst);
                    disq.push(src);
                }

                I::Rem { dst, a, b }
                | I::And { dst, a, b }
                | I::Or { dst, a, b }
                | I::StrConcat { dst, a, b } => {
                    disq.push(dst);
                    disq.push(a);
                    disq.push(b);
                }

                I::ArrayGet { dst, arr, idx, .. } => {
                    disq.push(dst);
                    disq.push(arr);
                    disq.push(idx);
                }
                I::ArraySet { arr, idx, val } => {
                    disq.push(arr);
                    disq.push(idx);
                    disq.push(val);
                }
                I::ArrayLen { dst, arr } => {
                    disq.push(dst);
                    disq.push(arr);
                }
                I::ArrayNew { dst, size, .. } => {
                    disq.push(dst);
                    disq.push(size);
                }
                I::ArrayNewLit { dst, elems, .. } => {
                    disq.push(dst);
                    disq.extend_from_slice(unsafe { elems.as_slice() });
                }

                I::StructFieldGetPrim { dst, base, .. } => {
                    disq.push(dst);
                    disq.push(base);
                }
                I::StructFieldSetPrim { base, val, .. } => {
                    disq.push(base);
                    disq.push(val);
                }

                I::CallIndirect { dst, callee, args, .. } => {
                    disq.push(dst);
                    disq.push(callee);
                    disq.extend_from_slice(unsafe { args.as_slice() });
                }
                I::Call { dst, args, .. }
                | I::Builtin { dst, args, .. }
                | I::CallNative { dst, args, .. }
                | I::ObjNew { dst, args, .. } => {
                    disq.push(dst);
                    disq.extend_from_slice(unsafe { args.as_slice() });
                }
                I::VCall { dst, obj, args, .. } => {
                    disq.push(dst);
                    disq.push(obj);
                    disq.extend_from_slice(unsafe { args.as_slice() });
                }
                I::MkClos { dst, captures, .. } => {
                    disq.push(dst);
                    disq.extend_from_slice(unsafe { captures.as_slice() });
                }
                I::FieldGet { dst, obj, .. }
                | I::IsInstance { dst, obj, .. }
                | I::AsCast { dst, obj, .. } => {
                    disq.push(dst);
                    disq.push(obj);
                }
                I::FieldSet { obj, val, .. } => {
                    disq.push(obj);
                    disq.push(val);
                }
                I::StaticSet { val, .. } => disq.push(val),
                I::LoadLocalAddr { dst, slot } => {
                    disq.push(dst);
                    disq.push(slot);
                }
                I::LoadElemAddr { dst, arr, idx } => {
                    disq.push(dst);
                    disq.push(arr);
                    disq.push(idx);
                }
                I::LoadFieldAddr { dst, obj, .. } => {
                    disq.push(dst);
                    disq.push(obj);
                }
                I::CallNativeVtable { dst, obj, args, .. } => {
                    disq.push(dst);
                    disq.push(obj);
                    disq.extend_from_slice(unsafe { args.as_slice() });
                }
                I::PinPtr { dst, src } => {
                    disq.push(dst);
                    disq.push(src);
                }
                I::UnpinPtr { view } => disq.push(view),
            }
        }
        if let IrTerm::Throw { reg, .. } = block.terminator {
            disq.push(reg);
        }
    }
    for r in disq {
        if (r as usize) < n {
            ok[r as usize] = false;
        }
    }
    ok
}

#[cfg(test)]
mod analysis_tests {
    use super::*;
    use z42_abi::ir::{AbiStr, AbiU32Span};

    #[test]
    fn promotes_int_and_f64_across_async_suspend_await_task_and_typed_copy() {
        let rt = [
            IrType::I64,     // r0: promoted loop counter
            IrType::I64,     // r1: promoted copy target
            IrType::F64,     // r2: promoted float accumulator
            IrType::F64,     // r3: promoted float copy target
            IrType::Unknown, // r4: __async_suspend arg
            IrType::Unknown, // r5: __async_suspend dst
            IrType::I64,     // r6: disqualified (builtin arg)
        ];
        let suspend_args = [4u32];
        let await_args = [6u32];
        let insns = [
            IrInsn::ConstI64 { dst: 0, val: 1 },
            IrInsn::Copy { dst: 1, src: 0 },
            IrInsn::Add { dst: 0, a: 0, b: 1 },
            IrInsn::ConstF64 { dst: 2, val: 1.5 },
            IrInsn::Copy { dst: 3, src: 2 },
            IrInsn::Builtin {
                dst: 5,
                name: AbiStr::from_str("__async_suspend"),
                args: AbiU32Span {
                    ptr: suspend_args.as_ptr(),
                    len: suspend_args.len(),
                },
                builtin_id: u32::MAX,
            },
            IrInsn::Builtin {
                dst: 5,
                name: AbiStr::from_str("__await_task"),
                args: AbiU32Span {
                    ptr: await_args.as_ptr(),
                    len: await_args.len(),
                },
                builtin_id: u32::MAX,
            },
        ];
        let blocks = [IrBlock {
            insns_start: 0,
            insns_len: insns.len() as u32,
            terminator: IrTerm::RetVal { reg: 0 },
        }];
        let ok = compute_promotable_regs(&rt, 6, &blocks, &insns, true);
        assert!(ok[0], "int counter should be promoted");
        assert!(ok[1], "int Copy target should be promoted");
        assert!(ok[2], "f64 accumulator should be promoted");
        assert!(ok[3], "f64 Copy target should be promoted");
        assert!(!ok[4], "suspend arg must stay in frame.regs");
        assert!(!ok[5], "suspend dst must stay in frame.regs");
        assert!(!ok[6], "await_task arg must stay in frame.regs");
        assert!(instr_uses_int_cache(&rt, &insns[1]));
        assert!(!instr_uses_int_cache(&rt, &insns[4]));
    }
}
