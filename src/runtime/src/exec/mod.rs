//! Shared instruction execution semantics.
//!
//! Consumers name the execution contract, not its implementation files:
//! ```
//! use z42::exec::{Engine, Initialization, TierBackend, invoke_mode};
//! let _ = invoke_mode;
//! ```
//! ```compile_fail
//! use z42::exec::engine::Engine;
//! ```
//! ```compile_fail
//! use z42::exec::init::Initialization;
//! ```
//! ```compile_fail
//! fn jit_slot(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.exec().pending_exception;
//! }
//! ```
//! The activation vocabulary is reached through the exec root re-exports:
//! ```
//! use z42::exec::frames::VmFrame;
//! let _ = std::mem::size_of::<*const VmFrame>();
//! ```
//! ```compile_fail
//! use z42::exec::call::frames::VmFrame;
//! ```
//! ```
//! use z42::{exec::{current_tier, TierApi}, vm::VmContext};
//! fn active_tier(ctx: &VmContext) -> Option<&TierApi> { current_tier(ctx) }
//! ```
//! ```compile_fail
//! use z42::exec::EngineRegistry;
//! ```
//! ```compile_fail
//! fn engine_state(ctx: &z42::vm::VmContext) {
//!     let _ = ctx.core().exec();
//! }
//! ```
//! ```compile_fail
//! use z42::{exec::frames::VmFrame, vm::VmContext};
//! fn push(stack_owner: &VmContext, active_vm: &VmContext, frame: VmFrame) {
//!     stack_owner.exec().push_frame(active_vm, frame);
//! }
//! ```
//! ```compile_fail
//! use z42::exec::frame_stack::FrameStack;
//! ```
//! ```compile_fail
//! fn raw_frames(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.exec().call_stack;
//! }
//! ```
//! ```compile_fail
//! use z42::exec::transient_arena::TransientArena;
//! ```
//! ```compile_fail
//! fn raw_transient_values(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.exec().transient_arena;
//! }
//! ```
//! ```compile_fail
//! use z42::exec::ops::object::array::array_new;
//! ```
//! ```compile_fail
//! use z42::exec::ops::object::field::field_get;
//! ```
//! ```compile_fail
//! use z42::exec::builtin_abi::BuiltinDesc;
//! ```
//! ```compile_fail
//! use z42::exec::stack_alloc::StackArena;
//! ```
//! ```compile_fail
//! fn raw_stack_allocations(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.exec().stack_arena;
//! }
//! ```
//! ```compile_fail
//! use z42::exec::struct_arena::StructArena;
//! ```
//! ```compile_fail
//! fn raw_struct_allocations(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.exec().struct_arena;
//! }
//! ```
//! ```compile_fail
//! use z42::exec::reg_pool::RegPool;
//! ```
//! ```compile_fail
//! fn raw_register_pool(ctx: &z42::vm::VmContext) {
//!     let _ = &ctx.exec().reg_pool;
//! }
//! ```
//! ```compile_fail
//! use z42::exec::builtin_abi::error::Raised;
//! ```
//! ```compile_fail
//! use z42::exec::builtin_abi::ParamKind;
//! ```
pub mod exception;
pub mod symbol_resolution;
pub mod stack_guard;
pub mod ops;
#[cfg(feature = "native-interop")]
pub mod native;
#[cfg(feature = "native-interop")]
pub mod active_vm;
#[cfg(feature = "native-interop")]
pub use active_vm::VmGuard;
#[cfg(feature = "native-interop")]
pub(crate) use active_vm::current_vm;
/// Engine-shared activation and call machinery. The stable vocabulary is
/// re-exported at the exec root (frames / stack allocation policy / arguments /
/// outcome / forwarding / builtin ABI and dispatch). The frame stack, register
/// pool, arenas and activation guards are private to execution.
mod call;
pub(crate) use ops::union_frame::{typed::DESCS as UNION_FRAME_DESCS, STORE as UNION_FRAME_STORE};
pub(crate) use call::{invoke_entry, EntryError};
#[cfg(any(test, feature = "jit-test-support"))]
pub(crate) use call::builtin_abi::test_builtins::DESCS as TEST_BUILTIN_DESCS;
pub use call::{
    args, builtin_abi, builtins, forward, frames, indirect_return,
    outcome, stack_alloc, type_param_env,
};
pub mod stack;
pub(crate) mod engine;
pub(crate) use engine::EngineRegistry;
pub use engine::{Engine, JitConfig, OsrState, TierApi, TierBackend, TierTarget,
    invoke, invoke_args, invoke_mode};

mod init;
pub use init::{Initialization, make_type_init_exception};
#[cfg(test)]
pub(crate) use init::{claim as claim_initialization, claim_with as claim_initialization_with};

mod state;
pub(crate) use state::ExecState;

mod thread_state;
pub use thread_state::{ThreadExecState, current_tier, push_frame, refresh_tier};

pub(crate) mod ir_lower;
pub(crate) mod services;

#[cfg(feature = "interp")]
pub(crate) mod async_cont;
#[cfg(feature = "interp")]
pub(crate) mod task_sched;

#[cfg(all(test, feature = "interp", z42_test_facade))]
mod interp_tests;

#[cfg(all(
    test,
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
mod jit_tests;
