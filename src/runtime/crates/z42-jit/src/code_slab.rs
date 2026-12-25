//! Compact dual-mapped (`memfd_create`) JIT code slab allocator for Linux.
//!
//! `cranelift-jit`'s built-in memory providers seal an entire OS page on every
//! `finalize_definitions()` call, so lazy per-function compilation wastes one
//! 4 KiB/16 KiB RX page and one `mmap`+`mprotect` TLB shootdown per function.
//!
//! On Linux, this allocator backs each 64 KiB slab with an anonymous `memfd`
//! mapped twice: a strictly `rw-s` view for emitting and relocating machine code
//! and a strictly `r-xs` view for execution. New functions bump-allocate into
//! unused tail bytes without ever calling `mprotect` on live RX pages already
//! executing on other VM threads, preserving W^X and multi-thread safety.

use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::ptr::{self, write_unaligned};
use std::sync::atomic::Ordering;

use cranelift_codegen::binemit::Reloc;
use cranelift_codegen::ir::{ExternalName, Function, LibCall};
use cranelift_codegen::{MachReloc, RelocTarget};

/// Default slab capacity (64 KiB, rounded up to host page size).
const DEFAULT_SLAB_BYTES: usize = 64 * 1024;
/// Minimum per-function entry alignment (one cache line / two 32-byte x86 DSB windows).
/// Prevents tight hot loops in packed slabs from landing on misaligned fetch/DSB boundaries.
const MIN_FUNC_ALIGN: usize = 64;
/// Worst-case branch veneer size: 16 bytes on AArch64, 14 bytes on x86_64.
const VENEER_SIZE: usize = 16;
/// Size of one inline GOT entry holding an absolute 64-bit target address.
const GOT_ENTRY_SIZE: usize = 8;

struct DualSlab {
    rw_ptr: *mut u8,
    rx_ptr: *mut u8,
    len: usize,
    pos: usize,
}

// SAFETY: `DualSlab` is exclusively owned by `LazyCompiler` (serialized under
// `JitRuntime`'s compile mutex). The RX view is only ever read/executed after
// writes to disjoint tail slices complete and publish via release/icache sync.
unsafe impl Send for DualSlab {}

impl Drop for DualSlab {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.rx_ptr.cast::<c_void>(), self.len);
            libc::munmap(self.rw_ptr.cast::<c_void>(), self.len);
        }
    }
}

