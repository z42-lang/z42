use super::*;
use crate::ir::BranchTargets;
use std::sync::Arc;

/// Index-addressed `Arc<str>` interning cache over a decoded STRS pool.
/// Every repeated lookup of the same pool index becomes an O(1) `Arc::clone`
/// instead of allocating and copying a new `String`.
pub(super) struct SharedStrPool {
    cache: Vec<Option<Arc<str>>>,
    unresolved: Option<Arc<str>>,
}

impl SharedStrPool {
    #[inline]
    pub(super) fn new(pool_len: usize) -> Self {
        Self {
            cache: vec![None; pool_len],
            unresolved: None,
        }
    }

    #[inline]
    pub(super) fn get(&mut self, pool: &[impl AsRef<str>], idx: u32) -> Result<Arc<str>> {
        let i = idx as usize;
        let Some(slot) = self.cache.get_mut(i) else {
            bail!("string pool index {} out of range", idx);
        };
        if let Some(s) = slot {
            return Ok(Arc::clone(s));
        }
        let s: Arc<str> = Arc::from(pool[i].as_ref());
        *slot = Some(Arc::clone(&s));
        Ok(s)
    }

    #[inline]
    pub(super) fn unresolved(&mut self) -> Arc<str> {
        Arc::clone(self.unresolved.get_or_insert_with(|| Arc::from("<unresolved>")))
    }
}

// ── Block decoding (zbc 1.51 compact wire, monomorphized on WIDE_REGS / WIDE_BLOCKS) ──

#[inline(always)]
fn read_reg<const WIDE_REGS: bool>(c: &mut Cursor) -> Result<u32> {
    if WIDE_REGS {
        Ok(c.read_u16()? as u32)
    } else {
        Ok(c.read_u8()? as u32)
    }
}

#[inline(always)]
fn read_blk<const WIDE_BLOCKS: bool>(c: &mut Cursor) -> Result<usize> {
    if WIDE_BLOCKS {
        Ok(c.read_u16()? as usize)
    } else {
        Ok(c.read_u8()? as usize)
    }
}

pub(super) fn decode_block(
    data: &[u8],
    block_count: usize,
    wide_regs: bool,
    wide_blocks: bool,
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
    id_map: &mut IdMap<'_, impl AsRef<str>>,
    local_strings: &mut LocalStringPool,
) -> Result<(Vec<Instruction>, Terminator, BranchTargets, u32)> {
    match (wide_regs, wide_blocks) {
        (false, false) => decode_block_inner::<false, false>(data, block_count, pool, shared_pool, id_map, local_strings),
        (true, false)  => decode_block_inner::<true, false>(data, block_count, pool, shared_pool, id_map, local_strings),
        (false, true)  => decode_block_inner::<false, true>(data, block_count, pool, shared_pool, id_map, local_strings),
        (true, true)   => decode_block_inner::<true, true>(data, block_count, pool, shared_pool, id_map, local_strings),
    }
}

fn decode_block_inner<const WIDE_REGS: bool, const WIDE_BLOCKS: bool>(
    data: &[u8],
    block_count: usize,
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
    id_map: &mut IdMap<'_, impl AsRef<str>>,
    local_strings: &mut LocalStringPool,
) -> Result<(Vec<Instruction>, Terminator, BranchTargets, u32)> {
    let mut c = Cursor::new(data);
    let est = data.len().saturating_sub(1) / 4;
    let mut instrs = if est > 0 { Vec::with_capacity(est) } else { Vec::new() };
    let mut max_written_reg = 0u32;

    while c.remaining() > 0 {
        let op = c.read_u8()?;

        match op {
            OP_RET => return Ok((instrs, Terminator::Ret { reg: None }, BranchTargets::NoBranch, max_written_reg)),
            OP_RET_VAL => {
                let reg = read_reg::<WIDE_REGS>(&mut c)?;
                return Ok((instrs, Terminator::Ret { reg: Some(reg) }, BranchTargets::NoBranch, max_written_reg));
            }
            OP_BR => {
                let lbl = read_blk::<WIDE_BLOCKS>(&mut c)?;
                let target = if lbl < block_count { BranchTargets::Br(lbl) } else { BranchTargets::NoBranch };
                return Ok((instrs, Terminator::Br { label: block_label(lbl) }, target, max_written_reg));
            }
            OP_BR_COND => {
                let cond = read_reg::<WIDE_REGS>(&mut c)?;
                let t = read_blk::<WIDE_BLOCKS>(&mut c)?;
                let f = read_blk::<WIDE_BLOCKS>(&mut c)?;
                let target = if t < block_count && f < block_count {
                    BranchTargets::BrCond(t, f)
                } else {
                    BranchTargets::NoBranch
                };
                return Ok((instrs, Terminator::BrCond {
                    cond,
                    true_label:  block_label(t),
                    false_label: block_label(f),
                }, target, max_written_reg));
            }
            OP_THROW => {
                let reg = read_reg::<WIDE_REGS>(&mut c)?;
                return Ok((instrs, Terminator::Throw { reg }, BranchTargets::NoBranch, max_written_reg));
            }
            _ => {
                let insn = decode_instr::<WIDE_REGS>(op, &mut c, pool, shared_pool, id_map, local_strings)?;
                if let Some(d) = insn.written_reg() {
                    if d > max_written_reg { max_written_reg = d; }
                }
                instrs.push(insn);
            }
        }
    }
    Ok((instrs, Terminator::Ret { reg: None }, BranchTargets::NoBranch, max_written_reg))
}

