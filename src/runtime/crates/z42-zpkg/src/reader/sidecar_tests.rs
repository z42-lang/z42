//! Tests for `.zsym` sidecar parsing rejection paths.
//!
//! Round-trip tests (write sidecar in C# → read in Rust → verify content)
//! are covered by golden tests under `src/tests/exception/sidecar_symbols/`.
//! These unit tests focus on Rust-side rejection of malformed / mispurposed
//! files.

use super::{parse_zbc_sidecar, parse_zpkg_sidecar, read_build_id};

// ── Helpers ──────────────────────────────────────────────────────────────────

/// Builds a minimal zbc header with the given flags + a single section directory
/// entry mapping to nothing (just enough to pass header validation).
fn make_zbc_header(major: u16, minor: u16, flags: u16, sec_count: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(16 + (sec_count as usize) * 12);
    v.extend_from_slice(b"ZBC\0");
    v.extend_from_slice(&major.to_le_bytes());
    v.extend_from_slice(&minor.to_le_bytes());
    v.extend_from_slice(&flags.to_le_bytes());
    v.extend_from_slice(&sec_count.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // reserved
    v
}

fn make_zpkg_header(major: u16, minor: u16, flags: u16, sec_count: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(16);
    v.extend_from_slice(b"ZPK\0");
    v.extend_from_slice(&major.to_le_bytes());
    v.extend_from_slice(&minor.to_le_bytes());
    v.extend_from_slice(&flags.to_le_bytes());
    v.extend_from_slice(&sec_count.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v
}

// ── Rejection paths ──────────────────────────────────────────────────────────

#[test]
fn parse_zbc_sidecar_rejects_non_zbc_magic() {
    let mut bytes = make_zbc_header(1, 3, 0x04, 0);
    bytes[0] = b'X';
    let err = parse_zbc_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("bad magic"), "{err}");
}

// Strict-pin policy (freeze-zbc-v1 / freeze-zpkg-v0): reader accepts
// only major.minor == ZBC_VERSION_* / ZPKG_VERSION_*. Tests that previously used
// pre-freeze "requires N+" semantics have been updated to use the current minor
// where SymOnly / BLID checks are reachable, and to use mismatched minors where
// the strict-pin reject path is being tested.

use crate::format::{ZBC_VERSION_MINOR, ZPKG_VERSION_MINOR};

#[test]
fn parse_zbc_sidecar_rejects_old_minor() {
    let bytes = make_zbc_header(1, ZBC_VERSION_MINOR - 1, 0x04, 0);
    let err = parse_zbc_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("regen via"), "{err}");
}

#[test]
fn parse_zbc_sidecar_rejects_when_symonly_flag_unset() {
    let bytes = make_zbc_header(1, ZBC_VERSION_MINOR, 0x00, 0);
    let err = parse_zbc_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("SymOnly"), "{err}");
}

#[test]
fn parse_zbc_sidecar_rejects_missing_blid() {
    let bytes = make_zbc_header(1, ZBC_VERSION_MINOR, 0x04, 0);
    let err = parse_zbc_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("BLID"), "{err}");
}

#[test]
fn parse_zpkg_sidecar_rejects_non_zpkg_magic() {
    let mut bytes = make_zpkg_header(0, ZPKG_VERSION_MINOR, 0x04, 0);
    bytes[0] = b'X';
    let err = parse_zpkg_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("bad magic"), "{err}");
}

#[test]
fn parse_zpkg_sidecar_rejects_old_minor() {
    let bytes = make_zpkg_header(0, ZPKG_VERSION_MINOR - 1, 0x04, 0);
    let err = parse_zpkg_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("regen via"), "{err}");
}

#[test]
fn parse_zpkg_sidecar_rejects_when_symonly_flag_unset() {
    let bytes = make_zpkg_header(0, ZPKG_VERSION_MINOR, 0x00, 0);
    let err = parse_zpkg_sidecar(&bytes).unwrap_err();
    assert!(err.to_string().contains("SymOnly"), "{err}");
}

// ── read_build_id behaviour ─────────────────────────────────────────────────

#[test]
fn read_build_id_returns_none_when_absent() {
    let bytes = make_zbc_header(1, 3, 0x00, 0);
    assert!(read_build_id(&bytes).is_none());
}

#[test]
fn read_build_id_returns_none_for_too_short_input() {
    let bytes: Vec<u8> = vec![0; 8]; // < 16 bytes header
    assert!(read_build_id(&bytes).is_none());
}

// ── LazySidecar behaviour ───────────────────────────────────────────────────

#[test]
fn lazy_sidecar_defers_parsing_until_queried() {
    let bad = make_zbc_header(1, ZBC_VERSION_MINOR, 0x04, 0).into_boxed_slice();
    let lazy = super::LazySidecar::from_zbc_bytes(bad, [0xAA; 16], 1);
    assert!(!lazy.is_loaded(), "sidecar must not parse before first debug query");
    assert!(lazy.line_table(0).is_empty());
    assert!(lazy.is_loaded(), "sidecar should cache result after first query");
    assert!(lazy.local_vars(0).is_empty());
}

