use super::*;
use crate::ir::BranchTargets;
use crate::IrType;
use std::borrow::Cow;

// ── Static block labels (zero heap allocation for blocks 0..256) ──────────────

const STATIC_BLOCK_LABELS: [&str; 256] = [
    "entry", "block_1", "block_2", "block_3", "block_4", "block_5", "block_6", "block_7",
    "block_8", "block_9", "block_10", "block_11", "block_12", "block_13", "block_14", "block_15",
    "block_16", "block_17", "block_18", "block_19", "block_20", "block_21", "block_22", "block_23",
    "block_24", "block_25", "block_26", "block_27", "block_28", "block_29", "block_30", "block_31",
    "block_32", "block_33", "block_34", "block_35", "block_36", "block_37", "block_38", "block_39",
    "block_40", "block_41", "block_42", "block_43", "block_44", "block_45", "block_46", "block_47",
    "block_48", "block_49", "block_50", "block_51", "block_52", "block_53", "block_54", "block_55",
    "block_56", "block_57", "block_58", "block_59", "block_60", "block_61", "block_62", "block_63",
    "block_64", "block_65", "block_66", "block_67", "block_68", "block_69", "block_70", "block_71",
    "block_72", "block_73", "block_74", "block_75", "block_76", "block_77", "block_78", "block_79",
    "block_80", "block_81", "block_82", "block_83", "block_84", "block_85", "block_86", "block_87",
    "block_88", "block_89", "block_90", "block_91", "block_92", "block_93", "block_94", "block_95",
    "block_96", "block_97", "block_98", "block_99", "block_100", "block_101", "block_102", "block_103",
    "block_104", "block_105", "block_106", "block_107", "block_108", "block_109", "block_110", "block_111",
    "block_112", "block_113", "block_114", "block_115", "block_116", "block_117", "block_118", "block_119",
    "block_120", "block_121", "block_122", "block_123", "block_124", "block_125", "block_126", "block_127",
    "block_128", "block_129", "block_130", "block_131", "block_132", "block_133", "block_134", "block_135",
    "block_136", "block_137", "block_138", "block_139", "block_140", "block_141", "block_142", "block_143",
    "block_144", "block_145", "block_146", "block_147", "block_148", "block_149", "block_150", "block_151",
    "block_152", "block_153", "block_154", "block_155", "block_156", "block_157", "block_158", "block_159",
    "block_160", "block_161", "block_162", "block_163", "block_164", "block_165", "block_166", "block_167",
    "block_168", "block_169", "block_170", "block_171", "block_172", "block_173", "block_174", "block_175",
    "block_176", "block_177", "block_178", "block_179", "block_180", "block_181", "block_182", "block_183",
    "block_184", "block_185", "block_186", "block_187", "block_188", "block_189", "block_190", "block_191",
    "block_192", "block_193", "block_194", "block_195", "block_196", "block_197", "block_198", "block_199",
    "block_200", "block_201", "block_202", "block_203", "block_204", "block_205", "block_206", "block_207",
    "block_208", "block_209", "block_210", "block_211", "block_212", "block_213", "block_214", "block_215",
    "block_216", "block_217", "block_218", "block_219", "block_220", "block_221", "block_222", "block_223",
    "block_224", "block_225", "block_226", "block_227", "block_228", "block_229", "block_230", "block_231",
    "block_232", "block_233", "block_234", "block_235", "block_236", "block_237", "block_238", "block_239",
    "block_240", "block_241", "block_242", "block_243", "block_244", "block_245", "block_246", "block_247",
    "block_248", "block_249", "block_250", "block_251", "block_252", "block_253", "block_254", "block_255",
];

// ── FUNC section ─────────────────────────────────────────────────────────────

pub(super) struct FuncBody {
    pub(super) blocks: Vec<BasicBlock>,
    pub(super) branch_targets: Vec<BranchTargets>,
    pub(super) exception_table: Vec<ExceptionEntry>,
    pub(super) max_written_reg: u32,
}

/// Module-local ConstStr pool builder used inline during instruction decoding
/// (avoids a full second pass over every decoded instruction).
#[derive(Default)]
pub(super) struct LocalStringPool {
    seen: rustc_hash::FxHashMap<u32, u32>,
    strings: Vec<String>,
    passthrough: bool,
}

impl LocalStringPool {
    pub(super) fn passthrough() -> Self {
        Self {
            seen: rustc_hash::FxHashMap::default(),
            strings: Vec::new(),
            passthrough: true,
        }
    }

