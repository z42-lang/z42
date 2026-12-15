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

/// Compiled code and its source function are borrowed from the same VM.
/// Neither pointer is dereferenced until the caller supplies a live activation.
pub struct FnEntry<F, I> {
    pub ptr: *const u8,
    pub max_reg: usize,
    pub func: *const F,
    pub owner_init: I,
    pub forward: Option<u32>,
}

impl<F, I: Clone> Clone for FnEntry<F, I> {
    fn clone(&self) -> Self {
        Self { ptr: self.ptr, max_reg: self.max_reg, func: self.func,
            owner_init: self.owner_init.clone(), forward: self.forward }
    }
}

// Only immutable function metadata and code addresses are shared. Calls are
// unsafe and require the owning VM to keep both allocations alive.
unsafe impl<F: Sync, I: Send> Send for FnEntry<F, I> {}
unsafe impl<F: Sync, I: Sync> Sync for FnEntry<F, I> {}

impl<F, I> FnEntry<F, I> {
    /// # Safety
    /// The entry must belong to the active VM and implement its JitFn ABI.
    #[inline]
    pub unsafe fn invoke<H: Activation<Function = F>>(
        &self, host: &H, pool: &H::Pool, args: H::Arguments<'_>, types: &[String],
        on_entry: impl FnOnce(),
    ) -> anyhow::Result<H::Outcome> {
        let mut frame = JitFrame::<H>::prepare(pool, self.max_reg, args)?;
        frame.method_type_args = types;
        on_entry();
        Ok(unsafe { call_entry(host, self, frame) }.into_exec(host))
    }

    /// Preserve the suspended frame's arena identity and generic bindings.
    /// The interpreter retains its own registered roots until this call returns.
    ///
    /// # Safety
    /// The entry must implement the OSR ABI for this exact function and header.
    pub unsafe fn resume<H: Activation<Function = F>>(
        &self, host: &H, regs: &[H::Value], frame_id: u32, types: &[String],
    ) -> NativeOutcome<H> {
        let mut frame = JitFrame::from_interp_regs(host, regs, self.max_reg);
        frame.frame_id = frame_id;
        frame.method_type_args = types;
        unsafe { call_entry(host, self, frame) }
    }
}

/// # Safety
/// The code lease, metadata and frame must satisfy `enter_compiled`.
#[inline]
pub unsafe fn call_entry<H: Activation, I>(
    host: &H, entry: &FnEntry<H::Function, I>, frame: JitFrame<'_, H>,
) -> NativeOutcome<H> {
    unsafe { enter_compiled(host, entry.ptr, entry.func, frame) }
}
