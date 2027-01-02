//! Shared native execution runtime substrate (`engine`, `services`, `frame`, `ref_args`,
//! `ic`, and 103 monomorphized `extern "C"` runtime helpers) shared by `z42-jit` and
//! `z42-aot` with zero Cranelift dependencies.

pub mod engine;
pub mod frame;
pub mod helpers;
pub mod ic;
pub mod ref_args;
pub mod services;

pub use engine::NativeEngineRuntime;
pub use frame::{
    call_entry, enter_compiled, enter_compiled_resume, frame_recv0, frame_regs, frame_regs_mut,
    FnCodeSlot, FnEntry, JitFrame, NativeOutcome, ResumeEntry, INLINE_JIT_REG_CAP,
    JIT_STATUS_INTERNAL_ERROR, JIT_STATUS_SUSPEND,
};
pub use helpers::{helper_symbols, helper_table, HELPER_COUNT, HELPER_NAMES};
pub use services::ServiceBundle;
