use super::{compute_bce_loops, EntryMode};
use crate::translate::test_compiler::TestCompiler as LazyCompiler;
use crate::translate::reg_access::TAG_I64;
use core::ffi::c_void;
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use z42_abi::types::AbiValue;
use z42_rs::engine::ir::{
    AbiStr, IrBlock, IrCompilerConfig, IrFunction, IrInsn, IrTerm, IrType, IR_VERSION,
};
use z42_rs::engine::layout::{HelperSymbol, VmLayout, VM_LAYOUT_VERSION};

#[test]
fn bce_matches_array_len_and_field_get_length_with_extra_arr_and_step_one() {
    let len_str = b"Length";
    let strs = [AbiStr {
        ptr: len_str.as_ptr(),
        len: len_str.len(),
    }];
    let reg_types = [
        IrType::Ref,     // r0: src
        IrType::Ref,     // r1: dst
        IrType::I32,     // r2: i
        IrType::I32,     // r3: len
        IrType::I32,     // r4: step
        IrType::Bool,    // r5: cond
        IrType::I32,     // r6: elem
        IrType::I32,     // r7: sum
    ];
    let insns = [
        // pre (0..4)
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::FieldGet {
            dst: 3,
            obj: 0,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::ConstI32 { dst: 4, val: 1 },
        IrInsn::Lt { dst: 5, a: 2, b: 3 },
        // body (4..9)
        IrInsn::ArrayGet {
            dst: 6,
            arr: 0,
            idx: 2,
            erased: 0,
        },
        IrInsn::ArraySet {
            arr: 1,
            idx: 2,
            val: 6,
        },
        IrInsn::Add { dst: 7, a: 7, b: 6 },
        IrInsn::Add { dst: 2, a: 2, b: 4 },
        IrInsn::Lt { dst: 5, a: 2, b: 3 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 4,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 5,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 9,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 7 },
        },
    ];
    let reg_defs = [0, 0, 2, 1, 1, 2, 1, 1];
    let (by_pre, by_body) =
        compute_bce_loops(&blocks, &insns, &[], &reg_types, &reg_defs, &strs, EntryMode::Normal);
    assert_eq!(by_pre.len(), 1);
    let info = &by_body[&1];
    assert_eq!(info.bound_arr, 0);
    assert_eq!(info.idx_reg, 2);
    assert_eq!(info.step_pos, 3);
    assert!(info.step_is_one);
    assert!(!info.bound_is_ref);
    assert_eq!(info.extra_arrs, vec![(1, 4)]);
}

