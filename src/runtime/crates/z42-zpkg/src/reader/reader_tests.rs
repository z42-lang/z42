//! Phase 3 S3 (tokenize-ir-and-zbc-bump) IdMap unit tests.
//!
//! IdMap is the v1.0 wire-format token decoder. Pre-1.0 support was dropped
//! in S3c (pre-1.0 keeps no old-version compatibility).

use super::*;
use crate::format::{as_version_mismatch, FormatKind};

fn pool_for_test() -> Vec<String> {
    vec![
        "Demo.Aaa".to_owned(),     // pool[0]
        "Std.IO.Print".to_owned(), // pool[1]
        "Std.Math.Abs".to_owned(), // pool[2]
    ]
}

fn sigs_for_test(names: &[&str]) -> Vec<FuncSig> {
    names.iter().map(|&name| FuncSig {
        name: name.to_owned(),
        ..FuncSig::default()
    }).collect()
}

fn classes_for_test(names: &[&str]) -> Vec<ClassDesc> {
    names.iter().map(|&name| ClassDesc {
        name: name.to_owned(),
        ..ClassDesc::default()
    }).collect()
}

#[test]
fn local_token_uses_local_funcs_table() {
    let pool = pool_for_test();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let sigs = sigs_for_test(&["Demo.Main", "Demo.Helper"]);
    let classes = classes_for_test(&["Demo.Foo"]);
    let mut id_map = IdMap::for_v1(&pool, &sigs, &classes);

    // token < IMPORT_BASE → local index.
    let first = id_map.resolve_method(0, &mut shared_pool).unwrap();
    let first_again = id_map.resolve_method(0, &mut shared_pool).unwrap();
    assert_eq!(&*first, "Demo.Main");
    assert!(std::sync::Arc::ptr_eq(&first, &first_again));
    assert_eq!(&*id_map.resolve_method(1, &mut shared_pool).unwrap(), "Demo.Helper");
}

#[test]
fn import_token_uses_pool() {
    let pool = pool_for_test();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let sigs = sigs_for_test(&["Demo.Main"]);
    let mut id_map = IdMap::for_v1(&pool, &sigs, &[]);

    // token >= IMPORT_BASE → pool[token - IMPORT_BASE].
    let io_print = id_map.resolve_method(IMPORT_BASE_TOKEN + 1, &mut shared_pool).unwrap();
    let io_print_again = id_map.resolve_method(IMPORT_BASE_TOKEN + 1, &mut shared_pool).unwrap();
    assert_eq!(&*io_print, "Std.IO.Print");
    assert!(std::sync::Arc::ptr_eq(&io_print, &io_print_again));
    assert_eq!(&*id_map.resolve_method(IMPORT_BASE_TOKEN + 2, &mut shared_pool).unwrap(), "Std.Math.Abs");
}

#[test]
fn local_class_token_uses_local_classes_table() {
    let pool = pool_for_test();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let classes = classes_for_test(&["Demo.Foo", "Demo.Bar"]);
    let mut id_map = IdMap::for_v1(&pool, &[], &classes);

    assert_eq!(&*id_map.resolve_type(0, &mut shared_pool).unwrap(), "Demo.Foo");
    assert_eq!(&*id_map.resolve_type(1, &mut shared_pool).unwrap(), "Demo.Bar");
}

#[test]
fn unresolved_token_returns_diagnostic_placeholder() {
    let pool = pool_for_test();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut id_map = IdMap::for_v1(&pool, &[], &[]);

    // UNRESOLVED is encoded as 0xFFFF_FFFF, separately handled (not a pool idx).
    assert_eq!(&*id_map.resolve_method(UNRESOLVED_TOKEN, &mut shared_pool).unwrap(), "<unresolved>");
    assert_eq!(&*id_map.resolve_type(UNRESOLVED_TOKEN, &mut shared_pool).unwrap(), "<unresolved>");
}

#[test]
fn local_token_oob_errors() {
    let pool = pool_for_test();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let sigs = sigs_for_test(&["only_one"]);
    let mut id_map = IdMap::for_v1(&pool, &sigs, &[]);
    assert!(id_map.resolve_method(99, &mut shared_pool).is_err()); // local OOB
}

#[test]
fn import_token_to_oob_pool_errors() {
    let pool = pool_for_test();
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut id_map = IdMap::for_v1(&pool, &[], &[]);

    // IMPORT_BASE + huge → pool OOB
    let bad = IMPORT_BASE_TOKEN + 999;
    assert!(bad < UNRESOLVED_TOKEN); // not the UNRESOLVED sentinel
    assert!(id_map.resolve_method(bad, &mut shared_pool).is_err());
}

