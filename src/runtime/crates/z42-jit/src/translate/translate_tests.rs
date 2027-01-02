use crate::translate::test_compiler::TestCompiler as LazyCompiler;
use crate::translate::reg_access::{TAG_BOOL, TAG_I64, TAG_NULL};
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiStr, IrBlock, IrCompilerConfig, IrFunction, IrInsn, IrTerm, IrType, IR_VERSION};
use z42_rs::engine::layout::{HelperSymbol, VmLayout, VM_LAYOUT_VERSION};
use z42_abi::types::AbiValue;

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

extern "C" fn stub_void(_: *mut u8, _: *const u8) {}

extern "C" fn stub_div(frame_ptr: *mut u8, _: *const u8, dst: u32, a: u32, b: u32) -> u8 {
    let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    let av = regs[a as usize].payload as i64;
    let bv = regs[b as usize].payload as i64;
    if bv == 0 || (av == i64::MIN && bv == -1) {
        return 1;
    }
    regs[dst as usize] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: av.wrapping_div(bv) as u64,
    };
    0
}

extern "C" fn stub_rem(frame_ptr: *mut u8, _: *const u8, dst: u32, a: u32, b: u32) -> u8 {
    let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
    let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
    let av = regs[a as usize].payload as i64;
    let bv = regs[b as usize].payload as i64;
    if bv == 0 {
        return 1;
    }
    let rem = if av == i64::MIN && bv == -1 { 0 } else { av.wrapping_rem(bv) };
    regs[dst as usize] = AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: rem as u64,
    };
    0
}

fn test_compiler() -> LazyCompiler {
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
        HelperSymbol::new("jit_div", stub_div as *const c_void),
        HelperSymbol::new("jit_rem", stub_rem as *const c_void),
    ];
    LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap()
}

unsafe fn invoke(
    code: *const u8,
    regs: &mut [AbiValue],
) -> (u8, Option<AbiValue>) {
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

fn i64_val(x: i64) -> AbiValue {
    AbiValue {
        tag: TAG_I64,
        _pad: [0; 7],
        payload: x as u64,
    }
}

fn f64_val(x: f64) -> AbiValue {
    AbiValue {
        tag: 1,
        _pad: [0; 7],
        payload: x.to_bits(),
    }
}

#[test]
fn signed_power_of_two_div_and_rem_match_wrapping_across_boundaries() {
    let mut compiler = test_compiler();
    for (idx, k) in [0u32, 1, 2, 5, 16, 31, 62].into_iter().enumerate() {
        let divisor = 1i64 << k;
        let rt = [IrType::I64, IrType::I64, IrType::I64, IrType::I64];
        let div_insns = [
            IrInsn::ConstI64 {
                dst: 1,
                val: divisor,
            },
            IrInsn::Div { dst: 2, a: 0, b: 1 },
            IrInsn::Rem { dst: 3, a: 0, b: 1 },
        ];
        // Return (q * divisor + r) in a check block, plus test q and r individually.
        let q_blocks = [IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::RetVal { reg: 2 },
        }];
        let q_name = format!("div_pow2_{idx}");
        let q_fn = IrFunction {
            abi_version: IR_VERSION,
            struct_size: core::mem::size_of::<IrFunction>() as u32,
            name: AbiStr::from_str(&q_name),
            max_reg: 3,
            param_count: 1,
            reg_types_ptr: rt.as_ptr(),
            reg_types_len: rt.len(),
            blocks_ptr: q_blocks.as_ptr(),
            blocks_len: q_blocks.len(),
            insns_ptr: div_insns.as_ptr(),
            insns_len: 2,
            ..IrFunction::EMPTY
        };
        let q_code = compiler.compile_fn(&q_fn, None).unwrap();

        let r_blocks = [IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::RetVal { reg: 3 },
        }];
        let r_name = format!("rem_pow2_{idx}");
        let r_fn = IrFunction {
            abi_version: IR_VERSION,
            struct_size: core::mem::size_of::<IrFunction>() as u32,
            name: AbiStr::from_str(&r_name),
            max_reg: 3,
            param_count: 1,
            reg_types_ptr: rt.as_ptr(),
            reg_types_len: rt.len(),
            blocks_ptr: r_blocks.as_ptr(),
            blocks_len: r_blocks.len(),
            insns_ptr: div_insns.as_ptr(),
            insns_len: 3,
            ..IrFunction::EMPTY
        };
        let r_code = compiler.compile_fn(&r_fn, None).unwrap();

        let samples = [
            i64::MIN,
            i64::MIN + 1,
            i64::MIN + divisor,
            -divisor - 1,
            -divisor,
            -divisor + 1,
            -17,
            -2,
            -1,
            0,
            1,
            2,
            17,
            divisor - 1,
            divisor,
            divisor + 1,
            i64::MAX - 1,
            i64::MAX,
        ];
        for x in samples {
            let mut regs = [i64_val(x), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
            let (rc_q, ret_q) = unsafe { invoke(q_code, &mut regs) };
            assert_eq!(rc_q, 0);
            assert_eq!(ret_q.unwrap().payload as i64, x.wrapping_div(divisor), "x={x} d={divisor}");

            let mut regs = [i64_val(x), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
            let (rc_r, ret_r) = unsafe { invoke(r_code, &mut regs) };
            assert_eq!(rc_r, 0);
            assert_eq!(ret_r.unwrap().payload as i64, x.wrapping_rem(divisor), "x={x} d={divisor}");
        }
    }
}

#[test]
fn unsigned_u64_power_of_two_div_and_rem_use_logical_shift_and_mask() {
    let mut compiler = test_compiler();
    let divisor = 1u64 << 63;
    let rt = [IrType::U64, IrType::U64, IrType::U64, IrType::U64];
    let insns = [
        IrInsn::ConstI64 {
            dst: 1,
            val: divisor as i64,
        },
        IrInsn::Div { dst: 2, a: 0, b: 1 },
        IrInsn::Rem { dst: 3, a: 0, b: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 3 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ir = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("u64_divrem_top_bit"),
        max_reg: 3,
        param_count: 1,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&ir, None).unwrap();
    for x in [0u64, 1, (1u64 << 63) - 1, 1u64 << 63, u64::MAX] {
        let mut regs = [
            i64_val(x as i64),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiValue::NULL,
        ];
        let (rc, ret) = unsafe { invoke(code, &mut regs) };
        assert_eq!(rc, 0);
        assert_eq!(ret.unwrap().payload, (x / divisor) + (x % divisor));
    }
}

#[test]
fn promoted_dynamic_div_handles_fast_and_cold_minus_one_and_zero() {
    let mut compiler = test_compiler();
    let rt = [IrType::I64, IrType::I64, IrType::I64];
    let insns = [
        IrInsn::Div { dst: 2, a: 0, b: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 0 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ir = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("promoted_dyn_div"),
        max_reg: 2,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&ir, None).unwrap();

    // Fast path: 21 / 3 + 21 = 28
    let mut regs = [i64_val(21), i64_val(3), AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 28);

    // Cold non-throwing path (b == -1): 21 / -1 + 21 = 0 (verifies cold_blk merges def_var)
    let mut regs = [i64_val(21), i64_val(-1), AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 0);

    // Cold throwing path (b == 0): returns status 1
    let mut regs = [i64_val(21), i64_val(0), AbiValue::NULL];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 1);
}

#[test]
fn dead_bool_cmp_brcond_elides_frame_store_while_live_bool_materializes_slot() {
    let mut compiler = test_compiler();
    // Function A: dead bool r2 (`Lt %2, %0, %1; BrCond %2 -> 1, 2`) + hoisted preheader div by 2.
    let rt_dead = [
        IrType::I64,  // r0: lo
        IrType::I64,  // r1: hi
        IrType::Bool, // r2: dead cond
        IrType::I64,  // r3: preheader const 2
        IrType::I64,  // r4: result
    ];
    let insns_dead = [
        // block 0 (preheader + compare):
        IrInsn::ConstI32 { dst: 3, val: 2 },
        IrInsn::Lt { dst: 2, a: 0, b: 1 },
        // block 1 (true): (hi - lo) / 2
        IrInsn::Sub { dst: 4, a: 1, b: 0 },
        IrInsn::Div { dst: 4, a: 4, b: 3 },
        // block 2 (false): 0
        IrInsn::ConstI32 { dst: 4, val: 0 },
    ];
    let blocks_dead = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 2,
            terminator: IrTerm::RetVal { reg: 4 },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 1,
            terminator: IrTerm::RetVal { reg: 4 },
        },
    ];
    let fn_dead = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("dead_bool_and_hoisted_pow2"),
        max_reg: 4,
        param_count: 2,
        reg_types_ptr: rt_dead.as_ptr(),
        reg_types_len: rt_dead.len(),
        blocks_ptr: blocks_dead.as_ptr(),
        blocks_len: blocks_dead.len(),
        insns_ptr: insns_dead.as_ptr(),
        insns_len: insns_dead.len(),
        ..IrFunction::EMPTY
    };
    let code_dead = compiler.compile_fn(&fn_dead, None).unwrap();

    let mut regs = [
        i64_val(10),
        i64_val(30),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc, ret) = unsafe { invoke(code_dead, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 10);
    assert_eq!(
        regs[2].tag, TAG_NULL,
        "dead bool slot frame.regs[2] must not be written when elided"
    );

    // Function B: live bool r2 returned from successor block + f64 cmp forwarding.
    let rt_live = [IrType::F64, IrType::F64, IrType::Bool];
    let insns_live = [IrInsn::Lt { dst: 2, a: 0, b: 1 }];
    let blocks_live = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let fn_live = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("live_f64_bool_cmp"),
        max_reg: 2,
        param_count: 2,
        reg_types_ptr: rt_live.as_ptr(),
        reg_types_len: rt_live.len(),
        blocks_ptr: blocks_live.as_ptr(),
        blocks_len: blocks_live.len(),
        insns_ptr: insns_live.as_ptr(),
        insns_len: insns_live.len(),
        ..IrFunction::EMPTY
    };
    let code_live = compiler.compile_fn(&fn_live, None).unwrap();
    let mut regs = [f64_val(1.5), f64_val(2.5), AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code_live, &mut regs) };
    assert_eq!(rc, 0);
    let ret = ret.unwrap();
    assert_eq!(ret.tag, TAG_BOOL);
    assert_eq!(ret.payload, 1);
    assert_eq!(regs[2].tag, TAG_BOOL, "live bool slot must be materialized");
}

