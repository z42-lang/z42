//! Interpreter register adapters for `IsInstance` and `AsCast`.

use std::borrow::Cow;
use crate::metadata::ids::tokens::TypeKeyCell;
use crate::metadata::Module;
use crate::object::Value;
use crate::components::bridge::VmContext;
use anyhow::Result;

use crate::exec::ops::cast;
use super::super::Frame;

/// A target naming a type parameter of a shared generic body (`o is T`, `o is List<T>`) carries
/// markers; it is substituted from this activation first and tested with a key of its own (the
/// site's cached key belongs to the marker spelling, which names a different type per call).
/// The site's key cell says which kind of target the site has; its spelling is read once.
/// The target borrows the frame's argument list, not the frame: the caller goes on to write it.
fn dynamic_target<'s>(ctx: &VmContext, frame: &Frame<'s>, class_name: &'s str, key: &TypeKeyCell) -> Option<Cow<'s, str>> {
    if !key.is_dynamic(|| crate::zpkg::index::type_param_markers::has_markers(class_name)) {
        return None;
    }
    let this = frame.get(0).ok().cloned();
    let env = crate::exec::type_param_env::TypeParamEnv::new(frame.method_type_args, this.as_ref());
    Some(env.test_target(ctx, class_name))
}

#[inline(never)] // 热循环布局：留在 exec_function_body 之外（见 exec_instr.rs 模块注释）
pub(crate) fn is_instance(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32, obj: u32, class_name: &str,
    key: &TypeKeyCell,
) -> Result<()> {
    let bound = dynamic_target(ctx, frame, class_name, key);
    let matches = cast::is_instance(ctx, module, frame.get(obj)?, class_name, key, bound.as_deref());
    frame.set(dst, Value::Bool(matches));
    Ok(())
}

#[inline(never)] // 热循环布局：留在 exec_function_body 之外（见 exec_instr.rs 模块注释）
pub(crate) fn as_cast(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32, obj: u32, class_name: &str,
    key: &TypeKeyCell,
) -> Result<()> {
    let bound = dynamic_target(ctx, frame, class_name, key);
    let value = cast::as_cast(ctx, module, frame.get(obj)?.clone(), class_name, key, bound.as_deref(),
        || frame.frame_id(ctx))?;
    frame.set(dst, value);
    Ok(())
}