// ── Strict-pin version invariants (freeze-zbc-v1 + freeze-zpkg-v0) ────────────
//
// Mirror of C# Z42.Tests.Zbc.FormatInvariantTests + Z42.Tests.Zpkg.FormatInvariantTests.
// Constructs minimal byte streams to exercise reader version checks without
// needing a fully-formed zbc / zpkg (those would require compiling z42 source).

fn build_zbc_header(major: u16, minor: u16, flags: u16) -> Vec<u8> {
    let mut data = vec![0u8; 16];
    data[0..4].copy_from_slice(&ZBC_MAGIC);
    data[4..6].copy_from_slice(&major.to_le_bytes());
    data[6..8].copy_from_slice(&minor.to_le_bytes());
    data[8..10].copy_from_slice(&flags.to_le_bytes());
    // sec_count = 0, reserved = 0
    data
}

fn build_zpkg_header(major: u16, minor: u16, flags: u16) -> Vec<u8> {
    let mut data = vec![0u8; 16];
    data[0..4].copy_from_slice(&ZPKG_MAGIC);
    data[4..6].copy_from_slice(&major.to_le_bytes());
    data[6..8].copy_from_slice(&minor.to_le_bytes());
    data[8..10].copy_from_slice(&flags.to_le_bytes());
    data
}

#[test]
fn zbc_version_constants_pinned() {
    // A **ratchet**, not a cross-check — be precise about which question this
    // answers. It compares the reader constant against a literal, so bumping the
    // format cannot happen without someone consciously editing this line too
    // (`xtask test` does not run it; CI's `test-host` does). It reads nothing on
    // the writer side, so it cannot notice writer↔reader skew.
    //
    // The comment here used to claim "writer's claimed version matches what the
    // reader pins", which it never did. The real agreement check now lives in
    // `tests/format_fixture_versions.rs` ::
    // `writer_and_reader_pin_the_same_format_versions`, which parses
    // `ZbcFormat.z42` / `ZpkgWriter.z42` and compares against these constants.
    assert_eq!(ZBC_VERSION_MAJOR, 1, "zbc major locked at 1 by freeze-zbc-v1");
    assert_eq!(
        ZBC_VERSION_MINOR, 54,
        "zbc minor at 1.54 (compact DBUG and single register count; coupled with zpkg 0.60)"
    );
}

#[test]
fn zpkg_version_constants_pinned() {
    assert_eq!(ZPKG_VERSION_MAJOR, 0, "zpkg major locked at 0 by freeze-zpkg-v0");
    assert_eq!(ZPKG_VERSION_MINOR, 60, "zpkg minor at 0.60 (embeds zbc 1.54)");
}

#[test]
fn zbc_read_rejects_wrong_major() {
    let bytes = build_zbc_header(2, ZBC_VERSION_MINOR, 0);
    let err = read_zbc(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("major 2"), "unexpected error: {msg}");
    assert!(msg.contains("not supported"), "unexpected error: {msg}");
}

#[test]
fn zbc_read_rejects_pre_1_0() {
    let bytes = build_zbc_header(0, 9, 0);
    let err = read_zbc(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("major 0"), "unexpected error: {msg}");
}

#[test]
fn zbc_read_rejects_lower_minor() {
    if ZBC_VERSION_MINOR == 0 { return; }
    let bytes = build_zbc_header(ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR - 1, 0);
    let err = read_zbc(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("minor"), "unexpected error: {msg}");
    assert!(msg.contains("regen via"), "expected regen hint: {msg}");
}

#[test]
fn zbc_read_rejects_higher_minor() {
    let bytes = build_zbc_header(ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR + 1, 0);
    let err = read_zbc(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("minor"), "unexpected error: {msg}");
    assert!(msg.contains("regen via"), "expected regen hint: {msg}");
}

#[test]
fn zbc_sidecar_rejects_wrong_minor() {
    // sidecar requires SymOnly flag (0x04) — set it so we hit the version check first
    let bytes = build_zbc_header(ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR + 1, 0x04);
    let err = parse_zbc_sidecar(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("sidecar"), "unexpected error: {msg}");
    assert!(msg.contains("regen via"), "expected regen hint: {msg}");
}

#[test]
fn zpkg_read_rejects_wrong_major() {
    let bytes = build_zpkg_header(1, ZPKG_VERSION_MINOR, 0x01);
    let err = read_zpkg_modules(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("major 1"), "unexpected error: {msg}");
    assert!(msg.contains("not supported"), "unexpected error: {msg}");
}

#[test]
fn zpkg_read_rejects_lower_minor() {
    if ZPKG_VERSION_MINOR == 0 { return; }
    let bytes = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR - 1, 0x01);
    let err = read_zpkg_modules(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("minor"), "unexpected error: {msg}");
    assert!(msg.contains("regen via"), "expected regen hint: {msg}");
}