#[test]
fn rotated_back_edge_brcond_runs_safepoint_and_fuses_cmp() {
    let mut compiler = test_compiler();

    // Rotated bottom-tested loop:
    // entry: sum = 0; i = 0; one = 1; c0 = (i < n); brcond c0, body, exit
    // body:  sum += i; i += 1; c1 = (i < n); brcond c1, body, exit
    // exit:  ret sum
    let rt = [
        IrType::I64,  // r0 = n
        IrType::I64,  // r1 = sum
        IrType::I64,  // r2 = i
        IrType::I64,  // r3 = 1
        IrType::Bool, // r4 = c0
        IrType::Bool, // r5 = c1
    ];
    let insns = [
        IrInsn::ConstI64 { dst: 1, val: 0 },
        IrInsn::ConstI64 { dst: 2, val: 0 },
        IrInsn::ConstI64 { dst: 3, val: 1 },
        IrInsn::Lt { dst: 4, a: 2, b: 0 },
        IrInsn::Add { dst: 1, a: 1, b: 2 },
        IrInsn::Add { dst: 2, a: 2, b: 3 },
        IrInsn::Lt { dst: 5, a: 2, b: 0 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 4,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("rotated_sum"),
        max_reg: 5,
        param_count: 1,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    // n = 10 => sum = 0+1+...+9 = 45; loop exits after 9 taken back-edges.
    let mut regs = [
        i64_val(10),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 45);
    assert_eq!(regs[4].tag, TAG_NULL, "entry dead bool must stay elided");
    assert_eq!(regs[5].tag, TAG_NULL, "back-edge dead bool must stay elided");

    // n = 0 => loop skipped completely, sum = 0.
    let mut regs0 = [
        i64_val(0),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc0, ret0) = unsafe { invoke(code, &mut regs0) };
    assert_eq!(rc0, 0);
    assert_eq!(ret0.unwrap().payload as i64, 0);
}

#[test]
fn if_convert_diamond_updates_two_promoted_int_regs_and_elides_dead_temps() {
    let mut compiler = test_compiler();

    // BinarySearch-style diamond:
    // entry: lo=0; hi=100; mid=r0; c=(r1 < r2); brcond c, then_b, else_b
    // then_b: one=1; tmp=mid+one; lo=tmp; br merge
    // else_b: hi=mid; br merge
    // merge:  out = lo * 1000 + hi; ret out
    let rt = [
        IrType::I64,  // r0 = mid
        IrType::I64,  // r1 = val
        IrType::I64,  // r2 = key
        IrType::I64,  // r3 = lo
        IrType::I64,  // r4 = hi
        IrType::Bool, // r5 = c
        IrType::I64,  // r6 = arm-local dead const 1
        IrType::I64,  // r7 = arm-local dead tmp (mid + 1)
        IrType::I64,  // r8 = 1000
        IrType::I64,  // r9 = lo * 1000
        IrType::I64,  // r10 = out
    ];
    let insns = [
        IrInsn::ConstI64 { dst: 3, val: 0 },
        IrInsn::ConstI64 { dst: 4, val: 100 },
        IrInsn::Lt { dst: 5, a: 1, b: 2 },
        // then_b (3..6)
        IrInsn::ConstI32 { dst: 6, val: 1 },
        IrInsn::Add { dst: 7, a: 0, b: 6 },
        IrInsn::Copy { dst: 3, src: 7 },
        // else_b (6..7)
        IrInsn::Copy { dst: 4, src: 0 },
        // merge (7..10)
        IrInsn::ConstI64 { dst: 8, val: 1000 },
        IrInsn::Mul { dst: 9, a: 3, b: 8 },
        IrInsn::Add { dst: 10, a: 9, b: 4 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 3,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 1,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 3,
            terminator: IrTerm::RetVal { reg: 10 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("if_convert_diamond"),
        max_reg: 10,
        param_count: 3,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    // True branch: mid=42, val=5 < key=10 => lo=43, hi=100 => 43100.
    let mut regs_t = [AbiValue::NULL; 11];
    regs_t[0] = i64_val(42);
    regs_t[1] = i64_val(5);
    regs_t[2] = i64_val(10);
    let (rc_t, ret_t) = unsafe { invoke(code, &mut regs_t) };
    assert_eq!(rc_t, 0);
    assert_eq!(ret_t.unwrap().payload as i64, 43_100);
    assert_eq!(regs_t[5].tag, TAG_NULL, "dead bool must stay elided");

    // False branch: mid=42, val=15 >= key=10 => lo=0, hi=42 => 42.
    let mut regs_f = [AbiValue::NULL; 11];
    regs_f[0] = i64_val(42);
    regs_f[1] = i64_val(15);
    regs_f[2] = i64_val(10);
    let (rc_f, ret_f) = unsafe { invoke(code, &mut regs_f) };
    assert_eq!(rc_f, 0);
    assert_eq!(ret_f.unwrap().payload as i64, 42);
}

#[test]
fn if_convert_then_and_else_triangles_preserve_untaken_value() {
    let mut compiler = test_compiler();

    // ThenTriangle: best = r0; if (r1 > best) best = r1; ret best
    let rt = [IrType::I64, IrType::I64, IrType::I64, IrType::Bool];
    let insns = [
        IrInsn::Copy { dst: 2, src: 0 },
        IrInsn::Gt { dst: 3, a: 1, b: 2 },
        IrInsn::Copy { dst: 2, src: 1 },
    ];
    let blocks_then = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let func_then = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("if_convert_then_triangle"),
        max_reg: 3,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks_then.as_ptr(),
        blocks_len: blocks_then.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code_then = compiler.compile_fn(&func_then, None).unwrap();

    // ElseTriangle: best = r0; if (!(r1 > best)) best = r1 (min); ret best
    let blocks_else = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 2,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let func_else = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("if_convert_else_triangle"),
        max_reg: 3,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks_else.as_ptr(),
        blocks_len: blocks_else.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code_else = compiler.compile_fn(&func_else, None).unwrap();

    for (a, b) in [(3, 9), (9, 3), (-5, -5)] {
        let mut r1 = [i64_val(a), i64_val(b), AbiValue::NULL, AbiValue::NULL];
        let (rc1, ret1) = unsafe { invoke(code_then, &mut r1) };
        assert_eq!(rc1, 0);
        assert_eq!(ret1.unwrap().payload as i64, a.max(b));

        let mut r2 = [i64_val(a), i64_val(b), AbiValue::NULL, AbiValue::NULL];
        let (rc2, ret2) = unsafe { invoke(code_else, &mut r2) };
        assert_eq!(rc2, 0);
        assert_eq!(ret2.unwrap().payload as i64, a.min(b));
    }
}

#[test]
fn if_convert_f64_diamond_selects_exact_value() {
    let mut compiler = test_compiler();

    let rt = [
        IrType::F64,  // r0 = x
        IrType::F64,  // r1 = y
        IrType::Bool, // r2 = x < y
        IrType::F64,  // r3 = const
        IrType::F64,  // r4 = out
    ];
    let insns = [
        IrInsn::Lt { dst: 2, a: 0, b: 1 },
        IrInsn::ConstF64 { dst: 3, val: 1.5 },
        IrInsn::Add { dst: 4, a: 0, b: 3 },
        IrInsn::ConstF64 { dst: 3, val: 0.5 },
        IrInsn::Sub { dst: 4, a: 1, b: 3 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 4 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("if_convert_f64"),
        max_reg: 4,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    let f64_val = |v: f64| AbiValue {
        tag: super::TAG_F64,
        _pad: [0; 7],
        payload: v.to_bits(),
    };
    let mut r_true = [f64_val(2.0), f64_val(5.0), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc_t, ret_t) = unsafe { invoke(code, &mut r_true) };
    assert_eq!(rc_t, 0);
    assert_eq!(f64::from_bits(ret_t.unwrap().payload), 3.5);

    let mut r_false = [f64_val(6.0), f64_val(5.0), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc_f, ret_f) = unsafe { invoke(code, &mut r_false) };
    assert_eq!(rc_f, 0);
    assert_eq!(f64::from_bits(ret_f.unwrap().payload), 4.5);
}

#[test]
fn if_convert_does_not_speculate_trapping_div_in_untaken_arm() {
    let mut compiler = test_compiler();

    // r2 = 0; c = (r1 != 0); if (c) r2 = r0 / r1; ret r2
    let rt = [IrType::I64, IrType::I64, IrType::I64, IrType::Bool];
    let insns = [
        IrInsn::ConstI64 { dst: 2, val: 0 },
        IrInsn::Ne { dst: 3, a: 1, b: 2 },
        IrInsn::Div { dst: 2, a: 0, b: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("no_speculate_div"),
        max_reg: 3,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    // b == 0 must skip the Div arm without calling the trapping div helper.
    let mut r_zero = [i64_val(42), i64_val(0), AbiValue::NULL, AbiValue::NULL];
    let (rc_z, ret_z) = unsafe { invoke(code, &mut r_zero) };
    assert_eq!(rc_z, 0);
    assert_eq!(ret_z.unwrap().payload as i64, 0);

    // b == 6 must take the Div arm and return 7.
    let mut r_ok = [i64_val(42), i64_val(6), AbiValue::NULL, AbiValue::NULL];
    let (rc_o, ret_o) = unsafe { invoke(code, &mut r_ok) };
    assert_eq!(rc_o, 0);
    assert_eq!(ret_o.unwrap().payload as i64, 7);
}


#[test]
fn hoisted_array_single_bounds_guard_handles_fast_non_packed_and_oob() {
    #[repr(C)]
    struct TestArr {
        data: *mut i32,
        len: i64,
        width: i64,
        get_fallbacks: usize,
        set_fallbacks: usize,
    }

    extern "C" fn stub_array_data_opt(
        frame_ptr: *mut u8,
        _: *const u8,
        arr: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_width: *mut i64,
    ) {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &*(regs[arr as usize].payload as *const TestArr) };
        unsafe {
            *out_ptr = desc.data as *const u8;
            *out_len = desc.len;
            *out_width = desc.width;
        }
    }

    extern "C" fn stub_array_get(
        frame_ptr: *mut u8,
        _: *const u8,
        dst: u32,
        arr: u32,
        idx: u32,
        _erased: u8,
    ) -> u8 {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &mut *(regs[arr as usize].payload as *mut TestArr) };
        desc.get_fallbacks += 1;
        let i = regs[idx as usize].payload as i64;
        regs[dst as usize] = i64_val(1000 + i);
        0
    }

    extern "C" fn stub_array_set(
        frame_ptr: *mut u8,
        _: *const u8,
        arr: u32,
        idx: u32,
        val: u32,
    ) -> u8 {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &mut *(regs[arr as usize].payload as *mut TestArr) };
        desc.set_fallbacks += 1;
        let _ = (regs[idx as usize], regs[val as usize]);
        0
    }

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
        HelperSymbol::new("jit_array_data_opt", stub_array_data_opt as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get as *const c_void),
        HelperSymbol::new("jit_array_set", stub_array_set as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // r0: arr (unwritten -> hoisted in entry), r1: idx, r2: count, r3: elem, r4: one, r5: cond
    // Loop executes `count` times: elem = arr[idx]; arr[idx] = elem + 1;
    let rt = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
    ];
    let insns = [
        // b0: entry
        IrInsn::ConstI32 { dst: 4, val: 1 },
        // b1: loop body
        IrInsn::ArrayGet {
            dst: 3,
            arr: 0,
            idx: 1,
            erased: 0,
        },
        IrInsn::Add { dst: 3, a: 3, b: 4 },
        IrInsn::ArraySet {
            arr: 0,
            idx: 1,
            val: 3,
        },
        IrInsn::Sub { dst: 2, a: 2, b: 4 },
        IrInsn::ConstI32 { dst: 4, val: 0 },
        IrInsn::Gt { dst: 5, a: 2, b: 4 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 6,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 3 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        name: AbiStr::from_str("single_guard_arr"),
        max_reg: 5,
        param_count: 3,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    // 1. Valid packed i32 array, in-bounds index 1: zero fallbacks, writes 41 -> 42.
    let mut backing = [10i32, 41, 99];
    let mut arr_ok = TestArr {
        data: backing.as_mut_ptr(),
        len: backing.len() as i64,
        width: 4,
        get_fallbacks: 0,
        set_fallbacks: 0,
    };
    let mut regs = [
        AbiValue {
            tag: 4,
            _pad: [0; 7],
            payload: core::ptr::addr_of_mut!(arr_ok) as u64,
        },
        i64_val(1),
        i64_val(1),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 42);
    assert_eq!(backing[1], 42);
    assert_eq!(arr_ok.get_fallbacks, 0);
    assert_eq!(arr_ok.set_fallbacks, 0);

    // 2. Non-packed array (width == 0, len == 0) at idx 0: single bounds check routes both to fallback.
    let mut arr_non_packed = TestArr {
        data: core::ptr::null_mut(),
        len: 0,
        width: 0,
        get_fallbacks: 0,
        set_fallbacks: 0,
    };
    let mut regs_np = [
        AbiValue {
            tag: 4,
            _pad: [0; 7],
            payload: core::ptr::addr_of_mut!(arr_non_packed) as u64,
        },
        i64_val(0),
        i64_val(1),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc_np, ret_np) = unsafe { invoke(code, &mut regs_np) };
    assert_eq!(rc_np, 0);
    assert_eq!(ret_np.unwrap().payload as i64, 1001);
    assert_eq!(arr_non_packed.get_fallbacks, 1);
    assert_eq!(arr_non_packed.set_fallbacks, 1);

    // 3. Out-of-bounds negative index (-1) on valid packed array: routes both to fallback.
    let mut regs_oob = [
        AbiValue {
            tag: 4,
            _pad: [0; 7],
            payload: core::ptr::addr_of_mut!(arr_ok) as u64,
        },
        i64_val(-1),
        i64_val(1),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc_oob, ret_oob) = unsafe { invoke(code, &mut regs_oob) };
    assert_eq!(rc_oob, 0);
    assert_eq!(ret_oob.unwrap().payload as i64, 1000);
    assert_eq!(arr_ok.get_fallbacks, 1);
    assert_eq!(arr_ok.set_fallbacks, 1);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn non_hoisted_inline_array_set_and_ref_get_skip_shape_helpers() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    static SHAPE_HELPER_HITS: AtomicUsize = AtomicUsize::new(0);
    static FALLBACK_SET_HITS: AtomicUsize = AtomicUsize::new(0);
    static FALLBACK_GET_HITS: AtomicUsize = AtomicUsize::new(0);
    static KIND_TO_TAG: [u8; 8] = [
        TAG_NULL, // 0 -> Null
        7,        // 1 -> Object
        6,        // 2 -> Str
        4,        // 3 -> Array
        0xFF,     // 4 -> slow
        0xFF,     // 5 -> slow
        0xFF,     // 6 -> slow
        0xFF,     // 7 -> BoxedValue -> slow
    ];

    #[repr(C, align(8))]
    struct FakeHeapArray<const N: usize> {
        gen: u16,
        _pad0: u16,
        size: u32,
        kind: u64,
        data: [u64; N],
    }

    extern "C" fn stub_shape_unexpected(
        _: *mut u8,
        _: *const u8,
        _: u32,
        _: *mut *const u8,
        _: *mut i64,
        _: *mut i64,
    ) {
        SHAPE_HELPER_HITS.fetch_add(1, Ordering::Relaxed);
    }

    extern "C" fn stub_array_set_fallback(
        _: *mut u8,
        _: *const u8,
        _: u32,
        _: u32,
        _: u32,
    ) -> u8 {
        FALLBACK_SET_HITS.fetch_add(1, Ordering::Relaxed);
        0
    }

    extern "C" fn stub_array_get_fallback(
        frame_ptr: *mut u8,
        _: *const u8,
        dst: u32,
        _: u32,
        _: u32,
        _: u8,
    ) -> u8 {
        FALLBACK_GET_HITS.fetch_add(1, Ordering::Relaxed);
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = i64_val(999);
        0
    }

    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(TestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(TestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(TestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(TestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(TestCtx, safepoint_skip) as i32;
    layout.arr_handle_addr_mask = (1u64 << 48) - 1;
    layout.arr_handle_gen_shift = 48;
    layout.arr_gen_offset = core::mem::offset_of!(FakeHeapArray<4>, gen) as i32;
    layout.arr_size_offset = core::mem::offset_of!(FakeHeapArray<4>, size) as i32;
    layout.arr_kind_offset = core::mem::offset_of!(FakeHeapArray<4>, kind) as i32;
    layout.arr_data_offset = core::mem::offset_of!(FakeHeapArray<4>, data) as i64;
    layout.arr_mode_mask_bits = 0x7;
    layout.arr_mode_i32 = 1;
    layout.arr_mode_i64 = 2;
    layout.arr_mode_ref = 5;
    layout.ref_word_kind_mask = 0x7;
    layout.ref_word_slow_path_tag = 0xFF;
    layout.kind_to_value_tag_ptr = KIND_TO_TAG.as_ptr();

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_void as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_array_data_opt", stub_shape_unexpected as *const c_void),
        HelperSymbol::new("jit_array_ref_data_opt", stub_shape_unexpected as *const c_void),
        HelperSymbol::new("jit_array_set", stub_array_set_fallback as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get_fallback as *const c_void),
    ];
    let mut compiler = LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // Copy array params into local regs `%4` / `%5` so neither is eligible for entry-block hoist.
    // Function: %4 = copy %0 (i32[]); %5 = copy %1 (ref[]); %4[%2] = %3; %6 = %5[%2]; ret %6
    let insns = [
        IrInsn::Copy { dst: 4, src: 0 },
        IrInsn::Copy { dst: 5, src: 1 },
        IrInsn::ArraySet {
            arr: 4,
            idx: 2,
            val: 3,
        },
        IrInsn::ArrayGet {
            dst: 6,
            arr: 5,
            idx: 2,
            erased: 0,
        },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 6 },
    }];
    let reg_types = [
        IrType::Ref,
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::Ref,
        IrType::Ref,
        IrType::Ref,
    ];
    let name = "non_hoisted_array_ops";
    let func = IrFunction {
        abi_version: IR_VERSION,
        name: AbiStr::from_str(name),
        param_count: 4,
        max_reg: 6,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    let mut i32_arr = FakeHeapArray::<4> {
        gen: 7,
        _pad0: 0,
        size: 16, // 4 x i32
        kind: 1,  // arr_mode_i32
        data: [0; 4],
    };
    let obj_word = 0x1234_5670u64 | 1u64; // Object ref word (kind 1)
    let boxed_word = 0x2222_3330u64 | 7u64; // BoxedValue (kind 7 -> slow path)
    let mut ref_arr = FakeHeapArray::<4> {
        gen: 3,
        _pad0: 0,
        size: 32, // 4 x 8B ref word
        kind: 5,  // arr_mode_ref
        data: [obj_word, 0, boxed_word, 0],
    };

    let make_handle = |ptr: u64, gen: u16| AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: ptr | ((gen as u64) << 48),
    };
    let h_i32 = make_handle(core::ptr::addr_of_mut!(i32_arr) as u64, 7);
    let h_ref = make_handle(core::ptr::addr_of_mut!(ref_arr) as u64, 3);

    SHAPE_HELPER_HITS.store(0, Ordering::Relaxed);
    FALLBACK_SET_HITS.store(0, Ordering::Relaxed);
    FALLBACK_GET_HITS.store(0, Ordering::Relaxed);

    // 1. In-bounds object ref read + i32 write: zero shape helper or fallback hits.
    let mut regs = [h_i32, h_ref, i64_val(0), i64_val(77), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    let rv = ret.unwrap();
    assert_eq!(rv.tag, 7);
    assert_eq!(rv.payload, 0x1234_5670u64);
    assert_eq!(i32_arr.data[0] as u32 as i32, 77);
    assert_eq!(SHAPE_HELPER_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_SET_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 0);

    // 2. Null ref element (raw == 0) decodes inline to TAG_NULL without fallback.
    let mut regs_null = [h_i32, h_ref, i64_val(1), i64_val(-5), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code, &mut regs_null) };
    assert_eq!(rc, 0);
    let rv = ret.unwrap();
    assert_eq!(rv.tag, TAG_NULL);
    assert_eq!(rv.payload, 0);
    assert_eq!((i32_arr.data[0] >> 32) as u32 as i32, -5);
    assert_eq!(SHAPE_HELPER_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_SET_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 0);

    // 3. Boxed ref element (kind 7 -> slow tag) routes ArrayGet to fallback while ArraySet stays inline.
    let mut regs_box = [h_i32, h_ref, i64_val(2), i64_val(9), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code, &mut regs_box) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 999);
    assert_eq!(i32_arr.data[1] as u32 as i32, 9);
    assert_eq!(FALLBACK_SET_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 1);

    // 4. Stale handle generation routes both to fallback (never hits shape helpers).
    let stale_i32 = make_handle(core::ptr::addr_of_mut!(i32_arr) as u64, 99);
    let stale_ref = make_handle(core::ptr::addr_of_mut!(ref_arr) as u64, 99);
    let mut regs_stale = [stale_i32, stale_ref, i64_val(0), i64_val(1), AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc, _) = unsafe { invoke(code, &mut regs_stale) };
    assert_eq!(rc, 0);
    assert_eq!(SHAPE_HELPER_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_SET_HITS.load(Ordering::Relaxed), 1);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 2);
}

#[test]
fn block0_initialized_array_hoists_once_across_loop_and_osr() {
    #[repr(C)]
    struct TestArr {
        data: *mut i32,
        len: i64,
        width: i64,
        data_opt_calls: usize,
        set_fallbacks: usize,
    }

    extern "C" fn stub_copy(frame_ptr: *mut u8, _: *const u8, dst: u32, src: u32) {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = regs[src as usize];
    }

    extern "C" fn stub_array_data_opt(
        frame_ptr: *mut u8,
        _: *const u8,
        arr: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_width: *mut i64,
    ) {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &mut *(regs[arr as usize].payload as *mut TestArr) };
        desc.data_opt_calls += 1;
        unsafe {
            *out_ptr = desc.data as *const u8;
            *out_len = desc.len;
            *out_width = desc.width;
        }
    }

    extern "C" fn stub_array_set(
        frame_ptr: *mut u8,
        _: *const u8,
        arr: u32,
        _idx: u32,
        _val: u32,
    ) -> u8 {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &mut *(regs[arr as usize].payload as *mut TestArr) };
        desc.set_fallbacks += 1;
        0
    }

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
        HelperSymbol::new("jit_copy", stub_copy as *const c_void),
        HelperSymbol::new("jit_array_data_opt", stub_array_data_opt as *const c_void),
        HelperSymbol::new("jit_array_set", stub_array_set as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // r0: param arr, r1: n, r2: local_arr (initialized in block 0 via Copy!),
    // r3: i, r4: one, r5: cond
    let rt = [
        IrType::Ref,
        IrType::I32,
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
    ];
    let insns = [
        // b0: local_arr = r0; i = 0; one = 1;
        IrInsn::Copy { dst: 2, src: 0 },
        IrInsn::ConstI32 { dst: 3, val: 0 },
        IrInsn::ConstI32 { dst: 4, val: 1 },
        // b1: local_arr[i] = i; i = i + 1; cond = i < n;
        IrInsn::ArraySet {
            arr: 2,
            idx: 3,
            val: 3,
        },
        IrInsn::Add { dst: 3, a: 3, b: 4 },
        IrInsn::Lt { dst: 5, a: 3, b: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 3 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("b0_hoist_local_arr"),
        max_reg: 5,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };

    // 1. Normal entry: block 0 initializes r2, post-block-0 hoist runs once before loop.
    let code_normal = compiler.compile_fn(&func, None).unwrap();
    let mut backing = [0i32; 5];
    let mut arr = TestArr {
        data: backing.as_mut_ptr(),
        len: backing.len() as i64,
        width: 4,
        data_opt_calls: 0,
        set_fallbacks: 0,
    };
    let arr_val = AbiValue {
        tag: 4,
        _pad: [0; 7],
        payload: core::ptr::addr_of_mut!(arr) as u64,
    };
    let mut regs = [
        arr_val,
        i64_val(5),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    let (rc, ret) = unsafe { invoke(code_normal, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 5);
    assert_eq!(backing, [0, 1, 2, 3, 4]);
    assert_eq!(
        arr.data_opt_calls, 1,
        "block-0 local array must be hoisted once before the loop, not per iteration"
    );
    assert_eq!(arr.set_fallbacks, 0);

    // 2. OSR entry at block 1: block 0 already ran in interpreter (r2, r3, r4 pre-populated).
    let code_osr = compiler.compile_fn(&func, Some(1)).unwrap();
    let mut backing_osr = [99i32, 99, 0, 0, 0];
    let mut arr_osr = TestArr {
        data: backing_osr.as_mut_ptr(),
        len: backing_osr.len() as i64,
        width: 4,
        data_opt_calls: 0,
        set_fallbacks: 0,
    };
    let arr_osr_val = AbiValue {
        tag: 4,
        _pad: [0; 7],
        payload: core::ptr::addr_of_mut!(arr_osr) as u64,
    };
    let mut regs_osr = [
        arr_osr_val,
        i64_val(5),
        arr_osr_val, // r2 populated by block 0 prior to OSR
        i64_val(2),  // i = 2
        i64_val(1),  // one = 1
        AbiValue::NULL,
    ];
    let (rc_osr, ret_osr) = unsafe { invoke(code_osr, &mut regs_osr) };
    assert_eq!(rc_osr, 0);
    assert_eq!(ret_osr.unwrap().payload as i64, 5);
    assert_eq!(backing_osr, [99, 99, 2, 3, 4]);
    assert_eq!(arr_osr.data_opt_calls, 1);
    assert_eq!(arr_osr.set_fallbacks, 0);
}

#[test]
fn hoisted_array_set_width8_and_ref_get_stride8_and_mixed_paths() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    #[repr(C)]
    struct PrimDesc {
        data: *mut u8,
        len: i64,
        width: i64,
    }
    #[repr(C)]
    struct RefDesc {
        data: *const u8,
        len: i64,
        info: i64,
    }

    static FALLBACK_GET: AtomicUsize = AtomicUsize::new(0);
    static KIND_TO_TAG: [u8; 8] = [TAG_NULL, 7, 4, 8, 9, 10, 11, 0xFF];
    static PRIM_TO_TAG: [u8; 16] = [
        TAG_NULL, TAG_I64, 1, TAG_BOOL, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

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

    extern "C" fn stub_ref_data(
        frame_ptr: *mut u8,
        _: *const u8,
        arr: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_info: *mut i64,
    ) {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &*(regs[arr as usize].payload as *const RefDesc) };
        unsafe {
            *out_ptr = desc.data;
            *out_len = desc.len;
            *out_info = desc.info;
        }
    }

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
        regs[dst as usize] = i64_val(4242);
        0
    }

    extern "C" fn stub_array_set_fb(_: *mut u8, _: *const u8, _: u32, _: u32, _: u32) -> u8 {
        0
    }

    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(TestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(TestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(TestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(TestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(TestCtx, safepoint_skip) as i32;
    layout.ref_word_kind_mask = 0x7;
    layout.ref_word_slow_path_tag = 0xFF;
    layout.tparam_null_flag = 1 << 8;
    layout.kind_to_value_tag_ptr = KIND_TO_TAG.as_ptr();
    layout.prim_kind_to_value_tag_ptr = PRIM_TO_TAG.as_ptr();

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_void as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_array_data_opt", stub_prim_data as *const c_void),
        HelperSymbol::new("jit_array_ref_data_opt", stub_ref_data as *const c_void),
        HelperSymbol::new("jit_array_set", stub_array_set_fb as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get_fb as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // Unwritten params r0 (packed array) and r1 (ref/mixed array) are hoisted in entry block.
    // Loop ensures hoisting triggers: r0[r2] = r3; r4 = r1[r2]; r5 = r5 - 1; if r5 > 0 goto loop; ret r4
    let insns = [
        IrInsn::ConstI32 { dst: 6, val: 1 },
        IrInsn::ConstI32 { dst: 7, val: 0 },
        IrInsn::ArraySet {
            arr: 0,
            idx: 2,
            val: 3,
        },
        IrInsn::ArrayGet {
            dst: 4,
            arr: 1,
            idx: 2,
            erased: 0,
        },
        IrInsn::Sub { dst: 5, a: 5, b: 6 },
        IrInsn::Gt { dst: 8, a: 5, b: 7 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 4,
            terminator: IrTerm::BrCond {
                cond: 8,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 4 },
        },
    ];
    let reg_types = [
        IrType::Ref,
        IrType::Ref,
        IrType::I32,
        IrType::I64,
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
    ];
    let name = "hoisted_shift_and_ref_paths";
    let func = IrFunction {
        abi_version: IR_VERSION,
        name: AbiStr::from_str(name),
        param_count: 6,
        max_reg: 8,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    // 1. Width-8 i64[] write + stride-8 Ref read (object, null, boxed).
    let mut i64_buf = [0i64; 4];
    let prim8 = PrimDesc {
        data: i64_buf.as_mut_ptr() as *mut u8,
        len: 4,
        width: 8,
    };
    let ref_buf: [u64; 3] = [0x1111_2220 | 1, 0, 0x3333_4440 | 7];
    let ref8 = RefDesc {
        data: ref_buf.as_ptr() as *const u8,
        len: 3,
        info: 8,
    };
    let h_prim8 = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &prim8 as *const PrimDesc as u64,
    };
    let h_ref8 = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &ref8 as *const RefDesc as u64,
    };

    FALLBACK_GET.store(0, Ordering::Relaxed);
    let mut regs = [
        h_prim8,
        h_ref8,
        i64_val(2),
        i64_val(0x1234_5678_9ABCi64),
        AbiValue::NULL,
        i64_val(1),
        AbiValue::NULL,
        AbiValue::NULL,
        AbiValue::NULL,
    ];
    // idx 2 is boxed (kind 7 -> fallback), while i64_buf[2] is written via << 3.
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(i64_buf[2], 0x1234_5678_9ABCi64);
    assert_eq!(ret.unwrap().payload as i64, 4242);
    assert_eq!(FALLBACK_GET.load(Ordering::Relaxed), 1);

    // idx 0 is object ref, idx 1 is null (raw == 0 -> TAG_NULL), both inline (no fallback).
    regs[2] = i64_val(0);
    regs[5] = i64_val(1);
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().tag, 7);
    assert_eq!(ret.unwrap().payload, 0x1111_2220);
    regs[2] = i64_val(1);
    regs[5] = i64_val(1);
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().tag, TAG_NULL);
    assert_eq!(ret.unwrap().payload, 0);
    assert_eq!(FALLBACK_GET.load(Ordering::Relaxed), 1);

    // 2. Width-4 i32[] write + stride-16 Mixed read (zero prim I64, non-zero prim, ref, null marker).
    let mut i32_buf = [0i32; 4];
    let prim4 = PrimDesc {
        data: i32_buf.as_mut_ptr() as *mut u8,
        len: 4,
        width: 4,
    };
    // 4 Mixed cells (16B each): [0]=zero(I64), [1]=prim I64 (77), [2]=ref obj, [3]=null marker
    let mixed_buf: [[u64; 2]; 4] = [
        [0, 0],
        [1 << 4, 77],
        [0x5555_6660 | 1, 0],
        [1 << 8, 0],
    ];
    let ref16 = RefDesc {
        data: mixed_buf.as_ptr() as *const u8,
        len: 4,
        info: 16 | (1 << 8), // stride=16, zero_kind=1 (TAG_I64)
    };
    let h_prim4 = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &prim4 as *const PrimDesc as u64,
    };
    let h_ref16 = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &ref16 as *const RefDesc as u64,
    };

    for (idx, exp_tag, exp_payload) in [
        (0i64, TAG_I64, 0u64),
        (1, TAG_I64, 77),
        (2, 7, 0x5555_6660),
        (3, TAG_NULL, 0),
    ] {
        let mut mregs = [
            h_prim4,
            h_ref16,
            i64_val(idx),
            i64_val(10 + idx),
            AbiValue::NULL,
            i64_val(1),
            AbiValue::NULL,
            AbiValue::NULL,
            AbiValue::NULL,
        ];
        let (rc, ret) = unsafe { invoke(code, &mut mregs) };
        assert_eq!(rc, 0);
        assert_eq!(i32_buf[idx as usize], (10 + idx) as i32);
        let rv = ret.unwrap();
        assert_eq!(rv.tag, exp_tag, "mixed idx {idx}");
        assert_eq!(rv.payload, exp_payload, "mixed idx {idx}");
    }
    assert_eq!(FALLBACK_GET.load(Ordering::Relaxed), 1);
}

#[test]
fn nested_loop_hoists_inner_array_once_per_outer_iteration() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[repr(C)]
    struct FakeArr {
        data: *const i32,
        len: i64,
    }

    static DATA_OPT_CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn fake_array_data_opt(
        frame_ptr: *mut u8,
        _: *const u8,
        arr_reg: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_width: *mut i64,
    ) {
        DATA_OPT_CALLS.fetch_add(1, Ordering::Relaxed);
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &*(regs[arr_reg as usize].payload as *const FakeArr) };
        unsafe {
            *out_ptr = desc.data as *const u8;
            *out_len = desc.len;
            *out_width = 4;
        }
    }

    extern "C" fn stub_array_get_fb(
        _: *mut u8,
        _: *const u8,
        _: u32,
        _: u32,
        _: u32,
        _: u8,
    ) -> u8 {
        panic!("unexpected fallback array_get call when inner array is hoisted");
    }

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
        HelperSymbol::new("jit_array_data_opt", fake_array_data_opt as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get_fb as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // Outer loop selects between param arrays r0/r1 into local r2 (`cur`), then inner loop
    // sums 4 elements of `cur`:
    //   r0: arrA (Ref), r1: arrB (Ref), r2: cur (Ref, written in b1/b2 -> NOT global invariant!)
    //   r3: outer (I64), r4: inner (I64), r5: sum (I64), r6: elem (I32)
    //   r7: one (I64), r8: zero (I64), r9: four (I64), r10: cond (Bool)
    // CFG:
    //   b0 (entry): r3=0, r5=0, r7=1, r8=0, r9=4, br b1
    //   b1 (outer header): cond = (r3 == r8); br_cond cond -> b2, b3
    //   b2 (pick A): r2 = copy r0; br b4
    //   b3 (pick B): r2 = copy r1; br b4
    //   b4 (inner preheader): r4 = copy r8; br b5   <-- UNIQUE preheader of inner loop {b5}!
    //   b5 (inner body): r6 = arr_get r2[r4]; r5 = r5 + r6; r4 = r4 + r7; cond = (r4 < r9); br_cond cond -> b5, b6
    //   b6 (outer latch): r3 = r3 + r7; cond = (r3 < r9); br_cond cond -> b1, b7
    //   b7 (exit): ret r5
    let rt = [
        IrType::Ref,
        IrType::Ref,
        IrType::Ref,
        IrType::I64,
        IrType::I64,
        IrType::I64,
        IrType::I32,
        IrType::I64,
        IrType::I64,
        IrType::I64,
        IrType::Bool,
    ];
    let insns = [
        // b0 (0..5)
        IrInsn::ConstI64 { dst: 3, val: 0 },
        IrInsn::ConstI64 { dst: 5, val: 0 },
        IrInsn::ConstI64 { dst: 7, val: 1 },
        IrInsn::ConstI64 { dst: 8, val: 0 },
        IrInsn::ConstI64 { dst: 9, val: 4 },
        // b1 (5..6)
        IrInsn::Eq { dst: 10, a: 3, b: 8 },
        // b2 (6..7)
        IrInsn::Copy { dst: 2, src: 0 },
        // b3 (7..8)
        IrInsn::Copy { dst: 2, src: 1 },
        // b4 (8..9)
        IrInsn::Copy { dst: 4, src: 8 },
        // b5 (9..13)
        IrInsn::ArrayGet {
            dst: 6,
            arr: 2,
            idx: 4,
            erased: 0,
        },
        IrInsn::Add { dst: 5, a: 5, b: 6 },
        IrInsn::Add { dst: 4, a: 4, b: 7 },
        IrInsn::Lt { dst: 10, a: 4, b: 9 },
        // b6 (13..15)
        IrInsn::Add { dst: 3, a: 3, b: 7 },
        IrInsn::Lt { dst: 10, a: 3, b: 9 },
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
                cond: 10,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 1,
            terminator: IrTerm::Br { target: 4 },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 1,
            terminator: IrTerm::Br { target: 4 },
        },
        IrBlock {
            insns_start: 8,
            insns_len: 1,
            terminator: IrTerm::Br { target: 5 },
        },
        IrBlock {
            insns_start: 9,
            insns_len: 4,
            terminator: IrTerm::BrCond {
                cond: 10,
                true_target: 5,
                false_target: 6,
            },
        },
        IrBlock {
            insns_start: 13,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 10,
                true_target: 1,
                false_target: 7,
            },
        },
        IrBlock {
            insns_start: 15,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 5 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("nested_loop_preheader_hoist"),
        max_reg: 10,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    let buf_a = [1i32, 2, 3, 4]; // sum = 10 (outer == 0)
    let buf_b = [10i32, 20, 30, 40]; // sum = 100 (outer == 1, 2, 3)
    let fa = FakeArr {
        data: buf_a.as_ptr(),
        len: 4,
    };
    let fb = FakeArr {
        data: buf_b.as_ptr(),
        len: 4,
    };
    let mut regs = [AbiValue::NULL; 11];
    regs[0] = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &fa as *const FakeArr as u64,
    };
    regs[1] = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &fb as *const FakeArr as u64,
    };

    DATA_OPT_CALLS.store(0, Ordering::Relaxed);
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 10 + 100 * 3);
    assert_eq!(
        DATA_OPT_CALLS.load(Ordering::Relaxed),
        4,
        "array_data_opt must run once per outer iteration (4x), not per inner element (16x)"
    );
}

#[test]
fn scoped_preheader_hoist_preserves_dead_bool_brcond() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[repr(C)]
    struct FakeArr {
        data: *const i32,
        len: i64,
    }

    static DATA_OPT_CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn fake_array_data_opt(
        frame_ptr: *mut u8,
        _: *const u8,
        arr_reg: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_width: *mut i64,
    ) {
        DATA_OPT_CALLS.fetch_add(1, Ordering::Relaxed);
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        let desc = unsafe { &*(regs[arr_reg as usize].payload as *const FakeArr) };
        unsafe {
            *out_ptr = desc.data as *const u8;
            *out_len = desc.len;
            *out_width = 4;
        }
    }

    extern "C" fn stub_array_get_fb(
        _: *mut u8,
        _: *const u8,
        _: u32,
        _: u32,
        _: u32,
        _: u8,
    ) -> u8 {
        panic!("unexpected fallback array_get call when array is hoisted");
    }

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
        HelperSymbol::new("jit_array_data_opt", fake_array_data_opt as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get_fb as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // Preheader b3 initializes local array r2 after an entry branch (so r2 is NOT hoisted at b0),
    // computes a dead-bool `r8 = r3 < r1` (never materialized to regs[8]), and exits via BrCond
    // into loop {b4} or exit b5. Scoped preheader hoisting at end of b3 must preserve pending_br_cond.
    //   r0: arr (Ref), r1: n (I64), r2: local_arr (Ref), r3: i (I64), r4: sum (I64),
    //   r5: elem (I32), r6: one (I64), r7: zero (I64), r8: cond (Bool, dead-bool)
    let rt = [
        IrType::Ref,
        IrType::I64,
        IrType::Ref,
        IrType::I64,
        IrType::I64,
        IrType::I32,
        IrType::I64,
        IrType::I64,
        IrType::Bool,
    ];
    let insns = [
        // b0 (0..5)
        IrInsn::ConstI64 { dst: 3, val: 0 },
        IrInsn::ConstI64 { dst: 4, val: 0 },
        IrInsn::ConstI64 { dst: 6, val: 1 },
        IrInsn::ConstI64 { dst: 7, val: 0 },
        IrInsn::Gt { dst: 8, a: 1, b: 7 },
        // b1 (5..6)
        IrInsn::Copy { dst: 2, src: 0 },
        // b2 (6..7)
        IrInsn::Copy { dst: 2, src: 0 },
        // b3 (7..8): preheader ending in dead-bool BrCond!
        IrInsn::Lt { dst: 8, a: 3, b: 1 },
        // b4 (8..12): loop body
        IrInsn::ArrayGet {
            dst: 5,
            arr: 2,
            idx: 3,
            erased: 0,
        },
        IrInsn::Add { dst: 4, a: 4, b: 5 },
        IrInsn::Add { dst: 3, a: 3, b: 6 },
        IrInsn::Lt { dst: 8, a: 3, b: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 5,
            terminator: IrTerm::BrCond {
                cond: 8,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 1,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 1,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 8,
                true_target: 4,
                false_target: 5,
            },
        },
        IrBlock {
            insns_start: 8,
            insns_len: 4,
            terminator: IrTerm::BrCond {
                cond: 8,
                true_target: 4,
                false_target: 5,
            },
        },
        IrBlock {
            insns_start: 12,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 4 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("scoped_preheader_dead_bool_brcond"),
        max_reg: 8,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    let buf = [5i32, 6, 7, 8];
    let fa = FakeArr {
        data: buf.as_ptr(),
        len: 4,
    };
    let arr_val = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: &fa as *const FakeArr as u64,
    };

    // Case 1: n == 0, dead-bool slot pre-seeded with TRUE garbage — must STILL skip loop and return 0!
    DATA_OPT_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 9];
    regs[0] = arr_val;
    regs[1] = i64_val(0);
    regs[8] = AbiValue {
        tag: TAG_BOOL,
        _pad: [0; 7],
        payload: 1,
    };
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 0);

    // Case 2: n == 4, dead-bool slot pre-seeded with FALSE garbage — must enter loop and sum 26!
    DATA_OPT_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 9];
    regs[0] = arr_val;
    regs[1] = i64_val(4);
    regs[8] = AbiValue {
        tag: TAG_BOOL,
        _pad: [0; 7],
        payload: 0,
    };
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 26);
    assert_eq!(DATA_OPT_CALLS.load(Ordering::Relaxed), 1);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn inline_vcall_packed_hoist_reads_fast_and_falls_back_on_mismatch_stale_and_non_array() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use z42_rs::engine::ir::{IrVCallSite, AbiU32Span, AbiOpaqueSpan};

    static DATA_OPT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static FALLBACK_GET_HITS: AtomicUsize = AtomicUsize::new(0);
    static VCALL_HITS: AtomicUsize = AtomicUsize::new(0);

    #[repr(C, align(8))]
    struct FakeHeapI32Array<const N: usize> {
        gen: u16,
        _pad0: u16,
        size: u32,
        kind: u64,
        data: [i32; N],
    }

    extern "C" fn stub_copy(frame_ptr: *mut u8, _: *const u8, dst: u32, src: u32) {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = regs[src as usize];
    }

    extern "C" fn stub_data_opt_unexpected(
        _: *mut u8,
        _: *const u8,
        _: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_width: *mut i64,
    ) {
        DATA_OPT_CALLS.fetch_add(1, Ordering::Relaxed);
        unsafe {
            *out_ptr = core::ptr::null();
            *out_len = 0;
            *out_width = 0;
        }
    }

    extern "C" fn stub_array_get_fallback(
        frame_ptr: *mut u8,
        _: *const u8,
        dst: u32,
        _: u32,
        _: u32,
        _: u8,
    ) -> u8 {
        FALLBACK_GET_HITS.fetch_add(1, Ordering::Relaxed);
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = i64_val(100);
        0
    }

    extern "C" fn stub_array_len_fallback(
        frame_ptr: *mut u8,
        _: *const u8,
        dst: u32,
        _: u32,
    ) -> u8 {
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = i64_val(2);
        0
    }

    extern "C" fn stub_vcall(
        frame_ptr: *mut u8,
        _: *const u8,
        dst: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: *const u32,
        _: usize,
        _: *const c_void,
        _: u32,
    ) -> u8 {
        VCALL_HITS.fetch_add(1, Ordering::Relaxed);
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = i64_val(1);
        0
    }

    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(TestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(TestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(TestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(TestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(TestCtx, safepoint_skip) as i32;
    layout.arr_handle_addr_mask = (1u64 << 48) - 1;
    layout.arr_handle_gen_shift = 48;
    layout.arr_gen_offset = core::mem::offset_of!(FakeHeapI32Array<4>, gen) as i32;
    layout.arr_size_offset = core::mem::offset_of!(FakeHeapI32Array<4>, size) as i32;
    layout.arr_kind_offset = core::mem::offset_of!(FakeHeapI32Array<4>, kind) as i32;
    layout.arr_data_offset = core::mem::offset_of!(FakeHeapI32Array<4>, data) as i64;
    layout.arr_mode_mask_bits = 0x7;
    layout.arr_mode_i32 = 2;
    layout.arr_mode_i64 = 4;
    layout.arr_struct_mode = 7;
    layout.arr_packed_shifts = ((2u64 << (2 * 4)) | (3u64 << (4 * 4))) as i64;

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_void as *const c_void),
        HelperSymbol::new("jit_copy", stub_copy as *const c_void),
        HelperSymbol::new("jit_array_data_opt", stub_data_opt_unexpected as *const c_void),
        HelperSymbol::new("jit_array_get", stub_array_get_fallback as *const c_void),
        HelperSymbol::new("jit_array_len", stub_array_len_fallback as *const c_void),
        HelperSymbol::new("jit_vcall", stub_vcall as *const c_void),
        HelperSymbol::new("jit_vcall_leaf", stub_vcall as *const c_void),
        HelperSymbol::new("jit_vcall_direct", stub_vcall as *const c_void),
        HelperSymbol::new(
            "jit_direct_call_post_cold",
            crate::helpers::call::jit_direct_call_post_cold::<super::test_compiler::DummyRuntime>
                as *const c_void,
        ),
        HelperSymbol::new("jit_capture_direct_suspend", stub_void as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // r0=param arr, r1=local arr copy (single-def in block 0 -> early inline hoist),
    // r2=len, r3=i, r4=sum, r5=elem(I32), r6=cond(Bool), r7=one(I32), r8=vcall_dst(I32).
    let rt = [
        IrType::Ref,
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
    ];
    let vcall_sites = [IrVCallSite {
        method: AbiStr::from_str("Ping"),
        args: AbiU32Span::EMPTY,
        mta: AbiOpaqueSpan::EMPTY,
        ic_ptr: core::ptr::null(),
        field_reader_entry_ptr: core::ptr::null(),
        str_intrinsic: z42_rs::engine::ir::IrStrIntrinsic::None,
        has_forwarded_mta: 0,
        _pad: [0; 2],
        linear_offset: 0,
    }];
    let insns = [
        // block 0: r1 = r0; r2 = ArrayLen(r1); r3 = 0; r4 = 0; r7 = 1
        IrInsn::Copy { dst: 1, src: 0 },
        IrInsn::ArrayLen { dst: 2, arr: 1 },
        IrInsn::ConstI32 { dst: 3, val: 0 },
        IrInsn::ConstI32 { dst: 4, val: 0 },
        IrInsn::ConstI32 { dst: 7, val: 1 },
        // block 1: r6 = (r3 < r2)
        IrInsn::Lt { dst: 6, a: 3, b: 2 },
        // block 2: r5 = r1[r3]; r8 = r1.Ping(); r4 += r5; r3 += 1
        IrInsn::ArrayGet { dst: 5, arr: 1, idx: 3, erased: 0 },
        IrInsn::VCall { dst: 8, obj: 1, site: 0 },
        IrInsn::Add { dst: 4, a: 4, b: 5 },
        IrInsn::Add { dst: 3, a: 3, b: 7 },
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
                cond: 6,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 4,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 10,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 4 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("inline_vcall_packed_hoist_test"),
        max_reg: 8,
        param_count: 1,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        vcall_sites_ptr: vcall_sites.as_ptr(),
        vcall_sites_len: vcall_sites.len(),
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    // 1) Packed I32 array with matching generation -> 0 calls to jit_array_data_opt or jit_array_get.
    let arr_ok = FakeHeapI32Array {
        gen: 7,
        _pad0: 0,
        size: 12, // 3 * 4 bytes
        kind: 2,  // arr_mode_i32
        data: [10, 20, 30, 0],
    };
    let handle_ok = ((7u64) << 48) | (&arr_ok as *const _ as u64);
    DATA_OPT_CALLS.store(0, Ordering::Relaxed);
    FALLBACK_GET_HITS.store(0, Ordering::Relaxed);
    VCALL_HITS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 9];
    regs[0] = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: handle_ok,
    };
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 60);
    assert_eq!(DATA_OPT_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 0);
    assert_eq!(VCALL_HITS.load(Ordering::Relaxed), 3);

    // 2) Wrong array mode (I64) -> inline hoist yields (0,0,0), loop falls back to jit_array_get.
    let arr_wrong_mode = FakeHeapI32Array {
        gen: 7,
        _pad0: 0,
        size: 16, // 2 * 8 bytes (len = 2 via shift 3)
        kind: 4,  // arr_mode_i64 != arr_mode_i32
        data: [1, 2, 3, 4],
    };
    let handle_wrong_mode = ((7u64) << 48) | (&arr_wrong_mode as *const _ as u64);
    FALLBACK_GET_HITS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 9];
    regs[0] = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: handle_wrong_mode,
    };
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 200);
    assert_eq!(DATA_OPT_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 2);

    // 3) Stale handle generation -> falls back to jit_array_get (ArrayLen falls back to 2).
    let handle_stale = ((8u64) << 48) | (&arr_ok as *const _ as u64);
    FALLBACK_GET_HITS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 9];
    regs[0] = AbiValue {
        tag: z42_abi::types::value_tag::ARRAY,
        _pad: [0; 7],
        payload: handle_stale,
    };
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 200);
    assert_eq!(DATA_OPT_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 2);

    // 4) Non-array (Null) -> falls back to jit_array_get safely without dereferencing.
    FALLBACK_GET_HITS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 9];
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 200);
    assert_eq!(DATA_OPT_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(FALLBACK_GET_HITS.load(Ordering::Relaxed), 2);
}

