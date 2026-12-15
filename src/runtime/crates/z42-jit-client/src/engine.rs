//! Host entry policy. A missing entry permits fallback. An error never does.
use z42_engine::{CallArgs, Engine, Host, Outcome};

pub struct JitEngine;

pub trait JitHost: Host {
    type Config;
    type Runtime;
    type Entry;

    fn config(ctx: &Self::Context) -> Result<Self::Config, Self::Error>;
    fn install<'a>(ctx: &'a Self::Context, module: &Self::Module,
        config: Self::Config) -> Result<&'a Self::Runtime, Self::Error>;
    fn resolve<'a>(ctx: &Self::Context, runtime: &'a Self::Runtime,
        func: &Self::Function) -> Option<&'a Self::Entry>;
    fn enter(ctx: &Self::Context, entry: &Self::Entry, args: CallArgs<'_, Self::Value>,
        types: &[Self::TypeArg]) -> Outcome<Self>;
    fn baseline(ctx: &Self::Context, module: &Self::Module, func: &Self::Function,
        args: CallArgs<'_, Self::Value>, types: &[Self::TypeArg]) -> Outcome<Self>;
}

impl<H: JitHost> Engine<H> for JitEngine {
    fn invoke(&self, ctx: &H::Context, module: &H::Module, func: &H::Function,
        args: CallArgs<'_, H::Value>, types: &[H::TypeArg]) -> Outcome<H> {
        invoke_with::<H>(ctx, module, func, args, types, H::config(ctx)?)
    }
}

pub fn invoke_with<H: JitHost>(ctx: &H::Context, module: &H::Module, func: &H::Function,
    args: CallArgs<'_, H::Value>, types: &[H::TypeArg], config: H::Config) -> Outcome<H> {
    let runtime = H::install(ctx, module, config)?;
    match H::resolve(ctx, runtime, func) {
        Some(entry) => H::enter(ctx, entry, args, types),
        None => H::baseline(ctx, module, func, args, types),
    }
}

/// Zero at a primary site means compile now. Zero at the fallback entry means
/// peek only, so a miss cannot advance the same counter twice.
#[inline]
pub fn tier_entry<F, E>(
    target: z42_engine::TierTarget<'_, F>,
    site_threshold: u32,
    fallback_threshold: u32,
    identify: impl FnOnce(&F) -> Option<usize>,
    peek: impl FnOnce(usize) -> Option<E>,
    resolve: impl FnOnce(usize, u32) -> Option<E>,
) -> Option<E> {
    match target {
        z42_engine::TierTarget::Site(id) => resolve(id, site_threshold),
        z42_engine::TierTarget::Existing(func) => {
            let id = identify(func)?;
            if fallback_threshold == 0 { peek(id) } else { resolve(id, fallback_threshold) }
        }
    }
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
    use z42_engine::TierTarget::{Existing, Site};

    #[test]
    fn primary_and_fallback_zero_have_distinct_meanings() {
        let lookup = |target, threshold| {
            tier_entry(target, 0, threshold, |id: &usize| Some(*id),
                |id| Some((id, None)), |id, n| Some((id, Some(n))))
        };
        assert_eq!(lookup(Site(3), 7), Some((3, Some(0))));
        assert_eq!(lookup(Existing(&3), 0), Some((3, None)));
        assert_eq!(lookup(Existing(&3), 7), Some((3, Some(7))));
        assert_eq!(tier_entry(Existing(&3), 1, 1, |_| None, |_| panic!(), |_, _| panic!()), None::<()>);
    }

    #[test]
    fn an_ineligible_loop_never_requests_compilation() {
        assert_eq!(osr_entry(true, || panic!(), |_| panic!()), None::<()>);
        assert_eq!(osr_entry(false, || None, |_| panic!()), None::<()>);
        assert_eq!(osr_entry(false, || Some(4), Some), Some(4));
    }
}