#[test]
fn zpkg_read_rejects_higher_minor() {
    let bytes = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR + 1, 0x01);
    let err = read_zpkg_modules(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("minor"), "unexpected error: {msg}");
    assert!(msg.contains("regen via"), "expected regen hint: {msg}");
}

#[test]
fn zpkg_sidecar_rejects_wrong_minor() {
    let bytes = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR + 1, 0x04);
    let err = parse_zpkg_sidecar(&bytes).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("sidecar"), "unexpected error: {msg}");
    assert!(msg.contains("regen via"), "expected regen hint: {msg}");
}

// ── add-struct-value-semantics (zbc 1.31): TYPE-section value-struct layout block ──

/// Build a minimal TYPE section holding one struct class with the given struct
/// layout block (size + reference bitmap). Mirrors the exact `read_type` field
/// order so the reader round-trips it.
fn build_type_section_one_struct(size: u32, ref_leaves: &[(u32, u8)]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&1u32.to_le_bytes());        // class count = 1
    b.extend_from_slice(&0u32.to_le_bytes());        // name_idx → pool[0]
    b.extend_from_slice(&u32::MAX.to_le_bytes());    // base_idx = none
    b.extend_from_slice(&0u16.to_le_bytes());        // field count = 0
    b.push(0u8);                                     // type-param count = 0
    b.extend_from_slice(&0u16.to_le_bytes());        // class attr count = 0
    b.push(crate::ir::CLASS_FLAG_STRUCT); // class_flags = struct
    b.push(0u8);                                     // class visibility = public (zbc 1.33, enforce-class-access)
    // zbc 1.45 (type-section-flags2-and-struct-fields): always-present class_flags2 u16,
    // immediately after visibility. 0 ⇒ the flag-gated per-field layout table is absent.
    // ⚠️ 漏它 → 读端多吃 2 字节 → 后面每个块都错位（症状是 struct 块读出垃圾 size / 越界）。
    // 🔴 这份手写 TYPE 记录在 **z42c 侧还有一份镜像**
    // （`src/compiler/z42c.emission/tests/zbcreader/constraint_bundle_tests.z42` 的 `_typeSection`）
    // —— 审计 R2「判据复制」的实例：改 TYPE 布局必须两边一起改，只改一边 CI 会分两轮报。
    b.extend_from_slice(&0u16.to_le_bytes());        // class_flags2 = 0
    b.extend_from_slice(&0u16.to_le_bytes());        // static field count = 0
    b.extend_from_slice(&0u16.to_le_bytes());        // interface count = 0
    // (no enum block: not CLASS_FLAG_ENUM; no iface-method block: not INTERFACE)
    // struct block (gated on CLASS_FLAG_STRUCT):
    b.extend_from_slice(&size.to_le_bytes());        // struct size
    b.extend_from_slice(&(ref_leaves.len() as u16).to_le_bytes()); // ref leaf count
    for &(off, kind) in ref_leaves {
        b.extend_from_slice(&off.to_le_bytes());
        b.push(kind);
    }
    // assoc-type-crosspkg (zbc 1.42): every TYPE record ends with an always-present
    // unified assoc block (assoc_count:u16 + …); count=0 here (no associated types).
    b.extend_from_slice(&0u16.to_le_bytes());        // assoc block count = 0
    b
}

#[test]
fn struct_layout_block_roundtrips_ref_bitmap() {
    // struct { s: string @0; n: int @16 } → size 20, one ArcString ref leaf @0.
    let pool = vec!["Demo.R".to_owned()];
    let sec = build_type_section_one_struct(20, &[(0, 1u8)]);
    let classes = read_type(&sec, &pool).expect("read_type");
    assert_eq!(classes.len(), 1);
    let sl = classes[0].struct_layout.as_ref().expect("struct class must carry a layout block");
    assert_eq!(sl.size, 20);
    assert_eq!(&*sl.ref_offsets, &[0u32]);
    assert_eq!(&*sl.ref_kinds, &[1u8]);
}

