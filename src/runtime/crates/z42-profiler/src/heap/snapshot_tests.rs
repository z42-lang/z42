//! Unit tests for pure V8 heap-snapshot builder and streaming JSON serializer.

use super::*;

#[test]
fn empty_builder_produces_root_only() {
    let snap = GraphSnapshotBuilder::new().finish();
    assert_eq!(snap.nodes.len(), 1, "only the synthetic root");
    assert_eq!(snap.edges.len(), 0, "no edges from a 0-object heap");
    assert_eq!(snap.nodes[0].id, 0, "root id is 0");
    assert_eq!(snap.nodes[0].node_type, NodeType::Synthetic);
    assert!(snap.strings.iter().any(|s| s == "(GC roots)"));
}

#[test]
fn single_object_creates_node_and_shortcut_root() {
    let mut b = GraphSnapshotBuilder::new();
    b.add_node(0x100, NodeType::Object, "Foo", 64);
    b.add_pinned_root(0x100);
    b.add_pinned_root(0x100); // dedup duplicate root
    let snap = b.finish();
    assert_eq!(snap.nodes.len(), 2);
    assert_eq!(snap.edges.len(), 1);
    assert_eq!(snap.edges[0].edge_type, EdgeType::Shortcut);
    assert_eq!(snap.nodes[1].node_type, NodeType::Object);
    assert_eq!(snap.strings[snap.nodes[1].name_idx as usize], "Foo");
    assert_eq!(snap.nodes[1].self_size, 64);
}

#[test]
fn linked_objects_and_arrays_emit_property_and_element_edges() {
    let mut b = GraphSnapshotBuilder::new();
    b.add_node(0x1, NodeType::Object, "Outer", 48);
    b.add_node(0x2, NodeType::Array, "Array[2]", 32);
    b.add_node(0x3, NodeType::Object, "Inner", 24);
    b.add_property_edge(0x1, 0x2, "items");
    b.add_element_edge(0x2, 0x3, 0);
    b.add_element_edge(0x2, 0x1, 1); // cycle back to Outer
    b.add_pinned_root(0x1);
    let snap = b.finish();

    assert_eq!(snap.nodes.len(), 4);
    assert!(snap.nodes[1..].iter().all(|n| n.id % 2 == 1), "non-root V8 ids are odd");
    assert!(snap.edges.iter().any(|e| {
        e.edge_type == EdgeType::Property
            && snap.strings[e.name_or_index as usize] == "items"
    }));
    assert!(snap.edges.iter().any(|e| e.edge_type == EdgeType::Element && e.name_or_index == 0));
    assert!(snap.edges.iter().any(|e| e.edge_type == EdgeType::Element && e.name_or_index == 1));
    assert_eq!(snap.nodes[0].edge_count, 1);
}

#[test]
fn string_table_is_deduped() {
    let mut b = GraphSnapshotBuilder::new();
    b.add_node(0x1, NodeType::Object, "SameType", 16);
    b.add_node(0x2, NodeType::Object, "SameType", 16);
    let snap = b.finish();
    assert_eq!(snap.nodes[1].name_idx, snap.nodes[2].name_idx);
    assert_eq!(snap.strings.iter().filter(|s| s.as_str() == "SameType").count(), 1);
}

#[test]
fn streaming_and_in_memory_produce_identical_bytes_with_escapes() {
    let mut b = GraphSnapshotBuilder::new();
    b.add_node(0x10, NodeType::Object, "Esc\"Name\\Line\n\t\x01", 40);
    b.add_node(0x20, NodeType::Array, "Array[1]", 24);
    b.add_property_edge(0x10, 0x20, "prop\"\\");
    b.add_element_edge(0x20, 0x10, 0);
    b.add_pinned_root(0x10);
    let snap = b.finish();

    let in_mem = serialize_v8_heapsnapshot(&snap);
    let mut streamed = Vec::new();
    let written = serialize_v8_heapsnapshot_to(&snap, &mut streamed).unwrap();
    assert_eq!(written as usize, in_mem.len());
    assert_eq!(String::from_utf8(streamed).unwrap(), in_mem);
    assert!(in_mem.contains("\"node_count\":3"));
    assert!(in_mem.contains("\"edge_count\":3"));
    assert!(in_mem.contains("Esc\\\"Name\\\\Line\\n\\t\\u0001"));
}
