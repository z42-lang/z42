use crate::translate::test_compiler::TestCompiler as LazyCompiler;
use crate::translate::reg_access::TAG_I64;
use core::ffi::c_void;
use core::sync::atomic::{AtomicUsize, Ordering};
use z42_abi::types::AbiValue;
use z42_rs::engine::ir::{
    AbiOpaqueSpan, AbiStr, AbiU32Span, IrBlock, IrCallSite, IrCompilerConfig,
    IrDirectFieldReader, IrFunction, IrInsn, IrStrIntrinsic, IrTerm, IrType, IR_VERSION,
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

static DIRECT_CALLS: AtomicUsize = AtomicUsize::new(0);
static GENERIC_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn stub_void(_: *mut u8, _: *const u8) {}
extern "C" fn stub_rc0(_: *mut u8, _: *const u8) -> u8 {
    0
}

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

fn call_test_compiler() -> LazyCompiler {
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
        HelperSymbol::new("jit_call_append", stub_call_generic as *const c_void),
        HelperSymbol::new("jit_call_direct", stub_call_direct as *const c_void),
        HelperSymbol::new("jit_direct_call_post_cold", stub_rc0 as *const c_void),
        HelperSymbol::new("jit_capture_direct_suspend", stub_rc0 as *const c_void),
        HelperSymbol::new("jit_obj_new", stub_rc0 as *const c_void),
        HelperSymbol::new("jit_obj_new_ctorless_fast", stub_rc0 as *const c_void),
        HelperSymbol::new("jit_obj_new_plain_alloc_fast", stub_rc0 as *const c_void),
        HelperSymbol::new("jit_obj_new_direct", stub_rc0 as *const c_void),
        HelperSymbol::new("jit_throw", stub_rc0 as *const c_void),
    ];
    LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap()
}

unsafe fn invoke(code: *const u8, regs: &mut [AbiValue]) -> u8 {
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
    entry(&mut frame, &ctx)
}

