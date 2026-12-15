//! Core-side wrapper exposing [`z42_abi::layout::VmLayout`] from [`crate::exec::services::vm_layout`].

use z42_abi::layout::VmLayout;

/// Return the process-constant [`VmLayout`] describing this Core's exact memory layout.
pub fn jit_vm_layout() -> VmLayout {
    *crate::exec::services::vm_layout()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::statics::StaticCell;
    use crate::object::tokens::UNRESOLVED;
    use crate::object::value::tparam_cell;
    use crate::object::Value;
    use z42_abi::layout::VM_LAYOUT_VERSION;

    #[test]
    fn jit_vm_layout_matches_core_constants() {
        let layout = jit_vm_layout();
        assert_eq!(layout.abi_version, VM_LAYOUT_VERSION);
        assert_eq!(layout.struct_size as usize, core::mem::size_of::<VmLayout>());
        assert_eq!(layout.value_stride, core::mem::size_of::<Value>() as i64);
        assert_eq!(layout.jit_frame_regs_ptr_offset as usize, crate::exec::jit_rt::runtime::frame::JIT_FRAME_REGS_PTR_OFFSET);
        assert_eq!(layout.jit_frame_ret_offset as usize, crate::exec::jit_rt::runtime::frame::JIT_FRAME_RET_OFFSET);
        assert_eq!(layout.jit_frame_has_ret_offset as usize, crate::exec::jit_rt::runtime::frame::JIT_FRAME_HAS_RET_OFFSET);
        assert_eq!(layout.static_tag_offset, StaticCell::JIT_TAG_OFFSET);
        assert_eq!(layout.tparam_null_flag, tparam_cell::NULL_FLAG);
        assert!(!layout.value_tag_to_kind_ptr.is_null());
        assert!(!layout.kind_to_value_tag_ptr.is_null());
        assert!(!layout.prim_kind_to_value_tag_ptr.is_null());
        assert!(!layout.satb_marking_heaps_addr.is_null());
        assert_eq!(layout.unresolved_token, UNRESOLVED);
    }
}