fn decode_instr<const WIDE_REGS: bool>(
    op: u8,
    c: &mut Cursor,
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
    id_map: &mut IdMap<'_, impl AsRef<str>>,
    local_strings: &mut LocalStringPool,
) -> Result<Instruction> {
    // Void ops carry no dst register in zbc 1.51.
    match op {
        OP_FIELD_SET => {
            let obj        = read_reg::<WIDE_REGS>(c)?;
            let field_name = shared_pool.get(pool, c.read_varint()?)?;
            let val        = read_reg::<WIDE_REGS>(c)?;
            return Ok(Instruction::FieldSet(Box::new(FieldSetInsn { obj, field_name, val })));
        }
        OP_STATIC_SET => {
            let field = shared_pool.get(pool, c.read_varint()?)?;
            let val   = read_reg::<WIDE_REGS>(c)?;
            return Ok(Instruction::StaticSet(Box::new(StaticSetInsn { field, val })));
        }
        OP_ARRAY_SET => {
            let arr = read_reg::<WIDE_REGS>(c)?;
            let idx = read_reg::<WIDE_REGS>(c)?;
            let val = read_reg::<WIDE_REGS>(c)?;
            return Ok(Instruction::ArraySet { arr, idx, val });
        }
        OP_STRUCT_FIELD_SET_PRIM => {
            let base      = read_reg::<WIDE_REGS>(c)?;
            let root_type = shared_pool.get(pool, c.read_varint()?)?;
            let path      = read_field_path(c)?;
            let kind      = c.read_u8()?;
            let val       = read_reg::<WIDE_REGS>(c)?;
            return Ok(Instruction::StructFieldSetPrim(Box::new(
                crate::ir::StructFieldSetInsn { base, root_type, path, kind, val },
            )));
        }
        OP_UNPIN_PTR => {
            let pinned = read_reg::<WIDE_REGS>(c)?;
            return Ok(Instruction::UnpinPtr { pinned });
        }
        _ => {}
    }

    let dst = read_reg::<WIDE_REGS>(c)?;
    let instr = match op {
        OP_CONST_STR  => {
            let idx = local_strings.intern(c.read_varint()?, pool);
            Instruction::ConstStr { dst, idx }
        }
        OP_CONST_I    => Instruction::ConstI32 { dst, val: c.read_svarint32()? },
        OP_CONST_I64  => Instruction::ConstI64 { dst, val: c.read_svarint64()? },
        OP_CONST_F    => Instruction::ConstF64 { dst, val: c.read_f64()? },
        OP_CONST_BOOL => Instruction::ConstBool { dst, val: c.read_u8()? != 0 },
        OP_CONST_CHAR => {
            let code_point = c.read_varint()?;
            Instruction::ConstChar { dst, val: char::from_u32(code_point).unwrap_or('\0') }
        }
        OP_CONST_NULL => Instruction::ConstNull { dst },
        OP_COPY       => Instruction::Copy { dst, src: read_reg::<WIDE_REGS>(c)? },

        OP_ADD     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Add { dst, a, b } }
        OP_SUB     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Sub { dst, a, b } }
        OP_MUL     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Mul { dst, a, b } }
        OP_DIV     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Div { dst, a, b } }
        OP_REM     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Rem { dst, a, b } }
        OP_AND     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::And { dst, a, b } }
        OP_OR      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Or  { dst, a, b } }
        OP_BIT_AND => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::BitAnd { dst, a, b } }
        OP_BIT_OR  => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::BitOr  { dst, a, b } }
        OP_BIT_XOR => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::BitXor { dst, a, b } }
        OP_SHL     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Shl { dst, a, b } }
        OP_SHR     => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Shr { dst, a, b } }
        OP_STR_CONCAT => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::StrConcat { dst, a, b } }
        OP_EQ      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Eq { dst, a, b } }
        OP_NE      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Ne { dst, a, b } }
        OP_LT      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Lt { dst, a, b } }
        OP_LE      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Le { dst, a, b } }
        OP_GT      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Gt { dst, a, b } }
        OP_GE      => { let (a,b) = read_ab::<WIDE_REGS>(c)?; Instruction::Ge { dst, a, b } }

        OP_NEG     => Instruction::Neg    { dst, src: read_reg::<WIDE_REGS>(c)? },
        OP_NOT     => Instruction::Not    { dst, src: read_reg::<WIDE_REGS>(c)? },
        OP_BIT_NOT => Instruction::BitNot { dst, src: read_reg::<WIDE_REGS>(c)? },
        OP_TO_STR  => Instruction::ToStr  { dst, src: read_reg::<WIDE_REGS>(c)? },
        OP_ARRAY_LEN => Instruction::ArrayLen { dst, arr: read_reg::<WIDE_REGS>(c)? },

        OP_CALL => {
            let func = id_map.resolve_method(c.read_compact_tok()?, shared_pool)?;
            let args = read_args::<WIDE_REGS>(c)?;
            Instruction::Call(Box::new(CallInsn { dst, func, args, method_type_args: Box::from([]) }))
        }
        OP_CALL_GENERIC => {
            let func = id_map.resolve_method(c.read_compact_tok()?, shared_pool)?;
            let method_type_args = read_mta(c, pool, shared_pool)?;
            let args = read_args::<WIDE_REGS>(c)?;
            Instruction::Call(Box::new(CallInsn { dst, func, args, method_type_args }))
        }
        OP_METHOD_TYPE_ARG => Instruction::MethodTypeArg { dst, param_index: c.read_u8()? },
        OP_LOAD_METHOD_WITNESS => Instruction::LoadMethodWitness { dst, slot: c.read_varint()? as u16 },
        OP_METHOD_STRUCT_ALLOC => Instruction::MethodStructAlloc { dst, param_index: c.read_varint()? as u16 },
        OP_METHOD_DEFAULT => Instruction::MethodDefault { dst, param_index: c.read_u8()? },
        OP_LOAD_FN => {
            let func = id_map.resolve_method(c.read_compact_tok()?, shared_pool)?;
            Instruction::LoadFn(Box::new(LoadFnInsn { dst, func }))
        }
        OP_CALL_INDIRECT => {
            let callee = read_reg::<WIDE_REGS>(c)?;
            let args   = read_args::<WIDE_REGS>(c)?;
            Instruction::CallIndirect { dst, callee, args }
        }
        OP_MK_CLOS => {
            let fn_name  = id_map.resolve_method(c.read_compact_tok()?, shared_pool)?;
            let captures = read_args::<WIDE_REGS>(c)?;
            Instruction::MkClos(Box::new(MkClosInsn { dst, fn_name, captures }))
        }
        OP_BUILTIN => {
            let name = shared_pool.get(pool, c.read_varint()?)?;
            let args = read_args::<WIDE_REGS>(c)?;
            Instruction::Builtin(Box::new(BuiltinInsn { dst, name, args }))
        }
        OP_VCALL => {
            let method = shared_pool.get(pool, c.read_varint()?)?;
            let obj    = read_reg::<WIDE_REGS>(c)?;
            let args   = read_args::<WIDE_REGS>(c)?;
            Instruction::VCall(Box::new(VCallInsn { dst, obj, method, args, method_type_args: Box::from([]) }))
        }
        OP_VCALL_GENERIC => {
            let method = shared_pool.get(pool, c.read_varint()?)?;
            let obj    = read_reg::<WIDE_REGS>(c)?;
            let method_type_args = read_mta(c, pool, shared_pool)?;
            let args   = read_args::<WIDE_REGS>(c)?;
            Instruction::VCall(Box::new(VCallInsn { dst, obj, method, args, method_type_args }))
        }
        OP_FIELD_GET => {
            let obj        = read_reg::<WIDE_REGS>(c)?;
            let field_name = shared_pool.get(pool, c.read_varint()?)?;
            Instruction::FieldGet(Box::new(FieldGetInsn { dst, obj, field_name }))
        }
        OP_STATIC_GET => Instruction::StaticGet(Box::new(StaticGetInsn { dst, field: shared_pool.get(pool, c.read_varint()?)? })),
        OP_STRUCT_ALLOC => {
            let type_name = shared_pool.get(pool, c.read_varint()?)?;
            let size = c.read_varint()?;
            Instruction::StructAlloc(Box::new(StructAllocInsn { dst, type_name, size }))
        }
        OP_STRUCT_COPY => {
            let src  = read_reg::<WIDE_REGS>(c)?;
            let size = c.read_varint()?;
            Instruction::StructCopy { dst, src, size }
        }
        OP_STRUCT_COPY_DYNAMIC => Instruction::StructCopyDynamic { dst, src: read_reg::<WIDE_REGS>(c)? },
        OP_STRUCT_FIELD_GET_PRIM => {
            let base      = read_reg::<WIDE_REGS>(c)?;
            let root_type = shared_pool.get(pool, c.read_varint()?)?;
            let path      = read_field_path(c)?;
            let kind      = c.read_u8()?;
            Instruction::StructFieldGetPrim(Box::new(
                crate::ir::StructFieldGetInsn { dst, base, root_type, path, kind },
            ))
        }
        OP_OBJ_NEW => {
            let class_name = id_map.resolve_type(c.read_compact_tok()?, shared_pool)?;
            let ctor_name  = id_map.resolve_method(c.read_compact_tok()?, shared_pool)?;
            let args       = read_args::<WIDE_REGS>(c)?;
            let t_count = c.read_u8()? as usize;
            let mut type_args = Vec::with_capacity(t_count);
            for _ in 0..t_count {
                type_args.push(shared_pool.get(pool, c.read_varint()?)?);
            }
            let fl = c.read_u8()?;
            let stack_alloc = (fl & 1) != 0;
            let ctor_known  = (fl & 2) != 0;
            Instruction::ObjNew(Box::new(ObjNewInsn { dst, class_name, ctor_name, args, type_args: type_args.into_boxed_slice(), stack_alloc, ctor_known }))
        }
        OP_TYPEOF => {
            let type_name = shared_pool.get(pool, c.read_varint()?)?;
            let t_count = c.read_u8()? as usize;
            let mut type_args = Vec::with_capacity(t_count);
            for _ in 0..t_count {
                type_args.push(shared_pool.get(pool, c.read_varint()?)?);
            }
            Instruction::Typeof(Box::new(TypeofInsn { dst, type_name, type_args: type_args.into_boxed_slice() }))
        }
        OP_IS_INSTANCE => {
            let obj        = read_reg::<WIDE_REGS>(c)?;
            let class_name = id_map.resolve_type(c.read_compact_tok()?, shared_pool)?;
            Instruction::IsInstance(Box::new(IsInstanceInsn { dst, obj, class_name }))
        }
        OP_AS_CAST => {
            let obj        = read_reg::<WIDE_REGS>(c)?;
            let class_name = id_map.resolve_type(c.read_compact_tok()?, shared_pool)?;
            Instruction::AsCast(Box::new(AsCastInsn { dst, obj, class_name }))
        }
        OP_ARRAY_NEW => {
            let size = read_reg::<WIDE_REGS>(c)?;
            let elem_tag = c.read_u8()?;
            let et_idx = c.read_varint()?;
            let element_type = shared_pool.get(pool, et_idx)?;
            let fl = c.read_u8()?;
            let stack_alloc = (fl & 1) != 0;
            let type_param_kind = (fl >> 1) & 3;
            let type_param_index = if type_param_kind != 0 { c.read_varint()? as i32 } else { -1 };
            Instruction::ArrayNew(Box::new(crate::ir::ArrayNewInsn { dst, size, elem_tag, element_type, stack_alloc, type_param_kind, type_param_index }))
        }
        OP_ARRAY_NEW_LIT => {
            let elems = read_args::<WIDE_REGS>(c)?;
            let et_idx = c.read_varint()?;
            let element_type = shared_pool.get(pool, et_idx)?;
            let stack_alloc = c.read_u8()? != 0;
            Instruction::ArrayNewLit(Box::new(crate::ir::ArrayNewLitInsn { dst, elems, element_type, stack_alloc }))
        }
        OP_ARRAY_GET => {
            let arr = read_reg::<WIDE_REGS>(c)?;
            let idx = read_reg::<WIDE_REGS>(c)?;
            Instruction::ArrayGet { dst, arr, idx }
        }
        OP_CALL_NATIVE => {
            let module    = shared_pool.get(pool, c.read_varint()?)?;
            let type_name = shared_pool.get(pool, c.read_varint()?)?;
            let symbol    = shared_pool.get(pool, c.read_varint()?)?;
            let args      = read_args::<WIDE_REGS>(c)?;
            Instruction::CallNative(Box::new(CallNativeInsn { dst, module, type_name, symbol, args }))
        }
        OP_CALL_NATIVE_VTABLE => {
            let recv = read_reg::<WIDE_REGS>(c)?;
            let slot = c.read_varint()? as u16;
            let args = read_args::<WIDE_REGS>(c)?;
            Instruction::CallNativeVtable { dst, recv, vtable_slot: slot, args }
        }
        OP_PIN_PTR => Instruction::PinPtr { dst, src: read_reg::<WIDE_REGS>(c)? },

        OP_LOAD_LOCAL_ADDR => Instruction::LoadLocalAddr { dst, slot: read_reg::<WIDE_REGS>(c)? },
        OP_LOAD_ELEM_ADDR => {
            let arr = read_reg::<WIDE_REGS>(c)?;
            let idx = read_reg::<WIDE_REGS>(c)?;
            Instruction::LoadElemAddr { dst, arr, idx }
        }
        OP_LOAD_FIELD_ADDR => {
            let obj = read_reg::<WIDE_REGS>(c)?;
            let field_name = shared_pool.get(pool, c.read_varint()?)?;
            Instruction::LoadFieldAddr(Box::new(LoadFieldAddrInsn { dst, obj, field_name }))
        }

        OP_DEFAULT_OF => Instruction::DefaultOf { dst, param_index: c.read_u8()? },
        OP_CONVERT => {
            let to_tag = c.read_u8()?;
            let src = read_reg::<WIDE_REGS>(c)?;
            Instruction::Convert { dst, src, to_tag }
        }

        _ => bail!("unknown opcode 0x{op:02X}"),
    };
    Ok(instr)
}

