use super::*;

fn build_sample_rmet() -> Vec<u8> {
    let mut strings = Vec::new();
    let mut intern = |s: &str| -> (u32, u32) {
        let off = strings.len() as u32;
        strings.extend_from_slice(s.as_bytes());
        (off, s.len() as u32)
    };
    let (t_name_o, t_name_l) = intern("Point");
    let (t_full_o, t_full_l) = intern("Demo.Point");
    let (fx_o, fx_l) = intern("X");
    let (ft_o, ft_l) = intern("int");
    let (m_o, m_l) = intern("Demo.Point.Length");
    let (mr_o, mr_l) = intern("double");

    let header = ZpkgMetaHeader {
        magic: RMET_MAGIC,
        version: RMET_VERSION,
        flags: 0,
        type_count: 1,
        field_count: 1,
        method_count: 1,
        str_bytes_len: strings.len() as u32,
        types_off: 48,
        fields_off: 48 + 40,
        methods_off: 48 + 40 + 32,
        strings_off: 48 + 40 + 32 + 32,
        _reserved: [0, 0],
    };
    let tdef = ZpkgTypeDef {
        header: ZpkgMemberHeader { kind_and_flags: RMET_KIND_TYPE | (0x04 << 8), name_off: t_name_o, name_len: t_name_l },
        full_name_off: t_full_o,
        full_name_len: t_full_l,
        field_start: 0,
        field_count: 1,
        static_field_count: 0,
        method_start: 0,
        method_count: 1,
        type_param_count: 0,
        class_flags2: 0,
    };
    let fdef = ZpkgFieldDef {
        header: ZpkgMemberHeader { kind_and_flags: RMET_KIND_FIELD | (1 << 9), name_off: fx_o, name_len: fx_l },
        type_name_off: ft_o,
        type_name_len: ft_l,
        declaring_type_idx: 0,
        slot_index: 0,
        byte_offset: 0,
    };
    let mdef = ZpkgMethodDef {
        header: ZpkgMemberHeader { kind_and_flags: RMET_KIND_METHOD | (1 << 9), name_off: m_o, name_len: m_l },
        ret_type_off: mr_o,
        ret_type_len: mr_l,
        declaring_type_idx: 0,
        func_row: 7,
        param_count: 1,
        min_arg: 1,
    };

    let mut out = Vec::new();
    let push_pod = |buf: &mut Vec<u8>, ptr: *const u8, len: usize| {
        buf.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
    };
    push_pod(&mut out, (&header as *const ZpkgMetaHeader).cast(), std::mem::size_of::<ZpkgMetaHeader>());
    push_pod(&mut out, (&tdef as *const ZpkgTypeDef).cast(), std::mem::size_of::<ZpkgTypeDef>());
    push_pod(&mut out, (&fdef as *const ZpkgFieldDef).cast(), std::mem::size_of::<ZpkgFieldDef>());
    push_pod(&mut out, (&mdef as *const ZpkgMethodDef).cast(), std::mem::size_of::<ZpkgMethodDef>());
    out.extend_from_slice(&strings);
    while out.len() % 8 != 0 {
        out.push(0);
    }
    out
}

#[test]
fn parses_rmet_zero_copy_and_resolves_pinned_field_pointers() {
    let rmet = build_sample_rmet();
    let meta = MmapZpkgMeta::from_rmet_bytes(&rmet).expect("valid RMET");
    assert_eq!(meta.types().len(), 1);
    assert_eq!(meta.fields().len(), 1);
    assert_eq!(meta.methods().len(), 1);

    let td = &meta.types()[0];
    assert_eq!(meta.str_at(td.header.name_off, td.header.name_len), "Point");
    assert_eq!(meta.str_at(td.full_name_off, td.full_name_len), "Demo.Point");
    assert_eq!(meta.find_type_index("Demo.Point"), Some(0));

    let fptr = meta.field_ptr_of("Demo.Point", 0, false).expect("field ptr");
    let f = unsafe { &*fptr };
    assert_eq!(meta.str_at(f.header.name_off, f.header.name_len), "X");
    assert_eq!(meta.str_at(f.type_name_off, f.type_name_len), "int");
    assert_eq!(f.byte_offset, 0);
}

#[test]
fn rejects_truncated_or_bad_magic_rmet() {
    assert!(MmapZpkgMeta::from_rmet_bytes(&[0u8; 16]).is_err());
    let mut bad = build_sample_rmet();
    bad[0] = b'X';
    assert!(MmapZpkgMeta::from_rmet_bytes(&bad).is_err());
}