#[test]
fn bce_rejects_negative_init_overwritten_bound_arr_and_post_step_access() {
    let reg_types = [IrType::Ref, IrType::I32, IrType::I32, IrType::I32, IrType::Bool, IrType::I32];
    let reg_defs = [0, 2, 1, 1, 2, 1];

    // Case 1: negative init (`-1`).
    let insns_neg = [
        IrInsn::ConstI32 { dst: 1, val: -1 },
        IrInsn::ArrayLen { dst: 2, arr: 0 },
        IrInsn::ConstI32 { dst: 3, val: 1 },
        IrInsn::Lt { dst: 4, a: 1, b: 2 },
        IrInsn::ArrayGet { dst: 5, arr: 0, idx: 1, erased: 0 },
        IrInsn::Add { dst: 1, a: 1, b: 3 },
        IrInsn::Lt { dst: 4, a: 1, b: 2 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 4,
            terminator: IrTerm::BrCond { cond: 4, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 3,
            terminator: IrTerm::BrCond { cond: 4, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 5 },
        },
    ];
    let (by_pre, _) =
        compute_bce_loops(&blocks, &insns_neg, &[], &reg_types, &reg_defs, &[], EntryMode::Normal);
    assert!(by_pre.is_empty());

    // Case 2: bound_arr overwritten after ArrayLen in pre.
    let insns_clobber = [
        IrInsn::ConstI32 { dst: 1, val: 0 },
        IrInsn::ArrayLen { dst: 2, arr: 0 },
        IrInsn::ConstNull { dst: 0 },
        IrInsn::ConstI32 { dst: 3, val: 1 },
        IrInsn::Lt { dst: 4, a: 1, b: 2 },
        IrInsn::ArrayGet { dst: 5, arr: 0, idx: 1, erased: 0 },
        IrInsn::Add { dst: 1, a: 1, b: 3 },
        IrInsn::Lt { dst: 4, a: 1, b: 2 },
    ];
    let blocks_clobber = [
        IrBlock { insns_start: 0, insns_len: 5, terminator: blocks[0].terminator },
        IrBlock { insns_start: 5, insns_len: 3, terminator: blocks[1].terminator },
        IrBlock { insns_start: 8, insns_len: 0, terminator: blocks[2].terminator },
    ];
    let (by_pre, _) = compute_bce_loops(
        &blocks_clobber,
        &insns_clobber,
        &[],
        &reg_types,
        &reg_defs,
        &[],
        EntryMode::Normal,
    );
    assert!(by_pre.is_empty());

    // Case 3: only array access is after step_pos -> not a candidate.
    let insns_post = [
        IrInsn::ConstI32 { dst: 1, val: 0 },
        IrInsn::ArrayLen { dst: 2, arr: 0 },
        IrInsn::ConstI32 { dst: 3, val: 1 },
        IrInsn::Lt { dst: 4, a: 1, b: 2 },
        IrInsn::Add { dst: 1, a: 1, b: 3 },
        IrInsn::ArrayGet { dst: 5, arr: 0, idx: 1, erased: 0 },
        IrInsn::Lt { dst: 4, a: 1, b: 2 },
    ];
    let (by_pre, _) =
        compute_bce_loops(&blocks, &insns_post, &[], &reg_types, &reg_defs, &[], EntryMode::Normal);
    assert!(by_pre.is_empty());
}

#[repr(C)]
struct BceTestFrame {
    regs_ptr: *mut AbiValue,
    regs_len: usize,
    ret: AbiValue,
    has_ret: u8,
}

#[repr(C)]
struct BceTestCtx {
    stack_limit: usize,
    safepoint_skip: i32,
}

static ARR_DATA: [i32; 160] = {
    let mut a = [0i32; 160];
    let mut i = 0;
    while i < 160 {
        a[i] = (i as i32) + 1;
        i += 1;
    }
    a
};
static ARR_WIDTH: AtomicI32 = AtomicI32::new(4);
static HELPER_GET_CALLS: AtomicU32 = AtomicU32::new(0);
static SAFEPOINT_SLOW_CALLS: AtomicU32 = AtomicU32::new(0);
static LAST_SAFEPOINT_PC: AtomicU32 = AtomicU32::new(u32::MAX);

extern "C" fn stub_void(_: *mut u8, _: *const u8) {}

extern "C" fn stub_safepoint_slow(_: *mut u8, ctx_ptr: *const u8, pc: u32) {
    SAFEPOINT_SLOW_CALLS.fetch_add(1, Ordering::Relaxed);
    LAST_SAFEPOINT_PC.store(pc, Ordering::Relaxed);
    let ctx = unsafe { &mut *(ctx_ptr as *mut BceTestCtx) };
    ctx.safepoint_skip = 1024;
}

extern "C" fn stub_array_data(
    _: *mut u8,
    _: *const u8,
    _arr: u32,
    out_ptr: *mut *const u8,
    out_len: *mut u64,
    out_width: *mut u64,
) {
    let w = ARR_WIDTH.load(Ordering::Relaxed);
    unsafe {
        if w == 0 {
            *out_ptr = core::ptr::null();
            *out_len = 0;
            *out_width = 0;
        } else {
            *out_ptr = ARR_DATA.as_ptr() as *const u8;
            *out_len = ARR_DATA.len() as u64;
            *out_width = w as u64;
        }
    }
}

extern "C" fn stub_array_len(frame_ptr: *mut u8, _: *const u8, dst: u32, _arr: u32) -> u8 {
    let frame = unsafe { &mut *(frame_ptr as *mut BceTestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    regs[dst as usize] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: ARR_DATA.len() as u64,
    };
    0
}

extern "C" fn stub_array_get(
    frame_ptr: *mut u8,
    _: *const u8,
    dst: u32,
    _arr: u32,
    idx: u32,
    _erased: u8,
) -> u8 {
    HELPER_GET_CALLS.fetch_add(1, Ordering::Relaxed);
    let frame = unsafe { &mut *(frame_ptr as *mut BceTestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    let i = regs[idx as usize].payload as usize;
    regs[dst as usize] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: ARR_DATA[i] as i64 as u64,
    };
    0
}

#[test]
fn bce_fast_body_executes_without_helper_and_polls_batched_safepoint_and_falls_back() {
    for diamond in [false, true] {
        execute_bce_loop(diamond);
    }
}

fn execute_bce_loop(diamond: bool) {
    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(BceTestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(BceTestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(BceTestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(BceTestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(BceTestCtx, safepoint_skip) as i32;

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_safepoint_slow as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_array_data_opt", stub_array_data as *const c_void),
        HelperSymbol::new("jit_array_len", stub_array_len as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get as *const c_void),
    ];
    let mut compiler = LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    let name = b"bce_sum";
    let reg_types = [
        IrType::Ref,  // r0: arr
        IrType::I32,  // r1: sum
        IrType::I32,  // r2: i
        IrType::I32,  // r3: len
        IrType::I32,  // r4: step
        IrType::Bool, // r5: cond
        IrType::I32,  // r6: elem
        IrType::I32,  // r7: midpoint
    ];
    let insns = [
        IrInsn::ConstI32 { dst: 1, val: 0 },
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::ArrayLen { dst: 3, arr: 0 },
        IrInsn::ConstI32 { dst: 4, val: 1 },
        IrInsn::Lt { dst: 5, a: 2, b: 3 },
        IrInsn::ArrayGet { dst: 6, arr: 0, idx: 2, erased: 0 },
        IrInsn::Add { dst: 1, a: 1, b: 6 },
        IrInsn::Add { dst: 2, a: 2, b: 4 },
        IrInsn::Lt { dst: 5, a: 2, b: 3 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 5,
            terminator: IrTerm::BrCond { cond: 5, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 4,
            terminator: IrTerm::BrCond { cond: 5, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 9,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let mut ops = insns.to_vec();
    let mut graph = blocks.to_vec();
    if diamond {
        let branch = |start, len, t, f| IrBlock {
            insns_start: start, insns_len: len,
            terminator: IrTerm::BrCond { cond: 5, true_target: t, false_target: f },
        };
        // Both arms sum the element. The condition changes halfway through.
        ops.insert(6, IrInsn::ConstI32 { dst: 7, val: 80 });
        ops.insert(7, IrInsn::Lt { dst: 5, a: 2, b: 7 });
        ops.insert(9, insns[6]);
        graph = vec![
            branch(0, 5, 1, 5),
            branch(5, 3, 2, 3),
            IrBlock { insns_start: 8, insns_len: 1, terminator: IrTerm::Br { target: 4 } },
            IrBlock { insns_start: 9, insns_len: 1, terminator: IrTerm::Br { target: 4 } },
            branch(10, 2, 1, 5),
            IrBlock { insns_start: 12, insns_len: 0, terminator: IrTerm::RetVal { reg: 1 } },
        ];
        let matches = |ops: &[IrInsn], graph: &[IrBlock]| {
            compute_bce_loops(graph, ops, &[], &reg_types, &[0, 3, 2, 1, 1, 3, 1, 1],
                &[], EntryMode::Normal).1.len()
        };
        assert_eq!(matches(&ops, &graph), 4);
        let mut bad = ops.clone();
        bad[9] = IrInsn::ConstI32 { dst: 2, val: -1 };
        assert_eq!(matches(&bad, &graph), 0);
        bad[9] = IrInsn::ConstI32 { dst: 3, val: 1000 };
        assert_eq!(matches(&bad, &graph), 0);
        let mut bypass = graph.clone();
        bypass[2].terminator = IrTerm::Br { target: 1 };
        assert_eq!(matches(&ops, &bypass), 0);
    }
    let blocks = graph;
    let insns = ops;
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr { ptr: name.as_ptr(), len: name.len() },
        max_reg: 7,
        param_count: 1,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();
    let f: extern "C" fn(*mut u8, *const u8) -> u8 = unsafe { core::mem::transmute(code) };
    let expected_sum: i64 = (1..=160).sum();

    // 1. Packed fast path: 0 helper calls, exact sum, and batched safepoint fires when skip == 1.
    ARR_WIDTH.store(4, Ordering::Relaxed);
    HELPER_GET_CALLS.store(0, Ordering::Relaxed);
    SAFEPOINT_SLOW_CALLS.store(0, Ordering::Relaxed);
    LAST_SAFEPOINT_PC.store(u32::MAX, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 8];
    let mut frame = BceTestFrame {
        regs_ptr: regs.as_mut_ptr(),
        regs_len: regs.len(),
        ret: AbiValue::NULL,
        has_ret: 0,
    };
    let mut ctx = BceTestCtx {
        stack_limit: 0,
        safepoint_skip: 1,
    };
    assert_eq!(f(&mut frame as *mut _ as *mut u8, &ctx as *const _ as *const u8), 0);
    assert_eq!(frame.has_ret, 1);
    assert_eq!(frame.ret.payload as i64, expected_sum);
    assert_eq!(HELPER_GET_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(SAFEPOINT_SLOW_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(LAST_SAFEPOINT_PC.load(Ordering::Relaxed), 0);

    // 1b. Skip prologue (safepoint_skip == 2 -> 1) so the batched back-edge safepoint fires.
    SAFEPOINT_SLOW_CALLS.store(0, Ordering::Relaxed);
    LAST_SAFEPOINT_PC.store(u32::MAX, Ordering::Relaxed);
    ctx.safepoint_skip = 2;
    frame.has_ret = 0;
    assert_eq!(f(&mut frame as *mut _ as *mut u8, &ctx as *const _ as *const u8), 0);
    assert_eq!(frame.has_ret, 1);
    assert_eq!(frame.ret.payload as i64, expected_sum);
    assert_eq!(SAFEPOINT_SLOW_CALLS.load(Ordering::Relaxed), 1);
    let expected_backedge_pc = if diamond { (4u32 << 16) | 2 } else { (1u32 << 16) | 4 };
    assert_eq!(LAST_SAFEPOINT_PC.load(Ordering::Relaxed), expected_backedge_pc);

    // 2. Non-packed fallback (width == 0): falls back to checked body and computes exact same sum.
    ARR_WIDTH.store(0, Ordering::Relaxed);
    HELPER_GET_CALLS.store(0, Ordering::Relaxed);
    ctx.safepoint_skip = 1024;
    frame.has_ret = 0;
    assert_eq!(f(&mut frame as *mut _ as *mut u8, &ctx as *const _ as *const u8), 0);
    assert_eq!(frame.ret.payload as i64, expected_sum);
    assert_eq!(HELPER_GET_CALLS.load(Ordering::Relaxed), 160);
}

#[test]
fn bce_follows_copied_loop_bounds_at_their_definition() {
    use IrInsn::*;
    let mut types = [IrType::Ref, IrType::I32, IrType::I32, IrType::I32, IrType::Bool, IrType::I32, IrType::I32];
    let defs = [0, 2, 1, 1, 2, 1, 3];
    let branch = || IrTerm::BrCond { cond: 4, true_target: 1, false_target: 2 };
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 7, terminator: branch() },
        IrBlock { insns_start: 7, insns_len: 3, terminator: branch() },
        IrBlock { insns_start: 10, insns_len: 0, terminator: IrTerm::RetVal { reg: 5 } },
    ];
    let mut ops = [
        ConstI32 { dst: 6, val: 0 },
        Copy { dst: 1, src: 6 },
        ArrayLen { dst: 6, arr: 0 },
        Copy { dst: 2, src: 6 },
        ConstI32 { dst: 3, val: 1 },
        Lt { dst: 4, a: 1, b: 2 },
        ConstI32 { dst: 6, val: -1 },
        ArrayGet { dst: 5, arr: 0, idx: 1, erased: 0 },
        Add { dst: 1, a: 1, b: 3 },
        Lt { dst: 4, a: 1, b: 2 },
    ];
    let matches = |ops: &[IrInsn], types: &[IrType]| {
        compute_bce_loops(&blocks, ops, &[], types, &defs, &[], EntryMode::Normal).0.contains_key(&0)
    };
    assert!(matches(&ops, &types));
    types[6] = IrType::I64;
    assert!(!matches(&ops, &types));
    types[6] = IrType::I32;
    ops[0] = ConstI32 { dst: 6, val: -1 };
    assert!(!matches(&ops, &types));
    ops[0] = ConstI32 { dst: 6, val: 0 };
    ops[6] = ConstI32 { dst: 1, val: 99 };
    assert!(!matches(&ops, &types));
    ops[6] = Copy { dst: 0, src: 0 };
    assert!(!matches(&ops, &types));
}

static BYTE_SRC: [u8; 8] = [0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF, 0x2A, 0xC3];
static mut BYTE_DST: [u8; 8] = [0u8; 8];
static BYTE_SRC_WIDTH: AtomicI32 = AtomicI32::new(1);
static BYTE_HELPER_GETS: AtomicU32 = AtomicU32::new(0);
static BYTE_HELPER_SETS: AtomicU32 = AtomicU32::new(0);

extern "C" fn stub_byte_array_data(
    _: *mut u8,
    _: *const u8,
    arr: u32,
    out_ptr: *mut *const u8,
    out_len: *mut u64,
    out_width: *mut u64,
) {
    unsafe {
        if arr == 0 {
            let w = BYTE_SRC_WIDTH.load(Ordering::Relaxed);
            *out_ptr = BYTE_SRC.as_ptr();
            *out_len = BYTE_SRC.len() as u64;
            *out_width = w as u64;
        } else {
            *out_ptr = core::ptr::addr_of_mut!(BYTE_DST) as *const u8;
            *out_len = 8;
            *out_width = 1;
        }
    }
}

extern "C" fn stub_byte_array_len(frame_ptr: *mut u8, _: *const u8, dst: u32, _arr: u32) -> u8 {
    let frame = unsafe { &mut *(frame_ptr as *mut BceTestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    regs[dst as usize] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: BYTE_SRC.len() as u64,
    };
    0
}

extern "C" fn stub_byte_array_get(
    frame_ptr: *mut u8,
    _: *const u8,
    dst: u32,
    _arr: u32,
    idx: u32,
    _erased: u8,
) -> u8 {
    BYTE_HELPER_GETS.fetch_add(1, Ordering::Relaxed);
    let frame = unsafe { &mut *(frame_ptr as *mut BceTestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    let i = regs[idx as usize].payload as usize;
    regs[dst as usize] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: BYTE_SRC[i] as u64,
    };
    0
}

extern "C" fn stub_byte_array_set(
    frame_ptr: *mut u8,
    _: *const u8,
    _arr: u32,
    idx: u32,
    val: u32,
) -> u8 {
    BYTE_HELPER_SETS.fetch_add(1, Ordering::Relaxed);
    let frame = unsafe { &mut *(frame_ptr as *mut BceTestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    let i = regs[idx as usize].payload as usize;
    let v = regs[val as usize].payload as u8;
    unsafe {
        BYTE_DST[i] = v;
    }
    0
}

#[test]
fn bce_byte_array_fast_body_and_width_mismatch_fallback() {
    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(BceTestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(BceTestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(BceTestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(BceTestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(BceTestCtx, safepoint_skip) as i32;

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_safepoint_slow as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_array_data_opt", stub_byte_array_data as *const c_void),
        HelperSymbol::new("jit_array_len", stub_byte_array_len as *const c_void),
        HelperSymbol::new("jit_array_get", stub_byte_array_get as *const c_void),
        HelperSymbol::new("jit_array_set", stub_byte_array_set as *const c_void),
    ];
    let mut compiler = LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    let name = b"bce_byte_copy_sum";
    let reg_types = [
        IrType::Ref,  // r0: src byte[]
        IrType::Ref,  // r1: dst byte[]
        IrType::I32,  // r2: sum
        IrType::I32,  // r3: i
        IrType::I32,  // r4: len
        IrType::I32,  // r5: step
        IrType::Bool, // r6: cond
        IrType::U8,   // r7: elem
    ];
    let insns = [
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::ConstI32 { dst: 3, val: 0 },
        IrInsn::ArrayLen { dst: 4, arr: 0 },
        IrInsn::ConstI32 { dst: 5, val: 1 },
        IrInsn::Lt { dst: 6, a: 3, b: 4 },
        IrInsn::ArrayGet { dst: 7, arr: 0, idx: 3, erased: 0 },
        IrInsn::ArraySet { arr: 1, idx: 3, val: 7 },
        IrInsn::Add { dst: 2, a: 2, b: 7 },
        IrInsn::Add { dst: 3, a: 3, b: 5 },
        IrInsn::Lt { dst: 6, a: 3, b: 4 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 5,
            terminator: IrTerm::BrCond { cond: 6, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 5,
            terminator: IrTerm::BrCond { cond: 6, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 10,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let reg_defs = [0, 0, 2, 2, 1, 1, 2, 1];
    let (by_pre, by_body) =
        compute_bce_loops(&blocks, &insns, &[], &reg_types, &reg_defs, &[], EntryMode::Normal);
    assert_eq!(by_pre.len(), 1);
    assert_eq!(by_body[&1].extra_arrs, vec![(1, 1)]);

    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr { ptr: name.as_ptr(), len: name.len() },
        max_reg: 7,
        param_count: 2,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();
    let f: extern "C" fn(*mut u8, *const u8) -> u8 = unsafe { core::mem::transmute(code) };
    let expected_sum: i64 = BYTE_SRC.iter().map(|&b| b as i64).sum();

    // 1. Matching width == 1: BCE fast body runs with 0 helper calls and unsigned zero-extension.
    BYTE_SRC_WIDTH.store(1, Ordering::Relaxed);
    BYTE_HELPER_GETS.store(0, Ordering::Relaxed);
    BYTE_HELPER_SETS.store(0, Ordering::Relaxed);
    unsafe {
        BYTE_DST = [0u8; 8];
    }
    let mut regs = [AbiValue::NULL; 8];
    let mut frame = BceTestFrame {
        regs_ptr: regs.as_mut_ptr(),
        regs_len: regs.len(),
        ret: AbiValue::NULL,
        has_ret: 0,
    };
    let ctx = BceTestCtx {
        stack_limit: 0,
        safepoint_skip: 1024,
    };
    assert_eq!(f(&mut frame as *mut _ as *mut u8, &ctx as *const _ as *const u8), 0);
    assert_eq!(frame.has_ret, 1);
    assert_eq!(frame.ret.payload as i64, expected_sum);
    assert_eq!(unsafe { BYTE_DST }, BYTE_SRC);
    assert_eq!(BYTE_HELPER_GETS.load(Ordering::Relaxed), 0);
    assert_eq!(BYTE_HELPER_SETS.load(Ordering::Relaxed), 0);

    // 2. Width mismatch (runtime width == 4 vs expected byte width == 1):
    //    preheader clamps both dlen and dwidth to 0, so BCE skips fast_blk and falls back safely.
    BYTE_SRC_WIDTH.store(4, Ordering::Relaxed);
    BYTE_HELPER_GETS.store(0, Ordering::Relaxed);
    BYTE_HELPER_SETS.store(0, Ordering::Relaxed);
    unsafe {
        BYTE_DST = [0u8; 8];
    }
    frame.has_ret = 0;
    assert_eq!(f(&mut frame as *mut _ as *mut u8, &ctx as *const _ as *const u8), 0);
    assert_eq!(frame.ret.payload as i64, expected_sum);
    assert_eq!(unsafe { BYTE_DST }, BYTE_SRC);
    assert_eq!(BYTE_HELPER_GETS.load(Ordering::Relaxed), BYTE_SRC.len() as u32);
    assert_eq!(BYTE_HELPER_SETS.load(Ordering::Relaxed), 0);
}