    #[inline]
    pub(super) fn intern(&mut self, global_idx: u32, pool: &(impl StringLookup + ?Sized)) -> u32 {
        if self.passthrough {
            return global_idx;
        }
        *self.seen.entry(global_idx).or_insert_with(|| {
            let local_idx = self.strings.len() as u32;
            self.strings.push(
                pool.lookup(global_idx as usize)
                    .map(str::to_owned)
                    .unwrap_or_default(),
            );
            local_idx
        })
    }

    pub(super) fn into_vec(self) -> Vec<String> {
        self.strings
    }
}

pub(super) fn assemble_function(
    index: usize,
    body: FuncBody,
    signature: Option<FuncSig>,
    debug: DebugFuncEntry,
    reg_types: Box<[IrType]>,
) -> Function {
    let signature = signature.unwrap_or_else(|| FuncSig {
        name: format!("func#{index}"),
        ret_type: "void".to_owned(),
        params_from: 0xff,
        ..FuncSig::default()
    });
    let max_param = crate::ir::physical_param_count(signature.param_count, signature.method_flags)
        .saturating_sub(1) as u32;
    let max_reg = body.max_written_reg.max(max_param) + 1;
    let param_types = signature.param_types.into_boxed_slice();
    let param_names = signature.param_names.into_boxed_slice();
    let cold = crate::ir::FunctionCold {
        exception_table: body.exception_table.into_boxed_slice(),
        line_table: debug.line_table.into_boxed_slice(),
        local_vars: debug.local_vars.into_boxed_slice(),
        type_params: signature.type_params.into_boxed_slice(),
        type_param_constraints: signature.type_param_constraints.into_boxed_slice(),
        custom_attributes: signature.custom_attributes,
        param_attributes: signature.param_attributes.into_boxed_slice(),
        param_defaults: signature.param_defaults.into_boxed_slice(),
    };
    let cold = if cold.exception_table.is_empty()
        && cold.line_table.is_empty()
        && cold.local_vars.is_empty()
        && cold.type_params.is_empty()
        && cold.type_param_constraints.is_empty()
        && cold.custom_attributes.is_empty()
        && cold.param_attributes.iter().all(|p| p.is_empty())
        && cold.param_defaults.is_empty()
    {
        None
    } else {
        Some(Box::new(cold))
    };
    Function {
        name: signature.name,
        param_count: signature.param_count,
        ret_type: signature.ret_type,
        param_types,
        param_names,
        exec_mode: signature.exec_mode,
        blocks: body.blocks,
        is_static: signature.is_static,
        visibility: signature.visibility,
        method_flags: signature.method_flags,
        min_arg: signature.min_arg,
        params_from: signature.params_from,
        max_reg,
        cold,
        reg_types,
        block_index: HashMap::new(),
        branch_targets: body.branch_targets,
        frame_meta: std::sync::OnceLock::new(),
    }
}

// ── Phase 3 S3c (tokenize-ir-and-zbc-bump) ────────────────────────
//
// IdMap: maps a v1.0 zbc IR-field token to its FQ name string.
//
//   • token < IMPORT_BASE   → `local_funcs[token]` or `local_classes[token]`
//   • token >= IMPORT_BASE  → `pool[token - IMPORT_BASE]` (cross-zpkg STRS idx)
//   • token == UNRESOLVED   → "<unresolved>" diagnostic placeholder

pub(super) const IMPORT_BASE_TOKEN: u32 = 0x8000_0000;
pub(super) const UNRESOLVED_TOKEN:  u32 = 0xFFFF_FFFF;

pub(super) struct IdMap<'a, P: ?Sized> {
    pool: &'a P,
    local_funcs: &'a [FuncSig],
    local_classes: &'a [ClassDesc],
    local_func_arcs: Vec<Option<std::sync::Arc<str>>>,
    local_class_arcs: Vec<Option<std::sync::Arc<str>>>,
    pre_func_names: Option<&'a LazyStrings>,
    pre_class_names: Option<&'a LazyStrings>,
}

impl<'a, P: AsRef<str>> IdMap<'a, [P]> {
    #[inline]
    pub(super) fn for_v1(
        pool: &'a [P],
        local_funcs: &'a [FuncSig],
        local_classes: &'a [ClassDesc],
    ) -> Self {
        Self {
            pool,
            local_funcs,
            local_classes,
            local_func_arcs: vec![None; local_funcs.len()],
            local_class_arcs: vec![None; local_classes.len()],
            pre_func_names: None,
            pre_class_names: None,
        }
    }
}

