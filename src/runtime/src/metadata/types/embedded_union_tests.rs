use super::*;
use crate::zpkg::ir::{
    FieldDesc, StructFieldEntry, StructLayoutDesc, UnionLayoutDesc, UnionLayoutEntry, UnionLayoutNode,
};

fn message() -> ClassDesc {
    ClassDesc {
        name: "$union.Demo.Message".into(),
        struct_layout: Some(StructLayoutDesc { size: 16, ..Default::default() }),
        union_layout: Some(std::sync::Arc::new(UnionLayoutDesc {
            nodes: Box::new([UnionLayoutNode {
                size: 16, align: 8, tag_bytes: 1, reference_count: 1,
                cases: Box::new([Box::new([]), Box::new([UnionLayoutEntry {
                    offset: 8, slot: 0, child: None,
                }])]),
            }]),
        })),
        ..Default::default()
    }
}

fn wrapper(name: &str, field: &str, size: u32) -> ClassDesc {
    ClassDesc {
        name: name.into(),
        struct_layout: Some(StructLayoutDesc { size: size + 8, ..Default::default() }),
        fields: Box::new([FieldDesc {
            name: "Value".into(), type_tag: field.into(), attributes: Box::new([]), visibility: 0,
        }]),
        struct_field_table: Box::new([StructFieldEntry { offset: 8, size, kind: STRUCT_LEAF_STRUCT }]),
        ..Default::default()
    }
}

#[test]
fn nested_offsets_use_the_nominal_field_key() {
    let frame = wrapper("$embedded.Demo.Frame", "$union.Demo.Message", 16);
    let packet = wrapper("Packet", "Demo.Frame", 24);
    let regions = build(&[packet, frame, message()]).unwrap();
    assert_eq!(regions["Packet"][0].offset, 16);
    assert_eq!(regions["Packet"][0].refs(), 0..1);
}

#[test]
fn invalid_imports_do_not_silently_lose_gc_slots() {
    let frame = wrapper("$embedded.Demo.Frame", "$union.Demo.Message", 16);
    let packet = wrapper("Packet", "Demo.Frame", 16);
    let local = wrapper("Demo.Frame", "$union.Demo.Message", 16);
    assert!(build(&[frame.clone()]).is_err());
    assert!(build(&[frame.clone(), packet, message()]).is_err());
    assert!(build(&[local, frame, message()]).is_err());
}

#[test]
fn auto_reordered_fields_validate_cleanly() {
    use crate::object::STRUCT_LEAF_PRIM;
    use crate::zpkg::ir::ObjectLayoutDesc;

    let frame = ClassDesc {
        name: "Demo.Frame".into(),
        struct_layout: Some(StructLayoutDesc { size: 24, ..Default::default() }),
        fields: Box::new([
            FieldDesc { name: "Tag".into(), type_tag: "int".into(), attributes: Box::new([]), visibility: 0 },
            FieldDesc { name: "Msg".into(), type_tag: "$union.Demo.Message".into(), attributes: Box::new([]), visibility: 0 },
        ]),
        struct_field_table: Box::new([
            StructFieldEntry { offset: 16, size: 4, kind: STRUCT_LEAF_PRIM },
            StructFieldEntry { offset: 0, size: 16, kind: STRUCT_LEAF_STRUCT },
        ]),
        ..Default::default()
    };
    let host_class = ClassDesc {
        name: "Demo.Host".into(),
        fields: Box::new([
            FieldDesc { name: "Flag".into(), type_tag: "byte".into(), attributes: Box::new([]), visibility: 0 },
            FieldDesc { name: "Frame".into(), type_tag: "Demo.Frame".into(), attributes: Box::new([]), visibility: 0 },
        ]),
        object_layout: Some(ObjectLayoutDesc {
            size: 32,
            field_offsets: Box::new([24, 0]),
            field_sizes: Box::new([1, 24]),
            field_kinds: Box::new([STRUCT_LEAF_PRIM, STRUCT_LEAF_STRUCT]),
            ref_offsets: Box::new([]),
            ref_kinds: Box::new([]),
        }),
        ..Default::default()
    };
    let regions = build(&[host_class, frame, message()]).unwrap();
    assert_eq!(regions["Demo.Frame"][0].offset, 0);
}

