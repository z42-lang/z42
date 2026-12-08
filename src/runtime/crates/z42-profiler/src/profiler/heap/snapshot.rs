//! V8 `.heapsnapshot` graph builder and streaming serializer (pure, zero Core dependency).

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

// ── Node / edge type discriminants ───────────────────────────────────────────

/// V8 node-type indices into the `node_types[0]` enum.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    Array = 1,
    Object = 3,
    Synthetic = 9,
}

/// V8 edge-type indices into the `edge_types[0]` enum.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeType {
    Element = 1,
    Property = 2,
    Shortcut = 5,
}

// ── Records ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct NodeRec {
    pub node_type: NodeType,
    pub name_idx: u32,
    pub id: u32,
    pub self_size: u32,
    pub edge_count: u32,
    pub trace_node_id: u32,
}

#[derive(Debug, Clone)]
pub struct EdgeRec {
    pub from_node_idx: u32,
    pub edge_type: EdgeType,
    pub name_or_index: u32,
    pub to_node_id: u32,
}

// ── GraphSnapshot ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct GraphSnapshot {
    pub nodes: Vec<NodeRec>,
    pub edges: Vec<EdgeRec>,
    pub strings: Vec<String>,
    pub root_node_id: u32,
    string_index: HashMap<String, u32>,
}

impl GraphSnapshot {
    /// Construct an empty snapshot with the synthetic root pre-installed at index 0 / id 0.
    pub fn new() -> Self {
        let mut s = Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            strings: Vec::new(),
            root_node_id: 0,
            string_index: HashMap::new(),
        };
        let root_name_idx = s.intern_str("(GC roots)");
        s.nodes.push(NodeRec {
            node_type: NodeType::Synthetic,
            name_idx: root_name_idx,
            id: 0,
            self_size: 0,
            edge_count: 0,
            trace_node_id: 0,
        });
        s
    }

    pub fn intern_str(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.string_index.get(s) {
            return i;
        }
        let i = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.string_index.insert(s.to_string(), i);
        i
    }

    /// Append a node, returning its V8 id (`2 * (k-1) + 1`, odd per V8 convention).
    pub fn push_node(&mut self, node_type: NodeType, name_idx: u32, self_size: u32) -> u32 {
        let k = self.nodes.len() as u32;
        let id = 2 * k - 1;
        self.nodes.push(NodeRec {
            node_type,
            name_idx,
            id,
            self_size,
            edge_count: 0,
            trace_node_id: 0,
        });
        id
    }

    pub fn push_edge(
        &mut self,
        from_node_idx: u32,
        edge_type: EdgeType,
        name_or_index: u32,
        to_node_id: u32,
    ) {
        self.edges.push(EdgeRec {
            from_node_idx,
            edge_type,
            name_or_index,
            to_node_id,
        });
        let i = from_node_idx as usize;
        if let Some(n) = self.nodes.get_mut(i) {
            n.edge_count = n.edge_count.saturating_add(1);
        }
    }
}

/// Incremental builder fed by Core over pure C ABI during a VM pause.
pub struct GraphSnapshotBuilder {
    snap: GraphSnapshot,
    id_map: HashMap<usize, u32>,
    idx_map: HashMap<u32, u32>,
    seen_roots: HashSet<u32>,
    empty_name_idx: Option<u32>,
}

impl Default for GraphSnapshotBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphSnapshotBuilder {
    pub fn new() -> Self {
        Self {
            snap: GraphSnapshot::new(),
            id_map: HashMap::new(),
            idx_map: HashMap::new(),
            seen_roots: HashSet::new(),
            empty_name_idx: None,
        }
    }

    pub fn add_node(&mut self, heap_id: usize, node_type: NodeType, name: &str, self_size: u32) {
        if self.id_map.contains_key(&heap_id) {
            return;
        }
        let name_idx = self.snap.intern_str(name);
        let id = self.snap.push_node(node_type, name_idx, self_size);
        let idx = (self.snap.nodes.len() - 1) as u32;
        self.id_map.insert(heap_id, id);
        self.idx_map.insert(id, idx);
    }

