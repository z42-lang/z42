use super::*;

#[derive(Default)]
pub(super) struct FuncSig {
    pub(super) name: String,
    pub(super) param_count: usize,
    pub(super) ret_type: String,
    pub(super) exec_mode: ExecMode,
    pub(super) is_static: bool,
    /// 1.23 add-member-visibility: 0=public / 1=private / 2=protected. Surfaced by
    /// MethodInfo.IsPublic / IsPrivate.
    pub(super) visibility: u8,
    /// 1.24 add-method-modifiers: bit0=virtual / bit1=abstract. Surfaced by
    /// MethodInfo.IsVirtual (authoritative) / IsAbstract.
    pub(super) method_flags: u8,
    /// 1.25 add-param-metadata: required (logical) param count → ParameterInfo.IsOptional
    /// (pos >= min_arg); params-varargs logical index (0xFF=none) → IsParams.
    pub(super) min_arg: u16,
    pub(super) params_from: u8,
    /// 1.25 add-param-metadata: per-param source name (this-slot = "this") →
    /// ParameterInfo.Name (authoritative). Length == param_count.
    pub(super) param_names: Vec<String>,
    /// 1.25 add-param-metadata: per-param default value (kind, i64-payload, str-payload)
    /// → ParameterInfo.DefaultValue. kind 0=none/1=null/2=i64/3=f64bits/4=bool/5=str.
    pub(super) param_defaults: Vec<(u8, i64, String)>,
    /// 1.3 split-debug-symbols: per-parameter type names for trace signature
    /// decoration. Length always equals `param_count` (writer pads unknowns
    /// with "?"). Empty Vec when param_count == 0.
    pub(super) param_types: Vec<String>,
    pub(super) type_params: Vec<String>,
    pub(super) type_param_constraints: Vec<ConstraintBundle>,
    /// C3b add-attribute-reflection-methods: user attributes on this function.
    pub(super) custom_attributes: Box<[crate::ir::AttributeRef]>,
    /// add-parameter-attribute-reflection (zbc 1.15): per-parameter attributes,
    /// aligned by index with the SIGS parameter array (length == param_count,
    /// incl. the implicit `this` slot for instance methods).
    pub(super) param_attributes: Vec<Box<[crate::ir::AttributeRef]>>,
}

pub(super) fn read_sigs(sec: &[u8], pool: &[impl AsRef<str>]) -> Result<Vec<FuncSig>> {
    let mut cursor = Cursor::new(sec);
    let count = cursor.read_u32()? as usize;
    let mut signatures = Vec::with_capacity(count);
    for _ in 0..count {
        signatures.push(read_signature(&mut cursor, pool)?);
    }
    Ok(signatures)
}

/// Decode forward through packed SIGS, remembering validated row starts so
/// overlapping or out-of-order MODS ranges can revisit the original bytes.
pub(super) struct PackedSignatures<'a> {
    bytes: &'a [u8],
    cursor: Cursor<'a>,
    count: usize,
    offsets: Vec<usize>,
}

impl<'a> PackedSignatures<'a> {
    pub(super) fn new(section: Option<&'a [u8]>) -> Result<Self> {
        let bytes = section.unwrap_or_default();
        let mut cursor = Cursor::new(bytes);
        let count = match section {
            Some(_) => cursor.read_u32()? as usize,
            None => 0,
        };
        Ok(Self { bytes, cursor, count, offsets: Vec::new() })
    }

    fn advance(&mut self, pool: &[impl AsRef<str>]) -> Result<FuncSig> {
        let offset = self.cursor.position();
        let signature = read_signature(&mut self.cursor, pool)?;
        self.offsets.push(offset);
        Ok(signature)
    }

    pub(super) fn read_member(
        &mut self,
        pool: &[impl AsRef<str>],
        start: usize,
        count: usize,
        signatures: &mut Vec<FuncSig>,
    ) -> Result<()> {
        let end = start.saturating_add(count).min(self.count);
        if start >= end {
            return Ok(());
        }
        while self.offsets.len() < start {
            self.advance(pool)?;
        }
        signatures.reserve(end - start);
        for row in start..end {
            let signature = match self.offsets.get(row) {
                Some(&offset) => read_signature(&mut Cursor::new(&self.bytes[offset..]), pool)?,
                None => self.advance(pool)?,
            };
            signatures.push(signature);
        }
        Ok(())
    }

    /// Every declared row is validated, including rows never used by a member.
    pub(super) fn finish(mut self, pool: &[impl AsRef<str>]) -> Result<()> {
        while self.offsets.len() < self.count {
            self.advance(pool)?;
        }
        Ok(())
    }
}

fn read_signature(cursor: &mut Cursor<'_>, pool: &[impl AsRef<str>]) -> Result<FuncSig> {
    let name_index = cursor.read_u32()?;
    let param_count = cursor.read_u16()? as usize;
    let _return_tag_hint = cursor.read_u8()?;
    let return_type_index = cursor.read_u32()?;
    let exec_mode = exec_mode_from_byte(cursor.read_u8()?);
    let is_static = cursor.read_u8()? != 0;
    let visibility = cursor.read_u8()?;
    let method_flags = cursor.read_u8()?;
    let min_arg = cursor.read_u16()?;
    let params_from = cursor.read_u8()?;

    let mut param_types = Vec::with_capacity(param_count);
    let mut param_names = Vec::with_capacity(param_count);
    let mut param_defaults = Vec::with_capacity(param_count);
    for _ in 0..param_count {
        let type_index = cursor.read_u32()?;
        param_types.push(cursor.pool_str(pool, type_index)?.to_owned());
        let name_index = cursor.read_u32()?;
        param_names.push(cursor.pool_str(pool, name_index)?.to_owned());
        let kind = cursor.read_u8()?;
        let (integer, string) = match kind {
            2 | 3 => (cursor.read_i64()?, String::new()),
            4 => (i64::from(cursor.read_u8()?), String::new()),
            5 => {
                let index = cursor.read_u32()?;
                (0, cursor.pool_str(pool, index)?.to_owned())
            }
            _ => (0, String::new()),
        };
        param_defaults.push((kind, integer, string));
    }

    let type_param_count = cursor.read_u8()? as usize;
    let mut type_params = Vec::with_capacity(type_param_count);
    let mut type_param_constraints = Vec::with_capacity(type_param_count);
    for _ in 0..type_param_count {
        let index = cursor.read_u32()?;
        type_params.push(cursor.pool_str(pool, index)?.to_owned());
        type_param_constraints.push(read_constraint_bundle(cursor, pool)?);
    }
    let custom_attributes = read_attr_refs(cursor, pool)?;
    let mut param_attributes = Vec::with_capacity(param_count);
    for _ in 0..param_count {
        param_attributes.push(read_attr_refs(cursor, pool)?);
    }
    Ok(FuncSig {
        name: cursor.pool_str(pool, name_index)?.to_owned(),
        param_count,
        ret_type: cursor.pool_str(pool, return_type_index)?.to_owned(),
        exec_mode,
        is_static,
        visibility,
        method_flags,
        min_arg,
        params_from,
        param_names,
        param_defaults,
        param_types,
        type_params,
        type_param_constraints,
        custom_attributes,
        param_attributes,
    })
}