/// fix-interface-overload-dispatch: `class_flags2` bit1 gates the interface-slot table at
/// the very end of the record (after the assoc block).
#[test]
fn iface_slot_table_roundtrips_when_flags2_bit1_is_set() {
    let pool = vec!["Demo.S".to_owned(), "Demo.IPlain#Get".to_owned(), "Get$1$string".to_owned()];
    let mut sec = build_type_section_one_struct(0, &[]);
    // class_flags2 sits right after class_flags(u8) + visibility(u8): offset 4+4+4+2+1+2+1+1.
    let flags2_at = 4 + 4 + 4 + 2 + 1 + 2 + 1 + 1;
    sec[flags2_at..flags2_at + 2].copy_from_slice(&crate::ir::CLASS_FLAGS2_HAS_IFACE_SLOTS.to_le_bytes());
    sec.extend_from_slice(&1u16.to_le_bytes());      // slot count
    sec.extend_from_slice(&1u32.to_le_bytes());      // key → pool[1]
    sec.extend_from_slice(&2u32.to_le_bytes());      // impl → pool[2]
    let classes = read_type(&sec, &pool).expect("read_type");
    assert_eq!(&*classes[0].iface_slots, &[("Demo.IPlain#Get".to_owned(), "Get$1$string".to_owned())]);

    // bit clear ⇒ no table read (the record ends at the assoc block).
    let plain = read_type(&build_type_section_one_struct(0, &[]), &pool).expect("read_type");
    assert!(plain[0].iface_slots.is_empty());
}

#[test]
fn pure_primitive_struct_block_has_no_ref_leaves() {
    // struct { x: int @0; y: int @4 } → size 8, empty reference bitmap.
    let pool = vec!["Demo.P".to_owned()];
    let sec = build_type_section_one_struct(8, &[]);
    let classes = read_type(&sec, &pool).expect("read_type");
    let sl = classes[0].struct_layout.as_ref().expect("layout present");
    assert_eq!(sl.size, 8);
    assert!(sl.ref_offsets.is_empty(), "pure-primitive struct has no ref leaves");
}

// ── fix-version-mismatch-diagnosis  ──────────────────────────────
// A version mismatch is now a *typed* error (`FormatVersionMismatch`) so callers
// that warn-and-continue on ordinary read failures can hard-fail on this one.
// These tests pin both halves: the user-visible strings must not drift (they are
// the same text the pre- inline `bail!`s produced), and the type must
// stay recoverable from an anyhow chain that has been `.context(…)`-wrapped.

#[test]
fn zpkg_wrong_minor_is_a_typed_version_mismatch() {
    let bytes = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR + 1, 0x01);
    let err = read_zpkg_modules(&bytes).unwrap_err();
    let m = as_version_mismatch(&err).expect("should carry FormatVersionMismatch");
    assert_eq!(m.kind, FormatKind::Zpkg);
    assert_eq!(m.found, (ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR + 1));
    assert_eq!(m.writer, (ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR));
    assert!(!m.major_differs);
    assert_eq!(m.remedy(), "xtask build stdlib");
}

#[test]
fn zbc_wrong_minor_is_a_typed_version_mismatch() {
    let bytes = build_zbc_header(ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR + 1, 0);
    let err = read_zbc(&bytes).unwrap_err();
    let m = as_version_mismatch(&err).expect("should carry FormatVersionMismatch");
    assert_eq!(m.kind, FormatKind::Zbc);
    assert!(!m.major_differs);
    assert_eq!(m.remedy(), "xtask regen");
}

#[test]
fn version_mismatch_survives_context_wrapping() {
    // The real path wraps the reader error in `.context("cannot read zpkg
    // metadata")` (loader/artifact.rs) before app.rs sees it — the downcast must
    // still find it, or the hard-fail silently degrades back to a warning.
    use anyhow::Context;
    let bytes = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR + 1, 0x01);
    let err = read_zpkg_modules(&bytes)
        .context("cannot read zpkg metadata")
        .context("cannot parse zpkg `x.zpkg`")
        .unwrap_err();
    assert!(as_version_mismatch(&err).is_some(), "downcast lost through context()");
}

#[test]
fn version_mismatch_messages_are_unchanged() {
    // Byte-identical to the strings the inline bail!s produced.
    let zpkg = read_zpkg_modules(&build_zpkg_header(ZPKG_VERSION_MAJOR, 41, 0x01)).unwrap_err();
    assert_eq!(
        as_version_mismatch(&zpkg).unwrap().to_string(),
        format!(
            "zpkg minor 41 not supported (writer is at {ZPKG_VERSION_MAJOR}.{ZPKG_VERSION_MINOR}); \
             regen via xtask build stdlib"
        )
    );
    let zpkg_maj = read_zpkg_modules(&build_zpkg_header(9, ZPKG_VERSION_MINOR, 0x01)).unwrap_err();
    assert_eq!(
        as_version_mismatch(&zpkg_maj).unwrap().to_string(),
        format!("zpkg major 9 not supported (writer is at {ZPKG_VERSION_MAJOR})")
    );
    let zbc = read_zbc(&build_zbc_header(ZBC_VERSION_MAJOR, 7, 0)).unwrap_err();
    assert_eq!(
        as_version_mismatch(&zbc).unwrap().to_string(),
        format!("zbc minor 7 not supported (writer is at {ZBC_VERSION_MINOR}); regen via xtask regen")
    );
}

