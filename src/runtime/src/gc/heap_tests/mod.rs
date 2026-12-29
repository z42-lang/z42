//! `Heap` 单元测试 —— 覆盖全部 11 个能力组。

// drop/forget(Copy 句柄) 是「此后不再使用该局部」的表意写法：句柄是 Copy、数据存活由
// root/scanner 机制决定，这些调用本就是无操作 —— 关 lint 而不改写一百多处。
#![allow(dropping_copy_types, forgetting_copy_types)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::gc::{GcEvent, GcHandleKind, GcKind, GcObserver, Heap};
use crate::object::{NativeData, TypeDesc, Value};
use crate::object::FieldSlot;

mod context_reclaim;

/// unify-object-byte-layout (PR-2): a test TypeDesc with 4 **reference-typed** fields
/// (`f0..f3`). The GC tests store arbitrary `Value`s (object refs to test reachability,
/// or primitives) into low slots; reference fields land in `ScriptObject::refs` via the
/// synthesis fallback (`object_regions` / `field_value` see no delivered object layout,
/// so they synthesize from these fields). Tests access refs directly as `obj.refs[i]`,
/// and `alloc_object`'s `slots` vec is applied by index through `set_field_value`.
/// (Pre-PR-2 the descriptor had zero fields and `alloc_object` stored the raw `slots`
/// vec; the byte-layout model sizes storage from the type, so the fields are now real.)
pub(super) fn dummy_type_desc(name: &str) -> Arc<TypeDesc> {
    let fields: Vec<FieldSlot> = (0..4).map(|i| FieldSlot {
        name: format!("f{i}").into(),
        type_tag: "object".into(),
        visibility: 0,
    }).collect();
    let field_index: crate::zpkg::NameIndex =
        fields.iter().enumerate().map(|(i, f)| (f.name.to_string(), i)).collect();
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: None,
        fields,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

mod allocation;
mod card_verify;
mod array_modes;
mod collection;
mod config_stats;
mod cycle_collection;
mod events;
mod finalization;
mod generational;
mod holes;
mod incremental;
// `invariants` calls `Heap::debug_validate_invariants()` which is
// `#[cfg(debug_assertions)]` only. Gate the module to match so
// `cargo build --release --lib --tests` doesn't break.
// (fix-gc-tests-release-build)
#[cfg(debug_assertions)]
mod invariants;
mod mark_phase;
mod mark_queue;
mod mode_selection;
mod multi_vm;
mod object_model;
mod objects;
mod oom;
mod pause_histogram;
pub(super) mod remembered;
mod roots;
mod send_sync;
mod stress;
mod tenure;
mod tlab;
mod weak_refs;
mod write_barriers;

/// Binds the test thread's SATB records to `heap` for the scope (what `VmContext::new` does).
struct Bound(u64);
impl Bound {
    fn to(heap: &Heap) -> Self {
        crate::gc::satb::bind_thread(heap.heap_epoch());
        Bound(heap.heap_epoch())
    }
}
impl Drop for Bound {
    fn drop(&mut self) {
        crate::gc::satb::set_disabled_for_test(false);
        crate::gc::satb::unbind_thread(self.0);
    }
}
