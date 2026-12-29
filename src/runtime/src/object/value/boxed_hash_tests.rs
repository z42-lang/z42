//! add-value-hash-ref-leaves：引用叶子的哈希贡献——object/array 走地址身份哈希（此前常量 0，
//! 引用叶子互异的 struct 全落同一桶），string 走内容，null/委托保持常量。

use super::*;
use crate::gc::Heap;
use crate::object::{NativeData, TypeDesc};
use std::sync::Arc;

fn plain_td(name: &str) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: name.to_string(), base_name: None,
        fields: Vec::new(), field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(), owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None, id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

fn new_object(heap: &Heap) -> Value {
    match heap.alloc_object(plain_td("Demo.Cell"), Vec::new(), NativeData::None) {
        Value::Object(gc) => Value::Object(gc),
        other => panic!("expected a fresh object, got {other:?}"),
    }
}

#[test]
fn object_leaf_hash_separates_distinct_objects() {
    let heap = Heap::default();
    let a = new_object(&heap);
    let b = new_object(&heap);
    // 此前两者贡献同为 0 ⇒ 哈希相同（全落同一桶）；现在按地址身份散布。
    // fmix64 混合下碰撞概率 2^-31，与 obj_hash_code 同底。
    assert_ne!(hash_struct_payload(&[], &[a.clone()]), hash_struct_payload(&[], &[b]));
}

#[test]
fn object_leaf_hash_is_stable_and_contract_holds() {
    let heap = Heap::default();
    let a = new_object(&heap);
    let h1 = hash_struct_payload(&[1, 2], &[a.clone()]);
    let h2 = hash_struct_payload(&[1, 2], &[a.clone()]);   // 同一引用（同值 struct）⇒ 同哈希
    assert_eq!(h1, h2);
    assert!(h1 >= 0);                                       // 非负（Dictionary 契约）
}

#[test]
fn string_leaf_hashes_content_null_leaf_contributes_nothing() {
    let s1 = Value::Str("a".into());
    let s2 = Value::Str("a".into());
    assert_eq!(hash_struct_payload(&[], &[s1]), hash_struct_payload(&[], &[s2]));   // 内容相等 ⇒ 同哈希
    assert_ne!(hash_struct_payload(&[], &[Value::Str("a".into())]),
               hash_struct_payload(&[], &[Value::Str("b".into())]));
    // null 叶子是常量贡献：FNV 对每个叶子都有一步乘法进位（xor 0 仍乘 prime）⇒ 有 null 叶子
    // 与无叶子哈希不同，但同形状同 null 的两个 struct 哈希相同——null 相等语义下契约成立。
    assert_ne!(hash_struct_payload(&[], &[Value::Null]), hash_struct_payload(&[], &[]));
    assert_eq!(hash_struct_payload(&[1], &[Value::Null]), hash_struct_payload(&[1], &[Value::Null]));
}

#[test]
fn borrowed_float_hash_matches_normalized_snapshot() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&i32::MIN.to_le_bytes());
    bytes.extend_from_slice(&(-0.0_f32).to_le_bytes());
    bytes.extend_from_slice(&(-2.5_f64).to_le_bytes());
    bytes.extend_from_slice(&(-0.0_f64).to_le_bytes());
    bytes.push(17);
    let ranges = [4..8, 8..16, 16..24];
    let refs = [Value::Str("field".into()), Value::Null];
    let mut normalized = bytes.clone();
    normalize_signed_zero(&mut normalized, &ranges).unwrap();

    assert_eq!(normalized[7], 0);
    assert_eq!(normalized[15], 0xc0);
    assert_eq!(normalized[23], 0);
    assert_eq!(hash_struct_with_floats(&bytes, &refs, &ranges).unwrap(),
               hash_struct_payload(&normalized, &refs));
}

#[test]
fn primitive_cell_hash_matches_snapshots_for_all_tail_widths() {
    let mut words = [0_u64; 24];
    for (i, word) in words.iter_mut().enumerate() {
        *word = 0x0180_23fe_4576_abcd_u64.rotate_left(i as u32);
    }
    for len in 0..=std::mem::size_of_val(&words) {
        // SAFETY: aligned storage lives for this iteration and is read only through Cells.
        let cells = unsafe { super::super::Cells::from_raw(words.as_mut_ptr().cast(), len) };
        let mut bytes = vec![0; len];
        assert!(cells.copy_out(0, &mut bytes));
        assert_eq!(hash_primitive_cells(cells), hash_struct_payload(&bytes, &[]), "length {len}");
    }
}

#[test]
fn string_leaf_memoizes_and_matches_full_fnv_across_bit31() {
    use crate::object::Str;
    let reference = |bytes: &[u8], strs: &[&str]| -> i64 {
        let mut h = hash_bytes(FNV_OFFSET, bytes);
        for s in strs {
            let rh = hash_bytes(FNV_OFFSET, s.as_bytes());
            h = (h ^ rh).wrapping_mul(FNV_PRIME);
        }
        (h & 0x7fff_ffff) as i64
    };
    // Exercise strings whose raw 32-bit FNV-1a has bit 31 = 0 and bit 31 = 1 in non-final and final positions.
    let cases = ["", "a", "b", "hello, world", "z42::runtime::boxed_hash", "é😀中/path\\file"];
    let mut saw_high_bit = false;
    for a in cases {
        saw_high_bit |= (hash_bytes(FNV_OFFSET, a.as_bytes()) & 0x8000_0000) != 0;
        let sa = Str::new_leaked(a);
        assert_eq!(sa.memoized_hash_code(), None);
        for b in cases {
            let sb = Str::new_leaked(b);
            let got = hash_struct_payload(&[0x12, 0x34], &[Value::Str(sa), Value::Str(sb)]);
            assert_eq!(got, reference(&[0x12, 0x34], &[a, b]), "pair ({a:?}, {b:?})");
        }
        if !a.is_empty() {
            assert!(sa.memoized_hash_code().is_some(), "struct hash must populate Str memo for {a:?}");
        }
    }
    assert!(saw_high_bit, "test corpus must cover a string with bit 31 set in raw FNV-1a");
}
