//! Cached flat C ABI [`IrFunction`] storage attached to [`crate::metadata::Function`].
//!
//! Lives in `metadata` so function metadata never depends upward on `exec`; lowering logic
//! in `exec::ir_lower` constructs [`LoweredFunction`] and publishes it into [`CachedIrFunction`].

use core::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use z42_rs::engine::ir::{
    AbiStr, IrAuxSite, IrBlock, IrCallSite, IrException, IrFunction, IrInsn, IrType as AbiIrType,
    IrVCallSite, IR_VERSION,
};

/// Backing buffers for a lowered [`IrFunction`].
pub(crate) struct LoweredFunction {
    pub(crate) name: AbiStr,
    pub(crate) owner_type: AbiStr,
    pub(crate) max_reg: u32,
    pub(crate) param_count: u32,
    pub(crate) method_flags: u32,
    pub(crate) forward_token: u32,
    pub(crate) has_direct_field_reader: u8,
    pub(crate) jit_valid: bool,
    pub(crate) has_unresolved_jit_sites: bool,
    pub(crate) reg_types: Vec<AbiIrType>,
    pub(crate) blocks: Vec<IrBlock>,
    pub(crate) insns: Vec<IrInsn>,
    pub(crate) exceptions: Vec<IrException>,
    pub(crate) call_sites: Vec<IrCallSite>,
    pub(crate) vcall_sites: Vec<IrVCallSite>,
    pub(crate) aux_sites: Vec<IrAuxSite>,
    pub(crate) strs: Vec<AbiStr>,
    pub(crate) call_init_ready_ptr: *const c_void,
    pub(crate) barrier_epoch_ptr: *const c_void,
    pub(crate) symbol_ambiguity_ptr: *const c_void,
    pub(crate) barrier_mode_ptr: *const c_void,
    pub(crate) barrier_promo_ptr: *const c_void,
}

impl LoweredFunction {
    /// Produce the C ABI header borrowing `self` and Core's immutable `Function`.
    pub(crate) fn as_ir(&self) -> IrFunction {
        IrFunction {
            abi_version: IR_VERSION,
            struct_size: core::mem::size_of::<IrFunction>() as u32,
            name: self.name,
            owner_type: self.owner_type,
            max_reg: self.max_reg,
            param_count: self.param_count,
            method_flags: self.method_flags,
            forward_token: self.forward_token,
            has_direct_field_reader: self.has_direct_field_reader,
            _pad: [0; 3],
            reg_types_ptr: self.reg_types.as_ptr(),
            reg_types_len: self.reg_types.len(),
            blocks_ptr: self.blocks.as_ptr(),
            blocks_len: self.blocks.len(),
            insns_ptr: self.insns.as_ptr(),
            insns_len: self.insns.len(),
            exceptions_ptr: self.exceptions.as_ptr(),
            exceptions_len: self.exceptions.len(),
            call_sites_ptr: self.call_sites.as_ptr(),
            call_sites_len: self.call_sites.len(),
            vcall_sites_ptr: self.vcall_sites.as_ptr(),
            vcall_sites_len: self.vcall_sites.len(),
            aux_sites_ptr: self.aux_sites.as_ptr(),
            aux_sites_len: self.aux_sites.len(),
            strs_ptr: self.strs.as_ptr(),
            strs_len: self.strs.len(),
            call_init_ready_ptr: self.call_init_ready_ptr,
            barrier_epoch_ptr: self.barrier_epoch_ptr,
            symbol_ambiguity_ptr: self.symbol_ambiguity_ptr,
            barrier_mode_ptr: self.barrier_mode_ptr,
            barrier_promo_ptr: self.barrier_promo_ptr,
            ir_id: 0,
        }
    }
}

/// Long-lived lowered IR stored inside [`crate::metadata::Function::lowered_ir`] so both
/// baseline (`z42-interp`) and optimizing (`z42-jit`) engines borrow a stable `*const IrFunction`
/// without redundant lowering.
pub(crate) struct CachedIrFunction {
    owner_core_id: u64,
    backing: LoweredFunction,
    ir: IrFunction,
}

// SAFETY: `CachedIrFunction` stores immutable backing slices and pointers into the owning
// immutable `Function` / owning `VmCore`; readers verify `owner_core_id` matches the live VM.
unsafe impl Send for CachedIrFunction {}
unsafe impl Sync for CachedIrFunction {}

impl core::fmt::Debug for CachedIrFunction {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CachedIrFunction")
            .field("owner_core_id", &self.owner_core_id)
            .field("blocks", &self.ir.blocks_len)
            .field("insns", &self.ir.insns_len)
            .finish()
    }
}

static NEXT_IR_ID: AtomicU64 = AtomicU64::new(1);

impl CachedIrFunction {
    pub(crate) fn new(owner_core_id: u64, backing: LoweredFunction) -> Box<Self> {
        let mut ir = backing.as_ir();
        ir.ir_id = NEXT_IR_ID.fetch_add(1, Ordering::Relaxed);
        Box::new(Self {
            owner_core_id,
            backing,
            ir,
        })
    }

    #[inline(always)]
    pub(crate) fn owner_core_id(&self) -> u64 {
        self.owner_core_id
    }

    #[inline(always)]
    pub(crate) fn ir_ptr(&self) -> *const IrFunction {
        &self.ir as *const IrFunction
    }

    #[inline(always)]
    pub(crate) fn ir_id(&self) -> u64 {
        self.ir.ir_id
    }

    /// True when this cached IR belongs to `core_id` and can be handed directly to `z42-jit`.
    #[inline(always)]
    pub(crate) fn is_reusable_for_jit(&self, core_id: u64) -> bool {
        self.owner_core_id == core_id
            && self.backing.jit_valid
            && !self.backing.has_unresolved_jit_sites
    }
}