impl<'a> IdMap<'a, LazyStrings> {
    #[inline]
    pub(super) fn for_lazy(
        pool: &'a LazyStrings,
        pre_func_names: &'a LazyStrings,
        pre_class_names: &'a LazyStrings,
    ) -> Self {
        Self {
            pool,
            local_funcs: &[],
            local_classes: &[],
            local_func_arcs: Vec::new(),
            local_class_arcs: Vec::new(),
            pre_func_names: Some(pre_func_names),
            pre_class_names: Some(pre_class_names),
        }
    }
}

impl<'a, P: StringLookup + ?Sized> IdMap<'a, P> {
    pub(super) fn pool(&self) -> &'a P {
        self.pool
    }

    #[inline]
    pub(super) fn resolve_method(
        &mut self,
        token: u32,
        shared_pool: &mut SharedStrPool,
    ) -> Result<std::sync::Arc<str>> {
        if token == UNRESOLVED_TOKEN {
            return Ok(shared_pool.unresolved());
        }
        if token >= IMPORT_BASE_TOKEN {
            return shared_pool.get(self.pool, token - IMPORT_BASE_TOKEN);
        }
        let i = token as usize;
        if let Some(names) = self.pre_func_names {
            let Some(s) = names.lookup(i) else {
                bail!(
                    "zbc 1.0 method token {} out of range (local_funcs len {})",
                    token,
                    names.len()
                );
            };
            return Ok(std::sync::Arc::from(s));
        }
        let Some(slot) = self.local_func_arcs.get_mut(i) else {
            bail!(
                "zbc 1.0 method token {} out of range (local_funcs len {})",
                token,
                self.local_funcs.len()
            );
        };
        if let Some(s) = slot {
            return Ok(std::sync::Arc::clone(s));
        }
        let s: std::sync::Arc<str> = std::sync::Arc::from(self.local_funcs[i].name.as_str());
        *slot = Some(std::sync::Arc::clone(&s));
        Ok(s)
    }

    #[inline]
    pub(super) fn resolve_type(
        &mut self,
        token: u32,
        shared_pool: &mut SharedStrPool,
    ) -> Result<std::sync::Arc<str>> {
        if token == UNRESOLVED_TOKEN {
            return Ok(shared_pool.unresolved());
        }
        if token >= IMPORT_BASE_TOKEN {
            return shared_pool.get(self.pool, token - IMPORT_BASE_TOKEN);
        }
        let i = token as usize;
        if let Some(names) = self.pre_class_names {
            let Some(s) = names.lookup(i) else {
                bail!(
                    "zbc 1.0 type token {} out of range (local_classes len {})",
                    token,
                    names.len()
                );
            };
            return Ok(std::sync::Arc::from(s));
        }
        let Some(slot) = self.local_class_arcs.get_mut(i) else {
            bail!(
                "zbc 1.0 type token {} out of range (local_classes len {})",
                token,
                self.local_classes.len()
            );
        };
        if let Some(s) = slot {
            return Ok(std::sync::Arc::clone(s));
        }
        let s: std::sync::Arc<str> = std::sync::Arc::from(self.local_classes[i].name.as_str());
        *slot = Some(std::sync::Arc::clone(&s));
        Ok(s)
    }
}

