use crate::translate::test_compiler::TestCompiler as LazyCompiler;
use crate::translate::reg_access::{TAG_F64, TAG_I64};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use z42_abi::types::AbiValue;
use z42_rs::engine::ir::{
    AbiStr, IrBlock, IrCompilerConfig, IrFunction, IrInsn, IrTerm, IrType, IR_VERSION,
};
use z42_rs::engine::layout::{HelperSymbol, VmLayout, VM_LAYOUT_VERSION};

#[repr(C)]
struct TestFrame {
    regs_ptr: *mut AbiValue,
    regs_len: usize,
    ret: AbiValue,
    has_ret: u8,
}

#[repr(C)]
struct TestCtx {
    stack_limit: usize,
    safepoint_skip: i32,
}

#[repr(C)]
struct PrimDesc {
    data: *mut u8,
    len: i64,
    width: i64,
}

extern "C" fn stub_void(_: *mut u8, _: *const u8) {}

extern "C" fn stub_prim_data(
    frame_ptr: *mut u8,
    _: *const u8,
    arr: u32,
    out_ptr: *mut *const u8,
    out_len: *mut i64,
    out_width: *mut i64,
) {
    let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    let desc = unsafe { &*(regs[arr as usize].payload as *const PrimDesc) };
    unsafe {
        *out_ptr = desc.data;
        *out_len = desc.len;
        *out_width = desc.width;
    }
}

static FALLBACK_GET: AtomicUsize = AtomicUsize::new(0);
static FALLBACK_SET: AtomicUsize = AtomicUsize::new(0);
static FALLBACK_SET_TAG: AtomicUsize = AtomicUsize::new(0);
static FALLBACK_SET_BITS: AtomicU64 = AtomicU64::new(0);

extern "C" fn stub_array_get_fb(
    frame_ptr: *mut u8,
    _: *const u8,
    dst: u32,
    _: u32,
    _: u32,
    _: u8,
) -> u8 {
    FALLBACK_GET.fetch_add(1, Ordering::Relaxed);
    let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    regs[dst as usize] = AbiValue {
        tag: TAG_F64,
        _pad: [0; 7],
        payload: 10.0f64.to_bits(),
    };
    0
}

extern "C" fn stub_array_set_fb(
    frame_ptr: *mut u8,
    _: *const u8,
    _: u32,
    _: u32,
    val: u32,
) -> u8 {
    FALLBACK_SET.fetch_add(1, Ordering::Relaxed);
    let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    FALLBACK_SET_TAG.store(regs[val as usize].tag as usize, Ordering::Relaxed);
    FALLBACK_SET_BITS.store(regs[val as usize].payload, Ordering::Relaxed);
    0
}

