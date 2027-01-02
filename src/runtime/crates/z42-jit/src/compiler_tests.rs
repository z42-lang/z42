//! Count finalized machine-code buffers separately from pages intersecting them.
use super::*;
use core::sync::atomic::AtomicU64;
use crate::ic::{
    JitDirectCallIc, JitTypeCheckIc, JitVCallDirectIc, JitVCallFieldExprPic, CALL_IC_GUARDED_KEY,
    TYPE_CHECK_IC_SLOTS,
};
use z42_rs::engine::ir::{AbiStr, IrBlock, IrTerm, IR_VERSION};
use z42_rs::engine::layout::VM_LAYOUT_VERSION;

#[derive(Clone, Copy, Debug)]
pub(super) struct Body {
    pub(super) osr_entry: Option<usize>,
    pub(super) start: usize,
    pub(super) len: usize,
}

fn compiler() -> LazyCompiler {
    // SAFETY: VmLayout contains only integers and raw pointers. These
    // compile-only fixtures never execute generated code or access the tables.
    let mut layout: VmLayout = unsafe { std::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = std::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = 16;
    // Entry checks and cold call paths need relocation targets at finalize time.
    extern "C" fn unused(_: *mut u8, _: *const u8) {}
    let symbols = [
        "jit_stack_overflow", "jit_check_safepoint_slow", "jit_null_locals",
        "jit_call_direct", "jit_call_append", "jit_vcall", "jit_vcall_direct",
        "jit_direct_call_post_cold", "jit_capture_direct_suspend",
    ]
        .map(|name| HelperSymbol::new(name, unused as *const core::ffi::c_void));
    LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap()
}

#[test]
fn guarded_key_loop_compiles_both_direct_and_virtual_probes() {
    use z42_rs::engine::ir::{
        AbiOpaqueSpan, AbiU32Span, IrCallSite, IrDirectFieldReader, IrInsn,
        IrStrIntrinsic, IrType, IrVCallSite,
    };

    let mut c = compiler();
    c.layout.str_handle_addr_mask = (1u64 << 48) - 1;
    c.layout.arr_handle_addr_mask = (1u64 << 48) - 1;
    c.layout.arr_handle_gen_shift = 48;
    let regs = [IrType::Ref, IrType::Str, IrType::Bool, IrType::Ref, IrType::Ref];
    let args = [0u32, 1];
    let call = IrCallSite {
        func: AbiStr::from_str("Map.Get"),
        args: AbiU32Span { ptr: args.as_ptr(), len: 2 },
        mta: AbiOpaqueSpan::EMPTY, token_ptr: core::ptr::null(),
        direct_reader: IrDirectFieldReader::NONE, method_id: 0, linear_offset: 0,
        has_forwarded_mta: 0, str_intrinsic: IrStrIntrinsic::None, guarded_exclude: 0, _pad: [0; 5],
    };
    let ic = AtomicU64::new(0);
    let vcall = IrVCallSite {
        method: AbiStr::from_str("Get"),
        args: AbiU32Span { ptr: args[1..].as_ptr(), len: 1 },
        mta: AbiOpaqueSpan::EMPTY, ic_ptr: core::ptr::from_ref(&ic).cast(),
        field_reader_entry_ptr: core::ptr::null(), linear_offset: 1,
        has_forwarded_mta: 0, str_intrinsic: IrStrIntrinsic::None, _pad: [0; 2],
    };
    let insns = [
        IrInsn::Call { dst: 3, site: 0 },
        IrInsn::VCall { dst: 4, obj: 3, site: 0 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 0, terminator: IrTerm::Br { target: 1 } },
        IrBlock { insns_start: 0, insns_len: 2, terminator: IrTerm::BrCond {
            cond: 2, true_target: 1, false_target: 2,
        } },
        IrBlock { insns_start: 2, insns_len: 0, terminator: IrTerm::RetVal { reg: 4 } },
    ];
    let ir = IrFunction {
        abi_version: IR_VERSION, struct_size: std::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("guarded_key_loop"), param_count: 3, max_reg: 4,
        reg_types_ptr: regs.as_ptr(), reg_types_len: regs.len(),
        blocks_ptr: blocks.as_ptr(), blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(), insns_len: insns.len(),
        call_sites_ptr: &call, call_sites_len: 1,
        vcall_sites_ptr: &vcall, vcall_sites_len: 1,
        ..IrFunction::EMPTY
    };
    c.compile_fn(&ir, None).unwrap();
    // A fallback-only translation would never exercise the probe's hit block.
    assert_eq!(c.ics.append_ics.iter().filter(|ic| ic.kind == CALL_IC_GUARDED_KEY).count(), 2);
}

fn compile_pair(compiler: &mut LazyCompiler) {
    let block = IrBlock {
        insns_start: 0,
        insns_len: 0,
        terminator: IrTerm::RetVoid,
    };
    let ir = IrFunction {
        abi_version: IR_VERSION,
        struct_size: std::mem::size_of::<IrFunction>() as u32,
        name: AbiStr::from_str("test_body"),
        blocks_ptr: &block,
        blocks_len: 1,
        ..IrFunction::EMPTY
    };
    assert!(compiler.compile_fn(&ir, Some(1)).is_err());
    assert!(compiler.finalized.is_empty());
    for entry in [None, Some(0)] {
        let ptr = compiler.compile_fn(&ir, entry).unwrap();
        let body = compiler.finalized.last().unwrap();
        assert_eq!(body.osr_entry, entry);
        assert_eq!(body.start, ptr as usize);
        assert!(body.len > 0);
    }
    assert_eq!(compiler.finalized.len(), 2);
}

#[test]
fn finalized_bodies_distinguish_normal_osr_and_failed_translation() {
    compile_pair(&mut compiler());
}

#[test]
fn direct_call_ic_uses_max_sentinel_for_type_id_zero() {
    use core::sync::atomic::Ordering;

    let ic = JitDirectCallIc::new();
    assert!(ic.code_ptr.load(Ordering::Relaxed).is_null());
    assert_eq!(ic.expected_tid.load(Ordering::Relaxed), u32::MAX);
    assert_ne!(ic.expected_tid.load(Ordering::Relaxed), 0);
}

#[test]
fn vcall_direct_ic_claims_two_distinct_tids_and_pins_megamorphic() {
    use core::sync::atomic::Ordering;

    let ic = JitVCallDirectIc::new();
    let s0_ptr = &ic.slots[0] as *const JitDirectCallIc;
    let s1_ptr = &ic.slots[1] as *const JitDirectCallIc;

    // First distinct TypeId (including 0) claims slot 0.
    let claimed0 = unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_direct_ic_slot(&ic, 0) };
    assert_eq!(claimed0.map(|s| s as *const _), Some(s0_ptr));
    assert_eq!(ic.slots[0].expected_tid.load(Ordering::Relaxed), 0);
    // Duplicate TypeId(0) does not consume slot 1.
    assert!(unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_direct_ic_slot(&ic, 0) }.is_none());
    assert_eq!(ic.slots[1].expected_tid.load(Ordering::Relaxed), u32::MAX);

    // Second distinct TypeId claims slot 1.
    let claimed1 = unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_direct_ic_slot(&ic, 1) };
    assert_eq!(claimed1.map(|s| s as *const _), Some(s1_ptr));
    assert_eq!(ic.slots[1].expected_tid.load(Ordering::Relaxed), 1);
    assert!(unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_direct_ic_slot(&ic, 1) }.is_none());

    // Third distinct TypeId leaves both slots pinned (megamorphic fallback).
    assert!(unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_direct_ic_slot(&ic, 2) }.is_none());
    assert_eq!(ic.slots[0].expected_tid.load(Ordering::Relaxed), 0);
    assert_eq!(ic.slots[1].expected_tid.load(Ordering::Relaxed), 1);
}