pub(super) fn decode_func_entry(
    c: &mut Cursor<'_>,
    shared_pool: &mut SharedStrPool,
    id_map: &mut IdMap<'_, impl StringLookup + ?Sized>,
    local_strings: &mut LocalStringPool,
    block_lens: &mut Vec<usize>,
    raw_exc: &mut Vec<(u16, u16, u16, u32, u16)>,
) -> Result<FuncBody> {
    let flags = c.read_u8()?;
    let wide_regs   = (flags & 1) != 0;
    let wide_blocks = (flags & 2) != 0;
    let has_exc     = (flags & 4) != 0;
    let block_count = c.read_varint()? as usize;
    let instr_len   = c.read_varint()? as usize;

    raw_exc.clear();
    let mut max_written_reg = 0u32;
    if has_exc {
        let exc_count = c.read_varint()? as usize;
        if exc_count > raw_exc.capacity() {
            raw_exc.reserve(exc_count - raw_exc.len());
        }
        for _ in 0..exc_count {
            let try_start = if wide_blocks { c.read_u16()? } else { u16::from(c.read_u8()?) };
            let try_end   = if wide_blocks { c.read_u16()? } else { u16::from(c.read_u8()?) };
            let catch_blk = if wide_blocks { c.read_u16()? } else { u16::from(c.read_u8()?) };
            let ct_raw    = c.read_varint()?;
            let catch_reg = if wide_regs { c.read_u16()? } else { u16::from(c.read_u8()?) };
            if u32::from(catch_reg) > max_written_reg {
                max_written_reg = u32::from(catch_reg);
            }
            raw_exc.push((try_start, try_end, catch_blk, ct_raw, catch_reg));
        }
    }

    block_lens.clear();
    if block_count > block_lens.capacity() {
        block_lens.reserve(block_count - block_lens.len());
    }
    for _ in 0..block_count {
        block_lens.push(c.read_varint()? as usize);
    }

    let instr_bytes = c.read_bytes(instr_len)?;

    let mut blocks = Vec::with_capacity(block_count);
    let mut branch_targets = Vec::with_capacity(block_count);
    let mut start = 0usize;
    for &blen in block_lens.iter() {
        let end = start.checked_add(blen).ok_or_else(|| anyhow::anyhow!("block length overflow"))?;
        if end > instr_len {
            bail!("invalid block length range {start}..{end} (instr_len {instr_len})");
        }
        let (instrs, term, target, blk_max_reg) =
            decode_block(&instr_bytes[start..end], block_count, wide_regs, wide_blocks, shared_pool, id_map, local_strings)?;
        if blk_max_reg > max_written_reg {
            max_written_reg = blk_max_reg;
        }
        blocks.push(BasicBlock {
            label: block_label(blocks.len()),
            instructions: instrs,
            terminator: term,
        });
        branch_targets.push(target);
        start = end;
    }
    if start != instr_len {
        bail!("block lengths sum {start} != instr_len {instr_len}");
    }

    let exception_table = if raw_exc.is_empty() {
        Vec::new()
    } else {
        raw_exc.drain(..).map(|(ts, te, cb, ct_raw, cr)| {
            let try_start = block_label(ts as usize).into_owned();
            let try_end = if (te as usize) < blocks.len() {
                block_label(te as usize).into_owned()
            } else {
                block_label(blocks.len()).into_owned()
            };
            let catch_label = block_label(cb as usize).into_owned();
            let catch_type = if ct_raw == 0 {
                None
            } else {
                id_map.pool().lookup((ct_raw - 1) as usize).map(str::to_owned)
            };
            ExceptionEntry { try_start, try_end, catch_label, catch_type, catch_reg: cr as u32 }
        }).collect()
    };

    Ok(FuncBody { blocks, branch_targets, exception_table, max_written_reg })
}

pub(super) fn read_func(
    sec: &[u8],
    shared_pool: &mut SharedStrPool,
    id_map: &mut IdMap<'_, impl StringLookup + ?Sized>,
    local_strings: &mut LocalStringPool,
) -> Result<Vec<FuncBody>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut bodies = Vec::with_capacity(func_count);
    let mut block_lens = Vec::new();
    let mut raw_exc = Vec::new();

    for _ in 0..func_count {
        bodies.push(decode_func_entry(
            &mut c, shared_pool, id_map, local_strings, &mut block_lens, &mut raw_exc,
        )?);
    }
    Ok(bodies)
}

#[inline(always)]
pub(super) fn block_label(idx: usize) -> Cow<'static, str> {
    match STATIC_BLOCK_LABELS.get(idx) {
        Some(&s) => Cow::Borrowed(s),
        None => Cow::Owned(format!("block_{idx}")),
    }
}

// ── DBUG section (delta-encoded source locations and local variables) ───────

pub(super) fn read_dbug(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
) -> Result<Vec<DebugFuncEntry>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(func_count.min(c.remaining() / 2));

    for _ in 0..func_count {
        let line_count = c.read_varint()? as usize;
        let mut line_table = Vec::with_capacity(line_count.min(c.remaining() / 5));
        let mut block = 0u32;
        let mut instr = 0u32;
        let mut line = 0u32;
        let mut column = 0u32;
        let mut file: Option<std::sync::Arc<str>> = None;
        for _ in 0..line_count {
            block = block.wrapping_add_signed(c.read_svarint32()?);
            instr = instr.wrapping_add_signed(c.read_svarint32()?);
            line = line.wrapping_add_signed(c.read_svarint32()?);
            column = column.wrapping_add_signed(c.read_svarint32()?);
            if c.read_u8()? != 0 {
                let id = c.read_varint()?;
                file = if id == 0 { None } else { Some(shared_pool.get(pool, id - 1)?) };
            }
            line_table.push(crate::debug::LineEntry {
                block, instr, line, file: file.clone(), column,
            });
        }

        let var_count = c.read_varint()? as usize;
        let mut local_vars = Vec::with_capacity(var_count.min(c.remaining() / 2));
        for _ in 0..var_count {
            let name = shared_pool.get(pool, c.read_varint()?)?;
            let reg = u16::try_from(c.read_varint()?)?;
            local_vars.push(crate::debug::LocalVar { name, reg });
        }

        result.push(DebugFuncEntry { line_table, local_vars });
    }
    Ok(result)
}

