use super::{merge_with_base, needs_fixup, FieldSlot, TypeDesc};
use crate::object::{tokens::TypeId, TypeDescCold};

fn field(i: usize) -> FieldSlot {
    FieldSlot { name: format!("F{i:04}").into(), type_tag: "int".into(), visibility: 0 }
}

fn descriptor(own_fields: Vec<FieldSlot>, base: Option<&TypeDesc>) -> TypeDesc {
    let name = if base.is_some() { "Derived" } else { "Base" };
    let (fields, field_index, vtable, vtable_index) =
        merge_with_base(&own_fields, &[], &[], &[], name, base);
    let mut cold = TypeDescCold::default();
    cold.own_fields = own_fields.into();
    TypeDesc {
        name: name.into(), id: TypeId::UNRESOLVED,
        base_name: base.map(|td| td.name.clone()),
        class_flags: 0, visibility: 0,
        fields, field_index, vtable, vtable_index,
        cold: Some(Box::new(cold)),
    }
}

#[test]
fn wide_inherited_indexes_keep_field_slots_and_interface_aliases() {
    let fields: Vec<_> = (0..64).map(field).collect();
    let methods: Vec<Box<str>> = (0..64).map(|i| format!("Base.M{i}").into()).collect();
    let aliases = [("IReader#Get".into(), "M42".into())];
    let mut base = descriptor(Vec::new(), None);
    (base.fields, base.field_index, base.vtable, base.vtable_index) =
        merge_with_base(&fields, &methods, &[], &aliases, "Base", None);

    let (fields, field_index, vtable, vtable_index) = merge_with_base(
        &[field(42), field(64)], &["Derived.M42".into(), "Derived.M64".into()],
        &[false, false], &[], "Derived", Some(&base),
    );
    assert_eq!(fields.len(), 65);
    assert_eq!(field_index.get("F0042"), Some(&42));
    assert_eq!(field_index.get("F0064"), Some(&64));
    assert_eq!(vtable_index.get("M64"), Some(&64));
    assert_eq!(vtable_index.get("IReader#Get"), Some(&42));
    assert_eq!(vtable[42].1, "Derived.M42");
    assert_eq!(base.vtable[42].1, "Base.M42");
}

#[test]
fn field_collisions_keep_first_declaration_and_fixup_converges() {
    for width in [1, 31, 32, 64] {
        let base = descriptor((0..width).map(field).collect(), None);
        let shadow = |i| FieldSlot { type_tag: "str".into(), visibility: 1, ..field(i) };
        let own = vec![shadow(0), field(width), shadow(width), field(width + 1), shadow(width)];
        let child = descriptor(own, Some(&base));
        assert_eq!(child.fields.len(), width + 2);
        assert_eq!(child.field_index.len(), child.fields.len());
        for (i, slot) in child.fields.iter().enumerate() {
            assert_eq!(slot.name, field(i).name);
            assert_eq!(slot.type_tag.as_ref(), "int");
            assert_eq!(slot.visibility, 0);
            assert_eq!(child.field_index.get(&slot.name), Some(&i));
        }
        assert!(!needs_fixup(&child, &base));
        assert_eq!(base.field_index.len(), width);
        assert!(!base.field_index.contains_key(&field(width).name));
    }
}

#[test]
fn marker_base_clears_only_after_arrival_without_layout_changes() {
    let base = descriptor(vec![], None);
    let mut child = descriptor(vec![], Some(&base));
    child.cold.as_mut().unwrap().base_unmerged = true;
    let original = std::sync::Arc::new(child);
    let mut types = rustc_hash::FxHashMap::default();
    types.insert(original.name.clone(), original.clone());
    assert_eq!(super::try_fixup_inheritance(&mut types), 0);
    assert!(types["Derived"].base_unmerged());

    types.insert(base.name.clone(), std::sync::Arc::new(base));
    assert_eq!(super::try_fixup_inheritance(&mut types), 0);
    assert!(!types["Derived"].base_unmerged());
    assert!(original.base_unmerged());
    let settled = types["Derived"].clone();
    assert_eq!(super::try_fixup_inheritance(&mut types), 0);
    assert!(std::sync::Arc::ptr_eq(&settled, &types["Derived"]));
}