#[test]
fn throw_block_calls_excluded_from_non_loop_direct_call_cap() {
    DIRECT_CALLS.store(0, Ordering::Relaxed);
    GENERIC_CALLS.store(0, Ordering::Relaxed);

    // r0..r2 = args, r3 = branch cond (Bool param), r4 = hot dst, r5 = throw dst
    // 1 hot non-throw Call + 14 cold Calls inside Throw-terminated blocks (total 15 > cap 12).
    // Excluding throw blocks keeps the non-throw call within the cap so it uses `jit_call_direct`,
    // while the throw-block call uses `jit_call` directly without emitting a dead DirectCallIc.
    let reg_types = [
        IrType::I64,
        IrType::I64,
        IrType::I64,
        IrType::Bool,
        IrType::I64,
        IrType::Unknown,
    ];
    let args3: [u32; 3] = [0, 1, 2];
    let make_site = |name: &'static str| IrCallSite {
        func: AbiStr::from_str(name),
        args: AbiU32Span {
            ptr: args3.as_ptr(),
            len: args3.len(),
        },
        mta: AbiOpaqueSpan::EMPTY,
        method_id: 0,
        token_ptr: core::ptr::null(),
        linear_offset: 0,
        str_intrinsic: IrStrIntrinsic::None,
        has_forwarded_mta: 0,
        guarded_exclude: 0,
        _pad: [0; 5],
        direct_reader: IrDirectFieldReader::NONE,
    };

    let mut sites = Vec::new();
    sites.push(make_site("HotCallee"));
    for _ in 0..14 {
        sites.push(make_site("MakeErr"));
    }

    let mut insns = Vec::new();
    let mut blocks = Vec::new();

    // Block 0: branch on r3 -> block 1 (hot) or block 2 (throw).
    blocks.push(IrBlock {
        insns_start: 0,
        insns_len: 0,
        terminator: IrTerm::BrCond {
            cond: 3,
            true_target: 1,
            false_target: 2,
        },
    });

    // Block 1 (hot non-throw): calls site 0 and returns r4.
    let b1_start = insns.len() as u32;
    insns.push(IrInsn::Call { dst: 4, site: 0 });
    blocks.push(IrBlock {
        insns_start: b1_start,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 4 },
    });

    // Blocks 2..16: 14 throw blocks, each calling MakeErr and throwing r5.
    for s in 1..=14u32 {
        let start = insns.len() as u32;
        insns.push(IrInsn::Call { dst: 5, site: s });
        blocks.push(IrBlock {
            insns_start: start,
            insns_len: 1,
            terminator: IrTerm::Throw {
                reg: 5,
                linear_offset: s,
            },
        });
    }

    let func = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("dispatcher_with_many_throws"),
        param_count: 4,
        max_reg: (reg_types.len() - 1) as u32,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..IrFunction::EMPTY
    };

    let mut compiler = call_test_compiler();
    let code = compiler.compile_fn(&func, None).unwrap();

    // 1. Hot path (r3 = true): must route through `jit_call_direct`.
    let mut regs = vec![AbiValue::NULL; reg_types.len()];
    regs[0] = AbiValue { tag: TAG_I64, _pad: [0; 7], payload: 1 };
    regs[1] = AbiValue { tag: TAG_I64, _pad: [0; 7], payload: 2 };
    regs[2] = AbiValue { tag: TAG_I64, _pad: [0; 7], payload: 3 };
    regs[3] = AbiValue { tag: 2, _pad: [0; 7], payload: 1 };
    assert_eq!(unsafe { invoke(code, &mut regs) }, 0);
    assert_eq!(DIRECT_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(GENERIC_CALLS.load(Ordering::Relaxed), 0);

    // 2. Throw path (r3 = false): must route through generic `jit_call` without a DirectCallIc.
    regs[3] = AbiValue { tag: 2, _pad: [0; 7], payload: 0 };
    let _ = unsafe { invoke(code, &mut regs) };
    assert_eq!(DIRECT_CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(GENERIC_CALLS.load(Ordering::Relaxed), 1);
}

#[test]
fn guarded_exclude_skips_dead_inline_guarded_ics_and_shrinks_codegen() {
    use z42_rs::engine::ir::GUARDED_EXCLUDE_ALL;

    let reg_types = [IrType::Ref, IrType::I32, IrType::Void, IrType::I32];
    let args2 = [0u32, 1];
    let build_and_compile = |exclude: u8| -> (usize, usize) {
        let sites = [
            IrCallSite {
                func: AbiStr::from_str("Writer.PutInt"),
                args: AbiU32Span { ptr: args2.as_ptr(), len: 2 },
                mta: AbiOpaqueSpan::EMPTY,
                token_ptr: core::ptr::null(),
                direct_reader: IrDirectFieldReader::NONE,
                method_id: 0,
                linear_offset: 0,
                has_forwarded_mta: 0,
                str_intrinsic: IrStrIntrinsic::None,
                guarded_exclude: exclude,
                _pad: [0; 5],
            },
            IrCallSite {
                func: AbiStr::from_str("Parser.SkipWs"),
                args: AbiU32Span { ptr: args2.as_ptr(), len: 2 },
                mta: AbiOpaqueSpan::EMPTY,
                token_ptr: core::ptr::null(),
                direct_reader: IrDirectFieldReader::NONE,
                method_id: 0,
                linear_offset: 1,
                has_forwarded_mta: 0,
                str_intrinsic: IrStrIntrinsic::None,
                guarded_exclude: exclude,
                _pad: [0; 5],
            },
        ];
        let insns = [
            IrInsn::Call { dst: 2, site: 0 },
            IrInsn::Call { dst: 3, site: 1 },
        ];
        let blocks = [IrBlock {
            insns_start: 0,
            insns_len: insns.len() as u32,
            terminator: IrTerm::RetVal { reg: 3 },
        }];
        let func = IrFunction {
            abi_version: IR_VERSION,
            struct_size: core::mem::size_of::<IrFunction>() as u32,
            name: AbiStr::from_str("excluded_vs_unexcluded"),
            param_count: 2,
            max_reg: 3,
            reg_types_ptr: reg_types.as_ptr(),
            reg_types_len: reg_types.len(),
            insns_ptr: insns.as_ptr(),
            insns_len: insns.len(),
            blocks_ptr: blocks.as_ptr(),
            blocks_len: blocks.len(),
            call_sites_ptr: sites.as_ptr(),
            call_sites_len: sites.len(),
            ..IrFunction::EMPTY
        };
        let mut compiler = call_test_compiler();
        let _ = compiler.compile_fn(&func, None).unwrap();
        let (append_ics, _, body_len) = compiler.test_ic_counts_and_last_body_len();
        (append_ics, body_len)
    };

    let (unexcluded_ics, unexcluded_bytes) = build_and_compile(0);
    let (excluded_ics, excluded_bytes) = build_and_compile(GUARDED_EXCLUDE_ALL);
    assert_eq!(unexcluded_ics, 2);
    assert_eq!(excluded_ics, 0);
    assert!(
        excluded_bytes + 1000 < unexcluded_bytes,
        "expected >1 KiB smaller machine code across 2 calls when dead guarded ICs are excluded ({excluded_bytes} vs {unexcluded_bytes})"
    );
}

#[test]
fn ctorless_zero_arg_obj_new_skips_direct_ctor_ic_and_shrinks_codegen() {
    use z42_rs::engine::ir::IrAuxSite;

    let reg_types = [IrType::Ref, IrType::Ref];
    let dummy_site: u64 = 0;
    let site_ptr = (&dummy_site as *const u64).cast::<c_void>();
    let build_and_compile = |ctor_known: u8| -> (usize, usize) {
        let aux = [
            IrAuxSite::ObjNew {
                class_name: AbiStr::from_str("Std.Json.JsonValue"),
                ctor_name: AbiStr::from_str("Std.Json.JsonValue..ctor$0"),
                args: AbiU32Span { ptr: core::ptr::null(), len: 0 },
                object_args_raw: core::ptr::null(),
                site_ptr,
                ctor_known,
                stack_alloc: 0,
            },
            IrAuxSite::ObjNew {
                class_name: AbiStr::from_str("Std.Json.JsonValue"),
                ctor_name: AbiStr::from_str("Std.Json.JsonValue..ctor$0"),
                args: AbiU32Span { ptr: core::ptr::null(), len: 0 },
                object_args_raw: core::ptr::null(),
                site_ptr,
                ctor_known,
                stack_alloc: 0,
            },
        ];
        let insns = [
            IrInsn::ObjNew { dst: 0, site: 0 },
            IrInsn::ObjNew { dst: 1, site: 1 },
        ];
        let blocks = [IrBlock {
            insns_start: 0,
            insns_len: insns.len() as u32,
            terminator: IrTerm::RetVal { reg: 1 },
        }];
        let func = IrFunction {
            abi_version: IR_VERSION,
            struct_size: core::mem::size_of::<IrFunction>() as u32,
            name: AbiStr::from_str("ctorless_vs_ctor_known"),
            param_count: 0,
            max_reg: 1,
            reg_types_ptr: reg_types.as_ptr(),
            reg_types_len: reg_types.len(),
            insns_ptr: insns.as_ptr(),
            insns_len: insns.len(),
            blocks_ptr: blocks.as_ptr(),
            blocks_len: blocks.len(),
            aux_sites_ptr: aux.as_ptr(),
            aux_sites_len: aux.len(),
            ..IrFunction::EMPTY
        };
        let mut compiler = call_test_compiler();
        let _ = compiler.compile_fn(&func, None).unwrap();
        let (_, direct_ics, body_len) = compiler.test_ic_counts_and_last_body_len();
        (direct_ics, body_len)
    };

    let (known_ics, known_bytes) = build_and_compile(1);
    let (ctorless_ics, ctorless_bytes) = build_and_compile(0);
    assert_eq!(known_ics, 2);
    assert_eq!(ctorless_ics, 0);
    assert!(
        ctorless_bytes + 800 < known_bytes,
        "expected >800 B smaller machine code across 2 ctorless ObjNew sites ({ctorless_bytes} vs {known_bytes})"
    );
}