#[test]
fn extent_validation_matches_pairwise_rules() {
    // Include zero-sized members, reordered fields, containment and a boundary overflow.
    let cells = [(0, 0), (0, 1), (0, 3), (1, 0), (1, 2), (3, 1), (3, 2), (u32::MAX, 2)];
    for a in cells {
        for b in cells {
            for c in cells {
                let spans: [(u32, u32); 3] = [a, b, c];
                for mask in 0..8 {
                    let tagged: Vec<usize> = (0..3).filter(|i| mask & (1 << i) != 0).collect();
                    let end = |(offset, size): (u32, u32)| u64::from(offset) + u64::from(size);
                    let valid = spans.iter().all(|&span| end(span) <= 4)
                        && tagged.iter().all(|&i| spans.iter().enumerate().all(|(j, &other)| {
                            i == j || other.1 == 0 || u64::from(other.0) >= end(spans[i])
                                || end(other) <= u64::from(spans[i].0)
                        }));
                    assert_eq!(validate_extents("T", 4, &spans, &tagged).is_ok(), valid,
                        "spans={spans:?}, tagged={tagged:?}");
                }
            }
        }
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_union_extents() {
    use std::hint::black_box;
    use std::time::Instant;

    for (width, count, order) in [
        (2, 1, "asc"), (8, 1, "asc"), (64, 1, "asc"), (64, 32, "asc"),
        (512, 256, "asc"), (8, 1, "desc"), (64, 32, "desc"),
        (8, 1, "mixed"), (64, 32, "mixed"),
    ] {
        let mut spans: Vec<_> = (0..width).map(|i| (i * 16, 16)).collect();
        match order {
            "desc" => spans.reverse(),
            "mixed" => spans.rotate_left(1),
            _ => {}
        }
        let tagged: Vec<usize> = (0..count).map(|i| i * 2).collect();
        let n = (500_000 / (width * count as u32)).max(16);
        let mut samples = Vec::new();
        for _ in 0..31 {
            let start = Instant::now();
            for _ in 0..n {
                validate_extents("T", black_box(width * 16), black_box(&spans), black_box(&tagged)).unwrap();
            }
            samples.push(start.elapsed().as_nanos() as f64 / n as f64);
        }
        samples.sort_by(f64::total_cmp);
        println!("extents {width} {count} {order} ns={:.2}", samples[15]);
    }
}

fn reference_frame(count: usize, every: usize) -> ClassDesc {
    use crate::object::{STRUCT_LEAF_GCREF, STRUCT_REF_GCREF};
    let mut fields = Vec::new();
    let mut cells = Vec::new();
    let mut refs = Vec::new();
    let mut offset = 0;
    for i in 0..count {
        if every != 0 && i % every == 0 {
            refs.push(offset);
            fields.push(FieldDesc {
                name: format!("Ref{i}"), type_tag: "Demo.Node".into(), attributes: Box::new([]), visibility: 0,
            });
            cells.push(StructFieldEntry { offset, size: 8, kind: STRUCT_LEAF_GCREF });
            offset += 8;
        }
        fields.push(FieldDesc {
            name: format!("Value{i}"), type_tag: "$union.Demo.Message".into(), attributes: Box::new([]), visibility: 0,
        });
        cells.push(StructFieldEntry { offset, size: 16, kind: STRUCT_LEAF_STRUCT });
        offset += 16;
    }
    ClassDesc {
        name: "Frame".into(),
        struct_layout: Some(StructLayoutDesc {
            size: offset, ref_kinds: vec![STRUCT_REF_GCREF; refs.len()].into(), ref_offsets: refs.into(),
        }),
        fields: fields.into(), struct_field_table: cells.into(), ..Default::default()
    }
}

#[test]
fn reference_offsets_match_all_regions_even_when_reordered() {
    let mut classes = [reference_frame(3, 1), message()];
    let offsets = [0, 1, 8, 23, 24, 25, 40, 47, 48, 55, 71, 72, u32::MAX];
    for a in offsets {
        for b in offsets {
            for c in offsets {
                let refs = [a, b, c];
                classes[0].struct_layout.as_mut().unwrap().ref_offsets.copy_from_slice(&refs);
                let valid = [8_u64, 32, 56].iter().all(|&start| refs.iter().all(|&r| {
                    u64::from(r) + 8 <= start || u64::from(r) >= start + 16
                }));
                let result = build(&classes);
                assert_eq!(result.is_ok(), valid, "refs={refs:?}");
                if let Ok(regions) = result {
                    assert_eq!(regions["Frame"][2].refs(), 5..6);
                }
            }
        }
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_union_references() {
    use std::hint::black_box;
    use std::time::Instant;
    for (count, every, reversed) in [
        (1, 1, false), (8, 1, false), (64, 0, false), (64, 16, false),
        (64, 1, false), (512, 1, false), (64, 1, true),
    ] {
        let mut frame = reference_frame(count, every);
        if reversed { frame.struct_layout.as_mut().unwrap().ref_offsets.reverse(); }
        let classes = [frame, message()];
        assert_eq!(build(&classes).unwrap()["Frame"].len(), count);
        let n = 8000 / count;
        let mut samples = Vec::new();
        for _ in 0..21 {
            let start = Instant::now();
            for _ in 0..n { black_box(build(black_box(&classes)).unwrap()); }
            samples.push(start.elapsed().as_nanos() as f64 / n as f64);
        }
        samples.sort_by(f64::total_cmp);
        println!("refscan {count} {every} {reversed} ns={:.2}", samples[10]);
    }
}

fn reversed_frame_host(frame: &ClassDesc) -> ClassDesc {
    use crate::object::STRUCT_REF_GCREF;
    use crate::zpkg::ir::ObjectLayoutDesc;

    let layout = frame.struct_layout.as_ref().unwrap();
    let size = layout.size;
    let mut refs = Vec::new();
    for base in [8, 8 + size] {
        refs.extend(layout.ref_offsets.iter().map(|r| base + r));
    }
    ClassDesc {
        name: "Host".into(),
        fields: ["Second", "First"].map(|name| FieldDesc {
            name: name.into(), type_tag: frame.name.clone(), attributes: Box::new([]), visibility: 0,
        }).into(),
        object_layout: Some(ObjectLayoutDesc {
            size: 8 + size * 2,
            field_offsets: Box::new([8 + size, 8]),
            field_sizes: Box::new([size, size]),
            field_kinds: Box::new([STRUCT_LEAF_STRUCT; 2]),
            ref_kinds: vec![STRUCT_REF_GCREF; refs.len()].into(),
            ref_offsets: refs.into(),
        }),
        ..Default::default()
    }
}

#[test]
fn object_reference_checks_restart_for_each_reordered_field() {
    let frame = reference_frame(3, 1);
    let mut classes = [reversed_frame_host(&frame), frame, message()];
    for reverse in [false, true] {
        for offset in 0..=152 {
            let refs = &mut classes[0].object_layout.as_mut().unwrap().ref_offsets;
            refs.copy_from_slice(&[offset, 32, 56, 80, 104, 128]);
            if reverse { refs.reverse(); }
            let valid = [16, 40, 64, 88, 112, 136].iter()
                .all(|&start| offset + 8 <= start || offset >= start + 16);
            assert_eq!(build(&classes).is_ok(), valid, "offset={offset}, reverse={reverse}");
        }
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_object_union_references() {
    use std::hint::black_box;
    use std::time::Instant;
    for (count, reversed) in [(1, false), (8, false), (64, false), (64, true), (512, false)] {
        let frame = reference_frame(count, 1);
        let mut host = reversed_frame_host(&frame);
        if reversed { host.object_layout.as_mut().unwrap().ref_offsets.reverse(); }
        let layouts = [frame, message()];
        let types = layouts.iter().map(|c| (layout_key(c), c)).collect();
        let regions = build(&layouts).unwrap();
        let classes = [host];
        let n = (8000 / count / count).max(4);
        let mut samples = Vec::new();
        for _ in 0..21 {
            let start = Instant::now();
            for _ in 0..n {
                validate_objects(black_box(&classes), black_box(&types), black_box(&regions)).unwrap();
            }
            samples.push(start.elapsed().as_nanos() as f64 / n as f64);
        }
        samples.sort_by(f64::total_cmp);
        println!("objectscan {count} {reversed} ns={:.2}", samples[10]);
    }
}