#[test]
fn ordinary_read_failures_are_not_version_mismatches() {
    // Guard the discrimination the fix depends on: a corrupt/unrelated file must
    // stay a plain error so app.rs keeps warn-and-continue for it.
    let mut bytes = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR, 0x01);
    bytes[0..4].copy_from_slice(b"XXXX");
    let err = read_zpkg_modules(&bytes).unwrap_err();
    assert!(as_version_mismatch(&err).is_none(), "bad magic must not read as a version mismatch");
}

#[test]
fn decode_load_method_witness_uses_a_varint_slot() {
    let pool: [&str; 0] = [];
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut map = IdMap::for_v1(&pool, &[], &[]);
    let mut local_strings = LocalStringPool::default();
    // 513 in LEB128 = [0x81, 0x04]
    let bytes = [OP_LOAD_METHOD_WITNESS, 3, 0x81, 0x04, OP_RET];
    let (instructions, _, target, max_reg) = decode_block(&bytes, 1, false, false, &pool, &mut shared_pool, &mut map, &mut local_strings).unwrap();
    assert!(matches!(&instructions[..], [Instruction::LoadMethodWitness { dst: 3, slot: 513 }]));
    assert_eq!(target, crate::ir::BranchTargets::NoBranch);
    assert_eq!(max_reg, 3);
}

#[test]
fn decode_method_struct_alloc_uses_a_varint_type_parameter_index() {
    let pool: [&str; 0] = [];
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut map = IdMap::for_v1(&pool, &[], &[]);
    let mut local_strings = LocalStringPool::default();
    // 513 in LEB128 = [0x81, 0x04]
    let bytes = [OP_METHOD_STRUCT_ALLOC, 3, 0x81, 0x04, OP_RET];
    let (instructions, _, _, max_reg) = decode_block(&bytes, 1, false, false, &pool, &mut shared_pool, &mut map, &mut local_strings).unwrap();
    assert!(matches!(&instructions[..], [Instruction::MethodStructAlloc { dst: 3, param_index: 513 }]));
    assert_eq!(max_reg, 3);
    assert!(decode_block(&bytes[..3], 1, false, false, &pool, &mut shared_pool, &mut map, &mut local_strings).is_err());
}

#[test]
fn decode_struct_copy_dynamic_uses_two_registers_without_a_size() {
    let pool: [&str; 0] = [];
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut map = IdMap::for_v1(&pool, &[], &[]);
    let mut local_strings = LocalStringPool::default();
    // wide_regs=true so src=513 fits in u16: [op, dst_lo, dst_hi, src_lo, src_hi, OP_RET]
    let bytes = [OP_STRUCT_COPY_DYNAMIC, 3, 0, 1, 2, OP_RET];
    let (instructions, _, _, _) = decode_block(&bytes, 1, true, false, &pool, &mut shared_pool, &mut map, &mut local_strings).unwrap();
    assert!(matches!(&instructions[..], [Instruction::StructCopyDynamic { dst: 3, src: 513 }]));
    assert_eq!(instructions[0].written_reg(), None);
    assert!(decode_block(&bytes[..4], 1, true, false, &pool, &mut shared_pool, &mut map, &mut local_strings).is_err());
}

fn zpkg_with_namespace_indices(pool: &[u8], indices: &[u32]) -> Vec<u8> {
    let mut data = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR, 0x01);
    data[10..12].copy_from_slice(&2u16.to_le_bytes());
    let strs_offset = 16 + 2 * 12;
    let nspc_offset = strs_offset + pool.len();
    data.extend_from_slice(b"STRS");
    data.extend_from_slice(&(strs_offset as u32).to_le_bytes());
    data.extend_from_slice(&(pool.len() as u32).to_le_bytes());
    data.extend_from_slice(b"NSPC");
    data.extend_from_slice(&(nspc_offset as u32).to_le_bytes());
    data.extend_from_slice(&(4 + 4 * indices.len() as u32).to_le_bytes());
    data.extend_from_slice(pool);
    data.extend_from_slice(&(indices.len() as u32).to_le_bytes());
    for index in indices {
        data.extend_from_slice(&index.to_le_bytes());
    }
    data
}

// Segments A and B, with entries A, B.A and A.B.
const NAMESPACE_POOL: &[u8] = &[2, 0, 0, 0, 1, b'A', 1, b'B', 3, 0, 0, 0, 1, 0, 2, 1, 0, 2, 0, 1];

#[test]
fn namespace_scan_preserves_order_and_duplicates() {
    let data = zpkg_with_namespace_indices(NAMESPACE_POOL, &[2, 0, 2]);
    let namespaces = read_zpkg_namespaces(&data).unwrap();
    assert_eq!(namespaces, ["A.B", "A", "A.B"]);
    assert_eq!(namespaces, read_zpkg_meta(&data).unwrap().namespaces);
}

