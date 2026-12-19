use super::*;

#[test]
fn layout_rejection_does_not_poison_other_engines() {
    // Integer and raw pointer fields only. No lookup table is dereferenced here.
    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.jit_frame_ret_offset = z42_rs::engine::layout::NATIVE_FRAME_RET_OFFSET as i32;
    layout.jit_frame_has_ret_offset = z42_rs::engine::layout::NATIVE_FRAME_HAS_RET_OFFSET as i32;
    layout.value_stride = 16;
    layout.value_payload_offset = 8;
    layout.vm_optimizing_engine_offset = 16;
    let slot = AtomicIsize::new(-1);
    for invalid in [
        VmLayout { jit_frame_regs_ptr_offset: 8, ..layout },
        VmLayout { jit_frame_ret_offset: 0, ..layout },
        VmLayout { jit_frame_has_ret_offset: 0, ..layout },
        VmLayout { value_stride: 8, ..layout },
        VmLayout { value_tag_offset: 1, ..layout },
        VmLayout { value_payload_offset: 0, ..layout },
        VmLayout { vm_optimizing_engine_offset: -8, ..layout },
        VmLayout { vm_optimizing_engine_offset: 1, ..layout },
        VmLayout { vm_reg_slab_offset: -8, ..layout },
        VmLayout { vm_reg_slab_offset: 1, ..layout },
        VmLayout { vm_frame_stack_offset: -8, ..layout },
        VmLayout { vm_frame_stack_offset: 1, ..layout },
    ] {
        assert_eq!(bind_layout(&slot, &invalid), Err(ComponentStatus::UNAVAILABLE));
        assert_eq!(slot.load(Ordering::Relaxed), -1);
    }
    bind_layout(&slot, &layout).unwrap();
    bind_layout(&slot, &layout).unwrap();
    layout.vm_optimizing_engine_offset = 32;
    assert_eq!(bind_layout(&slot, &layout), Err(ComponentStatus::UNAVAILABLE));
    assert_eq!(slot.load(Ordering::Relaxed), 16);
}
