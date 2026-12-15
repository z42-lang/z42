//! Shared native entry sequence for normal calls, OSR and recursion.
use super::frame::{Host, JitFrame};

pub type JitFn<H> = unsafe extern "C" fn(*mut JitFrame<'_, H>, *const H) -> u8;

/// Only the host knows its root stack and pending exception representation.
pub trait Activation: Host + Sized {
    type Function;
    type Outcome;
    /// # Safety
    /// The function and register file must remain live and stationary until pop.
    unsafe fn push(&self, func: *const Self::Function, regs: *const Vec<Self::Value>);
    /// # Safety
    /// A matching frame must be at the top of this thread's root stack.
    unsafe fn pop(&self);
    fn is_struct_ref(value: &Self::Value) -> bool;
    fn complete(&self, result: NativeOutcome<Self>) -> Self::Outcome;
}

pub const JIT_STATUS_SUSPEND: u8 = 2;

#[must_use]
pub enum NativeOutcome<H: Host> {
    Returned(Option<H::Value>),
    Suspended,
    Threw,
}

impl<H: Activation> NativeOutcome<H> {
    pub fn store_into(self, regs: &mut [H::Value], dst: u32) -> u8 {
        match self {
            Self::Returned(ret) => regs[dst as usize] = ret.unwrap_or_else(H::null),
            Self::Suspended => {
                if !regs.get(dst as usize).is_some_and(H::is_struct_ref) {
                    regs[dst as usize] = H::null();
                }
            }
            Self::Threw => return 1,
        }
        0
    }

    pub fn into_exec(self, host: &H) -> H::Outcome { host.complete(self) }
}

/// # Safety
/// The executing thread must own this activation. Code must have the exact
/// JitFn ABI for H. Keep code, metadata and the provider lease alive until return.
pub unsafe fn enter_compiled<H: Activation>(
    host: &H, code: *const u8, func: *const H::Function, mut frame: JitFrame<'_, H>,
) -> NativeOutcome<H> {
    // SAFETY: the caller supplies a compatible live entry. Nothing moves the
    // frame or recycles its registers while the root stack points into it.
    let status = unsafe {
        let entry: JitFn<H> = std::mem::transmute(code);
        host.push(func, &frame.regs);
        let status = entry(&mut frame, host);
        host.pop();
        status
    };
    let outcome = match status {
        0 => NativeOutcome::Returned(frame.take_ret()),
        JIT_STATUS_SUSPEND => NativeOutcome::Suspended,
        _ => NativeOutcome::Threw,
    };
    frame.recycle(host);
    outcome
}