    pub fn add_property_edge(&mut self, from_heap_id: usize, to_heap_id: usize, prop_name: &str) {
        let Some(&from_id) = self.id_map.get(&from_heap_id) else {
            return;
        };
        let Some(&from_idx) = self.idx_map.get(&from_id) else {
            return;
        };
        let Some(&to_id) = self.id_map.get(&to_heap_id) else {
            return;
        };
        let name_idx = self.snap.intern_str(prop_name);
        self.snap
            .push_edge(from_idx, EdgeType::Property, name_idx, to_id);
    }

    pub fn add_element_edge(&mut self, from_heap_id: usize, to_heap_id: usize, index: u32) {
        let Some(&from_id) = self.id_map.get(&from_heap_id) else {
            return;
        };
        let Some(&from_idx) = self.idx_map.get(&from_id) else {
            return;
        };
        let Some(&to_id) = self.id_map.get(&to_heap_id) else {
            return;
        };
        self.snap
            .push_edge(from_idx, EdgeType::Element, index, to_id);
    }

    pub fn add_pinned_root(&mut self, target_heap_id: usize) {
        let Some(&to_id) = self.id_map.get(&target_heap_id) else {
            return;
        };
        if !self.seen_roots.insert(to_id) {
            return;
        }
        let empty = *self
            .empty_name_idx
            .get_or_insert_with(|| self.snap.intern_str(""));
        self.snap.push_edge(0, EdgeType::Shortcut, empty, to_id);
    }

    pub fn ensure_finalized(&mut self) -> &GraphSnapshot {
        if self.empty_name_idx.is_none() {
            self.empty_name_idx = Some(self.snap.intern_str(""));
        }
        &self.snap
    }

    pub fn finish(mut self) -> GraphSnapshot {
        let _ = self.ensure_finalized();
        self.snap
    }
}

// ── V8 JSON serializer ───────────────────────────────────────────────────────

const NODE_FIELD_COUNT: u32 = 7;
const META_HEADER: &str = r##""meta":{"node_fields":["type","name","id","self_size","edge_count","trace_node_id","detachedness"],"node_types":[["hidden","array","string","object","code","closure","regexp","number","native","synthetic","concatenated string","sliced string","symbol","bigint"],"string","number","number","number","number","number"],"edge_fields":["type","name_or_index","to_node"],"edge_types":[["context","element","property","internal","hidden","shortcut","weak"],"string_or_number","node"],"trace_function_info_fields":["function_id","name","script_name","script_id","line","column"],"trace_node_fields":["id","function_info_index","count","size","children"],"sample_fields":["timestamp_us","last_assigned_id"],"location_fields":["object_index","script_id","line","column"]}"##;

fn to_node_offset(to_node_id: u32, idx_map: &HashMap<u32, u32>) -> u32 {
    let idx = idx_map.get(&to_node_id).copied().unwrap_or(0);
    idx * NODE_FIELD_COUNT
}

fn escape_json_str_to<W: Write>(s: &str, writer: &mut W) -> io::Result<u64> {
    let mut n: u64 = 0;
    writer.write_all(b"\"")?;
    n += 1;
    let mut buf = [0u8; 4];
    for c in s.chars() {
        match c {
            '"' => {
                writer.write_all(b"\\\"")?;
                n += 2;
            }
            '\\' => {
                writer.write_all(b"\\\\")?;
                n += 2;
            }
            '\n' => {
                writer.write_all(b"\\n")?;
                n += 2;
            }
            '\r' => {
                writer.write_all(b"\\r")?;
                n += 2;
            }
            '\t' => {
                writer.write_all(b"\\t")?;
                n += 2;
            }
            '\x08' => {
                writer.write_all(b"\\b")?;
                n += 2;
            }
            '\x0c' => {
                writer.write_all(b"\\f")?;
                n += 2;
            }
            c if (c as u32) < 0x20 => {
                let s = format!("\\u{:04x}", c as u32);
                writer.write_all(s.as_bytes())?;
                n += s.len() as u64;
            }
            c => {
                let enc = c.encode_utf8(&mut buf);
                writer.write_all(enc.as_bytes())?;
                n += enc.len() as u64;
            }
        }
    }
    writer.write_all(b"\"")?;
    n += 1;
    Ok(n)
}