#[test]
fn vcall_field_expr_pic_claims_two_slots_and_pins_megamorphic() {
    use core::sync::atomic::Ordering;
    use z42_rs::engine::scalar::{FIELD_EXPR_OP_SHIFT, FIELD_EXPR_PIC_EMPTY};

    let pic = JitVCallFieldExprPic::new();
    assert_eq!(pic.slots[0].meta.load(Ordering::Relaxed), FIELD_EXPR_PIC_EMPTY);
    assert_eq!(pic.slots[1].meta.load(Ordering::Relaxed), FIELD_EXPR_PIC_EMPTY);

    let m0 = 0u64 | (2u64 << FIELD_EXPR_OP_SHIFT); // TypeId(0), Sub
    let m1 = 1u64 | (1u64 << FIELD_EXPR_OP_SHIFT); // TypeId(1), Add
    let m2 = 2u64 | (1u64 << FIELD_EXPR_OP_SHIFT); // TypeId(2), Add

    assert!(unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_field_expr_slot(&pic, 0, m0, 0x0008_0000) });
    assert!(!unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_field_expr_slot(&pic, 0, m0, 0x0008_0000) });
    assert!(unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_field_expr_slot(&pic, 1, m1, 0x0000_0000) });
    assert!(!unsafe { z42_rs::engine::native::helpers::vcall_ic::claim_vcall_field_expr_slot(&pic, 2, m2, 0x0000_0004) });

    assert_eq!(pic.slots[0].meta.load(Ordering::Relaxed), m0);
    assert_eq!(pic.slots[0].offsets.load(Ordering::Relaxed), 0x0008_0000);
    assert_eq!(pic.slots[1].meta.load(Ordering::Relaxed), m1);
    assert_eq!(pic.slots[1].offsets.load(Ordering::Relaxed), 0x0000_0000);
}

