//! Count finalized machine-code buffers separately from pages intersecting them.
use super::*;
use z42_rs::engine::layout::VM_LAYOUT_VERSION;
use z42_rs::engine::ir::{IrBlock, AbiStr, IrTerm, IR_VERSION};

#[derive(Clone, Copy, Debug)]
pub(super) struct Body {
    pub(super) osr_entry: Option<usize>,
    pub(super) start: usize,
    pub(super) len: usize,
}

fn compiler() -> LazyCompiler {
    // SAFETY: VmLayout contains only integers and raw pointers. This RetVoid
    // fixture needs no lookup tables. The generated code is never executed.
    let mut layout: VmLayout = unsafe { std::mem::zeroed() };
    layout.abi_version = VM_LAYOUT_VERSION;
    layout.struct_size = std::mem::size_of::<VmLayout>() as u32;
    layout.value_stride = 16;
    // The entry checks still need two symbols for relocation at finalize time.
    extern "C" fn unused(_: *mut u8, _: *const u8) {}
    let symbols = ["jit_stack_overflow", "jit_check_safepoint_slow"]
        .map(|name| HelperSymbol::new(name, unused as *const core::ffi::c_void));
    LazyCompiler::setup(layout, &symbols, IrCompilerConfig::default()).unwrap()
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
fn type_check_ic_insert_generic_linear_probes_and_dedups() {
    let ic = JitTypeCheckIc::new();
    let tid = 42u32;
    let meta_a = 0x1000u64;
    let meta_b = 0x1100u64; // identical ((tid ^ (meta >> 4)) & 15) slot
    let base = ((tid as u64 ^ (meta_a >> 4)) as usize) & (TYPE_CHECK_IC_SLOTS - 1);
    assert_eq!(
        base,
        ((tid as u64 ^ (meta_b >> 4)) as usize) & (TYPE_CHECK_IC_SLOTS - 1)
    );

    ic.insert_generic(tid, meta_a, true);
    ic.insert_generic(tid, meta_a, true); // duplicate must not occupy probe slot 1
    let next = (base + 1) & (TYPE_CHECK_IC_SLOTS - 1);
    assert!(ic.generic_slots[next].load(core::sync::atomic::Ordering::Acquire).is_null());

    ic.insert_generic(tid, meta_b, false);
    let p0 = ic.generic_slots[base].load(core::sync::atomic::Ordering::Acquire);
    let p1 = ic.generic_slots[next].load(core::sync::atomic::Ordering::Acquire);
    assert!(!p0.is_null() && !p1.is_null());
    unsafe {
        assert_eq!(((*p0).tid, (*p0).meta_ptr, (*p0).matched), (tid, meta_a, 1));
        assert_eq!(((*p1).tid, (*p1).meta_ptr, (*p1).matched), (tid, meta_b, 0));
    }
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
