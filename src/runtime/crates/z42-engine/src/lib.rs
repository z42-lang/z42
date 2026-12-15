//! Static host contracts. Only the component C ABI crosses a library boundary.
#![no_std]
#![forbid(unsafe_code)]

/// Borrowed operands stay rooted in the caller until the callee takes ownership.
#[derive(Clone, Copy)]
pub enum CallArgs<'a, V> {
    Values(&'a [V]),
    Registers { regs: &'a [V], indices: &'a [u32] },
    Receiver { receiver: V, regs: &'a [V], indices: &'a [u32] },
}

/// A host supplies its own VM types without exposing their layout to engines.
pub trait Host {
    type Context;
    type Module;
    type Function;
    type Value: Copy;
    type TypeArg;
    type Outcome;
    type Error;
}

pub type Outcome<H> = Result<<H as Host>::Outcome, <H as Host>::Error>;

pub trait Engine<H: Host>: Send + Sync {
    fn invoke(&self, ctx: &H::Context, module: &H::Module, func: &H::Function,
        args: CallArgs<'_, H::Value>, types: &[H::TypeArg]) -> Outcome<H>;
}

/// Completion delivered to a suspended caller, independent of the producing tier.
pub enum StepInput<V> {
    Value(V),
    Thrown(V),
}

/// A site is the primary call. An existing function may have already been
/// counted by that site before control fell back to the baseline engine.
pub enum TierTarget<'a, F> {
    Site(usize),
    Existing(&'a F),
}
