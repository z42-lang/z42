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
}

impl LocalStringPool {
    #[inline]
    pub(super) fn intern(&mut self, global_idx: u32, pool: &[impl AsRef<str>]) -> u32 {
        *self.seen.entry(global_idx).or_insert_with(|| {
            let local_idx = self.strings.len() as u32;
            self.strings.push(
                pool.get(global_idx as usize)
                    .map(|s| s.as_ref().to_owned())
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
    debug: DbugFuncEntry,
    reg_types: Box<[IrType]>,
) -> Function {
    let signature = signature.unwrap_or_else(|| FuncSig {
        name: format!("func#{index}"),
        ret_type: "void".to_owned(),
        params_from: 0xff,
        ..FuncSig::default()
    });
    let max_reg = body.max_written_reg.max(signature.param_count.saturating_sub(1) as u32) + 1;
    let cold = crate::ir::FunctionCold {
        param_types: signature.param_types.into_boxed_slice(),
        exception_table: body.exception_table.into_boxed_slice(),
        line_table: debug.line_table.into_boxed_slice(),
        local_vars: debug.local_vars.into_boxed_slice(),
        type_params: signature.type_params.into_boxed_slice(),
        type_param_constraints: signature.type_param_constraints.into_boxed_slice(),
        custom_attributes: signature.custom_attributes,
        param_attributes: signature.param_attributes.into_boxed_slice(),
        param_names: signature.param_names.into_boxed_slice(),
        param_defaults: signature.param_defaults.into_boxed_slice(),
    };
    let cold = if cold.param_types.is_empty()
        && cold.exception_table.is_empty()
        && cold.line_table.is_empty()
        && cold.local_vars.is_empty()
        && cold.type_params.is_empty()
        && cold.type_param_constraints.is_empty()
        && cold.custom_attributes.is_empty()
        && cold.param_attributes.iter().all(|p| p.is_empty())
        && cold.param_names.is_empty()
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
        frame_meta: None,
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

pub(super) struct IdMap<'a, P> {
    pool: &'a [P],
    local_funcs: &'a [FuncSig],
    local_classes: &'a [ClassDesc],
}

impl<'a, P: AsRef<str>> IdMap<'a, P> {
    #[inline]
    pub(super) fn for_v1(
        pool: &'a [P],
        local_funcs: &'a [FuncSig],
        local_classes: &'a [ClassDesc],
    ) -> Self {
        Self { pool, local_funcs, local_classes }
    }

    #[inline]
    pub(super) fn resolve_method(&self, token: u32) -> Result<String> {
        if token == UNRESOLVED_TOKEN {
            return Ok("<unresolved>".to_owned());
        }
        if token >= IMPORT_BASE_TOKEN {
            return pool_str_owned(self.pool, token - IMPORT_BASE_TOKEN);
        }
        self.local_funcs.get(token as usize)
            .map(|sig| sig.name.clone())
            .ok_or_else(|| anyhow::anyhow!(
                "zbc 1.0 method token {} out of range (local_funcs len {})",
                token, self.local_funcs.len()))
    }

    #[inline]
    pub(super) fn resolve_type(&self, token: u32) -> Result<String> {
        if token == UNRESOLVED_TOKEN {
            return Ok("<unresolved>".to_owned());
        }
        if token >= IMPORT_BASE_TOKEN {
            return pool_str_owned(self.pool, token - IMPORT_BASE_TOKEN);
        }
        self.local_classes.get(token as usize)
            .map(|cls| cls.name.clone())
            .ok_or_else(|| anyhow::anyhow!(
                "zbc 1.0 type token {} out of range (local_classes len {})",
                token, self.local_classes.len()))
    }
}

pub(super) fn read_func(
    sec: &[u8],
    pool: &[impl AsRef<str>],
    id_map: &IdMap<'_, impl AsRef<str>>,
    local_strings: &mut LocalStringPool,
) -> Result<Vec<FuncBody>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut bodies = Vec::with_capacity(func_count);
    let mut block_offsets = Vec::new();
    let mut raw_exc = Vec::new();

    for _ in 0..func_count {
        let _reg_count  = c.read_u16()?;
        let block_count = c.read_u16()? as usize;
        let instr_len   = c.read_u32()? as usize;
        let exc_count   = c.read_u16()? as usize;

        block_offsets.clear();
        if block_count > block_offsets.capacity() {
            block_offsets.reserve(block_count - block_offsets.len());
        }
        let off_bytes = c.read_bytes(block_count * 4)?;
        for chunk in off_bytes.chunks_exact(4) {
            block_offsets.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize);
        }

        raw_exc.clear();
        let mut max_written_reg = 0u32;
        if exc_count > 0 {
            raw_exc.reserve(exc_count.saturating_sub(raw_exc.capacity()));
            for _ in 0..exc_count {
                let try_start  = c.read_u16()?;
                let try_end    = c.read_u16()?;
                let catch_blk  = c.read_u16()?;
                let catch_type = c.read_u32()?;
                let catch_reg  = c.read_u16()?;
                if u32::from(catch_reg) > max_written_reg {
                    max_written_reg = u32::from(catch_reg);
                }
                raw_exc.push((try_start, try_end, catch_blk, catch_type, catch_reg));
            }
        }

        let instr_bytes = c.read_bytes(instr_len)?;

        let mut blocks = Vec::with_capacity(block_count);
        let mut branch_targets = Vec::with_capacity(block_count);
        for bi in 0..block_count {
            let start = block_offsets[bi];
            let end   = if bi + 1 < block_count { block_offsets[bi + 1] } else { instr_len };
            if start > end || end > instr_len {
                bail!("invalid block offset range {start}..{end} (instr_len {instr_len})");
            }
            let (instrs, term, target, blk_max_reg) =
                decode_block(&instr_bytes[start..end], block_count, pool, id_map, local_strings)?;
            if blk_max_reg > max_written_reg {
                max_written_reg = blk_max_reg;
            }
            blocks.push(BasicBlock {
                label: block_label(bi),
                instructions: instrs,
                terminator: term,
            });
            branch_targets.push(target);
        }

        let exception_table = if raw_exc.is_empty() {
            Vec::new()
        } else {
            raw_exc.drain(..).map(|(ts, te, cb, ct, cr)| {
                let try_start = block_label(ts as usize).into_owned();
                let try_end = if (te as usize) < blocks.len() {
                    block_label(te as usize).into_owned()
                } else {
                    block_label(blocks.len()).into_owned()
                };
                let catch_label = block_label(cb as usize).into_owned();
                let catch_type = if ct == u32::MAX {
                    None
                } else {
                    pool.get(ct as usize).map(|s| s.as_ref().to_owned())
                };
                ExceptionEntry { try_start, try_end, catch_label, catch_type, catch_reg: cr as u32 }
            }).collect()
        };

        bodies.push(FuncBody { blocks, branch_targets, exception_table, max_written_reg });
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

// ── DBUG section (line table + local variable names; 1.2+) ──────────────────

pub(super) fn read_dbug(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<DbugFuncEntry>> {
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(func_count);

    for _ in 0..func_count {
        let line_count = c.read_u16()? as usize;
        let mut line_table = Vec::with_capacity(line_count);
        for _ in 0..line_count {
            let blk     = c.read_u16()? as u32;
            let ins     = c.read_u16()? as u32;
            let line    = c.read_u32()?;
            let file_id = c.read_u32()?;
            let column  = c.read_u32()?;
            let file = if file_id == u32::MAX { None } else {
                pool.get(file_id as usize).map(|s| s.as_ref().to_owned())
            };
            line_table.push(crate::debug::LineEntry {
                block: blk, instr: ins, line, file, column,
            });
        }

        let var_count = c.read_u16()? as usize;
        let mut local_vars = Vec::with_capacity(var_count);
        for _ in 0..var_count {
            let name_idx = c.read_u32()? as usize;
            let reg = c.read_u16()?;
            let name = pool.get(name_idx).map(|s| s.as_ref().to_owned()).unwrap_or_else(|| format!("?{name_idx}"));
            local_vars.push(crate::debug::LocalVar { name, reg });
        }

        result.push(DbugFuncEntry { line_table, local_vars });
    }
    Ok(result)
}

/// jit-type-specialization C2 P0 step 0.4 (zbc 1.8): decode the
/// REGT section into one `Box<[IrType]>` per function, indexed by position.
/// Reader is liberal — unknown byte values decode as `IrType::Unknown` (per
/// `IrType::from_u8`), so writer-side variant additions don't break older
/// runtimes.
pub(super) fn read_regt(sec: &[u8]) -> Result<Vec<Box<[crate::IrType]>>> {
    use crate::IrType;
    let mut c = Cursor::new(sec);
    let func_count = c.read_u32()? as usize;
    let mut result = Vec::with_capacity(func_count);
    for _ in 0..func_count {
        let reg_count = c.read_u32()? as usize;
        if reg_count == 0 {
            result.push(Box::new([]) as Box<[IrType]>);
            continue;
        }
        let bytes = c.read_bytes(reg_count)?;
        let types: Box<[IrType]> = bytes.iter().map(|&b| IrType::from_u8(b)).collect();
        result.push(types);
    }
    Ok(result)
}