#[test]
fn lazy_sidecar_missing_path_defers_io_and_returns_empty() {
    let path = std::path::PathBuf::from("/nonexistent/z42_lazy_sidecar_test.zsym");
    let lazy = super::LazySidecar::from_zpkg_path(path, [0x11; 16], vec![("Test".into(), 2)]);
    assert!(!lazy.is_loaded(), "path-backed sidecar must not read disk before query");
    assert!(lazy.line_table(0).is_empty());
    assert!(lazy.local_vars(1).is_empty());
    assert!(lazy.is_loaded());
}

#[test]
fn lazy_sidecar_zpkg_scopes_decoding_by_module_and_table_kind() {
    use crate::format::{ZPKG_MAGIC, ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR};

    fn push_varint(buf: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            buf.push(b);
            if v == 0 {
                break;
            }
        }
    }
    fn push_svarint(buf: &mut Vec<u8>, v: i32) {
        let zz = ((v << 1) ^ (v >> 31)) as u32 as u64;
        push_varint(buf, zz);
    }
    fn make_dbug(file_id_1based: u64, line: i32, var_name_idx: u64, var_reg: u64) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&1u32.to_le_bytes()); // func_count = 1
        push_varint(&mut d, 1); // line_count = 1
        push_svarint(&mut d, 0); // block
        push_svarint(&mut d, 0); // instr
        push_svarint(&mut d, line); // line
        push_svarint(&mut d, 4); // col
        d.push(1); // file changed
        push_varint(&mut d, file_id_1based);
        push_varint(&mut d, 1); // var_count = 1
        push_varint(&mut d, var_name_idx);
        push_varint(&mut d, var_reg);
        d
    }

    // String pool: 0="ModA", 1="ModB", 2="A.z42", 3="B.z42", 4="varA", 5="varB"
    let strings = ["ModA", "ModB", "A.z42", "B.z42", "varA", "varB"];
    let mut strs = Vec::new();
    strs.extend_from_slice(&(strings.len() as u32).to_le_bytes()); // seg_count
    for s in strings {
        push_varint(&mut strs, s.len() as u64);
        strs.extend_from_slice(s.as_bytes());
    }
    strs.extend_from_slice(&(strings.len() as u32).to_le_bytes()); // entry count
    for idx in 0..strings.len() {
        push_varint(&mut strs, 1); // 1 segment
        push_varint(&mut strs, idx as u64);
    }

    let dbug_a = make_dbug(3, 10, 4, 1); // file = pool[2] = "A.z42", var = pool[4] = "varA"
    let dbug_b = make_dbug(4, 20, 5, 2); // file = pool[3] = "B.z42", var = pool[5] = "varB"
    let mut mdbg = Vec::new();
    mdbg.extend_from_slice(&2u32.to_le_bytes()); // mod_count = 2
    for (ns_idx, dbug) in [(0u32, &dbug_a), (1u32, &dbug_b)] {
        mdbg.extend_from_slice(&ns_idx.to_le_bytes());
        mdbg.extend_from_slice(&1u32.to_le_bytes()); // func_count = 1
        mdbg.extend_from_slice(&0u32.to_le_bytes()); // frame_name_idx placeholder
        mdbg.extend_from_slice(&(dbug.len() as u32).to_le_bytes());
        mdbg.extend_from_slice(dbug);
    }

    let blid = [0x42u8; 16];
    let sections: [(&[u8; 4], &[u8]); 3] = [(b"STRS", &strs), (b"MDBG", &mdbg), (b"BLID", &blid)];
    let mut raw = Vec::new();
    raw.extend_from_slice(&ZPKG_MAGIC);
    raw.extend_from_slice(&ZPKG_VERSION_MAJOR.to_le_bytes());
    raw.extend_from_slice(&ZPKG_VERSION_MINOR.to_le_bytes());
    raw.extend_from_slice(&0x04u16.to_le_bytes()); // FlagSymOnly
    raw.extend_from_slice(&(sections.len() as u16).to_le_bytes());
    raw.extend_from_slice(&0u32.to_le_bytes());
    let mut offset = 16 + sections.len() * 12;
    for (tag, body) in sections {
        raw.extend_from_slice(tag);
        raw.extend_from_slice(&(offset as u32).to_le_bytes());
        raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
        offset += body.len();
    }
    for (_, body) in sections {
        raw.extend_from_slice(body);
    }

    let lazy = super::LazySidecar::from_zpkg_bytes(
        raw.into_boxed_slice(),
        blid,
        vec![("ModA".into(), 1), ("ModB".into(), 1)],
    );
    assert!(!lazy.is_loaded());

    // Querying module 0's line_table must NOT decode module 0's locals or module 1 at all.
    let lines_a = lazy.line_table(0);
    assert_eq!(lines_a.len(), 1);
    assert_eq!(lines_a[0].line, 10);
    assert_eq!(lines_a[0].file.as_deref(), Some("A.z42"));
    assert!(lazy.is_module_lines_loaded(0));
    assert!(!lazy.is_module_locals_loaded(0));
    assert!(!lazy.is_module_lines_loaded(1));
    assert!(!lazy.is_module_locals_loaded(1));

    // Querying module 1's local_vars must NOT decode module 1's lines or module 0's locals.
    let locals_b = lazy.local_vars(1);
    assert_eq!(locals_b.len(), 1);
    assert_eq!(&*locals_b[0].name, "varB");
    assert_eq!(locals_b[0].reg, 2);
    assert!(!lazy.is_module_locals_loaded(0));
    assert!(!lazy.is_module_lines_loaded(1));
    assert!(lazy.is_module_locals_loaded(1));
}


