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
        read_signature(&mut cursor, pool, &mut signatures)?;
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

    fn advance(&mut self, pool: &[impl AsRef<str>], signatures: &mut Vec<FuncSig>) -> Result<()> {
        let offset = self.cursor.position();
        read_signature(&mut self.cursor, pool, signatures)?;
        self.offsets.push(offset);
        Ok(())
    }

    fn skip_to(
        &mut self, pool: &[impl AsRef<str>], row: usize, signatures: &mut Vec<FuncSig>,
    ) -> Result<()> {
        while self.offsets.len() < row {
            self.advance(pool, signatures)?;
            signatures.pop();
        }
        Ok(())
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
        self.skip_to(pool, start, signatures)?;
        signatures.reserve(end - start);
        for row in start..end {
            match self.offsets.get(row) {
                Some(&offset) => read_signature(&mut Cursor::new(&self.bytes[offset..]), pool, signatures)?,
                None => self.advance(pool, signatures)?,
            }
        }
        Ok(())
    }

    /// Every declared row is validated, including rows never used by a member.
    pub(super) fn finish(mut self, pool: &[impl AsRef<str>], signatures: &mut Vec<FuncSig>) -> Result<()> {
        self.skip_to(pool, self.count, signatures)
    }
}

fn read_sig_attr_refs(
    cursor: &mut Cursor<'_>,
    pool: &[impl AsRef<str>],
) -> Result<Box<[crate::ir::AttributeRef]>> {
    let count = cursor.read_varint()? as usize;
    if count == 0 {
        return Ok(Box::new([]));
    }
    let mut attrs = Vec::with_capacity(count);
    for _ in 0..count {
        let type_idx = cursor.read_varint()?;
        let factory_idx = cursor.read_varint()?;
        attrs.push(crate::ir::AttributeRef {
            type_name: cursor.pool_str(pool, type_idx)?.to_owned(),
            factory_func: cursor.pool_str(pool, factory_idx)?.to_owned(),
        });
    }
    Ok(attrs.into_boxed_slice())
}

