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

