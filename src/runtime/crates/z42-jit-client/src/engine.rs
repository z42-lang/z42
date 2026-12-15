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