#[test]
fn namespace_scan_validates_unused_string_entries() {
    let mut pool = NAMESPACE_POOL.to_vec();
    *pool.last_mut().unwrap() = 2;
    let data = zpkg_with_namespace_indices(&pool, &[0]);
    assert!(read_zpkg_namespaces(&data).is_err());
}

#[test]
fn namespace_scan_rejects_out_of_range_indices() {
    let data = zpkg_with_namespace_indices(NAMESPACE_POOL, &[3]);
    assert!(read_zpkg_namespaces(&data).is_err());
}

#[test]
fn packed_reader_loads_metadata_and_modules_from_one_buffer() {
    let bytes = include_bytes!("../../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg");
    let mut reader = ZpkgReader::new(bytes).unwrap();
    let meta = reader.metadata().unwrap();
    let modules = reader.modules().unwrap();
    assert!(meta.is_packed);
    assert_eq!(meta.namespaces, ["Demo.Minimal"]);
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].1, "Demo.Minimal");
    assert!(reader.impl_pairs().unwrap().is_empty());
}

const PACKED_TWO_MODULES: &[u8] = include_bytes!(
    "../../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-multi-module/source.zpkg"
);

#[test]
fn packed_members_read_consecutive_local_signatures() {
    let modules = read_zpkg_modules(PACKED_TWO_MODULES).unwrap();
    assert_eq!(modules.len(), 2);
    assert_eq!(modules[0].0.functions[0].name, "Demo.Multi.A.WidgetA.Value");
    assert_eq!(modules[1].0.functions[0].name, "Demo.Multi.B.WidgetB.Value");
}

#[test]
fn packed_module_counts_must_account_for_all_signatures() {
    let mut bytes = PACKED_TWO_MODULES.to_vec();
    let section_count = u16::from_le_bytes([bytes[10], bytes[11]]);
    let (sigs, _) = read_directory(&bytes, section_count).unwrap()[b"SIGS"];
    let count = u32::from_le_bytes(bytes[sigs..sigs + 4].try_into().unwrap());
    for invalid in [count - 1, count + 1] {
        bytes[sigs..sigs + 4].copy_from_slice(&invalid.to_le_bytes());
        assert!(read_zpkg_modules(&bytes).is_err());
    }
}

#[test]
fn string_pool_remaps_repeated_indices_in_first_use_order() {
    let global = ["same", "other", "same"].map(String::from);
    let mut local_strings = LocalStringPool::default();
    let indices: Vec<u32> = [2, 1, 2, 99, 0, 99]
        .into_iter()
        .map(|idx| local_strings.intern(idx, &global))
        .collect();
    assert_eq!(local_strings.into_vec(), ["same", "other", "", "same"]);
    assert_eq!(indices, [0, 1, 0, 2, 3, 2]);
}

#[test]
fn indexed_reader_loads_metadata_and_file_entries_from_one_buffer() {
    let bytes = include_bytes!("../../../../../compiler/z42.package/tests/fixtures/zpkg-format/indexed-minimal/source.zpkg");
    let mut reader = ZpkgReader::new(bytes).unwrap();
    let meta = reader.metadata().unwrap();
    let files = reader.file_entries().unwrap();
    assert!(!meta.is_packed);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].rel, "source.zbc");
    assert_ne!(files[0].zbc_hash, [0; 16]);
    assert!(reader.section(b"SIGS").is_none());
    assert!(reader.impl_pairs().unwrap().is_empty());
}

fn candidate_package_with_deps(deps: &[u8]) -> Vec<u8> {
    let mut data = zpkg_with_namespace_indices(NAMESPACE_POOL, &[2]);
    data[10..12].copy_from_slice(&3u16.to_le_bytes());
    for offset_field in [20, 32] {
        let offset = u32::from_le_bytes(data[offset_field..offset_field + 4].try_into().unwrap());
        data[offset_field..offset_field + 4].copy_from_slice(&(offset + 12).to_le_bytes());
    }
    let deps_offset = (data.len() + 12) as u32;
    let mut directory_entry = b"DEPS".to_vec();
    directory_entry.extend_from_slice(&deps_offset.to_le_bytes());
    directory_entry.extend_from_slice(&(deps.len() as u32).to_le_bytes());
    data.splice(40..40, directory_entry);
    data.extend_from_slice(deps);
    data
}