/// Decode only `line_table` entries from a `DBUG` section, skipping `local_vars`
/// without allocating `LocalVar` vectors or interning local variable names.
pub(super) fn read_dbug_lines_only(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
) -> Result<Box<[Box<[crate::debug::LineEntry]>]>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(func_count.min(c.remaining() / 2));

    for _ in 0..func_count {
        let line_count = c.read_varint()? as usize;
        let mut line_table = Vec::with_capacity(line_count.min(c.remaining() / 5));
        let mut block = 0u32;
        let mut instr = 0u32;
        let mut line = 0u32;
        let mut column = 0u32;
        let mut file: Option<std::sync::Arc<str>> = None;
        for _ in 0..line_count {
            block = block.wrapping_add_signed(c.read_svarint32()?);
            instr = instr.wrapping_add_signed(c.read_svarint32()?);
            line = line.wrapping_add_signed(c.read_svarint32()?);
            column = column.wrapping_add_signed(c.read_svarint32()?);
            if c.read_u8()? != 0 {
                let id = c.read_varint()?;
                file = if id == 0 { None } else { Some(shared_pool.get(pool, id - 1)?) };
            }
            line_table.push(crate::debug::LineEntry {
                block, instr, line, file: file.clone(), column,
            });
        }

        let var_count = c.read_varint()? as usize;
        for _ in 0..var_count {
            let _name_idx = c.read_varint()?;
            let _reg = c.read_varint()?;
        }

        result.push(line_table.into_boxed_slice());
    }
    Ok(result.into_boxed_slice())
}

/// Decode only `local_vars` entries from a `DBUG` section, skipping `line_table`
/// entries without allocating `LineEntry` vectors or interning file paths.
pub(super) fn read_dbug_locals_only(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    shared_pool: &mut SharedStrPool,
) -> Result<Box<[Box<[crate::debug::LocalVar]>]>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(func_count.min(c.remaining() / 2));

    for _ in 0..func_count {
        let line_count = c.read_varint()? as usize;
        for _ in 0..line_count {
            let _db = c.read_svarint32()?;
            let _di = c.read_svarint32()?;
            let _dl = c.read_svarint32()?;
            let _dc = c.read_svarint32()?;
            if c.read_u8()? != 0 {
                let _id = c.read_varint()?;
            }
        }

        let var_count = c.read_varint()? as usize;
        let mut local_vars = Vec::with_capacity(var_count.min(c.remaining() / 2));
        for _ in 0..var_count {
            let name = shared_pool.get(pool, c.read_varint()?)?;
            let reg = u16::try_from(c.read_varint()?)?;
            local_vars.push(crate::debug::LocalVar { name, reg });
        }

        result.push(local_vars.into_boxed_slice());
    }
    Ok(result.into_boxed_slice())
}

/// zbc 1.51: decode nibble-packed REGT section (reg_count: varint + ceil(reg_count/2) bytes,
/// low nibble = even slot, high nibble = odd slot) into one `Box<[IrType]>` per function.
pub(super) fn read_regt(sec: &[u8]) -> Result<Vec<Box<[crate::IrType]>>> {
    use crate::IrType;
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(func_count);
    for _ in 0..func_count {
        let reg_count = c.read_varint()? as usize;
        if reg_count == 0 {
            result.push(Box::new([]) as Box<[IrType]>);
            continue;
        }
        let packed_len = (reg_count + 1) / 2;
        let bytes = c.read_bytes(packed_len)?;
        let mut types = Vec::with_capacity(reg_count);
        for (i, &b) in bytes.iter().enumerate() {
            types.push(IrType::from_u8(b & 0x0F));
            if i * 2 + 1 < reg_count {
                types.push(IrType::from_u8(b >> 4));
            }
        }
        result.push(types.into_boxed_slice());
    }
    Ok(result)
}