#[inline(always)]
fn read_ab<const WIDE_REGS: bool>(c: &mut Cursor) -> Result<(u32, u32)> {
    Ok((read_reg::<WIDE_REGS>(c)?, read_reg::<WIDE_REGS>(c)?))
}

fn read_field_path(c: &mut Cursor) -> Result<Box<[u16]>> {
    let depth = c.read_u8()? as usize;
    if depth == 0 {
        anyhow::bail!(
            "struct field access with an empty index path — the writer must emit at least \
             one field index (a flat `a.x` is depth 1). An empty path would silently \
             resolve to offset 0, i.e. the head of the blob."
        );
    }
    let mut path = Vec::with_capacity(depth);
    for _ in 0..depth {
        path.push(c.read_varint()? as u16);
    }
    Ok(path.into_boxed_slice())
}

#[inline]
fn read_args<const WIDE_REGS: bool>(c: &mut Cursor) -> Result<Box<[u32]>> {
    let count = c.read_u8()? as usize;
    if count == 0 {
        return Ok(Box::new([]));
    }
    if WIDE_REGS {
        let bytes = c.read_bytes(count * 2)?;
        let args: Box<[u32]> = bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as u32)
            .collect();
        Ok(args)
    } else {
        let bytes = c.read_bytes(count)?;
        let args: Box<[u32]> = bytes.iter().map(|&b| b as u32).collect();
        Ok(args)
    }
}