#[test]
fn generic_type_check_ic_linear_probes_across_64b_stride_and_collisions() {
    use core::sync::atomic::Ordering;

    let ic = JitTypeCheckIc::new();
    let tid = 0x7200_0021u32;
    // Simulate 16 consecutive 64-byte-strided Windows LFH subsegment allocations
    // (`subsegment + 0x10 + k * 0x40`), including guaranteed bucket collisions.
    let base = 0x0000_01F4_8010_0010u64;
    let metas: Vec<u64> = (0..TYPE_CHECK_IC_SLOTS as u64)
        .map(|k| base + k * 0x40)
        .collect();

    for (i, &meta) in metas.iter().enumerate() {
        ic.insert_generic(tid, meta, i % 2 == 0);
        // Re-inserting an existing `(tid, meta)` must be idempotent and not consume another slot.
        ic.insert_generic(tid, meta, i % 2 == 0);
    }

    let mut stored: Vec<(u64, u32, u8)> = ic
        .generic_slots
        .iter()
        .filter_map(|slot| {
            let p = slot.load(Ordering::Acquire);
            (!p.is_null()).then(|| {
                let e = unsafe { &*p };
                (e.meta_ptr, e.tid, e.matched)
            })
        })
        .collect();
    assert_eq!(stored.len(), TYPE_CHECK_IC_SLOTS);
    stored.sort_by_key(|e| e.0);
    for (i, &meta) in metas.iter().enumerate() {
        assert_eq!(stored[i], (meta, tid, u8::from(i % 2 == 0)));
    }

    // Overflowing a full 16-slot table drops the 17th entry cleanly without overwriting existing ones.
    ic.insert_generic(tid, base + 16 * 0x40, true);
    let count_after = ic
        .generic_slots
        .iter()
        .filter(|s| !s.load(Ordering::Acquire).is_null())
        .count();
    assert_eq!(count_after, TYPE_CHECK_IC_SLOTS);
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "windows"
))]
#[test]
fn multiple_lazy_functions_pack_into_single_slab() {
    let mut c = compiler();
    let block = IrBlock {
        insns_start: 0,
        insns_len: 0,
        terminator: IrTerm::RetVoid,
    };
    let names: Vec<String> = (0..16).map(|i| format!("slab_fn_{i}")).collect();
    for name in &names {
        let ir = IrFunction {
            abi_version: IR_VERSION,
            struct_size: std::mem::size_of::<IrFunction>() as u32,
            name: AbiStr::from_str(name),
            blocks_ptr: &block,
            blocks_len: 1,
            ..IrFunction::EMPTY
        };
        let _ = c.compile_fn(&ir, None).unwrap();
    }
    assert_eq!(c.finalized.len(), 16);
    let min_start = c.finalized.iter().map(|b| b.start).min().unwrap();
    let max_end = c.finalized.iter().map(|b| b.start + b.len).max().unwrap();
    assert!(
        max_end - min_start <= 64 * 1024,
        "16 tiny lazily-compiled functions should pack into one 64 KiB slab, got span {} bytes",
        max_end - min_start
    );
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::collections::BTreeSet;

    fn pages(bodies: &[Body], size: usize) -> BTreeSet<usize> {
        bodies
            .iter()
            .flat_map(|body| {
                let last = body.start + body.len - 1;
                (body.start / size..=last / size).map(move |page| page * size)
            })
            .collect()
    }

    #[test]
    fn shared_and_crossing_body_pages_are_counted_once() {
        let body = Body {
            osr_entry: None,
            start: 4090,
            len: 6,
        };
        let other = Body {
            osr_entry: Some(0),
            start: 4096,
            len: 4097,
        };
        assert_eq!(pages(&[body], 4096), BTreeSet::from([0]));
        assert_eq!(
            pages(&[body, other, other], 4096),
            BTreeSet::from([0, 4096, 8192])
        );
    }

    // AT_PAGESZ from this process's native-width Linux auxiliary vector.
    fn page_size() -> usize {
        let auxv = std::fs::read("/proc/self/auxv").unwrap();
        let width = std::mem::size_of::<usize>();
        let word = |bytes: &[u8]| usize::from_ne_bytes(bytes.try_into().unwrap());
        auxv.chunks_exact(2 * width)
            .find(|row| word(&row[..width]) == 6)
            .map(|row| word(&row[width..]))
            .unwrap()
    }

    // Only count observed RX pages intersecting code, never whole VMAs or RSS.
    fn mapped(pages: &BTreeSet<usize>) -> usize {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        maps.lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let (lo, hi) = fields.next()?.split_once('-')?;
                if !fields.next()?.starts_with("r-x") {
                    return None;
                }
                let start = usize::from_str_radix(lo, 16).ok()?;
                let end = usize::from_str_radix(hi, 16).ok()?;
                Some(pages.range(start..end).count())
            })
            .sum()
    }

    #[test]
    #[ignore = "run alone with procfs to observe mappings across compiler destruction"]
    fn observe_body_pages_across_compiler_drop() {
        let mut a = compiler();
        let mut b = compiler();
        compile_pair(&mut a);
        compile_pair(&mut b);
        let size = page_size();
        let bodies = [a.finalized.as_slice(), b.finalized.as_slice()].concat();
        let all = pages(&bodies, size);
        for body in bodies {
            println!("osr_entry={:?} emitted_bytes={}", body.osr_entry, body.len);
        }
        assert_eq!(mapped(&all), all.len());
        println!("both_live_rx_bytes={}", all.len() * size);
        drop(a);
        let live = pages(&b.finalized, size);
        assert_eq!(mapped(&live), live.len());
        println!("after_one_drop_rx_bytes={}", mapped(&all) * size);
        drop(b);
        assert_eq!(mapped(&all), 0, "LazyCompiler::drop must unmap JIT executable pages");
    }

    #[test]
    fn compiler_drop_frees_executable_pages() {
        let mut c = compiler();
        compile_pair(&mut c);
        let size = page_size();
        let body_pages = pages(&c.finalized, size);
        assert_eq!(mapped(&body_pages), body_pages.len());
        drop(c);
        assert_eq!(mapped(&body_pages), 0, "dropping LazyCompiler must free JITModule RX pages");
    }

    #[test]
    fn multiple_lazy_functions_pack_into_single_rx_page() {
        let mut c = compiler();
        let block = IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::RetVoid,
        };
        let names: Vec<String> = (0..16).map(|i| format!("compact_fn_{i}")).collect();
        for name in &names {
            let ir = IrFunction {
                abi_version: IR_VERSION,
                struct_size: std::mem::size_of::<IrFunction>() as u32,
                name: AbiStr::from_str(name),
                blocks_ptr: &block,
                blocks_len: 1,
                ..IrFunction::EMPTY
            };
            let _ = c.compile_fn(&ir, None).unwrap();
        }
        let size = page_size();
        let body_pages = pages(&c.finalized, size);
        assert_eq!(c.finalized.len(), 16);
        assert!(
            body_pages.len() <= 2,
            "16 tiny lazily-compiled functions should pack tightly into <=2 RX pages, got {}",
            body_pages.len()
        );
        assert_eq!(mapped(&body_pages), body_pages.len());
        drop(c);
        assert_eq!(mapped(&body_pages), 0, "dropping LazyCompiler must unmap all compact slab RX pages");
    }
}
