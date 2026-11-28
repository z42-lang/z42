//! Owned storage for a wide union static field.
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use anyhow::{Context, Result, ensure};

use crate::metadata::ids::tokens::StaticFieldId;
use crate::object::value::union_blob;
use crate::object::{Cells, TypeDesc, Value};
use crate::zpkg::ir::UnionLayoutDesc;

pub(crate) struct StaticUnionSlot {
    pub(crate) id: StaticFieldId,
    ty: Arc<TypeDesc>,
    layout: Arc<UnionLayoutDesc>,
    words: Box<[AtomicU64]>,
}

impl StaticUnionSlot {
    pub(super) fn new(id: StaticFieldId, ty: Arc<TypeDesc>) -> Result<Self> {
        let layout = ty.struct_layout_ref()
            .and_then(|shape| shape.union_layout.clone()).context("missing static union layout")?;
        let root = layout.root();
        ensure!(root.size > 8 || root.reference_count != 0, "expected a wide static union");
        let words = (root.size as usize).div_ceil(8);
        let mut storage = Vec::new();
        storage.try_reserve_exact(words).context("cannot allocate static union storage")?;
        storage.resize_with(words, || AtomicU64::new(0));
        Ok(Self { id, ty, layout, words: storage.into_boxed_slice() })
    }

    pub(crate) fn name(&self) -> &str {
        &self.ty.name
    }

    pub(crate) fn layout(&self) -> &UnionLayoutDesc {
        &self.layout
    }

    fn cells(&self) -> Cells<'_> {
        // SAFETY: the words give the bytes their alignment and lifetime.
        // All accesses use the same union region lock for this wide value.
        unsafe { Cells::from_raw(self.words.as_ptr().cast_mut().cast(), self.layout.root().size as usize) }
    }

    pub(crate) fn read(&self, bytes: &mut [u8], refs: &mut [Value]) -> Result<()> {
        if self.layout.root().reference_count != 0 {
            return union_blob::snapshot(&self.cells(), 0, &self.layout, bytes, refs);
        }
        ensure!(bytes.len() == self.layout.root().size as usize && refs.is_empty(),
            "static union snapshot shape mismatch");
        union_blob::read(&self.cells(), 0, bytes)
    }

    pub(crate) fn write(&self, bytes: &[u8]) -> Result<()> {
        if self.layout.root().reference_count != 0 {
            return union_blob::replace_encoded(&self.cells(), 0, &self.layout, bytes);
        }
        ensure!(bytes.len() == self.layout.root().size as usize, "static union write shape mismatch");
        union_blob::write(&self.cells(), 0, bytes)
    }

    pub(super) fn scan_roots(&self, visit: &mut dyn FnMut(&Value)) {
        if self.layout.root().reference_count != 0 {
            union_blob::visit_refs(&self.cells(), 0, &self.layout, &mut |_, value| visit(value))
                .expect("stored static union layout");
        }
    }

    pub(super) fn clear(&self) {
        union_blob::clear(&self.cells(), 0, &self.layout).expect("stored static union layout");
    }
}