#[test]
fn unresolved_prefix_checks_visibility_even_when_name_and_type_match() {
    let base = descriptor(vec![field(0)], None);
    let mut child = descriptor(vec![field(0)], Some(&base));
    child.cold.as_mut().unwrap().base_unmerged = true;
    child.fields[0].visibility = 1;
    assert!(needs_fixup(&child, &base));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_inherited_fields() {
    use std::hint::black_box;
    use std::time::Instant;

    for (inherited, own, overlap) in [
        (0, 4, 0), (8, 8, 0), (0, 64, 0), (32, 32, 0), (128, 128, 0),
        (256, 16, 0), (128, 128, 128), (256, 0, 0),
    ] {
        let base = descriptor((0..inherited).map(field).collect(), None);
        let start = inherited - overlap;
        let mut child = descriptor((start..start + own).map(field).collect(), Some(&base));
        assert_eq!(child.fields.len(), inherited + own - overlap);
        assert!(!needs_fixup(&child, &base));
        let n = 400_000 / (inherited + own);
        let t = Instant::now();
        for _ in 0..n {
            black_box(merge_with_base(black_box(child.own_fields()), &[], &[], &[], "Derived",
                                      Some(black_box(&base))));
        }
        let merge_ns = t.elapsed().as_nanos() as f64 / n as f64;
        let check = |child: &TypeDesc| {
            let t = Instant::now();
            for _ in 0..n {
                black_box(needs_fixup(black_box(child), black_box(&base)));
            }
            t.elapsed().as_nanos() as f64 / n as f64
        };
        let check_ns = check(&child);
        child.cold.as_mut().unwrap().base_unmerged = true;
        assert!(!needs_fixup(&child, &base));
        let pending_ns = check(&child);
        println!("fields {inherited} {own} {overlap} {merge_ns:.2} {check_ns:.2} {pending_ns:.2}");
    }
}

fn method_descriptor(base: Option<&TypeDesc>, methods: &[&str], flags: &[bool]) -> TypeDesc {
    let mut td = descriptor(vec![], base);
    let own: Vec<Box<str>> = methods.iter().map(|m| format!("{}.{m}", td.name).into()).collect();
    (td.fields, td.field_index, td.vtable, td.vtable_index) =
        merge_with_base(&[], &own, flags, &[], &td.name, base);
    let cold = td.cold.as_mut().unwrap();
    cold.own_methods = own.into();
    cold.own_static_flags = flags.into();
    td
}

#[test]
fn method_fixup_counts_only_distinct_new_instance_slots() {
    let mut base = method_descriptor(None, &["Read", "Write"], &[]);
    base.vtable_index.insert("IReader#Read".into(), 0);
    for (names, flags, extra) in [
        (&[][..], &[][..], 0),
        (&["Read", "IReader#Read", "Static"], &[false, false, true], 0),
        (&["Read", "Next", "Next"], &[], 1),
        (&["Next", "Skip", "Next"], &[false, true], 1),
        (&["Next", "Last", "Next"], &[], 2),
    ] {
        let mut child = method_descriptor(Some(&base), names, flags);
        assert_eq!(child.vtable.len(), base.vtable.len() + extra);
        assert!(!needs_fixup(&child, &base));
        child.vtable.push(("Stale".into(), "Derived.Stale".into()));
        assert!(needs_fixup(&child, &base));
        child.vtable.truncate(base.vtable.len() + extra - 1);
        assert!(needs_fixup(&child, &base));
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_method_fixup() {
    use std::hint::black_box;
    use std::time::Instant;

    let base = method_descriptor(None, &["Read", "Write"], &[]);
    for (case, names, flags) in [
        ("empty", &[][..], &[][..]),
        ("override", &["Read"], &[]),
        ("static", &["Skip"], &[true]),
        ("one", &["Next"], &[]),
        ("duplicate", &["Next", "Read", "Next"], &[]),
        ("two", &["Next", "Last"], &[]),
        ("many", &["A", "B", "C", "D", "E", "F", "G", "H"], &[]),
    ] {
        let child = method_descriptor(Some(&base), names, flags);
        assert!(!needs_fixup(&child, &base));
        let mut samples = [0; 31];
        for elapsed in &mut samples {
            let start = Instant::now();
            for _ in 0..20_000 {
                black_box(needs_fixup(black_box(&child), black_box(&base)));
            }
            *elapsed = start.elapsed().as_nanos();
        }
        samples.sort_unstable();
        println!("method_fixup {case} ns={:.2}", samples[15] as f64 / 20_000.0);
    }
}
