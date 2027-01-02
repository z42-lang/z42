//! Compact W^X JIT code slab allocator for Linux, Android, macOS, and Windows.
//!
//! `cranelift-jit`'s built-in memory providers seal an entire OS page on every
//! `finalize_definitions()` call, so lazy per-function compilation wastes one
//! 4 KiB/16 KiB RX page and one `mmap`/`VirtualProtect` TLB shootdown per function.
//!
//! - **Linux / Android**: backs each 64 KiB slab with an anonymous `memfd` mapped
//!   twice (`rw-s` for emitting/relocating, `r-xs` for execution).
//! - **macOS**: allocates each 64 KiB slab with `MAP_JIT` and toggles per-thread
//!   write protection via `pthread_jit_write_protect_np` on Apple Silicon while
//!   other executing threads retain RX permissions.
//! - **Windows**: backs each 64 KiB slab with an anonymous `CreateFileMappingW`
//!   section mapped twice (`FILE_MAP_WRITE` RW view and `FILE_MAP_READ | FILE_MAP_EXECUTE`
//!   RX view).
//!
//! New functions bump-allocate into unused tail bytes without ever changing page
//! protections on live RX pages already executing on other VM threads.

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

#[cfg(target_os = "windows")]
mod win32 {
    use std::ffi::{c_char, c_void};

    pub(super) const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
    pub(super) const PAGE_EXECUTE_READWRITE: u32 = 0x40;
    pub(super) const FILE_MAP_WRITE: u32 = 0x0002;
    pub(super) const FILE_MAP_READ: u32 = 0x0004;
    pub(super) const FILE_MAP_EXECUTE: u32 = 0x0020;

    #[repr(C)]
    pub(super) struct SystemInfo {
        pub _oem_id: u32,
        pub _page_size: u32,
        pub _min_app_addr: *mut c_void,
        pub _max_app_addr: *mut c_void,
        pub _active_processor_mask: usize,
        pub _number_of_processors: u32,
        pub _processor_type: u32,
        pub allocation_granularity: u32,
        pub _processor_level: u16,
        pub _processor_revision: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub(super) fn CreateFileMappingW(
            file: *mut c_void,
            attrs: *const c_void,
            protect: u32,
            max_size_high: u32,
            max_size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        pub(super) fn MapViewOfFile(
            mapping: *mut c_void,
            desired_access: u32,
            file_offset_high: u32,
            file_offset_low: u32,
            bytes_to_map: usize,
        ) -> *mut c_void;
        pub(super) fn UnmapViewOfFile(base_addr: *const c_void) -> i32;
        pub(super) fn CloseHandle(handle: *mut c_void) -> i32;
        pub(super) fn GetSystemInfo(info: *mut SystemInfo);
        pub(super) fn GetCurrentProcess() -> *mut c_void;
        pub(super) fn FlushInstructionCache(
            process: *mut c_void,
            base_addr: *const c_void,
            size: usize,
        ) -> i32;
        pub(super) fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        pub(super) fn GetProcAddress(
            module: *mut c_void,
            proc_name: *const c_char,
        ) -> *const c_void;
    }
}

/// RAII guard toggling per-thread W^X write protection on macOS Apple Silicon (`MAP_JIT`).
/// No-op on all other platforms where the slab exposes a separate writable alias.
pub(crate) struct JitWriteGuard;

impl JitWriteGuard {
    #[inline]
    pub(crate) fn enter() -> Self {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        unsafe {
            libc::pthread_jit_write_protect_np(0);
        }
        Self
    }
}

impl Drop for JitWriteGuard {
    #[inline]
    fn drop(&mut self) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        unsafe {
            libc::pthread_jit_write_protect_np(1);
        }
    }
}

pub(crate) struct DualSlab {
    rw_ptr: *mut u8,
    rx_ptr: *mut u8,
    len: usize,
    pos: usize,
}

// SAFETY: `DualSlab` is exclusively owned by `LazyCompiler` or `Tier0CodePool` (serialized under
// a mutex). The RX view is only ever read/executed after writes to disjoint tail slices complete
// and publish via release/icache sync.
unsafe impl Send for DualSlab {}

impl Drop for DualSlab {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        unsafe {
            libc::munmap(self.rx_ptr.cast::<c_void>(), self.len);
            libc::munmap(self.rw_ptr.cast::<c_void>(), self.len);
        }
        #[cfg(target_os = "macos")]
        unsafe {
            // `MAP_JIT` uses a single virtual mapping (`rw_ptr == rx_ptr`).
            libc::munmap(self.rx_ptr.cast::<c_void>(), self.len);
        }
        #[cfg(target_os = "windows")]
        unsafe {
            win32::UnmapViewOfFile(self.rx_ptr.cast::<c_void>());
            win32::UnmapViewOfFile(self.rw_ptr.cast::<c_void>());
        }
    }
}