fn read_signature(
    cursor: &mut Cursor<'_>, pool: &[impl AsRef<str>], signatures: &mut Vec<FuncSig>,
) -> Result<()> {
    let flags = cursor.read_u8()?;
    let is_static = (flags & 1) != 0;
    let visibility = (flags >> 1) & 3;
    let has_method_flags = (flags & 8) != 0;
    let has_opt_or_params = (flags & 16) != 0;
    let has_type_params = (flags & 32) != 0;
    let has_attrs = (flags & 64) != 0;
    let has_exec_mode = (flags & 128) != 0;

    let name_index = cursor.read_varint()?;
    let param_count = cursor.read_varint()? as usize;
    let return_type_index = cursor.read_varint()?;
    let exec_mode = if has_exec_mode {
        exec_mode_from_byte(cursor.read_u8()?)
    } else {
        ExecMode::Interp
    };
    let method_flags = if has_method_flags { cursor.read_u8()? } else { 0 };
    let (min_arg, params_from) = if has_opt_or_params {
        (cursor.read_varint()? as u16, cursor.read_u8()?)
    } else {
        let dflt = if is_static {
            param_count as u16
        } else {
            param_count.saturating_sub(1) as u16
        };
        (dflt, 0xFF)
    };

    let mut param_types = Vec::with_capacity(param_count);
    let mut param_names = Vec::with_capacity(param_count);
    let mut param_defaults = Vec::new();
    for index in 0..param_count {
        let type_index = cursor.read_varint()?;
        param_types.push(cursor.pool_str(pool, type_index)?.to_owned());
        let name_index = cursor.read_varint()?;
        param_names.push(cursor.pool_str(pool, name_index)?.to_owned());
        if has_opt_or_params {
            let kind = cursor.read_u8()?;
            if param_defaults.is_empty() {
                if kind == 0 { continue; }
                param_defaults.reserve_exact(param_count);
                param_defaults.resize_with(index, Default::default);
            }
            let (integer, string) = match kind {
                2 | 3 => (cursor.read_i64()?, String::new()),
                4 => (i64::from(cursor.read_u8()?), String::new()),
                5 => {
                    let index = cursor.read_varint()?;
                    (0, cursor.pool_str(pool, index)?.to_owned())
                }
                _ => (0, String::new()),
            };
            param_defaults.push((kind, integer, string));
        }
    }

    let (type_params, type_param_constraints) = if has_type_params {
        let type_param_count = cursor.read_u8()? as usize;
        let mut tps = Vec::with_capacity(type_param_count);
        let mut tcs = Vec::with_capacity(type_param_count);
        for _ in 0..type_param_count {
            let index = cursor.read_varint()?;
            tps.push(cursor.pool_str(pool, index)?.to_owned());
            tcs.push(read_constraint_bundle(cursor, pool)?);
        }
        (tps, tcs)
    } else {
        (Vec::new(), Vec::new())
    };

    let (custom_attributes, param_attributes) = if has_attrs {
        let ca = read_sig_attr_refs(cursor, pool)?;
        let mut pas = Vec::new();
        for index in 0..param_count {
            let attributes = read_sig_attr_refs(cursor, pool)?;
            if pas.is_empty() {
                if attributes.is_empty() { continue; }
                pas.reserve_exact(param_count);
                pas.resize_with(index, Default::default);
            }
            pas.push(attributes);
        }
        (ca, pas)
    } else {
        (Box::new([]) as Box<[crate::ir::AttributeRef]>, Vec::new())
    };

    signatures.push(FuncSig {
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
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A function with three parameters. The middle parameter optionally has
    // a string default and an attribute, so both padding and positions matter.
    fn parameter_metadata_signature(annotated: bool) -> FuncSig {
        let pool = ["Example", "void", "string", "value", "Tag", "make_tag"];
        let mut bytes = Vec::new();
        bytes.extend(1u32.to_le_bytes()); // one SIGS row
        let flags: u8 = 1 | if annotated { 16 | 64 } else { 0 }; // is_static + [opt|attrs]
        bytes.push(flags);
        bytes.push(0); // function name (varint)
        bytes.push(3); // parameter count (varint)
        bytes.push(1); // return type (varint)
        if annotated {
            bytes.push(3); // min_arg (varint)
            bytes.push(0xff); // no params array
        }
        for index in 0..3 {
            bytes.push(2); // parameter type (varint)
            bytes.push(3); // parameter name (varint)
            if annotated {
                if index == 1 {
                    bytes.push(5); // str default
                    bytes.push(3); // pool[3] = "value"
                } else {
                    bytes.push(0);
                }
            }
        }
        if annotated {
            bytes.push(0); // no method attributes
            for index in 0..3 {
                if index == 1 {
                    bytes.push(1); // 1 param attr
                    bytes.push(4); // Tag
                    bytes.push(5); // make_tag
                } else {
                    bytes.push(0);
                }
            }
        }
        read_sigs(&bytes, &pool).unwrap().pop().unwrap()
    }

    #[test]
    fn signature_elides_absent_parameter_metadata() {
        let signature = parameter_metadata_signature(false);
        assert_eq!(signature.param_count, 3);
        assert!(signature.param_defaults.is_empty());
        assert!(signature.param_attributes.is_empty());
    }

    #[test]
    fn populated_parameter_metadata_preserves_all_positions() {
        let signature = parameter_metadata_signature(true);
        assert_eq!(signature.param_defaults, [
            (0, 0, String::new()), (5, 0, "value".into()), (0, 0, String::new()),
        ]);
        assert_eq!(signature.param_attributes.len(), 3);
        assert!(signature.param_attributes[0].is_empty());
        assert_eq!(signature.param_attributes[1][0].type_name, "Tag");
        assert_eq!(signature.param_attributes[1][0].factory_func, "make_tag");
        assert!(signature.param_attributes[2].is_empty());
    }
}
