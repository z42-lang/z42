use super::*;

#[test]
fn layout_rejection_does_not_poison_other_engines() {
    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.jit_frame_ret_offset = NATIVE_FRAME_RET_OFFSET as i32;
    layout.jit_frame_has_ret_offset = NATIVE_FRAME_HAS_RET_OFFSET as i32;
    layout.value_stride = 16;
    layout.value_payload_offset = 8;
    layout.vm_optimizing_engine_offset = 16;
    layout.vm_aot_engine_offset = 24;
    let slot = AtomicIsize::new(-1);
    for (invalid, off) in [
        (VmLayout { jit_frame_regs_ptr_offset: 8, ..layout }, 16),
        (VmLayout { jit_frame_ret_offset: 0, ..layout }, 16),
        (VmLayout { jit_frame_has_ret_offset: 0, ..layout }, 16),
        (VmLayout { value_stride: 8, ..layout }, 16),
        (VmLayout { value_tag_offset: 1, ..layout }, 16),
        (VmLayout { value_payload_offset: 0, ..layout }, 16),
        (layout, -8),
        (layout, 1),
        (VmLayout { vm_reg_slab_offset: -8, ..layout }, 16),
        (VmLayout { vm_reg_slab_offset: 1, ..layout }, 16),
        (VmLayout { vm_frame_stack_offset: -8, ..layout }, 16),
        (VmLayout { vm_frame_stack_offset: 1, ..layout }, 16),
    ] {
        assert_eq!(
            bind_layout_offset(&slot, &invalid, off),
            Err(ComponentStatus::UNAVAILABLE)
        );
        assert_eq!(slot.load(Ordering::Relaxed), -1);
    }
    bind_layout_offset(&slot, &layout, layout.vm_optimizing_engine_offset).unwrap();
    bind_layout_offset(&slot, &layout, layout.vm_optimizing_engine_offset).unwrap();
    assert_eq!(
        bind_layout_offset(&slot, &layout, 32),
        Err(ComponentStatus::UNAVAILABLE)
    );
    assert_eq!(slot.load(Ordering::Relaxed), 16);

    let aot_slot = AtomicIsize::new(-1);
    bind_layout_offset(&aot_slot, &layout, layout.vm_aot_engine_offset).unwrap();
    assert_eq!(aot_slot.load(Ordering::Relaxed), 24);
}