fn f64_array_compiler() -> LazyCompiler {
    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(TestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(TestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(TestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(TestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(TestCtx, safepoint_skip) as i32;

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_void as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_array_data", stub_prim_data as *const c_void),
        HelperSymbol::new("jit_array_data_opt", stub_prim_data as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get_fb as *const c_void),
        HelperSymbol::new("jit_array_set", stub_array_set_fb as *const c_void),
    ];
    LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap()
}

unsafe fn invoke(code: *const u8, regs: &mut [AbiValue]) -> (u8, Option<AbiValue>) {
    let mut frame = TestFrame {
        regs_ptr: regs.as_mut_ptr(),
        regs_len: regs.len(),
        ret: AbiValue::NULL,
        has_ret: 0,
    };
    let ctx = TestCtx {
        stack_limit: 0,
        safepoint_skip: 1_000_000,
    };
    let entry: extern "C" fn(*mut TestFrame, *const TestCtx) -> u8 =
        unsafe { core::mem::transmute(code) };
    let rc = entry(&mut frame, &ctx);
    let ret = (frame.has_ret != 0).then_some(frame.ret);
    (rc, ret)
}

#[test]
fn promoted_f64_packed_array_get_set_fast_and_oob_spill() {
    FALLBACK_GET.store(0, Ordering::Relaxed);
    FALLBACK_SET.store(0, Ordering::Relaxed);
    FALLBACK_SET_TAG.store(0, Ordering::Relaxed);
    FALLBACK_SET_BITS.store(0, Ordering::Relaxed);

    let reg_types = [
        IrType::Unknown,
        IrType::I64,
        IrType::I64,
        IrType::F64,
        IrType::F64,
        IrType::F64,
        IrType::F64,
        IrType::Bool,
        IrType::F64,
        IrType::I64,
    ];
    let insns = [
        // Block 0 (0..5)
        IrInsn::ConstI64 { dst: 2, val: 0 },
        IrInsn::ConstF64 { dst: 3, val: 0.0 },
        IrInsn::ConstF64 { dst: 5, val: 2.0 },
        IrInsn::ConstF64 { dst: 6, val: 0.5 },
        IrInsn::ConstI64 { dst: 9, val: 1 },
        // Block 1 (5..6)
        IrInsn::Lt {
            dst: 7,
            a: 2,
            b: 1,
        },
        // Block 2 (6..12)
        IrInsn::ArrayGet {
            dst: 4,
            arr: 0,
            idx: 2,
            erased: 0,
        },
        IrInsn::Mul {
            dst: 8,
            a: 4,
            b: 5,
        },
        IrInsn::Add {
            dst: 8,
            a: 8,
            b: 6,
        },
        IrInsn::ArraySet {
            arr: 0,
            idx: 2,
            val: 8,
        },
        IrInsn::Add {
            dst: 3,
            a: 3,
            b: 8,
        },
        IrInsn::Add {
            dst: 2,
            a: 2,
            b: 9,
        },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 5,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 7,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 6,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 12,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 3 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("f64_array_scale_and_sum"),
        param_count: 2,
        max_reg: (reg_types.len() - 1) as u32,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        ..IrFunction::EMPTY
    };

    let mut compiler = f64_array_compiler();
    let code = compiler.compile_fn(&func, None).unwrap();

    // 1. In-bounds fast path: exact F64 values, zero helper fallbacks.
    let mut data = [1.0f64, -2.5f64, 0.0f64, 3.25f64];
    let desc = PrimDesc {
        data: data.as_mut_ptr() as *mut u8,
        len: data.len() as i64,
        width: 8,
    };
    let mut regs = vec![AbiValue::NULL; reg_types.len()];
    regs[0] = AbiValue {
        tag: 4,
        _pad: [0; 7],
        payload: (&desc as *const PrimDesc) as u64,
    };
    regs[1] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: data.len() as u64,
    };

    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(data, [2.5, -4.5, 0.5, 7.0]);
    let ret_val = ret.expect("return value");
    assert_eq!(ret_val.tag, TAG_F64);
    assert_eq!(f64::from_bits(ret_val.payload), 5.5);
    assert_eq!(FALLBACK_GET.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_SET.load(Ordering::Relaxed), 0);

    // 2. OOB fallback on ArraySet: verify promoted F64 value is spilled with TAG_F64 and exact bits.
    let mut small = [1.5f64];
    let small_desc = PrimDesc {
        data: small.as_mut_ptr() as *mut u8,
        len: 1,
        width: 8,
    };
    let mut regs2 = vec![AbiValue::NULL; reg_types.len()];
    regs2[0] = AbiValue {
        tag: 4,
        _pad: [0; 7],
        payload: (&small_desc as *const PrimDesc) as u64,
    };
    regs2[1] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: 2,
    };
    let (rc2, _) = unsafe { invoke(code, &mut regs2) };
    assert_eq!(rc2, 0);
    assert_eq!(small[0], 3.5);
    assert_eq!(FALLBACK_GET.load(Ordering::Relaxed), 1);
    assert_eq!(FALLBACK_SET.load(Ordering::Relaxed), 1);
    assert_eq!(FALLBACK_SET_TAG.load(Ordering::Relaxed), TAG_F64 as usize);
    assert_eq!(
        f64::from_bits(FALLBACK_SET_BITS.load(Ordering::Relaxed)),
        20.5
    );
}