impl DualSlab {
    fn alloc(min_bytes: usize, use_bti: bool) -> Option<Self> {
        let page_size = host_page_size();
        let slab_len = min_bytes
            .max(DEFAULT_SLAB_BYTES)
            .checked_next_multiple_of(page_size)?;
        let off_len = libc::off_t::try_from(slab_len).ok()?;

        // SAFETY: `c"z42-jit-slab"` is a valid NUL-terminated static string.
        let fd = unsafe { libc::memfd_create(c"z42-jit-slab".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        if unsafe { libc::ftruncate(fd, off_len) } < 0 {
            unsafe { libc::close(fd) };
            return None;
        }

        let rw = unsafe {
            libc::mmap(
                ptr::null_mut(),
                slab_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if rw == libc::MAP_FAILED {
            unsafe { libc::close(fd) };
            return None;
        }

        let rx = unsafe {
            libc::mmap(
                ptr::null_mut(),
                slab_len,
                libc::PROT_READ | libc::PROT_EXEC,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        unsafe { libc::close(fd) };
        if rx == libc::MAP_FAILED {
            unsafe { libc::munmap(rw, slab_len) };
            return None;
        }

        #[cfg(target_arch = "aarch64")]
        if use_bti && std::arch::is_aarch64_feature_detected!("bti") {
            const PROT_BTI: libc::c_int = 0x10;
            let prot = libc::PROT_READ | libc::PROT_EXEC | PROT_BTI;
            if unsafe { libc::mprotect(rx, slab_len, prot) } < 0 {
                unsafe {
                    libc::munmap(rx, slab_len);
                    libc::munmap(rw, slab_len);
                }
                return None;
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        let _ = use_bti;

        Some(Self {
            rw_ptr: rw.cast::<u8>(),
            rx_ptr: rx.cast::<u8>(),
            len: slab_len,
            pos: 0,
        })
    }

    fn try_reserve(&mut self, size: usize, align: usize) -> Option<(*mut u8, *mut u8)> {
        let aligned = self.pos.checked_next_multiple_of(align)?;
        let end = aligned.checked_add(size)?;
        if end > self.len {
            return None;
        }
        self.pos = end;
        let rw = unsafe { self.rw_ptr.add(aligned) };
        let rx = unsafe { self.rx_ptr.add(aligned) };
        Some((rw, rx))
    }
}

fn host_page_size() -> usize {
    let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(raw).ok().filter(|&n| n > 0).unwrap_or(4096)
}

#[derive(Clone, Copy)]
enum ResolvedTarget {
    Abs(usize),
    Label(u32),
}

#[derive(Clone, Copy)]
struct ResolvedReloc {
    kind: Reloc,
    offset: usize,
    target: ResolvedTarget,
    addend: isize,
}

pub(crate) struct CodeSlabAllocator {
    slabs: Vec<DualSlab>,
    use_bti: bool,
    unavailable: bool,
    libcall_names: Box<dyn Fn(LibCall) -> String + Send + Sync>,
    libcall_cache: HashMap<LibCall, usize>,
}

impl CodeSlabAllocator {
    pub(crate) fn new(use_bti: bool) -> Self {
        Self {
            slabs: Vec::new(),
            use_bti,
            unavailable: false,
            libcall_names: cranelift_module::default_libcall_names(),
            libcall_cache: HashMap::new(),
        }
    }

    /// Compile-finished machine code emission into a compact dual-mapped slab.
    ///
    /// Returns `Some(rx_entry_ptr)` on success, or `None` if the host kernel
    /// rejects `memfd_create` or the code contains a relocation kind/target that
    /// should fall back to `JITModule`.
    pub(crate) fn emit(
        &mut self,
        func: &Function,
        bytes: &[u8],
        req_align: u64,
        relocs: &[MachReloc],
        bb_starts: &[u32],
        bb_edges: &[(u32, u32)],
        helper_addrs: &HashMap<u32, usize>,
    ) -> Option<*const u8> {
        if self.unavailable {
            return None;
        }
        let req_align = usize::try_from(req_align).ok()?.max(1);
        if !req_align.is_power_of_two() {
            return None;
        }
        let align = req_align.max(MIN_FUNC_ALIGN);

        let mut veneer_count = 0usize;
        let mut got_count = 0usize;
        let mut resolved = Vec::with_capacity(relocs.len());

        for reloc in relocs {
            let offset = usize::try_from(reloc.offset).ok()?;
            let width = match reloc.kind {
                Reloc::Abs8 => 8usize,
                Reloc::Abs4
                | Reloc::X86PCRel4
                | Reloc::Aarch64AdrPrelPgHi21
                | Reloc::Aarch64AddAbsLo12Nc => 4usize,
                Reloc::X86CallPCRel4 | Reloc::X86CallPLTRel4 | Reloc::Arm64Call => {
                    veneer_count = veneer_count.checked_add(1)?;
                    4usize
                }
                Reloc::X86GOTPCRel4 => {
                    got_count = got_count.checked_add(1)?;
                    4usize
                }
                _ => return None,
            };
            if offset.checked_add(width).is_none_or(|end| end > bytes.len()) {
                return None;
            }
            let addend = isize::try_from(reloc.addend).ok()?;

            let target = match reloc.target {
                RelocTarget::ExternalName(ExternalName::User(reff)) => {
                    let uname = &func.params.user_named_funcs()[reff];
                    if uname.namespace != 0 {
                        return None;
                    }
                    ResolvedTarget::Abs(*helper_addrs.get(&uname.index)?)
                }
                RelocTarget::ExternalName(ExternalName::LibCall(lc)) => {
                    ResolvedTarget::Abs(self.resolve_libcall(lc)?)
                }
                RelocTarget::Label(label) => ResolvedTarget::Label(label.as_offset()),
                _ => return None,
            };

            resolved.push(ResolvedReloc {
                kind: reloc.kind,
                offset,
                target,
                addend,
            });
        }

        let shift = choose_x86_jcc_phase(bytes, bb_starts, bb_edges, req_align);
        let code_len = bytes.len().max(1);
        let veneer_base = shift
            .checked_add(code_len)?
            .checked_next_multiple_of(16)?
            - shift;
        let after_veneers = veneer_base.checked_add(veneer_count.checked_mul(VENEER_SIZE)?)?;
        let got_base = if got_count > 0 {
            shift
                .checked_add(after_veneers)?
                .checked_next_multiple_of(GOT_ENTRY_SIZE)?
                - shift
        } else {
            after_veneers
        };
        let total_size = got_base.checked_add(got_count.checked_mul(GOT_ENTRY_SIZE)?)?;

        let (rw_raw, rx_raw) = self.reserve(total_size.checked_add(shift)?, align)?;
        if shift > 0 {
            // Fill leading alignment padding with INT3 so unexecuted slab bytes trap cleanly.
            unsafe { ptr::write_bytes(rw_raw, 0xcc, shift) };
        }
        let (rw_base, rx_base) = unsafe { (rw_raw.add(shift), rx_raw.add(shift)) };

        unsafe {
            if bytes.is_empty() {
                *rw_base = 0;
            } else {
                ptr::copy_nonoverlapping(bytes.as_ptr(), rw_base, bytes.len());
            }
        }

        if !apply_relocations(
            rw_base,
            rx_base,
            veneer_base,
            got_base,
            veneer_count,
            got_count,
            &resolved,
        ) {
            return None;
        }

        if !sync_code_range(rw_raw, rx_raw, total_size + shift) {
            return None;
        }

        Some(rx_base.cast_const())
    }

    fn reserve(&mut self, size: usize, align: usize) -> Option<(*mut u8, *mut u8)> {
        if let Some(last) = self.slabs.last_mut() {
            if let Some(pair) = last.try_reserve(size, align) {
                return Some(pair);
            }
        }
        let mut slab = match DualSlab::alloc(size.checked_add(align)?, self.use_bti) {
            Some(s) => s,
            None => {
                self.unavailable = true;
                return None;
            }
        };
        let pair = slab.try_reserve(size, align)?;
        self.slabs.push(slab);
        Some(pair)
    }

    fn resolve_libcall(&mut self, lc: LibCall) -> Option<usize> {
        if let Some(&addr) = self.libcall_cache.get(&lc) {
            return Some(addr);
        }
        let name = (self.libcall_names)(lc);
        let c_name = CString::new(name).ok()?;
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c_name.as_ptr()) };
        if sym.is_null() {
            return None;
        }
        let addr = sym as usize;
        self.libcall_cache.insert(lc, addr);
        Some(addr)
    }
}

#[inline]
unsafe fn modify_inst32(iptr: *mut u32, modifier: impl FnOnce(u32) -> u32) {
    let inst = iptr.read_unaligned();
    iptr.write_unaligned(modifier(inst));
}

fn apply_relocations(
    rw_base: *mut u8,
    rx_base: *mut u8,
    veneer_base: usize,
    got_base: usize,
    veneer_count: usize,
    got_count: usize,
    relocs: &[ResolvedReloc],
) -> bool {
    let mut next_veneer_idx = 0usize;
    let mut next_got_idx = 0usize;
    let rx_addr = rx_base as usize;

    for &r in relocs {
        let base_target = match r.target {
            ResolvedTarget::Abs(addr) => addr,
            ResolvedTarget::Label(off) => match rx_addr.checked_add(off as usize) {
                Some(a) => a,
                None => return false,
            },
        };
        let what = match base_target.checked_add_signed(r.addend) {
            Some(w) => w,
            None => return false,
        };
        let at_rw = unsafe { rw_base.add(r.offset) };
        let at_rx = match rx_addr.checked_add(r.offset) {
            Some(a) => a,
            None => return false,
        };

        match r.kind {
            Reloc::Abs4 => {
                let Ok(val) = u32::try_from(what) else {
                    return false;
                };
                unsafe { write_unaligned(at_rw.cast::<u32>(), val) };
            }
            Reloc::Abs8 => {
                let Ok(val) = u64::try_from(what) else {
                    return false;
                };
                unsafe { write_unaligned(at_rw.cast::<u64>(), val) };
            }
            Reloc::X86PCRel4 => {
                let Ok(pcrel) = i32::try_from((what as isize).wrapping_sub(at_rx as isize)) else {
                    return false;
                };
                unsafe { write_unaligned(at_rw.cast::<i32>(), pcrel) };
            }
            Reloc::X86CallPCRel4 | Reloc::X86CallPLTRel4 => {
                if let Ok(pcrel) = i32::try_from((what as isize).wrapping_sub(at_rx as isize)) {
                    unsafe { write_unaligned(at_rw.cast::<i32>(), pcrel) };
                } else {
                    if next_veneer_idx >= veneer_count {
                        return false;
                    }
                    let veneer_off = veneer_base + next_veneer_idx * VENEER_SIZE;
                    next_veneer_idx += 1;
                    let veneer_rw = unsafe { rw_base.add(veneer_off) };
                    let veneer_rx = rx_addr + veneer_off;
                    let Some(target) = what.checked_add(4).and_then(|v| u64::try_from(v).ok())
                    else {
                        return false;
                    };
                    unsafe {
                        ptr::copy_nonoverlapping([0xffu8, 0x25, 0, 0, 0, 0].as_ptr(), veneer_rw, 6);
                        write_unaligned(veneer_rw.add(6).cast::<u64>(), target);
                    }
                    let Ok(pcrel) =
                        i32::try_from((veneer_rx as isize).wrapping_sub(at_rx as isize) - 4)
                    else {
                        return false;
                    };
                    unsafe { write_unaligned(at_rw.cast::<i32>(), pcrel) };
                }
            }
            Reloc::X86GOTPCRel4 => {
                let Some(symbol_addr) = what.checked_add(4).and_then(|v| u64::try_from(v).ok())
                else {
                    return false;
                };
                let insn = (r.offset >= 3)
                    .then(|| unsafe { at_rw.cast_const().sub(3).cast::<[u8; 3]>().read() });
                let is_rip_relative_mov = insn.is_some_and(
                    |b| matches!(b, [0x48..=0x4f, 0x8b, modrm] if modrm & 0xc7 == 0x05),
                );
                let direct_pcrel = i32::try_from((what as isize).wrapping_sub(at_rx as isize));
                match (is_rip_relative_mov, direct_pcrel) {
                    (true, Ok(pcrel)) => unsafe {
                        at_rw.sub(2).write(0x8d); // mov -> lea
                        write_unaligned(at_rw.cast::<i32>(), pcrel);
                    },
                    _ => {
                        if next_got_idx >= got_count {
                            return false;
                        }
                        let entry_off = got_base + next_got_idx * GOT_ENTRY_SIZE;
                        next_got_idx += 1;
                        let entry_rw = unsafe { rw_base.add(entry_off) };
                        let entry_rx = rx_addr + entry_off;
                        unsafe { write_unaligned(entry_rw.cast::<u64>(), symbol_addr) };
                        let Ok(pcrel) =
                            i32::try_from((entry_rx as isize).wrapping_sub(at_rx as isize) - 4)
                        else {
                            return false;
                        };
                        unsafe { write_unaligned(at_rw.cast::<i32>(), pcrel) };
                    }
                }
            }
            Reloc::Arm64Call => {
                let iptr = at_rw.cast::<u32>();
                let diff = (what as isize).wrapping_sub(at_rx as isize) >> 2;
                if (diff >> 25 == -1) || (diff >> 25 == 0) {
                    let imm26 = ((diff as u32) << 6) >> 6;
                    unsafe { modify_inst32(iptr, |inst| inst | imm26) };
                } else {
                    if next_veneer_idx >= veneer_count {
                        return false;
                    }
                    let veneer_off = veneer_base + next_veneer_idx * VENEER_SIZE;
                    next_veneer_idx += 1;
                    let veneer_rw = unsafe { rw_base.add(veneer_off) };
                    let veneer_rx = rx_addr + veneer_off;
                    unsafe {
                        // ldr x16, #8; br x16; .quad target
                        write_unaligned(veneer_rw.cast::<u32>(), 0x5800_0050);
                        write_unaligned(veneer_rw.add(4).cast::<u32>(), 0xd61f_0200);
                        write_unaligned(veneer_rw.add(8).cast::<u64>(), what as u64);
                    }
                    let diff = (veneer_rx as isize).wrapping_sub(at_rx as isize) >> 2;
                    if (diff >> 25 != -1) && (diff >> 25 != 0) {
                        return false;
                    }
                    let imm26 = ((diff as u32) << 6) >> 6;
                    unsafe { modify_inst32(iptr, |inst| inst | imm26) };
                }
            }
            Reloc::Aarch64AdrPrelPgHi21 => {
                let get_page = |x: isize| x & (!0xfff);
                let Ok(pcrel) = i32::try_from(get_page(what as isize) - get_page(at_rx as isize))
                else {
                    return false;
                };
                let hi21 = (pcrel >> 12) as u32;
                let lo = (hi21 & 0x3) << 29;
                let hi = (hi21 & 0x1f_fffc) << 3;
                unsafe { modify_inst32(at_rw.cast::<u32>(), |inst| inst | lo | hi) };
            }
            Reloc::Aarch64AddAbsLo12Nc => {
                let imm12 = ((what as u32) & 0xfff) << 10;
                unsafe { modify_inst32(at_rw.cast::<u32>(), |inst| inst | imm12) };
            }
            _ => return false,
        }
    }
    true
}

#[cfg(target_arch = "x86_64")]
fn sync_code_range(_rw_base: *mut u8, _rx_base: *mut u8, _len: usize) -> bool {
    core::sync::atomic::fence(Ordering::Release);
    true
}

#[cfg(target_arch = "aarch64")]
fn sync_code_range(rw_base: *mut u8, rx_base: *mut u8, len: usize) -> bool {
    use core::arch::asm;
    use core::sync::atomic::AtomicU64;

    static CTR_EL0: AtomicU64 = AtomicU64::new(0);
    let mut ctr = CTR_EL0.load(Ordering::Relaxed);
    if ctr == 0 {
        unsafe {
            asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags));
        }
        CTR_EL0.store(ctr, Ordering::Relaxed);
    }

    let idc = ctr & (1 << 28) != 0;
    let dic = ctr & (1 << 29) != 0;
    let dmin_line = 4u64 << ((ctr >> 16) & 15);
    let imin_line = 4u64 << (ctr & 15);

    // Clean D-cache on the written RW alias, then invalidate I-cache on the RX alias.
    if !idc {
        let start = rw_base as u64;
        let end = start.saturating_add(len as u64);
        for addr in (start - start % dmin_line..end).step_by(dmin_line as usize) {
            unsafe {
                asm!("dc cvau, {}", in(reg) addr, options(nostack, preserves_flags));
            }
        }
    }
    unsafe {
        asm!("dsb ish", options(nostack, preserves_flags));
    }
    if !dic {
        let start = rx_base as u64;
        let end = start.saturating_add(len as u64);
        for addr in (start - start % imin_line..end).step_by(imin_line as usize) {
            unsafe {
                asm!("ic ivau, {}", in(reg) addr, options(nostack, preserves_flags));
            }
        }
        unsafe {
            asm!("dsb ish", options(nostack, preserves_flags));
        }
    }
    unsafe {
        asm!("isb", options(nostack, preserves_flags));
    }

    aarch64_pipeline_flush_mt()
}

#[cfg(target_arch = "aarch64")]
fn aarch64_pipeline_flush_mt() -> bool {
    const MEMBARRIER_CMD_GLOBAL: libc::c_int = 1;
    const MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE: libc::c_int = 32;
    const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE: libc::c_int = 64;

    let call = |cmd: libc::c_int| -> Result<(), i32> {
        let res = unsafe { libc::syscall(libc::SYS_membarrier, cmd, 0 as libc::c_int) };
        if res == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        }
    };

    match call(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE) {
        Ok(()) => true,
        Err(libc::EPERM) => {
            call(MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE).is_ok()
                && call(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE).is_ok()
        }
        Err(libc::EINVAL) => call(MEMBARRIER_CMD_GLOBAL).is_ok(),
        Err(_) => false,
    }
}

/// Choose a function start phase `shift ∈ [0, 32)` (a multiple of `req_align`) within a
/// 64-byte-aligned slab slot so hot loop branches (`jcc`/`jmp` and macro-fused `cmp/test + jcc`)
/// neither cross nor end on a 32-byte boundary, preventing Intel JCC-erratum DSB decode stalls.
#[cfg(not(target_arch = "x86_64"))]
fn choose_x86_jcc_phase(
    _bytes: &[u8],
    _bb_starts: &[u32],
    _bb_edges: &[(u32, u32)],
    _req_align: usize,
) -> usize {
    0
}

#[cfg(target_arch = "x86_64")]
fn choose_x86_jcc_phase(
    bytes: &[u8],
    bb_starts: &[u32],
    bb_edges: &[(u32, u32)],
    req_align: usize,
) -> usize {
    if req_align >= 32 || bb_starts.is_empty() {
        return 0;
    }
    // Deduplicate identical offsets left when Cranelift fuses adjacent blocks (e.g. two
    // identical `jmp header` blocks), so every entry has a strictly positive byte span.
    let mut starts: Vec<u32> = bb_starts.to_vec();
    starts.sort_unstable();
    starts.dedup();
    let bb_starts = starts.as_slice();
    let n = bb_starts.len();

    // Reconstruct block-index CFG from `bb_edges` PLUS decoded trailing `jmp`/`jcc` targets,
    // and collect `raw_back` STRICTLY from actual emitted negative-displacement branches (`rel < 0`).
    // Using emitted backward branches avoids Cranelift's collapsed-block fake self-edges `(x, x)`
    // in `bb_edges` while recovering fused trampoline back-edges omitted when `bb_starts` drops a block.
    let mut idx_edges: Vec<(usize, usize)> = Vec::with_capacity(bb_edges.len() + n);
    for &(from, to) in bb_edges {
        if let (Ok(fi), Ok(ti)) = (bb_starts.binary_search(&from), bb_starts.binary_search(&to)) {
            if fi != ti {
                idx_edges.push((fi, ti));
            }
        }
    }
    let resolve_rel = |base_end: usize, rel: i32| -> Option<usize> {
        let tgt = base_end.checked_add_signed(rel as isize)?;
        let tgt_u32 = u32::try_from(tgt).ok()?;
        bb_starts.binary_search(&tgt_u32).ok()
    };
    let mut raw_back: Vec<(usize, usize)> = Vec::new();
    for (i, &start) in bb_starts.iter().enumerate() {
        let end = bb_starts
            .get(i + 1)
            .copied()
            .unwrap_or(bytes.len() as u32) as usize;
        let lo = start as usize;
        if end <= lo || end > bytes.len() {
            continue;
        }
        let mut cur = end;
        let mut has_uncond = false;
        if cur >= lo + 5 && bytes[cur - 5] == 0xe9 {
            let rel = i32::from_le_bytes([
                bytes[cur - 4],
                bytes[cur - 3],
                bytes[cur - 2],
                bytes[cur - 1],
            ]);
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            cur -= 5;
            has_uncond = true;
        } else if cur >= lo + 2 && bytes[cur - 2] == 0xeb {
            let rel = bytes[cur - 1] as i8 as i32;
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            cur -= 2;
            has_uncond = true;
        }
        let mut has_jcc = false;
        if cur >= lo + 6 && bytes[cur - 6] == 0x0f && (0x80..=0x8f).contains(&bytes[cur - 5]) {
            let rel = i32::from_le_bytes([
                bytes[cur - 4],
                bytes[cur - 3],
                bytes[cur - 2],
                bytes[cur - 1],
            ]);
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            has_jcc = true;
        } else if cur >= lo + 2 && (0x70..=0x7f).contains(&bytes[cur - 2]) {
            let rel = bytes[cur - 1] as i8 as i32;
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            has_jcc = true;
        }
        if !has_uncond && has_jcc && i + 1 < n {
            idx_edges.push((i, i + 1));
        }
    }
    raw_back.sort_unstable();
    raw_back.dedup();
    if raw_back.is_empty() {
        return 0;
    }

    idx_edges.sort_unstable();
    idx_edges.dedup();

    let mut pred_counts = vec![0u32; n];
    for &(_, ti) in &idx_edges {
        pred_counts[ti] += 1;
    }
    let mut pred_off = vec![0usize; n + 1];
    for i in 0..n {
        pred_off[i + 1] = pred_off[i] + pred_counts[i] as usize;
    }
    let mut preds = vec![0usize; idx_edges.len()];
    let mut cursor = pred_off[..n].to_vec();
    for &(u, v) in &idx_edges {
        preds[cursor[v]] = u;
        cursor[v] += 1;
    }

    let block_slice = |idx: usize| -> &[u8] {
        let lo = bb_starts[idx] as usize;
        let hi = bb_starts
            .get(idx + 1)
            .copied()
            .unwrap_or(bytes.len() as u32) as usize;
        if hi <= lo || hi > bytes.len() {
            &[]
        } else {
            &bytes[lo..hi]
        }
    };
    let block_has_call = |idx: usize| -> bool {
        block_slice(idx)
            .windows(2)
            .any(|w| w[0] == 0xff && (0xd0..=0xd7).contains(&w[1]))
    };
    let block_has_batched_poll = |idx: usize| -> bool {
        block_slice(idx)
            .windows(6)
            .any(|w| w[0] == 0xf7 && (0xc0..=0xc7).contains(&w[1]) && w[2..6] == [0x3f, 0, 0, 0])
    };

    // Keep only genuine loops where `from` is reachable from `to` strictly inside `[to..=from]`,
    // and check whether a call-free cycle exists (so cold inline slow-paths don't downgrade a hot loop).
    let mut real_loops: Vec<(usize, usize, u32)> = Vec::new();
    let mut seen = vec![0u32; n];
    let mut visit_gen = 0u32;
    let mut stack: Vec<usize> = Vec::new();
    for &(fi, ti) in &raw_back {
        if block_has_call(fi) {
            continue;
        }
        // Pass 1: reachability inside `[ti..=fi]` using call-free blocks only.
        visit_gen += 1;
        stack.clear();
        seen[fi] = visit_gen;
        stack.push(fi);
        let mut call_free = fi == ti && !block_has_call(ti);
        while let Some(cur) = stack.pop() {
            for &p in &preds[pred_off[cur]..pred_off[cur + 1]] {
                if p < ti || p > fi || block_has_call(p) {
                    continue;
                }
                if p == ti {
                    call_free = true;
                }
                if seen[p] != visit_gen {
                    seen[p] = visit_gen;
                    stack.push(p);
                }
            }
        }
        let mut reaches_header = call_free;
        if !reaches_header {
            // Pass 2: general reachability inside `[ti..=fi]`.
            visit_gen += 1;
            stack.clear();
            seen[fi] = visit_gen;
            stack.push(fi);
            while let Some(cur) = stack.pop() {
                for &p in &preds[pred_off[cur]..pred_off[cur + 1]] {
                    if p < ti || p > fi {
                        continue;
                    }
                    if p == ti {
                        reaches_header = true;
                    }
                    if seen[p] != visit_gen {
                        seen[p] = visit_gen;
                        stack.push(p);
                    }
                }
            }
        }
        if reaches_header {
            let batched = block_has_batched_poll(fi)
                || (fi > 0 && bb_starts[fi - 1] >= bb_starts[ti] && block_has_batched_poll(fi - 1));
            let weight = if batched {
                32
            } else if call_free {
                8
            } else {
                2
            };
            real_loops.push((fi, ti, weight));
        }
    }
    if real_loops.is_empty() {
        return 0;
    }

    let push_block_branches = |idx: usize,
                               weight: u32,
                               scan_inner_jcc: bool,
                               spans: &mut Vec<(usize, usize, u32)>| {
        let start = bb_starts[idx];
        let end = bb_starts
            .get(idx + 1)
            .copied()
            .unwrap_or(bytes.len() as u32);
        if end <= start || (end as usize) > bytes.len() {
            return;
        }
        let lo = start as usize;
        let mut cur = end as usize;
        if cur >= lo + 5 && bytes[cur - 5] == 0xe9 {
            spans.push((cur - 5, cur, weight));
            cur -= 5;
        } else if cur >= lo + 2 && bytes[cur - 2] == 0xeb {
            spans.push((cur - 2, cur, weight));
            cur -= 2;
        }
        if cur >= lo + 6 && bytes[cur - 6] == 0x0f && (0x80..=0x8f).contains(&bytes[cur - 5]) {
            let span_start = macro_fused_cmp_test_start(bytes, lo, cur - 6);
            spans.push((span_start, cur, weight));
        } else if cur >= lo + 2 && (0x70..=0x7f).contains(&bytes[cur - 2]) {
            let span_start = macro_fused_cmp_test_start(bytes, lo, cur - 2);
            spans.push((span_start, cur, weight));
        } else if scan_inner_jcc && cur > lo + 6 {
            // When regalloc emits register/stack reload moves between a latch's `test/cmp + jcc`
            // and its fused trailing `jmp`, scan back within the latch block for the `0f 8x` jcc.
            let scan_lo = cur.saturating_sub(32).max(lo);
            for pos in (scan_lo..=cur - 6).rev() {
                if bytes[pos] == 0x0f && (0x80..=0x8f).contains(&bytes[pos + 1]) {
                    let span_start = macro_fused_cmp_test_start(bytes, lo, pos);
                    spans.push((span_start, pos + 6, weight));
                    break;
                }
            }
        }
    };

    // Only score innermost real loops, prioritizing batched-safepoint and call-free tight loops.
    let mut spans: Vec<(usize, usize, u32)> = Vec::new();
    for &(fi, ti, weight) in &real_loops {
        let encloses_inner = real_loops
            .iter()
            .any(|&(f2, t2, _)| t2 >= ti && f2 <= fi && (f2 - t2) < (fi - ti));
        if encloses_inner {
            continue;
        }
        push_block_branches(ti, weight, false, &mut spans);
        if fi != ti {
            push_block_branches(fi, weight, true, &mut spans);
            if fi > 0
                && fi - 1 != ti
                && bb_starts[fi - 1] >= bb_starts[ti]
                && preds[pred_off[fi]..pred_off[fi + 1]].contains(&(fi - 1))
            {
                push_block_branches(fi - 1, weight, false, &mut spans);
            }
        }
    }

    if spans.is_empty() {
        return 0;
    }

    // Preserve at least 8-byte function entry alignment (and `req_align` if larger).
    const PHASE_ORDER: [usize; 4] = [0, 16, 8, 24];
    let align_mask = req_align.max(8) - 1;
    let mut best_shift = 0usize;
    let mut best_penalty = u32::MAX;
    for shift in PHASE_ORDER {
        if (shift & align_mask) != 0 {
            continue;
        }
        let mut penalty = 0u32;
        for &(s, e, w) in &spans {
            if ((s + shift) >> 5) != ((e + shift) >> 5) {
                penalty += w;
            }
        }
        if penalty == 0 {
            return shift;
        }
        if penalty < best_penalty {
            best_penalty = penalty;
            best_shift = shift;
        }
    }
    best_shift
}

#[cfg(target_arch = "x86_64")]
fn macro_fused_cmp_test_start(bytes: &[u8], lo: usize, jcc_start: usize) -> usize {
    let with_opt_rex = |op_pos: usize| -> usize {
        if op_pos > lo && (0x40..=0x4f).contains(&bytes[op_pos - 1]) {
            op_pos - 1
        } else {
            op_pos
        }
    };
    // `test r, imm32` (`f7 /0 id`) or `cmp r, imm32` (`81 /7 id`): 6B (+ optional REX).
    if jcc_start >= lo + 6 {
        let op = bytes[jcc_start - 6];
        let modrm = bytes[jcc_start - 5];
        if (op == 0xf7 && (0xc0..=0xc7).contains(&modrm))
            || (op == 0x81 && (0xf8..=0xff).contains(&modrm))
        {
            return with_opt_rex(jcc_start - 6);
        }
    }
    // `cmp eax/rax, imm32` (`3d id`) or `test eax/rax, imm32` (`a9 id`): 5B (+ optional REX).
    if jcc_start >= lo + 5 && matches!(bytes[jcc_start - 5], 0x3d | 0xa9) {
        return with_opt_rex(jcc_start - 5);
    }
    // `cmp r, imm8` (`83 /7 ib`) or `test r8, imm8` (`f6 /0 ib`): 3B (+ optional REX).
    if jcc_start >= lo + 3 {
        let op = bytes[jcc_start - 3];
        let modrm = bytes[jcc_start - 2];
        if (op == 0x83 && (0xf8..=0xff).contains(&modrm))
            || (op == 0xf6 && (0xc0..=0xc7).contains(&modrm))
        {
            return with_opt_rex(jcc_start - 3);
        }
    }
    // `cmp r, r` (`39`/`3b`), `test r, r` (`85`): 2B (+ optional REX), or `cmp/test al, imm8` (`3c`/`a8`).
    if jcc_start >= lo + 2 {
        let op = bytes[jcc_start - 2];
        let b1 = bytes[jcc_start - 1];
        if matches!(op, 0x39 | 0x3b | 0x85) && b1 >= 0xc0 {
            return with_opt_rex(jcc_start - 2);
        }
        if matches!(op, 0x3c | 0xa8) {
            return jcc_start - 2;
        }
    }
    jcc_start
}

#[cfg(all(test, target_arch = "x86_64"))]
#[path = "code_slab_tests.rs"]
mod tests;