#[test]
fn char_int_conversions_stay_inline_and_fall_back_on_invalid_scalar() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    static CONVERT_CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn stub_convert(
        frame_ptr: *mut u8,
        _: *const u8,
        dst: u32,
        _: u32,
        to_tag: u32,
    ) -> u8 {
        CONVERT_CALLS.fetch_add(1, Ordering::Relaxed);
        if to_tag == z42_abi::types::type_tag::CHAR as u32 {
            return 1;
        }
        let frame = unsafe { &mut *(frame_ptr as *mut TestFrame) };
        let regs = unsafe { core::slice::from_raw_parts_mut(frame.regs_ptr, frame.regs_len) };
        regs[dst as usize] = i64_val(-999);
        0
    }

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
        HelperSymbol::new("jit_convert", stub_convert as *const c_void),
    ];
    let mut compiler = LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // 1) Char -> I32 (0x04) and Char -> I8 (0x02)
    let insns_c2i32 = [IrInsn::Convert { dst: 1, src: 0, to_tag: 0x04 }];
    let insns_c2i8 = [IrInsn::Convert { dst: 1, src: 0, to_tag: 0x02 }];
    let blocks_c2i = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let rt_c2i32 = [IrType::Char, IrType::I32];
    let rt_c2i8 = [IrType::Char, IrType::I8];
    let fn_c2i32 = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("char_to_i32_test"),
        max_reg: 1,
        param_count: 1,
        reg_types_ptr: rt_c2i32.as_ptr(),
        reg_types_len: rt_c2i32.len(),
        blocks_ptr: blocks_c2i.as_ptr(),
        blocks_len: blocks_c2i.len(),
        insns_ptr: insns_c2i32.as_ptr(),
        insns_len: insns_c2i32.len(),
        ..IrFunction::EMPTY
    };
    let fn_c2i8 = IrFunction {
        name: AbiStr::from_str("char_to_i8_test"),
        reg_types_ptr: rt_c2i8.as_ptr(),
        reg_types_len: rt_c2i8.len(),
        insns_ptr: insns_c2i8.as_ptr(),
        insns_len: insns_c2i8.len(),
        ..fn_c2i32
    };
    let code_c2i32 = compiler.compile_fn(&fn_c2i32, None).unwrap();
    let code_c2i8 = compiler.compile_fn(&fn_c2i8, None).unwrap();

    CONVERT_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL; 2];
    regs[0] = AbiValue::from_char('A');
    let (rc, ret) = unsafe { invoke(code_c2i32, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 65);
    let (rc, ret) = unsafe { invoke(code_c2i8, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 65);
    assert_eq!(CONVERT_CALLS.load(Ordering::Relaxed), 0);

    // 0x00FF -> 255 as I32 and -1 as I8
    regs = [AbiValue::NULL; 2];
    regs[0] = AbiValue::from_char('\u{00FF}');
    let (rc, ret) = unsafe { invoke(code_c2i32, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, 255);
    let (rc, ret) = unsafe { invoke(code_c2i8, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, -1);
    assert_eq!(CONVERT_CALLS.load(Ordering::Relaxed), 0);

    // Unexpected runtime tag falls back to jit_convert
    regs = [AbiValue::NULL; 2];
    regs[0] = AbiValue::NULL;
    let (rc, ret) = unsafe { invoke(code_c2i32, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, -999);
    assert_eq!(CONVERT_CALLS.load(Ordering::Relaxed), 1);

    // 2) I32 -> Char (type_tag::CHAR = 0x0C)
    let insns_i2c = [IrInsn::Convert {
        dst: 1,
        src: 0,
        to_tag: z42_abi::types::type_tag::CHAR,
    }];
    let blocks_i2c = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let rt_i2c = [IrType::I32, IrType::Char];
    let fn_i2c = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("int_to_char_test"),
        max_reg: 1,
        param_count: 1,
        reg_types_ptr: rt_i2c.as_ptr(),
        reg_types_len: rt_i2c.len(),
        blocks_ptr: blocks_i2c.as_ptr(),
        blocks_len: blocks_i2c.len(),
        insns_ptr: insns_i2c.as_ptr(),
        insns_len: insns_i2c.len(),
        ..IrFunction::EMPTY
    };
    let code_i2c = compiler.compile_fn(&fn_i2c, None).unwrap();

    for scalar in [0i64, 65, 0xD7FF, 0xE000, 0x10_FFFF] {
        CONVERT_CALLS.store(0, Ordering::Relaxed);
        let mut r = [AbiValue::NULL; 2];
        r[0] = i64_val(scalar);
        let (rc, ret) = unsafe { invoke(code_i2c, &mut r) };
        assert_eq!(rc, 0, "scalar {scalar:#x} should convert inline");
        assert_eq!(ret.unwrap().tag, z42_abi::types::value_tag::CHAR);
        assert_eq!(ret.unwrap().payload as i64, scalar);
        assert_eq!(CONVERT_CALLS.load(Ordering::Relaxed), 0);
    }

    for invalid in [0xD800i64, 0xDFFF, 0x11_0000, -1] {
        CONVERT_CALLS.store(0, Ordering::Relaxed);
        let mut r = [AbiValue::NULL; 2];
        r[0] = i64_val(invalid);
        let (rc, _) = unsafe { invoke(code_i2c, &mut r) };
        assert_eq!(rc, 1, "invalid scalar {invalid:#x} must hit fallback");
        assert_eq!(CONVERT_CALLS.load(Ordering::Relaxed), 1);
    }

    // 3) Regression: I32 -> Bool (type_tag::BOOL = 0x01) must NOT take the inline Char path.
    let insns_i2b = [IrInsn::Convert {
        dst: 1,
        src: 0,
        to_tag: z42_abi::types::type_tag::BOOL,
    }];
    let rt_i2b = [IrType::I32, IrType::Bool];
    let fn_i2b = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("int_to_bool_fallback_test"),
        max_reg: 1,
        param_count: 1,
        reg_types_ptr: rt_i2b.as_ptr(),
        reg_types_len: rt_i2b.len(),
        blocks_ptr: blocks_i2c.as_ptr(),
        blocks_len: blocks_i2c.len(),
        insns_ptr: insns_i2b.as_ptr(),
        insns_len: insns_i2b.len(),
        ..IrFunction::EMPTY
    };
    let code_i2b = compiler.compile_fn(&fn_i2b, None).unwrap();
    CONVERT_CALLS.store(0, Ordering::Relaxed);
    let mut r = [AbiValue::NULL; 2];
    r[0] = i64_val(65);
    let (rc, ret) = unsafe { invoke(code_i2b, &mut r) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload as i64, -999);
    assert_eq!(CONVERT_CALLS.load(Ordering::Relaxed), 1);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn null_and_string_eq_ne_use_inline_fast_paths() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    static EQ_STR_CALLS: AtomicUsize = AtomicUsize::new(0);
    static EQ_HELPER_CALLS: AtomicUsize = AtomicUsize::new(0);
    static NE_HELPER_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[repr(C, align(8))]
    struct FakeStr {
        len: u32,
        data: [u8; 24],
    }

    extern "C" fn stub_eq_str(_: *const u8, pa: *const AbiValue, pb: *const AbiValue) -> u8 {
        EQ_STR_CALLS.fetch_add(1, Ordering::Relaxed);
        let a = unsafe { &*((*pa).payload as *const FakeStr) };
        let b = unsafe { &*((*pb).payload as *const FakeStr) };
        u8::from(a.len == b.len && a.data[..a.len as usize] == b.data[..b.len as usize])
    }
    extern "C" fn stub_eq(_: *mut u8, _: *const u8, _: u32, _: u32, _: u32) {
        EQ_HELPER_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    extern "C" fn stub_ne(_: *mut u8, _: *const u8, _: u32, _: u32, _: u32) {
        NE_HELPER_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(TestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(TestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(TestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(TestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(TestCtx, safepoint_skip) as i32;
    layout.str_handle_addr_mask = !0u64;
    layout.str_len_offset = 0;
    layout.str_data_offset = 4;

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_void as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_eq_str", stub_eq_str as *const c_void),
        HelperSymbol::new("jit_eq", stub_eq as *const c_void),
        HelperSymbol::new("jit_ne", stub_ne as *const c_void),
    ];
    let mut compiler = LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    let insns_eq = [IrInsn::Eq { dst: 2, a: 0, b: 1 }];
    let insns_ne = [IrInsn::Ne { dst: 2, a: 0, b: 1 }];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let rt = [IrType::Unknown, IrType::Unknown, IrType::Bool];
    let fn_eq = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("null_str_eq_test"),
        max_reg: 2,
        param_count: 2,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns_eq.as_ptr(),
        insns_len: insns_eq.len(),
        ..IrFunction::EMPTY
    };
    let fn_ne = IrFunction {
        name: AbiStr::from_str("null_str_ne_test"),
        insns_ptr: insns_ne.as_ptr(),
        insns_len: insns_ne.len(),
        ..fn_eq
    };
    let code_eq = compiler.compile_fn(&fn_eq, None).unwrap();
    let code_ne = compiler.compile_fn(&fn_ne, None).unwrap();

    // Null == Null and Null != Null stay inline (zero helper calls).
    EQ_HELPER_CALLS.store(0, Ordering::Relaxed);
    NE_HELPER_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [AbiValue::NULL, AbiValue::NULL, AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code_eq, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 1);
    let (rc, ret) = unsafe { invoke(code_ne, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 0);
    assert_eq!(EQ_HELPER_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(NE_HELPER_CALLS.load(Ordering::Relaxed), 0);

    // String length mismatch short-circuits inline (zero jit_eq_str calls).
    let make_str = |bytes: &[u8]| {
        let mut s = FakeStr {
            len: bytes.len() as u32,
            data: [0; 24],
        };
        s.data[..bytes.len()].copy_from_slice(bytes);
        s
    };
    let make_val = |s: &FakeStr| AbiValue {
        tag: z42_abi::types::value_tag::STR,
        _pad: [0; 7],
        payload: s as *const _ as u64,
    };
    let s_ab = make_str(b"ab");
    let s_abc = make_str(b"abc");

    EQ_STR_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [make_val(&s_ab), make_val(&s_abc), AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code_eq, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 0);
    let (rc, ret) = unsafe { invoke(code_ne, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 1);
    assert_eq!(EQ_STR_CALLS.load(Ordering::Relaxed), 0);

    // Same-length distinct short handles (0..=16B) stay inline (zero jit_eq_str calls).
    let short_cases: &[(&[u8], &[u8], bool)] = &[
        (b"", b"", true),
        (b"a", b"a", true),
        (b"a", b"b", false),
        (b"ab", b"ab", true),
        (b"ab", b"ac", false),
        (b"abc", b"abc", true),
        (b"abc", b"abd", false),
        (b"abcd", b"abcd", true),
        (b"abcd", b"abce", false),
        (b"abcde", b"abcde", true),
        (b"abcde", b"abxde", false),
        (b"abcdefgh", b"abcdefgh", true),
        (b"abcdefgh", b"abcdefgx", false),
        (b"abcdefghi", b"abcdefghi", true),
        (b"abcdefghi", b"abcdxfghi", false),
        (b"0123456789abcdef", b"0123456789abcdef", true),
        (b"0123456789abcdef", b"01234567x9abcdef", false),
    ];
    for &(a_bytes, b_bytes, expect_eq) in short_cases {
        let sa = make_str(a_bytes);
        let sb = make_str(b_bytes);
        let mut regs = [make_val(&sa), make_val(&sb), AbiValue::NULL];
        let (rc, ret) = unsafe { invoke(code_eq, &mut regs) };
        assert_eq!(rc, 0);
        assert_eq!(ret.unwrap().payload, u64::from(expect_eq), "eq {:?}", a_bytes);
        let (rc, ret) = unsafe { invoke(code_ne, &mut regs) };
        assert_eq!(rc, 0);
        assert_eq!(ret.unwrap().payload, u64::from(!expect_eq), "ne {:?}", a_bytes);
    }
    assert_eq!(EQ_STR_CALLS.load(Ordering::Relaxed), 0);

    // >16B with differing first/last 8 bytes rejects inline (zero jit_eq_str calls).
    let s_long_a = make_str(b"01234567_89abcdef");
    let s_long_diff = make_str(b"01234567_89abcdeX");
    let mut regs = [make_val(&s_long_a), make_val(&s_long_diff), AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code_eq, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 0);
    let (rc, ret) = unsafe { invoke(code_ne, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 1);
    assert_eq!(EQ_STR_CALLS.load(Ordering::Relaxed), 0);

    // >16B with matching first and last 8 bytes falls back to jit_eq_str.
    let s_long_same = make_str(b"01234567_89abcdef");
    let mut regs = [make_val(&s_long_a), make_val(&s_long_same), AbiValue::NULL];
    let (rc, ret) = unsafe { invoke(code_eq, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 1);
    let (rc, ret) = unsafe { invoke(code_ne, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(ret.unwrap().payload, 0);
    assert_eq!(EQ_STR_CALLS.load(Ordering::Relaxed), 2);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn non_loop_direct_call_ic_cap_enables_medium_dispatchers() {
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use z42_rs::engine::ir::{
        AbiOpaqueSpan, AbiU32Span, IrCallSite, IrDirectFieldReader, IrStrIntrinsic,
    };

    static DIRECT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static GENERIC_CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn stub_void() {}
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn stub_call_direct(
        _: *mut u8,
        _: *mut u8,
        _: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: *const u32,
        _: usize,
        _: *const u8,
        _: u32,
        _: *const u8,
    ) -> u8 {
        DIRECT_CALLS.fetch_add(1, Ordering::Relaxed);
        0
    }
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn stub_call_generic(
        _: *mut u8,
        _: *mut u8,
        _: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: *const u32,
        _: usize,
        _: *const u8,
        _: u32,
    ) -> u8 {
        GENERIC_CALLS.fetch_add(1, Ordering::Relaxed);
        0
    }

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
        HelperSymbol::new("jit_call", stub_call_generic as *const c_void),
        HelperSymbol::new("jit_call_direct", stub_call_direct as *const c_void),
        HelperSymbol::new(
            "jit_direct_call_post_cold",
            crate::helpers::call::jit_direct_call_post_cold::<super::test_compiler::DummyRuntime>
                as *const c_void,
        ),
        HelperSymbol::new("jit_capture_direct_suspend", stub_void as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    let build_and_run = |compiler: &mut LazyCompiler, count: usize, one_per_block: bool, name: &str| {
        let mut sites = Vec::with_capacity(count);
        let mut insns = Vec::with_capacity(count);
        let mut blocks = Vec::new();
        for i in 0..count {
            sites.push(IrCallSite {
                func: AbiStr::from_str("Target.Step"),
                args: AbiU32Span::EMPTY,
                mta: AbiOpaqueSpan::EMPTY,
                token_ptr: core::ptr::null(),
                direct_reader: IrDirectFieldReader::NONE,
                method_id: 1,
                linear_offset: i as u32,
                has_forwarded_mta: 0,
                str_intrinsic: IrStrIntrinsic::None,
                guarded_exclude: 0,
                _pad: [0; 5],
            });
            insns.push(IrInsn::Call {
                dst: 0,
                site: i as u32,
            });
        }
        if one_per_block {
            for i in 0..count {
                blocks.push(IrBlock {
                    insns_start: i as u32,
                    insns_len: 1,
                    terminator: if i + 1 < count {
                        IrTerm::Br {
                            target: (i + 1) as u32,
                        }
                    } else {
                        IrTerm::RetVal { reg: 0 }
                    },
                });
            }
        } else {
            blocks.push(IrBlock {
                insns_start: 0,
                insns_len: insns.len() as u32,
                terminator: IrTerm::RetVal { reg: 0 },
            });
        }
        let rt = [IrType::I64];
        let func = IrFunction {
            abi_version: IR_VERSION,
            struct_size: core::mem::size_of::<IrFunction>() as u32,
            name: AbiStr::from_str(name),
            max_reg: 0,
            param_count: 0,
            reg_types_ptr: rt.as_ptr(),
            reg_types_len: rt.len(),
            blocks_ptr: blocks.as_ptr(),
            blocks_len: blocks.len(),
            insns_ptr: insns.as_ptr(),
            insns_len: insns.len(),
            call_sites_ptr: sites.as_ptr(),
            call_sites_len: sites.len(),
            ..IrFunction::EMPTY
        };
        let code = compiler.compile_fn(&func, None).unwrap();
        let mut regs = [AbiValue::from_i64(0)];
        let (rc, _) = unsafe { invoke(code, &mut regs) };
        assert_eq!(rc, 0);
    };

    // Medium dispatcher (6 calls spread <= 2 per block) -> enables direct call ICs.
    DIRECT_CALLS.store(0, Ordering::Relaxed);
    GENERIC_CALLS.store(0, Ordering::Relaxed);
    build_and_run(&mut compiler, 6, true, "non_loop_6_spread");
    assert_eq!(DIRECT_CALLS.load(Ordering::Relaxed), 6);
    assert_eq!(GENERIC_CALLS.load(Ordering::Relaxed), 0);

    // Linear 6-call block (> 2 calls in one block) -> stays on jit_call to keep compile time lean.
    DIRECT_CALLS.store(0, Ordering::Relaxed);
    GENERIC_CALLS.store(0, Ordering::Relaxed);
    build_and_run(&mut compiler, 6, false, "non_loop_6_linear");
    assert_eq!(DIRECT_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(GENERIC_CALLS.load(Ordering::Relaxed), 6);

    // > 12 calls even spread across blocks -> stays on jit_call.
    DIRECT_CALLS.store(0, Ordering::Relaxed);
    GENERIC_CALLS.store(0, Ordering::Relaxed);
    build_and_run(&mut compiler, 13, true, "non_loop_13_spread");
    assert_eq!(DIRECT_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(GENERIC_CALLS.load(Ordering::Relaxed), 13);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn ref_array_set_inline_and_barrier_fallbacks() {
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use z42_abi::types::value_tag;

    static SET_HELPER_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SATB_MARKING: AtomicUsize = AtomicUsize::new(0);
    static BARRIER_MODE: AtomicU8 = AtomicU8::new(1); // generational
    static BARRIER_PROMO: AtomicU8 = AtomicU8::new(2);
    static TAG_TO_KIND: [u8; 32] = {
        let mut t = [0xFFu8; 32];
        t[value_tag::NULL as usize] = 0;
        t[value_tag::OBJECT as usize] = 1;
        t[value_tag::ARRAY as usize] = 2;
        t[value_tag::STR as usize] = 3;
        t
    };

    #[repr(C, align(8))]
    struct FakeRefArray {
        gen: u16,
        type_tag: u8,
        _pad0: u8,
        size: u32,
        kind: u64,
        data: [u64; 4],
    }

    #[repr(C, align(8))]
    struct FakeObj {
        gen: u16,
        type_tag: u8,
        _pad0: [u8; 5],
    }

    unsafe extern "C" fn stub_void() {}
    unsafe extern "C" fn stub_array_set(
        _: *mut u8,
        _: *mut u8,
        _: u32,
        _: u32,
        _: u32,
    ) -> u8 {
        SET_HELPER_CALLS.fetch_add(1, Ordering::Relaxed);
        0
    }

    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = core::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = core::mem::size_of::<AbiValue>() as i64;
    layout.jit_frame_regs_ptr_offset = core::mem::offset_of!(TestFrame, regs_ptr) as i32;
    layout.jit_frame_ret_offset = core::mem::offset_of!(TestFrame, ret) as i32;
    layout.jit_frame_has_ret_offset = core::mem::offset_of!(TestFrame, has_ret) as i32;
    layout.vm_stack_limit_offset = core::mem::offset_of!(TestCtx, stack_limit) as i32;
    layout.vm_safepoint_skip_offset = core::mem::offset_of!(TestCtx, safepoint_skip) as i32;
    layout.obj_handle_addr_mask = (1u64 << 48) - 1;
    layout.obj_type_tag_offset = core::mem::offset_of!(FakeRefArray, type_tag) as i32;
    layout.obj_age_shift = 2;
    layout.obj_age_mask = 0x07;
    layout.obj_remembered_bit = 0x20;
    layout.arr_handle_addr_mask = (1u64 << 48) - 1;
    layout.arr_handle_gen_shift = 48;
    layout.arr_gen_offset = core::mem::offset_of!(FakeRefArray, gen) as i32;
    layout.arr_size_offset = core::mem::offset_of!(FakeRefArray, size) as i32;
    layout.arr_data_offset = core::mem::offset_of!(FakeRefArray, data) as i64;
    layout.arr_kind_offset = core::mem::offset_of!(FakeRefArray, kind) as i32;
    layout.arr_mode_mask_bits = 7;
    layout.arr_mode_ref = 5;
    layout.value_tag_to_kind_ptr = TAG_TO_KIND.as_ptr();
    layout.ref_word_slow_path_kind = 0xFF;
    layout.ref_word_rk_array = 2;
    layout.satb_marking_heaps_addr = &SATB_MARKING as *const AtomicUsize as *const c_void;
    layout.gc_mode_generational = 1;

    let symbols = [
        HelperSymbol::new("jit_stack_overflow", stub_void as *const c_void),
        HelperSymbol::new("jit_check_safepoint_slow", stub_void as *const c_void),
        HelperSymbol::new(
            "jit_null_locals",
            crate::helpers::call::jit_null_locals as *const c_void,
        ),
        HelperSymbol::new("jit_array_set", stub_array_set as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    let insns = [IrInsn::ArraySet { arr: 0, idx: 1, val: 2 }];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVoid,
    }];
    let rt = [IrType::Ref, IrType::I32, IrType::Ref];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("ref_array_set_test"),
        max_reg: 2,
        param_count: 3,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        barrier_mode_ptr: &BARRIER_MODE as *const AtomicU8 as *const c_void,
        barrier_promo_ptr: &BARRIER_PROMO as *const AtomicU8 as *const c_void,
        ..IrFunction::EMPTY
    };
    let code = compiler.compile_fn(&func, None).unwrap();

    let young_obj = FakeObj { gen: 1, type_tag: 0 << 2, _pad0: [0; 5] };
    let old_obj = FakeObj { gen: 1, type_tag: 3 << 2, _pad0: [0; 5] };
    let v_young = AbiValue { tag: value_tag::OBJECT, _pad: [0; 7], payload: &young_obj as *const _ as u64 };
    let v_old = AbiValue { tag: value_tag::OBJECT, _pad: [0; 7], payload: &old_obj as *const _ as u64 };

    // 1. Young Ref array <- young obj: inline, 0 helper calls.
    let mut arr = FakeRefArray { gen: 5, type_tag: 0 << 2, _pad0: 0, size: 32, kind: 5, data: [0; 4] };
    let arr_val = AbiValue { tag: value_tag::ARRAY, _pad: [0; 7], payload: (5u64 << 48) | (&arr as *const _ as u64) };
    SET_HELPER_CALLS.store(0, Ordering::Relaxed);
    SATB_MARKING.store(0, Ordering::Relaxed);
    let mut regs = [arr_val, AbiValue::from_i64(2), v_young];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(SET_HELPER_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(arr.data[2], v_young.payload | 1);

    // 2. Old Ref array (even with REMEMBERED_BIT set) <- young obj: MUST fall back to helper.
    arr.type_tag = (3 << 2) | 0x20;
    let mut regs = [arr_val, AbiValue::from_i64(1), v_young];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(SET_HELPER_CALLS.load(Ordering::Relaxed), 1);

    // 3. Old Ref array <- old obj: inline, 0 helper calls.
    SET_HELPER_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [arr_val, AbiValue::from_i64(1), v_old];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(SET_HELPER_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(arr.data[1], v_old.payload | 1);

    // 4. Old Ref array <- null: inline, 0 helper calls.
    let mut regs = [arr_val, AbiValue::from_i64(1), AbiValue::NULL];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(SET_HELPER_CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(arr.data[1], 0);

    // 5. SATB marking active: MUST fall back to helper even on young array.
    arr.type_tag = 0;
    let _ = &arr;
    SATB_MARKING.store(1, Ordering::Relaxed);
    let mut regs = [arr_val, AbiValue::from_i64(0), v_young];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    SATB_MARKING.store(0, Ordering::Relaxed);
    assert_eq!(rc, 0);
    assert_eq!(SET_HELPER_CALLS.load(Ordering::Relaxed), 1);

    // 6. Out-of-bounds index: MUST fall back to helper.
    SET_HELPER_CALLS.store(0, Ordering::Relaxed);
    let mut regs = [arr_val, AbiValue::from_i64(4), v_young];
    let (rc, _) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(SET_HELPER_CALLS.load(Ordering::Relaxed), 1);
}

#[test]
fn prologue_selective_nulling_sets_gc_root_mask_and_skips_promoted_slots() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    static NULL_HELPER_CALLS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn stub_null_locals(regs: *mut AbiValue, start: usize, end: usize) {
        NULL_HELPER_CALLS.fetch_add(1, Ordering::Relaxed);
        unsafe { crate::helpers::call::jit_null_locals(regs, start, end) };
    }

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
        HelperSymbol::new("jit_null_locals", stub_null_locals as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // 14 regs (> 8 locals):
    //   r0: param (I64)
    //   r1..=r10: promoted I64 locals
    //   r11: fused comparison Bool local (only consumed by BrCond)
    //   r12: unused Ref local
    //   r13: live Ref local (read by RetVal)
    let rt = [
        IrType::I64, IrType::I64, IrType::I64, IrType::I64, IrType::I64,
        IrType::I64, IrType::I64, IrType::I64, IrType::I64, IrType::I64,
        IrType::I64, IrType::Bool, IrType::Ref, IrType::Ref,
    ];
    let mut insns = Vec::new();
    for r in 1..=10u32 {
        insns.push(IrInsn::ConstI64 { dst: r, val: r as i64 });
    }
    insns.push(IrInsn::Add { dst: 1, a: 0, b: 10 });
    insns.push(IrInsn::Lt { dst: 11, a: 1, b: 2 });
    let b0_len = insns.len() as u32;
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: b0_len,
            terminator: IrTerm::BrCond {
                cond: 11,
                true_target: 1,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: b0_len,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 13 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("selective_null_14"),
        max_reg: 13,
        param_count: 1,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let (code, gc_root_mask) = compiler.compile_fn_with_mask(&func, None).unwrap();

    let sentinel = AbiValue::from_i64(0x5A5A);
    let mut regs = [sentinel; 14];
    regs[0] = AbiValue::from_i64(42);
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
    NULL_HELPER_CALLS.store(0, Ordering::Relaxed);
    let entry: extern "C" fn(*mut TestFrame, *const TestCtx) -> u8 =
        unsafe { core::mem::transmute(code) };
    let rc = entry(&mut frame, &ctx);
    assert_eq!(rc, 0);
    assert_eq!(NULL_HELPER_CALLS.load(Ordering::Relaxed), 0, "must inline selective nulling instead of calling jit_null_locals");
    assert_eq!(gc_root_mask, [(1u64 << 0) | (1u64 << 13), 0]);
    assert_eq!(regs[13].tag, TAG_NULL);
    assert_eq!(frame.ret.tag, TAG_NULL);
    // Promoted, fused-bool, and unused local slots must remain untouched in memory.
    for r in 1..=12 {
        assert_eq!(regs[r].tag, sentinel.tag, "slot r{r} tag should not be nulled");
        assert_eq!(regs[r].payload, sentinel.payload, "slot r{r} should not be nulled");
    }
}

#[test]
fn prologue_tight_masks_skip_dead_prim_and_non_gc_temps_and_narrow_gc_root_mask() {
    use core::sync::atomic::{AtomicUsize, Ordering};

    static NULL_HELPER_CALLS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn stub_null_locals(regs: *mut AbiValue, start: usize, end: usize) {
        NULL_HELPER_CALLS.fetch_add(1, Ordering::Relaxed);
        unsafe { crate::helpers::call::jit_null_locals(regs, start, end) };
    }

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
        HelperSymbol::new("jit_null_locals", stub_null_locals as *const c_void),
    ];
    let mut compiler =
        LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap();

    // 22 regs (> INLINE_NULL_LOCAL_LIMIT = 16):
    //   r0: param (Bool)
    //   r1..=r12: definitely-assigned Char locals (not promoted, written before read)
    //   r13..=r18: dead-def Char locals (written, never read)
    //   r19: conditionally-assigned Char (only written in b1, read in b3) -> nulled, NOT in gc_root_mask
    //   r20: live Ref local (read by b3 if needed / kept in both null_mask and gc_root_mask)
    //   r21: I32 return sink
    let mut rt = vec![IrType::Char; 22];
    rt[0] = IrType::Bool;
    rt[20] = IrType::Ref;
    rt[21] = IrType::I32;

    let mut insns = Vec::new();
    // b0: write r1..=r18, branch on r0 -> b1, b2
    for r in 1..=18u32 {
        insns.push(IrInsn::ConstChar { dst: r, val: (b'a' as u32) + r });
    }
    let b0_len = insns.len() as u32;
    // b1: write r19, jump b3
    insns.push(IrInsn::ConstChar { dst: 19, val: b'Z' as u32 });
    let b1_start = b0_len;
    // b2: jump b3 (leaves r19 unwritten!)
    let b2_start = insns.len() as u32;
    // b3: read r1..=r12 + r19 + r20 via Copy/Eq/RetVal
    let b3_start = insns.len() as u32;
    for r in 1..=12u32 {
        insns.push(IrInsn::Copy { dst: 21, src: r });
    }
    insns.push(IrInsn::Copy { dst: 21, src: 19 });
    insns.push(IrInsn::Copy { dst: 21, src: 20 });
    let b3_len = insns.len() as u32 - b3_start;

    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: b0_len,
            terminator: IrTerm::BrCond {
                cond: 0,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: b1_start,
            insns_len: 1,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: b2_start,
            insns_len: 0,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: b3_start,
            insns_len: b3_len,
            terminator: IrTerm::RetVal { reg: 19 },
        },
    ];
    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("tight_null_22"),
        max_reg: 21,
        param_count: 1,
        reg_types_ptr: rt.as_ptr(),
        reg_types_len: rt.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let (code, gc_root_mask) = compiler.compile_fn_with_mask(&func, None).unwrap();

    // Only param r0 and live Ref r20 belong in gc_root_mask; r19 is nulled only.
    assert_eq!(gc_root_mask, [(1u64 << 0) | (1u64 << 20), 0]);

    // Take false branch (r0 = false): r19 must have been nulled in prologue and returned as TAG_NULL.
    let sentinel = AbiValue::from_i64(0x5A5A);
    let mut regs = [sentinel; 22];
    regs[0] = AbiValue { tag: TAG_BOOL, _pad: [0; 7], payload: 0 };
    NULL_HELPER_CALLS.store(0, Ordering::Relaxed);
    let (rc, ret) = unsafe { invoke(code, &mut regs) };
    assert_eq!(rc, 0);
    assert_eq!(
        NULL_HELPER_CALLS.load(Ordering::Relaxed),
        0,
        "22-reg function with only 2 live null slots must inline nulling instead of calling jit_null_locals"
    );
    assert_eq!(regs[19].tag, TAG_NULL);
    assert_eq!(regs[20].tag, TAG_NULL);
    assert_eq!(ret.unwrap().tag, TAG_NULL);
}