/// Streaming serializer: writes V8 `.heapsnapshot` JSON directly to `writer`.
pub fn serialize_v8_heapsnapshot_to<W: Write>(
    snap: &GraphSnapshot,
    writer: &mut W,
) -> io::Result<u64> {
    let mut n_bytes: u64 = 0;
    let node_count = snap.nodes.len();
    let edge_count = snap.edges.len();

    let mut idx_map: HashMap<u32, u32> = HashMap::with_capacity(node_count);
    for (i, n) in snap.nodes.iter().enumerate() {
        idx_map.insert(n.id, i as u32);
    }

    let mut edges_by_src: Vec<Vec<&EdgeRec>> = vec![Vec::new(); node_count];
    for e in &snap.edges {
        let i = e.from_node_idx as usize;
        if i < edges_by_src.len() {
            edges_by_src[i].push(e);
        }
    }

    macro_rules! wb {
        ($lit:expr) => {{
            let bytes: &[u8] = $lit;
            writer.write_all(bytes)?;
            n_bytes += bytes.len() as u64;
        }};
    }
    macro_rules! wfmt {
        ($($arg:tt)*) => {{
            let s = format!($($arg)*);
            writer.write_all(s.as_bytes())?;
            n_bytes += s.len() as u64;
        }};
    }

    wb!(b"{\"snapshot\":{");
    wb!(META_HEADER.as_bytes());
    wfmt!(",\"node_count\":{}", node_count);
    wfmt!(",\"edge_count\":{}", edge_count);
    wb!(b",\"trace_function_count\":0},");

    wb!(b"\"nodes\":[");
    for (i, n) in snap.nodes.iter().enumerate() {
        if i > 0 {
            wb!(b",");
        }
        wfmt!(
            "{},{},{},{},{},{},0",
            n.node_type as u8,
            n.name_idx,
            n.id,
            n.self_size,
            n.edge_count,
            n.trace_node_id,
        );
    }
    wb!(b"],");

    wb!(b"\"edges\":[");
    let mut first_edge = true;
    for src_edges in &edges_by_src {
        for e in src_edges {
            if !first_edge {
                wb!(b",");
            }
            first_edge = false;
            wfmt!(
                "{},{},{}",
                e.edge_type as u8,
                e.name_or_index,
                to_node_offset(e.to_node_id, &idx_map),
            );
        }
    }
    wb!(b"],");

    wb!(b"\"trace_function_infos\":[],");
    wb!(b"\"trace_tree\":[],");
    wb!(b"\"samples\":[],");
    wb!(b"\"locations\":[],");

    wb!(b"\"strings\":[");
    for (i, s) in snap.strings.iter().enumerate() {
        if i > 0 {
            wb!(b",");
        }
        n_bytes += escape_json_str_to(s, writer)?;
    }
    wb!(b"]");

    wb!(b"}");
    Ok(n_bytes)
}

/// In-memory helper driving [`serialize_v8_heapsnapshot_to`] into a `String`.
pub fn serialize_v8_heapsnapshot(snap: &GraphSnapshot) -> String {
    let mut buf: Vec<u8> =
        Vec::with_capacity(1024 + snap.nodes.len() * 48 + snap.edges.len() * 24);
    let _ = serialize_v8_heapsnapshot_to(snap, &mut buf);
    String::from_utf8(buf).unwrap_or_default()
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod snapshot_tests;