/// add-generic-methods (zbc 1.51): method type-argument list — count(varint) + count× pool idx(varint).
fn read_mta(
    c: &mut Cursor,
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
) -> Result<Box<[Arc<str>]>> {
    let count = c.read_varint()? as usize;
    let mut names = Vec::with_capacity(count);
    for _ in 0..count {
        names.push(shared_pool.get(pool, c.read_varint()?)?);
    }
    Ok(names.into_boxed_slice())
}

pub(super) fn pool_str_owned(pool: &[impl AsRef<str>], idx: u32) -> Result<String> {
    pool.get(idx as usize)
        .map(|s| s.as_ref().to_owned())
        .ok_or_else(|| anyhow::anyhow!("string pool index {} out of range", idx))
}

// ── String pool rebuild (ConstStr remap) ─────────────────────────────────────

// ── Conversion helpers ────────────────────────────────────────────────────────

/// Decode a u8 TypeTag to its canonical string. Kept as a debug / disasm
/// helper after 1.7 align-zbc-reader-writer-asymmetry made SIGS/TYPE carry
/// the authoritative string via str_idx. Reader no longer calls it on the
/// hot path; future linter / disasm tooling may.
#[allow(dead_code)]
pub(super) fn type_tag_to_str(tag: u8) -> &'static str {
    match tag {
        0x01 => "bool",
        0x02 => "i8",
        0x03 => "i16",
        0x04 => "i32",
        0x05 => "i64",
        0x06 => "u8",
        0x07 => "u16",
        0x08 => "u32",
        0x09 => "u64",
        0x0A => "f32",
        0x0B => "f64",
        0x0C => "char",
        0x0D => "str",
        0x20 => "object",
        0x21 => "array",
        _    => "void",
    }
}
