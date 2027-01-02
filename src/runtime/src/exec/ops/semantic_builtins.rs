//! Compiler-emitted VM semantic builtins (boxing, interface variance projection,
//! inline/imported struct adapters, value equality/hashing, and async/sync bridges).
//!
//! These intrinsics are emitted directly by the compiler and delegate to `exec::ops`,
//! `tasks::async_cont`, and `object` rather than implementing user-facing stdlib APIs.

use anyhow::Result;

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::ops::{box_struct_blob, OpError};
use crate::object::{Str, Value};
use crate::vm::VmContext;
use crate::zpkg::index::int_wrapper_scalar_spec;

/// Box an integer primitive scalar into a heap `ScriptObject` (`Value::BoxedStruct`).
/// `class` is the FQ wrapper name (or enum FQN); `raw` is the raw `i64`.
pub(crate) fn box_prim_to_heap(ctx: &VmContext, class: &str, raw: i64) -> Result<Value> {
    box_scalar_bits(ctx, class, raw.to_le_bytes())
}

fn box_scalar_bits(ctx: &VmContext, class: &str, bytes: [u8; 8]) -> Result<Value> {
    let td = ctx.loader().try_lookup_type(class).ok_or_else(|| {
        anyhow::anyhow!("__box_prim: unknown prim wrapper type `{class}`")
    })?;
    let is_enum = td.class_flags & crate::zpkg::ir::CLASS_FLAG_ENUM != 0;
    let (width, _signed) = if is_enum {
        (8, true)
    } else {
        int_wrapper_scalar_spec(&td.name).unwrap_or((8, true))
    };
    match ctx.heap().alloc_boxed_prim(td, &bytes[..width]) {
        Value::Object(gc) => Ok(Value::BoxedStruct(gc)),
        other => Ok(other), // Null under strict-OOM refusal
    }
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    /// Construct the runtime reference for a compiler-checked variance conversion.
    #[builtin(name = "__project_interface")]
    pub(crate) fn project_interface(
        ctx: &VmContext,
        value: &Value,
        source: &Value,
        legacy: &Value,
        target: &Value,
    ) -> Result<Value, BuiltinError> {
        match value {
            Value::Null => return Ok(Value::Null),
            Value::StackObject { .. }
            | Value::StackArray { .. }
            | Value::StructRef { .. }
            | Value::StructRefHeap { .. }
            | Value::PinnedView { .. }
            | Value::Ref { .. } => {
                return Err(BuiltinError::Internal(
                    "interface projection requires an owned receiver".into(),
                ));
            }
            _ => {}
        }
        let (Value::Str(source), Value::Str(legacy), Value::Str(target)) = (source, legacy, target)
        else {
            return Err(BuiltinError::Internal(
                "interface projection requires closed interface keys".into(),
            ));
        };
        crate::object::InterfaceRef::project(ctx.heap(), *value, *source, *legacy, *target)
            .map(Value::InterfaceRef)
            .ok_or_else(|| OpError::oom("projected interface reference".into()).into())
    }

    /// Box a primitive scalar into a heap `ScriptObject` with reference identity.
    #[builtin(name = "__box_prim")]
    pub(crate) fn box_prim(
        ctx: &VmContext,
        v: &Value,
        class: &Value,
    ) -> Result<Value, BuiltinError> {
        match v {
            Value::BoxedStruct(_) => Ok(*v),
            Value::Null if cfg!(debug_assertions) => Err(BuiltinError::Internal(format!(
                "__box_prim received Null — 「值类型的存储槽永不含 Value::Null」这条不变式被破。\
                 用户代码不可能合法地走到这里（E0475 / E0476 / E0483 已在编译期堵住），\
                 所以这是 VM 或编译器的缺陷：请查这个值是从哪个槽读出来的（字段 / 数组元素 / \
                 帧槽 / 泛型型参字段），而不是查调用方的 z42 代码。class arg = {class:?}"
            ))),
            Value::Null => Ok(Value::Null),
            Value::I64(raw) => match class {
                Value::Str(c) => super::box_prim_to_heap(ctx, c, *raw)
                    .map_err(|e| BuiltinError::Internal(e.to_string())),
                other => Err(BuiltinError::Internal(format!(
                    "__box_prim: class argument is {other:?}, not a type name"
                ))),
            },
            Value::F64(raw)
                if matches!(class, Value::Str(c) if &**c == crate::zpkg::index::STD_SINGLE) =>
            {
                super::box_scalar_bits(ctx, crate::zpkg::index::STD_SINGLE, raw.to_le_bytes())
                    .map_err(|e| BuiltinError::Internal(e.to_string()))
            }
            other => Err(BuiltinError::Internal(format!(
                "__box_prim: unexpected scalar {other:?} for {class:?}"
            ))),
        }
    }

    /// Box a blob value struct into a shared heap `Value::BoxedStruct`.
    #[builtin(name = "__box_struct")]
    pub(crate) fn box_struct(ctx: &VmContext, v: &Value) -> Result<Value, BuiltinError> {
        match v {
            Value::BoxedStruct(_) => Ok(*v),
            Value::StructRef { idx, frame_id } => {
                crate::exec::ops::box_struct_slot(ctx, *idx, *frame_id)
                    .map_err(|e| BuiltinError::Internal(e.to_string()))
            }
            Value::StructRefHeap { idx, frame_id } => {
                let (bytes, refs, _layout, type_name) =
                    crate::exec::ops::snapshot_struct_view(ctx, *idx, *frame_id)
                        .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                super::box_struct_blob(ctx, &type_name, &bytes, &refs)
                    .map_err(|e| BuiltinError::Internal(e.to_string()))
            }
            other => Ok(*other),
        }
    }

    /// Box an imported struct with the closed identity of this activation.
    #[builtin(name = "__box_imported_struct")]
    pub(crate) fn box_imported_struct(
        ctx: &VmContext,
        value: &Value,
        identity: &Value,
    ) -> Result<Value, BuiltinError> {
        use crate::object::{type_args_from_name, TypeArgs};
        use crate::zpkg::index::type_names::{canonical, erased};

        let map_error = |error: anyhow::Error| BuiltinError::Internal(error.to_string());
        let identity = match identity {
            Value::Str(name) => name.to_string(),
            Value::Object(rc) => {
                let name = rc
                    .type_desc()
                    .field_index
                    .get("__fullName")
                    .copied()
                    .and_then(|i| match rc.borrow().field_value(i) {
                        Value::Str(s) if !s.is_empty() => Some(canonical(&s)),
                        _ => None,
                    });
                name.ok_or_else(|| {
                    BuiltinError::Internal("missing imported struct type identity".into())
                })?
            }
            _ => {
                return Err(BuiltinError::Internal(
                    "missing imported struct type identity".into(),
                ));
            }
        };
        if crate::zpkg::index::type_param_markers::has_markers(&identity) {
            return box_struct(ctx, value);
        }
        let args = type_args_from_name(&identity);
        let (name, bytes, refs) = match value {
            Value::StructRef { idx, frame_id } => {
                ctx.exec().snapshot_struct(*idx, *frame_id).map_err(map_error)?
            }
            Value::StructRefHeap { idx, frame_id } => {
                let (bytes, refs, _, name) =
                    crate::exec::ops::snapshot_struct_view(ctx, *idx, *frame_id)
                        .map_err(map_error)?;
                (name, bytes, refs)
            }
            Value::BoxedStruct(boxed) => crate::object::snapshot_struct_box(boxed),
            _ => {
                return Err(BuiltinError::Internal(
                    "expected a struct value for imported boxing".into(),
                ));
            }
        };
        let descriptor = ctx
            .loader()
            .try_lookup_type(&name)
            .filter(|td| td.is_struct() && erased(&td.name) == erased(&identity))
            .ok_or_else(|| {
                BuiltinError::Internal(format!(
                    "invalid imported struct layout `{name}` for `{identity}`"
                ))
            })?;
        if !descriptor.type_args().is_empty() {
            if canonical(&descriptor.name) != canonical(&identity) {
                return Err(BuiltinError::Internal(format!(
                    "incompatible imported struct identity `{name}` for `{identity}`"
                )));
            }
            return super::box_struct_blob(ctx, &name, &bytes, &refs).map_err(map_error);
        }
        if args.is_empty() || args.len() != descriptor.type_params().len() {
            return Err(BuiltinError::Internal(format!(
                "invalid type arguments for imported struct `{identity}`"
            )));
        }
        crate::object::box_struct_with_args(
            ctx.heap(),
            descriptor,
            &bytes,
            &refs,
            TypeArgs::intern(&args),
        )
        .map_err(map_error)
    }

    /// Adapt an imported value after its exact type identity has been checked.
    #[builtin(name = "__adapt_imported_struct")]
    pub(crate) fn adapt_imported_struct(
        ctx: &VmContext,
        value: &Value,
        layout: &Str,
    ) -> Result<Value, BuiltinError> {
        crate::exec::ops::adapt_imported_struct(ctx, value, &layout.to_string())
            .map_err(|error| BuiltinError::Internal(format!("{error:#}")))
    }

    /// Borrow an inline struct for the current activation's instance call.
    #[builtin(name = "__struct_field_receiver")]
    pub(crate) fn struct_field_receiver(
        ctx: &VmContext,
        owner: &Value,
        root: &Str,
        indices: &Str,
    ) -> Result<Value, BuiltinError> {
        if matches!(owner, Value::Null) {
            return Err(BuiltinError::NullReference(
                "inline struct receiver has a null owner".into(),
            ));
        }
        let path = indices
            .to_string()
            .split('/')
            .map(str::parse::<u16>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| BuiltinError::Internal(format!("invalid inline struct field path: {e}")))?;
        crate::exec::ops::project_inline_struct(ctx, owner, &root.to_string(), &path)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Copy a custom-layout (`CUnion` / `Explicit` / `Size`) struct region preserving raw bytes and references.
    #[builtin(name = "__struct_copy_region")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn struct_copy_region(
        ctx: &VmContext,
        src_base: &Value,
        src_root: &Str,
        src_path: &Str,
        dst_base: &Value,
        dst_root: &Str,
        dst_path: &Str,
        struct_type: &Str,
    ) -> Result<(), BuiltinError> {
        if matches!(src_base, Value::Null) || matches!(dst_base, Value::Null) {
            return Err(BuiltinError::NullReference(
                "__struct_copy_region: null struct owner".into(),
            ));
        }
        crate::exec::ops::copy_struct_region(
            ctx,
            src_base,
            &src_root.to_string(),
            &src_path.to_string(),
            dst_base,
            &dst_root.to_string(),
            &dst_path.to_string(),
            &struct_type.to_string(),
        )
        .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    #[builtin(name = "__value_type_equals")]
    pub(crate) fn value_type_equals(
        ctx: &VmContext,
        this: &Value,
        other: &Value,
    ) -> Result<bool, BuiltinError> {
        crate::exec::ops::value_type_equals(ctx, this, other)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Field hash shared by the base implementation and direct struct calls.
    #[builtin(name = "__struct_hash_code", pure)]
    pub(crate) fn struct_hash_code(ctx: &VmContext, v: &Value) -> Result<i64, BuiltinError> {
        crate::exec::ops::struct_value_hash(ctx, v)
            .map_err(|e| BuiltinError::Internal(e.to_string()))?
            .ok_or_else(|| {
                BuiltinError::Internal(format!(
                    "__struct_hash_code: expected a struct value, got {v:?}"
                ))
            })
    }

    /// Value equality of two struct values in any representation.
    #[builtin(name = "__struct_eq")]
    pub(crate) fn struct_eq(ctx: &VmContext, a: &Value, b: &Value) -> Result<bool, BuiltinError> {
        crate::exec::ops::struct_value_eq(ctx, a, b)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Compare payloads after the compiler proves both operands have the same closed type.
    #[builtin(name = "__struct_eq_same_type")]
    pub(crate) fn struct_eq_same_type(
        ctx: &VmContext,
        a: &Value,
        b: &Value,
    ) -> Result<bool, BuiltinError> {
        crate::exec::ops::same_typed_struct_value_eq(ctx, a, b)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Fast-path synchronous pass-through for `await <async_call>` when the callee
    /// completes without suspending.
    #[builtin(name = "__async_suspend")]
    pub(crate) fn async_suspend(value: &Value) -> Value {
        *value
    }

    /// Synchronous bridge (`sync <async_call>`): returns `%raw` directly on the
    /// synchronous fast path, or drives the pending `Continuation` chain via
    /// `block_on_continuation` when the callee suspended.
    #[builtin(name = "__sync_await", reenters)]
    pub(crate) fn sync_await(ctx: &VmContext, value: &Value) -> Result<Value, BuiltinError> {
        if ctx.exec().has_async_cont() {
            #[cfg(feature = "interp")]
            {
                let module_arc = ctx
                    .core()
                    .runtime()
                    .module
                    .as_ref()
                    .ok_or_else(|| BuiltinError::Internal("__sync_await: VmCore.module is None".into()))?
                    .clone();
                let outcome = crate::tasks::async_cont::block_on_continuation(ctx, module_arc.as_ref())
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                return crate::tasks::async_cont::deliver_sync_await_result(ctx, value, outcome);
            }
            #[cfg(not(feature = "interp"))]
            {
                return Err(BuiltinError::Internal(
                    "__sync_await: async continuation resumption requires baseline engine support"
                        .into(),
                ));
            }
        }
        Ok(*value)
    }

    /// Synchronous bridge (`sync <task_handle>` / `Task.BlockOn(task)`): drives the task
    /// scheduler until `task` reaches a terminal state and unwraps its result or rethrows.
    #[builtin(name = "__sync_task", reenters)]
    pub(crate) fn sync_task(ctx: &VmContext, task: &Value) -> Result<Value, BuiltinError> {
        #[cfg(feature = "interp")]
        {
            let module_arc = ctx
                .core()
                .runtime()
                .module
                .as_ref()
                .ok_or_else(|| BuiltinError::Internal("__sync_task: VmCore.module is None".into()))?
                .clone();
            ctx.core()
                .exec()
                .task_runtime
                .sync_task(ctx, module_arc.as_ref(), task)
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = (ctx, task);
            Err(BuiltinError::Internal(
                "__sync_task: async task driving requires baseline engine support".into(),
            ))
        }
    }

    /// Dereference a `Value::Ref` produced by a `ref`-returning call or `ref` local.
    #[builtin(name = "__ref_load")]
    pub(crate) fn ref_load(ctx: &VmContext, ref_val: &Value) -> Result<Value, BuiltinError> {
        let Value::Ref { idx, frame_id } = ref_val else {
            return Err(BuiltinError::Internal(format!(
                "__ref_load: expected Value::Ref, got {ref_val:?}"
            )));
        };
        let kind = ctx
            .exec()
            .ref_kind(*idx, *frame_id)
            .map_err(|e| BuiltinError::Internal(e.to_string()))?;
        crate::exec::ops::references::deref_ref(&kind, ctx)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Load a value-struct through a `Value::Ref` as either a live writable handle (`live_view`)
    /// or an independent current-frame `StructRef` snapshot (`!live_view`).
    #[builtin(name = "__ref_load_struct")]
    pub(crate) fn ref_load_struct(
        ctx: &VmContext,
        ref_val: &Value,
        layout: &Str,
        live_view: bool,
    ) -> Result<Value, BuiltinError> {
        let Value::Ref { idx, frame_id } = ref_val else {
            return Err(BuiltinError::Internal(format!(
                "__ref_load_struct: expected Value::Ref, got {ref_val:?}"
            )));
        };
        let kind = ctx
            .exec()
            .ref_kind(*idx, *frame_id)
            .map_err(|e| BuiltinError::Internal(e.to_string()))?;
        crate::exec::ops::references::deref_ref_struct(&kind, &layout.to_string(), live_view, ctx)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Store `val` through a `Value::Ref` produced by a `ref`-returning call or `ref` local.
    #[builtin(name = "__ref_store")]
    pub(crate) fn ref_store(
        ctx: &VmContext,
        ref_val: &Value,
        val: &Value,
    ) -> Result<(), BuiltinError> {
        let Value::Ref { idx, frame_id } = ref_val else {
            return Err(BuiltinError::Internal(format!(
                "__ref_store: expected Value::Ref, got {ref_val:?}"
            )));
        };
        let kind = ctx
            .exec()
            .ref_kind(*idx, *frame_id)
            .map_err(|e| BuiltinError::Internal(e.to_string()))?;
        crate::exec::ops::references::store_thru_ref(&kind, *val, ctx)
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    /// Dynamic element read on an `[InlineArray(N)]` struct.
    #[builtin(name = "__inline_array_get")]
    pub(crate) fn inline_array_get(
        ctx: &VmContext,
        base: &Value,
        root: &Str,
        path: &Str,
        index: i64,
    ) -> Result<Value, BuiltinError> {
        crate::exec::ops::inline_array_get(ctx, base, &root.to_string(), &path.to_string(), index)
            .map_err(BuiltinError::from)
    }

    /// Dynamic element write on an `[InlineArray(N)]` struct.
    #[builtin(name = "__inline_array_set")]
    pub(crate) fn inline_array_set(
        ctx: &VmContext,
        base: &Value,
        root: &Str,
        path: &Str,
        index: i64,
        val: &Value,
    ) -> Result<(), BuiltinError> {
        crate::exec::ops::inline_array_set(
            ctx,
            base,
            &root.to_string(),
            &path.to_string(),
            index,
            val,
        )
        .map_err(BuiltinError::from)
    }

    /// Dynamic element address (`Value::Ref`) on an `[InlineArray(N)]` struct.
    #[builtin(name = "__inline_array_addr")]
    pub(crate) fn inline_array_addr(
        ctx: &VmContext,
        base: &Value,
        root: &Str,
        path: &Str,
        index: i64,
    ) -> Result<Value, BuiltinError> {
        crate::exec::ops::inline_array_addr(ctx, base, &root.to_string(), &path.to_string(), index)
            .map_err(BuiltinError::from)
    }

    /// Zero-fill a loop-hoisted packed primitive array in place before each iteration.
    #[builtin(name = "__array_zero")]
    pub(crate) fn array_zero(arr: &Value) -> Result<(), BuiltinError> {
        let Value::Array(arr_ref) = arr else {
            return Err(BuiltinError::Internal(format!(
                "__array_zero: expected heap Value::Array, got {arr:?}"
            )));
        };
        let a = arr_ref.borrow();
        let len = a.len();
        if len == 0 {
            return Ok(());
        }
        a.try_clear_elems(0, len)
            .map(|_| ())
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }
}

#[cfg(test)]
#[path = "semantic_builtins_tests.rs"]
mod tests;
