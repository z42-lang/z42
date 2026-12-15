//! Synchronous host side of the optional interpreter component. The callback
//! owns its activation, result and panic payload. None cross the C ABI.

/// Return None if the driver exits without delivering a terminal result.
///
/// # Safety
/// The provider must stay loaded throughout the call and invoke the callback
/// synchronously and exclusively with the supplied state until INTERP_STOP.
pub unsafe fn dispatch<T, F>(
    api: &z42_abi::component::InterpreterApi, pc: usize, offset: usize, step: F, slices: bool,
) -> Option<T>
where F: FnMut(usize, usize) -> Result<usize, T> {
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use z42_abi::component::INTERP_STOP;
    struct Activation<F, T> {
        step: F,
        result: Option<std::thread::Result<T>>,
    }
    unsafe extern "C" fn block<F, T, const SLICES: bool>(ptr: *mut std::ffi::c_void, pc: usize, offset: usize) -> usize
    where F: FnMut(usize, usize) -> Result<usize, T> {
        // SAFETY: execute borrows this activation synchronously and exclusively.
        let state = unsafe { &mut *ptr.cast::<Activation<F, T>>() };
        state.result = Some(match catch_unwind(AssertUnwindSafe(|| {
            if SLICES {
                crate::dispatch_slice(pc, offset, &mut state.step)
            } else {
                (state.step)(pc, offset)
            }
        })) {
            Ok(Ok(next)) => return next,
            Ok(Err(result)) => Ok(result),
            Err(panic) => Err(panic),
        });
        INTERP_STOP
    }
    let mut state = Activation { step, result: None };
    // Select once per frame. Keep the normal loop separate from the
    // single-block callback used by old drivers and debugging sessions.
    let callback: z42_abi::component::InterpBlock = if slices {
        block::<F, T, true>
    } else {
        block::<F, T, false>
    };
    // SAFETY: the validated table is leased for this VM. No pointer escapes.
    unsafe { (api.execute)((&mut state as *mut Activation<F, T>).cast(), pc, offset, callback) };
    match state.result {
        Some(Ok(result)) => Some(result),
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use z42_abi::component::{ApiHeader, ComponentInterface, InterpBlock, InterpreterApi};

    #[test]
    fn missing_terminal_callback_is_not_a_successful_return() {
        unsafe extern "C" fn stop(_: *mut std::ffi::c_void, _: usize, _: usize, _: InterpBlock) {}
        let api = InterpreterApi { header: ApiHeader::of::<InterpreterApi>(InterpreterApi::VERSION), execute: stop };
        // SAFETY: the driver does not retain or access any activation pointers.
        let result = unsafe { dispatch::<(), _>(&api, 0, 0, |_, _| unreachable!(), false) };
        assert_eq!(result, None);
    }
}