impl DualSlab {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn alloc(min_bytes: usize, use_bti: bool) -> Option<Self> {
        Self::alloc_with_default(min_bytes, DEFAULT_SLAB_BYTES, use_bti)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn alloc_with_default(
        min_bytes: usize,
        default_bytes: usize,
        use_bti: bool,
    ) -> Option<Self> {
        let page_size = host_page_size();
        let slab_len = min_bytes
            .max(default_bytes)
            .checked_next_multiple_of(page_size)?;
        let off_len = libc::off_t::try_from(slab_len).ok()?;

        // SAFETY: `c"z42-jit-slab"` is a valid NUL-terminated static string.
        // Android uses raw `SYS_memfd_create` so binaries link against NDK API < 30.
        #[cfg(target_os = "linux")]
        let fd = unsafe { libc::memfd_create(c"z42-jit-slab".as_ptr(), libc::MFD_CLOEXEC) };
        #[cfg(target_os = "android")]
        let fd = unsafe {
            libc::syscall(
                libc::SYS_memfd_create,
                c"z42-jit-slab".as_ptr(),
                libc::MFD_CLOEXEC as libc::c_ulong,
            ) as libc::c_int
        };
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

    #[cfg(target_os = "macos")]
    pub(crate) fn alloc_with_default(
        min_bytes: usize,
        default_bytes: usize,
        use_bti: bool,
    ) -> Option<Self> {
        let _ = use_bti;
        let page_size = host_page_size();
        let slab_len = min_bytes
            .max(default_bytes)
            .checked_next_multiple_of(page_size)?;

        let map = unsafe {
            libc::mmap(
                ptr::null_mut(),
                slab_len,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return None;
        }
        let ptr = map.cast::<u8>();
        Some(Self {
            rw_ptr: ptr,
            rx_ptr: ptr,
            len: slab_len,
            pos: 0,
        })
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn alloc_with_default(
        min_bytes: usize,
        default_bytes: usize,
        use_bti: bool,
    ) -> Option<Self> {
        let _ = use_bti;
        let page_size = host_page_size();
        let slab_len = min_bytes
            .max(default_bytes)
            .checked_next_multiple_of(page_size)?;
        let len_u64 = u64::try_from(slab_len).ok()?;
        let max_size_high = (len_u64 >> 32) as u32;
        let max_size_low = len_u64 as u32;

        let mapping = unsafe {
            win32::CreateFileMappingW(
                win32::INVALID_HANDLE_VALUE,
                ptr::null(),
                win32::PAGE_EXECUTE_READWRITE,
                max_size_high,
                max_size_low,
                ptr::null(),
            )
        };
        if mapping.is_null() {
            return None;
        }

        let rw = unsafe { win32::MapViewOfFile(mapping, win32::FILE_MAP_WRITE, 0, 0, slab_len) };
        if rw.is_null() {
            unsafe { win32::CloseHandle(mapping) };
            return None;
        }

        let rx = unsafe {
            win32::MapViewOfFile(
                mapping,
                win32::FILE_MAP_READ | win32::FILE_MAP_EXECUTE,
                0,
                0,
                slab_len,
            )
        };
        unsafe { win32::CloseHandle(mapping) };
        if rx.is_null() {
            unsafe { win32::UnmapViewOfFile(rw) };
            return None;
        }

        Some(Self {
            rw_ptr: rw.cast::<u8>(),
            rx_ptr: rx.cast::<u8>(),
            len: slab_len,
            pos: 0,
        })
    }

    pub(crate) fn try_reserve(&mut self, size: usize, align: usize) -> Option<(*mut u8, *mut u8)> {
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

#[cfg(not(target_os = "windows"))]
fn host_page_size() -> usize {
    let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(raw).ok().filter(|&n| n > 0).unwrap_or(4096)
}

#[cfg(target_os = "windows")]
fn host_page_size() -> usize {
    let mut info: win32::SystemInfo = unsafe { core::mem::zeroed() };
    unsafe { win32::GetSystemInfo(&mut info) };
    let gran = info.allocation_granularity as usize;
    if gran > 0 { gran } else { DEFAULT_SLAB_BYTES }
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

        let shift = crate::x86_align::choose_x86_jcc_phase(bytes, bb_starts, bb_edges, req_align);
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
        {
            let _write_guard = JitWriteGuard::enter();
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
        }

        if !sync_code_range(rw_raw, rx_raw, total_size + shift) {
            return None;
        }

        let rx_base = unsafe { rx_raw.add(shift) };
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
        #[cfg(not(target_os = "windows"))]
        let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c_name.as_ptr()) };
        #[cfg(target_os = "windows")]
        let sym = unsafe {
            let module = win32::GetModuleHandleW(ptr::null());
            if module.is_null() {
                ptr::null()
            } else {
                win32::GetProcAddress(module, c_name.as_ptr())
            }
        };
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

#[cfg(target_os = "macos")]
pub(crate) fn sync_code_range(_rw_base: *mut u8, rx_base: *mut u8, len: usize) -> bool {
    extern "C" {
        fn sys_icache_invalidate(start: *mut c_void, len: usize);
    }
    unsafe { sys_icache_invalidate(rx_base.cast::<c_void>(), len) };
    core::sync::atomic::fence(Ordering::Release);
    true
}

#[cfg(target_os = "windows")]
pub(crate) fn sync_code_range(_rw_base: *mut u8, rx_base: *mut u8, len: usize) -> bool {
    let ok = unsafe {
        win32::FlushInstructionCache(win32::GetCurrentProcess(), rx_base.cast::<c_void>(), len)
    } != 0;
    core::sync::atomic::fence(Ordering::Release);
    ok
}

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "x86_64"))]
pub(crate) fn sync_code_range(_rw_base: *mut u8, _rx_base: *mut u8, _len: usize) -> bool {
    core::sync::atomic::fence(Ordering::Release);
    true
}

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
pub(crate) fn sync_code_range(rw_base: *mut u8, rx_base: *mut u8, len: usize) -> bool {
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

#[cfg(all(any(target_os = "linux", target_os = "android"), target_arch = "aarch64"))]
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

