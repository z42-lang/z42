//! Host entry policy. A missing entry permits fallback. An error never does.
pub struct JitEngine;

impl JitEngine {
    /// The caller keeps the runtime lease, roots and borrowed arguments alive.
    #[inline]
    pub fn invoke_with<R, T, V, E>(
        &self,
        install: impl FnOnce() -> Result<R, E>,
        resolve: impl FnOnce(R) -> Option<T>,
        enter: impl FnOnce(T) -> Result<V, E>,
        baseline: impl FnOnce() -> Result<V, E>,
    ) -> Result<V, E> {
        match resolve(install()?) {
            Some(entry) => enter(entry),
            None => baseline(),
        }
    }
}

/// A primary call site already counted this call. With fallback tiering
/// disabled, inspect the published entry without counting or compiling.
#[inline]
pub fn existing_entry<E>(
    threshold: u32,
    identify: impl FnOnce() -> Option<usize>,
    peek: impl FnOnce(usize) -> Option<E>,
    resolve: impl FnOnce(usize, u32) -> Option<E>,
) -> Option<E> {
    let id = identify()?;
    if threshold == 0 { peek(id) } else { resolve(id, threshold) }
}

/// A native continuation cannot perform the baseline frame's pending copy-out.
/// Reject it before any lookup or compilation, even when the loop is already hot.
#[inline]
pub fn osr_entry<E>(
    has_ref_writebacks: bool,
    identify: impl FnOnce() -> Option<usize>,
    resolve: impl FnOnce(usize) -> Option<E>,
) -> Option<E> {
    if has_ref_writebacks { return None; }
    resolve(identify()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_only_runs_on_a_missing_entry() {
        let call = |install, entry, native| JitEngine.invoke_with(
            || install, |()| entry, |()| native, || Ok(42),
        );
        assert_eq!(call(Ok(()), None, Ok(7)), Ok(42));
        assert_eq!(call(Ok(()), Some(()), Ok(7)), Ok(7));
        assert_eq!(call(Ok(()), Some(()), Err("native")), Err("native"));
        assert_eq!(call(Err("install"), None, Ok(7)), Err("install"));
    }

    #[test]
    fn fallback_peeks_without_recounting_unless_configured() {
        let lookup = |threshold| existing_entry(threshold, || Some(3),
            |id| Some((id, None)), |id, n| Some((id, Some(n))));
        assert_eq!(lookup(0), Some((3, None)));
        assert_eq!(lookup(7), Some((3, Some(7))));
        assert_eq!(existing_entry(1, || None, |_| panic!(), |_, _| panic!()), None::<()>);
    }

    #[test]
    fn an_ineligible_loop_never_requests_compilation() {
        assert_eq!(osr_entry(true, || panic!(), |_| panic!()), None::<()>);
        assert_eq!(osr_entry(false, || None, |_| panic!()), None::<()>);
        assert_eq!(osr_entry(false, || Some(4), Some), Some(4));
    }
}

/// Borrowed module metadata. Function order is the module-local slot order.
/// Type lookup is local only. Loading another package is a separate VM service.
pub trait JitVm {
    type Function;
    type Type;
    fn functions(&self) -> &[Self::Function];
    fn string_pool(&self) -> &[String];
    fn module_name(&self) -> &str;
    fn type_lookup(&self, class_name: &str) -> Option<&Self::Type>;
}
