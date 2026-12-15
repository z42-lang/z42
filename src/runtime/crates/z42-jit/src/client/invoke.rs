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

/// Host operations called by the native builtin and qualified module entries.
/// A failure already owns the VM's pending exception and returns its status.
pub trait NativeCalls: Host + Sized {
    const UNRESOLVED: u32;
    fn builtin(&self, id: u32, name: &str, regs: &[Self::Value], args: &[u32])
        -> Result<Option<Self::Value>, u8>;
    fn native_module(&self, provider: &str, name: &str, regs: &[Self::Value], args: &[u32])
        -> Result<Option<Self::Value>, u8>;
    fn capture_pending(&self, frame: &mut JitFrame<'_, Self>, dst: u32, name: &str, args: &[u32])
        -> Option<u8>;
}

#[inline]
fn commit<V>(regs: &mut [V], dst: u32, result: Result<Option<V>, u8>) -> u8 {
    match result {
        Ok(Some(value)) => { regs[dst as usize] = value; 0 }
        Ok(None) => 0,
        Err(status) => status,
    }
}

#[inline]
fn builtin_name(bytes: &[u8], unresolved: bool) -> &str {
    if unresolved { std::str::from_utf8(bytes).unwrap_or("<invalid>") } else { "" }
}

/// # Safety
/// The caller owns the live frame exclusively and retains the VM, name and
/// argument spans throughout this call, including any reentrant VM work.
#[inline(always)]
pub unsafe fn jit_builtin<H: NativeCalls>(
    frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32, id: u32,
    name_ptr: *const u8, name_len: usize, args_ptr: *const u32, argc: usize,
) -> u8 {
    // SAFETY: generated code passes a live activation and retained IR spans.
    let (frame, host, bytes, args) = unsafe {
        (&mut *frame, &*ctx, std::slice::from_raw_parts(name_ptr, name_len),
         std::slice::from_raw_parts(args_ptr, argc))
    };
    // Check only the two suspension sites. A resolved ordinary builtin needs
    // neither UTF-8 validation nor a lookup of the pending continuation.
    if bytes == b"__async_suspend" {
        if let Some(status) = host.capture_pending(frame, dst, "__async_suspend", args) {
            return status;
        }
    }
    let result = host.builtin(id, builtin_name(bytes, id == H::UNRESOLVED), &frame.regs, args);
    if matches!(result, Ok(Some(_))) && bytes == b"__await_task" {
        if let Some(status) = host.capture_pending(frame, dst, "__await_task", args) {
            return status;
        }
    }
    commit(&mut frame.regs, dst, result)
}

/// # Safety
/// As for `jit_builtin`. Both text spans come from retained UTF-8 strings.
#[inline(always)]
pub unsafe fn jit_native_module<H: NativeCalls>(
    frame: *mut JitFrame<'_, H>, ctx: *const H, dst: u32,
    module_ptr: *const u8, module_len: usize, name_ptr: *const u8, name_len: usize,
    args_ptr: *const u32, argc: usize,
) -> u8 {
    // SAFETY: the compiler retains both Rust strings and the register indices.
    let (frame, host, provider, name, args) = unsafe {
        (&mut *frame, &*ctx,
         std::str::from_utf8_unchecked(std::slice::from_raw_parts(module_ptr, module_len)),
         std::str::from_utf8_unchecked(std::slice::from_raw_parts(name_ptr, name_len)),
         std::slice::from_raw_parts(args_ptr, argc))
    };
    let result = host.native_module(provider, name, &frame.regs, args);
    commit(&mut frame.regs, dst, result)
}

#[test]
fn only_unresolved_sites_need_a_name() {
    assert_eq!(builtin_name(b"\xff", false), "");
    assert_eq!(builtin_name(b"\xff", true), "<invalid>");
    assert_eq!(builtin_name(b"extension", true), "extension");
}

#[test]
fn void_and_failed_calls_never_write_the_destination() {
    let mut regs = [17];
    assert_eq!(commit(&mut regs, u32::MAX, Ok(None)), 0);
    assert_eq!(commit(&mut regs, 0, Err(1)), 1);
    assert_eq!(regs, [17]);
    assert_eq!(commit(&mut regs, 0, Ok(Some(42))), 0);
    assert_eq!(regs, [42]);
}
