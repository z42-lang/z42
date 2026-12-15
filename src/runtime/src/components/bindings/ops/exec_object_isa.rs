//! Interpreter register adapters for `IsInstance` and `AsCast`.

use crate::object::tokens::TypeKeyCell;
use crate::metadata::Module;
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::Result;

use crate::exec::ops::cast;
use super::super::Frame;

#[inline(never)] // 热循环布局：留在 exec_function_body 之外（见 exec_instr.rs 模块注释）
pub(crate) fn is_instance(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32, obj: u32, class_name: &str,
    key: &TypeKeyCell,
) -> Result<()> {
    let bound = cast::bind_target(ctx, class_name, key, frame.method_type_args, || frame.get(0).ok());
    let matches = cast::is_instance(ctx, module, frame.get(obj)?, class_name, key, bound.as_deref());
    frame.set(dst, Value::Bool(matches));
    Ok(())
}

#[inline(never)] // 热循环布局：留在 exec_function_body 之外（见 exec_instr.rs 模块注释）
pub(crate) fn as_cast(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32, obj: u32, class_name: &str,
    key: &TypeKeyCell,
) -> Result<Option<Value>> {
    let bound = cast::bind_target(ctx, class_name, key, frame.method_type_args, || frame.get(0).ok());
    match cast::as_cast(ctx, module, frame.get(obj)?.clone(), class_name, key, bound.as_deref(),
        || frame.frame_id(ctx.exec())) {
        Ok(value) => {
            frame.set(dst, value);
            Ok(None)
        }
        Err(error) => super::super::raise(ctx, module, error.into()),
    }
}
