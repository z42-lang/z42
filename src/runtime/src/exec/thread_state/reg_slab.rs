//! Per-thread virtual register slab chunk management.

use super::ThreadExecState;

/// Default slot capacity of one per-thread virtual register slab chunk (4096 × 16 B = 64 KiB).
const REG_SLAB_CHUNK_SLOTS: usize = 4096;
/// Upper bound on idle overflow chunks cached per thread to keep deep-recursion memory bounded.
const MAX_FREE_REG_SLAB_CHUNKS: usize = 4;

type RegSlabChunk = Box<[core::mem::MaybeUninit<z42_abi::types::AbiValue>]>;

#[derive(Default)]
pub(super) struct RegSlabState {
    active: Option<RegSlabChunk>,
    saved: Vec<(RegSlabChunk, z42_rs::engine::services::AbiRegBuffer)>,
    free_chunks: Vec<RegSlabChunk>,
}

// SAFETY: `AbiRegBuffer` inside `saved` is only touched by the owner thread.
unsafe impl Send for RegSlabState {}

impl ThreadExecState {
    /// Initialize the thread's base register-slab chunk (returning `0`) or stack a fresh/recycled
    /// overflow chunk on top of the active chunk (returning `1`) so all in-flight frame pointers
    /// remain pinned while the call stack grows past the active chunk.
    #[cold]
    #[inline(never)]
    pub(crate) fn push_reg_slab_chunk(&self, min_slots: usize) -> u8 {
        let need = min_slots.max(REG_SLAB_CHUNK_SLOTS);
        self.reg_slab_state.with_mut(|state| {
            let mut chunk = if need == REG_SLAB_CHUNK_SLOTS {
                state.free_chunks.pop()
            } else {
                None
            }
            .unwrap_or_else(|| vec![core::mem::MaybeUninit::uninit(); need].into_boxed_slice());

            let new_hdr = z42_rs::engine::services::AbiRegBuffer {
                ptr: chunk.as_mut_ptr().cast::<z42_abi::types::AbiValue>(),
                len: 0,
                cap: chunk.len(),
            };
            // SAFETY: owner-thread exclusive access to `jit_head.reg_slab`.
            let slab_slot = unsafe { &mut *self.jit_head.reg_slab.get() };
            let pushed = if let Some(prev_chunk) = state.active.replace(chunk) {
                let prev_hdr = *slab_slot;
                state.saved.push((prev_chunk, prev_hdr));
                1u8
            } else {
                0u8
            };
            *slab_slot = new_hdr;
            pushed
        })
    }

    /// Pop an overflow register-slab chunk stacked by [`Self::push_reg_slab_chunk`] and restore
    /// the previous active chunk header.
    #[cold]
    #[inline(never)]
    pub(crate) fn pop_reg_slab_chunk(&self) {
        self.reg_slab_state.with_mut(|state| {
            let Some((prev_chunk, prev_hdr)) = state.saved.pop() else {
                debug_assert!(false, "pop_reg_slab_chunk called with no saved chunk");
                return;
            };
            if let Some(old_chunk) = state.active.replace(prev_chunk) {
                if old_chunk.len() == REG_SLAB_CHUNK_SLOTS
                    && state.free_chunks.len() < MAX_FREE_REG_SLAB_CHUNKS
                {
                    state.free_chunks.push(old_chunk);
                }
            }
            // SAFETY: owner-thread exclusive access to `jit_head.reg_slab`.
            unsafe { *self.jit_head.reg_slab.get() = prev_hdr };
        });
    }
}