#[test]
fn named_candidate_validates_dependency_references() {
    // One dependency, with a filename and one symbol.
    let mut deps = [1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
    let data = candidate_package_with_deps(&deps);
    assert_eq!(read_zpkg_candidate_namespaces(&data).unwrap(), ["A.B"]);
    assert_eq!(read_zpkg_meta(&data).unwrap().dependencies[0].symbols, ["B.A"]);

    deps[12] = 3;
    let invalid_symbol = candidate_package_with_deps(&deps);
    assert!(read_zpkg_candidate_namespaces(&invalid_symbol).is_err());
    assert!(read_zpkg_meta(&invalid_symbol).is_err());

    let truncated = candidate_package_with_deps(&deps[..15]);
    assert!(read_zpkg_candidate_namespaces(&truncated).is_err());
    assert!(read_zpkg_meta(&truncated).is_err());
}

#[test]
fn named_candidate_preserves_strict_version_check() {
    let data = build_zpkg_header(ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR + 1, 0);
    let err = read_zpkg_candidate_namespaces(&data).unwrap_err();
    assert!(as_version_mismatch(&err).is_some());
}

#[test]
fn section_directory_handles_inline_and_overflow_entries() {
    let mut dir = SectionDirectory::new();
    for i in 0..20u8 {
        let name = [b'S', b'0' + (i / 10), b'0' + (i % 10), b'_'];
        dir.insert(name, (i as usize * 16, i as usize + 1));
    }
    // Overwrite an inline entry and an overflow entry.
    dir.insert(*b"S00_", (999, 42));
    dir.insert(*b"S19_", (888, 77));

    assert_eq!(dir.get(b"S00_"), Some(&(999, 42)));
    assert_eq!(dir.get(b"S15_"), Some(&(15 * 16, 16)));
    assert_eq!(dir.get(b"S16_"), Some(&(16 * 16, 17)));
    assert_eq!(dir.get(b"S19_"), Some(&(888, 77)));
    assert_eq!(dir.get(b"MISS"), None);
}

#[test]
fn block_label_borrows_static_names_below_256_and_owns_above() {
    use std::borrow::Cow;
    assert!(matches!(block_label(0), Cow::Borrowed("entry")));
    assert!(matches!(block_label(1), Cow::Borrowed("block_1")));
    assert!(matches!(block_label(255), Cow::Borrowed("block_255")));
    assert!(matches!(block_label(256), Cow::Owned(ref s) if s == "block_256"));
}

#[test]
fn decode_block_remaps_const_str_inline_via_local_string_pool() {
    let pool = ["alpha", "beta", "gamma"];
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut map = IdMap::for_v1(&pool, &[], &[]);
    let mut local_strings = LocalStringPool::default();
    // ConstStr dst=0 idx=2 ("gamma"), ConstStr dst=1 idx=0 ("alpha"), ConstStr dst=2 idx=2 (dedup -> 0), Br label=1
    let bytes = [
        OP_CONST_STR, 0, 2,
        OP_CONST_STR, 1, 0,
        OP_CONST_STR, 2, 2,
        OP_BR, 1,
    ];

    let (instrs, term, target, max_reg) = decode_block(&bytes, 2, false, false, &pool, &mut shared_pool, &mut map, &mut local_strings).unwrap();
    assert!(matches!(
        &instrs[..],
        [
            Instruction::ConstStr { dst: 0, idx: 0 },
            Instruction::ConstStr { dst: 1, idx: 1 },
            Instruction::ConstStr { dst: 2, idx: 0 },
        ]
    ));
    assert!(matches!(term, Terminator::Br { ref label } if label == "block_1"));
    assert_eq!(target, crate::ir::BranchTargets::Br(1));
    assert_eq!(max_reg, 2);
    assert_eq!(local_strings.into_vec(), vec!["gamma", "alpha"]);
}

#[test]
fn cursor_zigzag_svarint32_and_svarint64_roundtrip_edge_values() {
    fn enc_u64(mut u: u64, out: &mut Vec<u8>) {
        while u >= 0x80 {
            out.push(((u & 0x7F) as u8) | 0x80);
            u >>= 7;
        }
        out.push(u as u8);
    }
    let vals32 = [0i32, 1, -1, 63, -64, 64, -65, 123456, -123456, i32::MAX, i32::MIN];
    let mut buf32 = Vec::new();
    for &v in &vals32 {
        let zz = ((v << 1) ^ (v >> 31)) as u32;
        enc_u64(zz as u64, &mut buf32);
    }
    let mut c32 = Cursor::new(&buf32);
    for &v in &vals32 {
        assert_eq!(c32.read_svarint32().unwrap(), v);
    }
    assert_eq!(c32.remaining(), 0);

    let vals64 = [0i64, 1, -1, 63, -64, 64, -65, i32::MAX as i64, i32::MIN as i64, i64::MAX, i64::MIN];
    let mut buf64 = Vec::new();
    for &v in &vals64 {
        let zz = ((v << 1) ^ (v >> 63)) as u64;
        enc_u64(zz, &mut buf64);
    }
    let mut c64 = Cursor::new(&buf64);
    for &v in &vals64 {
        assert_eq!(c64.read_svarint64().unwrap(), v);
    }
    assert_eq!(c64.remaining(), 0);
}

#[test]
fn cursor_compact_tok_decodes_unresolved_local_and_import() {
    // 0 -> UNRESOLVED, 1 -> local 0, 2 -> import 0, 3 -> local 1, 4 -> import 1
    let buf = [0u8, 1, 2, 3, 4];
    let mut c = Cursor::new(&buf);
    assert_eq!(c.read_compact_tok().unwrap(), UNRESOLVED_TOKEN);
    assert_eq!(c.read_compact_tok().unwrap(), 0);
    assert_eq!(c.read_compact_tok().unwrap(), IMPORT_BASE_TOKEN | 0);
    assert_eq!(c.read_compact_tok().unwrap(), 1);
    assert_eq!(c.read_compact_tok().unwrap(), IMPORT_BASE_TOKEN | 1);
}

#[test]
fn read_regt_unpacks_odd_and_even_nibble_counts() {
    use crate::IrType;
    // 2 functions: func 0 has 3 regs [I32, U64, Ref], func 1 has 0 regs
    let mut sec = Vec::new();
    sec.extend_from_slice(&2u32.to_le_bytes());
    sec.push(3); // reg_count = 3 (varint)
    sec.push(((IrType::I32 as u8) & 0x0F) | (((IrType::U64 as u8) & 0x0F) << 4));
    sec.push((IrType::Ref as u8) & 0x0F);
    sec.push(0); // reg_count = 0 (varint)
    let regt = read_regt(&sec).unwrap();
    assert_eq!(regt.len(), 2);
    assert_eq!(&*regt[0], &[IrType::I32, IrType::U64, IrType::Ref]);
    assert!(regt[1].is_empty());
}

#[test]
fn decode_generic_type_args_share_pool_arc_allocations() {
    use super::instr_decode::decode_block;
    use super::opcodes::{OP_CALL_GENERIC, OP_OBJ_NEW, OP_RET, OP_TYPEOF, OP_VCALL_GENERIC};
    use crate::ir::Instruction;

    let pool = vec![
        "Demo.TypeArg".to_owned(), // pool[0]
        "Demo.Method".to_owned(),  // pool[1]
        "Demo.Type".to_owned(),    // pool[2]
    ];
    let sigs = sigs_for_test(&["Demo.Callee", "Demo.Ctor"]);
    let classes = classes_for_test(&["Demo.Box"]);
    let mut id_map = IdMap::for_v1(&pool, &sigs, &classes);
    let mut shared_pool = SharedStrPool::new(pool.len());
    let mut local_strings = LocalStringPool::default();

    let mut bytes = Vec::new();
    // 1. CallGeneric: dst=0, tok=local(0) -> compact 1, mta=[pool[0]], args=[]
    bytes.extend_from_slice(&[OP_CALL_GENERIC, 0, 1, 1, 0, 0]);
    // 2. VCallGeneric: dst=1, method=pool[1], obj=0, mta=[pool[0]], args=[]
    bytes.extend_from_slice(&[OP_VCALL_GENERIC, 1, 1, 0, 1, 0, 0]);
    // 3. ObjNew: dst=2, class=local(0)->1, ctor=local(1)->3, args=[], t_count=1, pool[0], flags=0
    bytes.extend_from_slice(&[OP_OBJ_NEW, 2, 1, 3, 0, 1, 0, 0]);
    // 4. Typeof: dst=3, type_name=pool[2], t_count=1, pool[0]
    bytes.extend_from_slice(&[OP_TYPEOF, 3, 2, 1, 0]);
    // Terminator: RetVoid
    bytes.push(OP_RET);

    let (instrs, _, _, _) = decode_block(
        &bytes,
        1,
        false,
        false,
        &pool,
        &mut shared_pool,
        &mut id_map,
        &mut local_strings,
    )
    .unwrap();
    assert_eq!(instrs.len(), 4);

    let Instruction::Call(c) = &instrs[0] else { panic!("expected Call") };
    let Instruction::VCall(v) = &instrs[1] else { panic!("expected VCall") };
    let Instruction::ObjNew(o) = &instrs[2] else { panic!("expected ObjNew") };
    let Instruction::Typeof(t) = &instrs[3] else { panic!("expected Typeof") };

    assert_eq!(&*c.method_type_args[0], "Demo.TypeArg");
    assert!(std::sync::Arc::ptr_eq(&c.method_type_args[0], &v.method_type_args[0]));
    assert!(std::sync::Arc::ptr_eq(&c.method_type_args[0], &o.type_args[0]));
    assert!(std::sync::Arc::ptr_eq(&c.method_type_args[0], &t.type_args[0]));
}
