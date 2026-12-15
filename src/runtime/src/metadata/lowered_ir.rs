//! Cached flat C ABI [`IrFunction`] storage attached to [`crate::metadata::Function`].
//!
//! Lives in `metadata` so function metadata never depends upward on `exec`; lowering logic
//! in `exec::ir_lower` constructs [`LoweredFunction`] and publishes it into [`CachedIrFunction`].

use core::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use z42_abi::ir::{
    AbiStr, IrBlock, IrException, IrFunction, IrInsn, IrType as AbiIrType, IR_VERSION,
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
    pub(crate) reg_types: Vec<AbiIrType>,
    pub(crate) blocks: Vec<IrBlock>,
    pub(crate) insns: Vec<IrInsn>,
    pub(crate) exceptions: Vec<IrException>,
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
            call_init_ready_ptr: self.call_init_ready_ptr,
            barrier_epoch_ptr: self.barrier_epoch_ptr,
            symbol_ambiguity_ptr: self.symbol_ambiguity_ptr,
            barrier_mode_ptr: self.barrier_mode_ptr,
            barrier_promo_ptr: self.barrier_promo_ptr,
            ir_id: 0,
        }
    }
}

/// Long-lived lowered IR stored inside [`crate::metadata::Function::lowered_ir`] so baseline
/// engines (`z42-interp`) borrow a stable `*const IrFunction` with zero per-call lowering.
pub(crate) struct CachedIrFunction {
    _backing: LoweredFunction,
    ir: IrFunction,
}

// SAFETY: `CachedIrFunction` stores immutable backing slices and pointers into the owning
// immutable `Function` / process-stable Core atomics; it is published once in a `OnceLock`.
unsafe impl Send for CachedIrFunction {}
unsafe impl Sync for CachedIrFunction {}

impl core::fmt::Debug for CachedIrFunction {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CachedIrFunction")
            .field("blocks", &self.ir.blocks_len)
            .field("insns", &self.ir.insns_len)
            .finish()
    }
}

static NEXT_IR_ID: AtomicU64 = AtomicU64::new(1);

impl CachedIrFunction {
    pub(crate) fn new(backing: LoweredFunction) -> Box<Self> {
        let mut ir = backing.as_ir();
        ir.ir_id = NEXT_IR_ID.fetch_add(1, Ordering::Relaxed);
        Box::new(Self {
            _backing: backing,
            ir,
        })
    }

    #[inline(always)]
    pub(crate) fn ir_ptr(&self) -> *const IrFunction {
        &self.ir as *const IrFunction
    }
}
