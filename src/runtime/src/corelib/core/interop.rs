//! Off-heap native memory access (`Ptr<T>`, `NativeMarshal`, `NativeMemory`, and
//! compiler-emitted `__native_read_*` / `__native_write_*` primitives) plus
//! `z42.core`-internal checked managed slot access (`ObjectMemory`).

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ptr;

use crate::corelib::core::reflection::{
    instantiation_desc, type_full_name, type_handle_of,
};
use crate::exec::builtin_abi::BuiltinError;
use crate::exec::ops::obj_new::alloc_default;
use crate::object::{
    snapshot_struct_box, store_field_access, FieldAccess, FieldCell, ObjRef, Str, TypeArgs,
    TypeDesc, Value, TAG_BOOL, TAG_CHAR, TAG_F32, TAG_F64, TAG_I16, TAG_I32, TAG_I64, TAG_I8,
    TAG_U16, TAG_U32, TAG_U64, TAG_U8,
};
use crate::vm::VmContext;
use crate::zpkg::ir::{CLASS_FLAG_ABSTRACT, CLASS_FLAG_ENUM, CLASS_FLAG_INTERFACE};

const NATIVE_PTR_SLOT_NAME: &str = "$native_ptr";
const NATIVE_PLANE_SENTINEL: &str = "$NativePlane";
const NATIVE_MEM_HEADER_BYTES: usize = 16;
const NATIVE_MEM_ALIGN: usize = 16;
const NATIVE_MEM_MAGIC: usize = 0x5A34_324E_4D45_4D31_u64 as usize;

#[inline]
fn check_native_addr(base: i64, offset: i64) -> Result<usize, BuiltinError> {
    if base == 0 {
        return Err(BuiltinError::NullReference(
            "cannot dereference null native pointer".into(),
        ));
    }
    Ok((base as usize).wrapping_add(offset as isize as usize))
}

fn require_heap_object<'a>(obj: &'a Value, op: &str) -> Result<&'a ObjRef, BuiltinError> {
    match obj {
        Value::Null => Err(BuiltinError::NullReference(format!(
            "{op}: target object is null"
        ))),
        Value::Object(rc) => Ok(rc),
        _ => Err(BuiltinError::Argument(format!(
            "{op}: target must be a managed class instance"
        ))),
    }
}

fn checked_slot_access(
    rc: &ObjRef,
    slot: i64,
    op: &str,
) -> Result<(usize, FieldAccess), BuiltinError> {
    let o = rc.borrow();
    let idx = usize::try_from(slot).map_err(|_| {
        BuiltinError::ArgumentOutOfRange(format!("{op}: negative slot index {slot}"))
    })?;
    if idx >= o.type_desc.fields.len() {
        return Err(BuiltinError::ArgumentOutOfRange(format!(
            "{op}: slot index {idx} out of range (count {})",
            o.type_desc.fields.len()
        )));
    }
    let name = &o.type_desc.fields[idx].name;
    if name.starts_with('$') {
        return Err(BuiltinError::InvalidOperation(format!(
            "{op}: hidden synthetic slot `{name}` is not accessible via ObjectMemory"
        )));
    }
    let access = o.field_access_of(idx).ok_or_else(|| {
        BuiltinError::InvalidOperation(format!("{op}: slot {idx} has no physical cell"))
    })?;
    Ok((idx, access))
}

fn is_int_tag(tag: u8) -> bool {
    matches!(
        tag,
        TAG_I8 | TAG_U8 | TAG_I16 | TAG_U16 | TAG_I32 | TAG_U32 | TAG_I64 | TAG_U64
    )
}

fn parse_native_plane_size(payload: &str) -> Option<i64> {
    let head = payload.split(';').next()?;
    let size_str = head.split(':').next()?;
    size_str.parse::<i64>().ok()
}

fn class_native_plane_size(ctx: &VmContext, td: &TypeDesc) -> Option<i64> {
    if let Some(sz) = td
        .custom_attributes()
        .iter()
        .find(|a| a.type_name == NATIVE_PLANE_SENTINEL)
        .and_then(|a| parse_native_plane_size(&a.factory_func))
    {
        return Some(sz);
    }
    let mut cur = td.base_name.as_deref().and_then(|b| ctx.loader().resolve_type(b));
    while let Some(c) = cur {
        if let Some(sz) = c
            .custom_attributes()
            .iter()
            .find(|a| a.type_name == NATIVE_PLANE_SENTINEL)
            .and_then(|a| parse_native_plane_size(&a.factory_func))
        {
            return Some(sz);
        }
        cur = c.base_name.as_deref().and_then(|b| ctx.loader().resolve_type(b));
    }
    None
}

fn primitive_byte_size(name: &str) -> Option<i64> {
    Some(match name {
        "sbyte" | "byte" | "bool" | "Std.SByte" | "Std.Byte" | "Std.Boolean" => 1,
        "short" | "ushort" | "Std.Int16" | "Std.UInt16" => 2,
        "int" | "uint" | "float" | "char" | "Std.Int32" | "Std.UInt32" | "Std.Single"
        | "Std.Char" => 4,
        "long" | "ulong" | "nint" | "nuint" | "double" | "Std.Int64" | "Std.UInt64"
        | "Std.IntPtr" | "Std.UIntPtr" | "Std.Double" => 8,
        _ => return None,
    })
}

fn resolve_alloc_type(
    ctx: &VmContext,
    ty: &Value,
) -> Result<(std::sync::Arc<TypeDesc>, TypeArgs), BuiltinError> {
    if matches!(ty, Value::Null) {
        return Err(BuiltinError::ArgumentNull("type".into()));
    }
    let td = instantiation_desc(ctx, ty)
        .or_else(|| type_handle_of(ty))
        .ok_or_else(|| {
            BuiltinError::Argument("ObjectMemory.AllocUninitialized: invalid Type handle".into())
        })?;
    if td.is_struct()
        || (td.class_flags & (CLASS_FLAG_ABSTRACT | CLASS_FLAG_INTERFACE | CLASS_FLAG_ENUM)) != 0
        || crate::zpkg::index::is_scalar_prim_wrapper(&td.name)
        || td.name == crate::zpkg::index::STD_STRING
    {
        return Err(BuiltinError::Argument(format!(
            "ObjectMemory.AllocUninitialized: `{}` is not a concrete reference class",
            td.name
        )));
    }
    let type_args = if !td.type_args().is_empty() {
        td.type_args_handle()
    } else if let Value::Str(full) = type_full_name(ty) {
        let canonical = crate::zpkg::index::type_names::canonical(&full);
        let args = crate::object::type_args_from_name(&canonical);
        TypeArgs::intern(&args)
    } else {
        TypeArgs::empty()
    };
    Ok((td, type_args))
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    // ── ObjectMemory (z42.core internal checked slot access) ─────────────────

    #[builtin(name = "__obj_mem_alloc_uninit")]
    pub(crate) fn obj_mem_alloc_uninit(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
        let (td, type_args) = resolve_alloc_type(ctx, ty)?;
        let obj = alloc_default(ctx, &td, type_args, None);
        if matches!(obj, Value::Null) {
            return Err(BuiltinError::InvalidOperation(format!(
                "ObjectMemory.AllocUninitialized: out of memory allocating `{}`",
                td.name
            )));
        }
        Ok(obj)
    }

    #[builtin(name = "__obj_mem_slot_count", pure)]
    pub(crate) fn obj_mem_slot_count(ctx: &VmContext, ty: &Value) -> Result<i64, BuiltinError> {
        if matches!(ty, Value::Null) {
            return Err(BuiltinError::ArgumentNull("type".into()));
        }
        let td = instantiation_desc(ctx, ty)
            .or_else(|| type_handle_of(ty))
            .ok_or_else(|| BuiltinError::Argument("ObjectMemory.SlotCount: invalid Type".into()))?;
        Ok(td.fields.len() as i64)
    }

    #[builtin(name = "__obj_mem_slot_index", pure)]
    pub(crate) fn obj_mem_slot_index(
        ctx: &VmContext,
        ty: &Value,
        field_name: &Str,
    ) -> Result<i64, BuiltinError> {
        if matches!(ty, Value::Null) {
            return Err(BuiltinError::ArgumentNull("type".into()));
        }
        let name = field_name.as_str();
        if name.starts_with('$') {
            return Ok(-1);
        }
        let td = instantiation_desc(ctx, ty)
            .or_else(|| type_handle_of(ty))
            .ok_or_else(|| BuiltinError::Argument("ObjectMemory.SlotIndex: invalid Type".into()))?;
        Ok(td.field_index.get(name).map_or(-1, |&idx| idx as i64))
    }

    #[builtin(name = "__obj_mem_read_i64")]
    pub(crate) fn obj_mem_read_i64(obj: &Value, slot: i64) -> Result<i64, BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.ReadI64")?;
        let (idx, access) = checked_slot_access(rc, slot, "ObjectMemory.ReadI64")?;
        if access.cell != FieldCell::Prim || !is_int_tag(access.tag) {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.ReadI64: target slot is not an integer scalar".into(),
            ));
        }
        match rc.borrow().field_value(idx) {
            Value::I64(v) => Ok(v),
            other => Err(BuiltinError::Internal(format!(
                "ObjectMemory.ReadI64: unexpected slot value {other:?}"
            ))),
        }
    }

    #[builtin(name = "__obj_mem_read_f64")]
    pub(crate) fn obj_mem_read_f64(obj: &Value, slot: i64) -> Result<f64, BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.ReadF64")?;
        let (idx, access) = checked_slot_access(rc, slot, "ObjectMemory.ReadF64")?;
        if access.cell != FieldCell::Prim || !matches!(access.tag, TAG_F32 | TAG_F64) {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.ReadF64: target slot is not a floating-point scalar".into(),
            ));
        }
        match rc.borrow().field_value(idx) {
            Value::F64(v) => Ok(v),
            other => Err(BuiltinError::Internal(format!(
                "ObjectMemory.ReadF64: unexpected slot value {other:?}"
            ))),
        }
    }

    #[builtin(name = "__obj_mem_read_bool")]
    pub(crate) fn obj_mem_read_bool(obj: &Value, slot: i64) -> Result<bool, BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.ReadBool")?;
        let (idx, access) = checked_slot_access(rc, slot, "ObjectMemory.ReadBool")?;
        if access.cell != FieldCell::Prim || access.tag != TAG_BOOL {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.ReadBool: target slot is not a bool scalar".into(),
            ));
        }
        match rc.borrow().field_value(idx) {
            Value::Bool(v) => Ok(v),
            other => Err(BuiltinError::Internal(format!(
                "ObjectMemory.ReadBool: unexpected slot value {other:?}"
            ))),
        }
    }

    #[builtin(name = "__obj_mem_read_char")]
    pub(crate) fn obj_mem_read_char(obj: &Value, slot: i64) -> Result<char, BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.ReadChar")?;
        let (idx, access) = checked_slot_access(rc, slot, "ObjectMemory.ReadChar")?;
        if access.cell != FieldCell::Prim || access.tag != TAG_CHAR {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.ReadChar: target slot is not a char scalar".into(),
            ));
        }
        match rc.borrow().field_value(idx) {
            Value::Char(v) => Ok(v),
            other => Err(BuiltinError::Internal(format!(
                "ObjectMemory.ReadChar: unexpected slot value {other:?}"
            ))),
        }
    }

    #[builtin(name = "__obj_mem_read_ref")]
    pub(crate) fn obj_mem_read_ref(obj: &Value, slot: i64) -> Result<Value, BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.ReadRef")?;
        let (idx, access) = checked_slot_access(rc, slot, "ObjectMemory.ReadRef")?;
        if !matches!(access.cell, FieldCell::Ref | FieldCell::TypeParam) {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.ReadRef: target slot is not a reference slot".into(),
            ));
        }
        Ok(rc.borrow().field_value(idx))
    }

    #[builtin(name = "__obj_mem_write_i64")]
    pub(crate) fn obj_mem_write_i64(
        ctx: &VmContext,
        obj: &Value,
        slot: i64,
        value: i64,
    ) -> Result<(), BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.WriteI64")?;
        let (_, access) = checked_slot_access(rc, slot, "ObjectMemory.WriteI64")?;
        if access.cell != FieldCell::Prim || !is_int_tag(access.tag) {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.WriteI64: target slot is not an integer scalar".into(),
            ));
        }
        store_field_access(ctx.heap(), rc, access, &Value::I64(value))
            .map_err(|_| BuiltinError::InvalidOperation("ObjectMemory.WriteI64 failed".into()))
    }

    #[builtin(name = "__obj_mem_write_f64")]
    pub(crate) fn obj_mem_write_f64(
        ctx: &VmContext,
        obj: &Value,
        slot: i64,
        value: f64,
    ) -> Result<(), BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.WriteF64")?;
        let (_, access) = checked_slot_access(rc, slot, "ObjectMemory.WriteF64")?;
        if access.cell != FieldCell::Prim || !matches!(access.tag, TAG_F32 | TAG_F64) {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.WriteF64: target slot is not a floating-point scalar".into(),
            ));
        }
        store_field_access(ctx.heap(), rc, access, &Value::F64(value))
            .map_err(|_| BuiltinError::InvalidOperation("ObjectMemory.WriteF64 failed".into()))
    }

    #[builtin(name = "__obj_mem_write_bool")]
    pub(crate) fn obj_mem_write_bool(
        ctx: &VmContext,
        obj: &Value,
        slot: i64,
        value: bool,
    ) -> Result<(), BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.WriteBool")?;
        let (_, access) = checked_slot_access(rc, slot, "ObjectMemory.WriteBool")?;
        if access.cell != FieldCell::Prim || access.tag != TAG_BOOL {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.WriteBool: target slot is not a bool scalar".into(),
            ));
        }
        store_field_access(ctx.heap(), rc, access, &Value::Bool(value))
            .map_err(|_| BuiltinError::InvalidOperation("ObjectMemory.WriteBool failed".into()))
    }

    #[builtin(name = "__obj_mem_write_char")]
    pub(crate) fn obj_mem_write_char(
        ctx: &VmContext,
        obj: &Value,
        slot: i64,
        value: char,
    ) -> Result<(), BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.WriteChar")?;
        let (_, access) = checked_slot_access(rc, slot, "ObjectMemory.WriteChar")?;
        if access.cell != FieldCell::Prim || access.tag != TAG_CHAR {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.WriteChar: target slot is not a char scalar".into(),
            ));
        }
        store_field_access(ctx.heap(), rc, access, &Value::Char(value))
            .map_err(|_| BuiltinError::InvalidOperation("ObjectMemory.WriteChar failed".into()))
    }

    #[builtin(name = "__obj_mem_write_ref")]
    pub(crate) fn obj_mem_write_ref(
        ctx: &VmContext,
        obj: &Value,
        slot: i64,
        value: &Value,
    ) -> Result<(), BuiltinError> {
        let rc = require_heap_object(obj, "ObjectMemory.WriteRef")?;
        let (_, access) = checked_slot_access(rc, slot, "ObjectMemory.WriteRef")?;
        if !matches!(access.cell, FieldCell::Ref | FieldCell::TypeParam) {
            return Err(BuiltinError::InvalidOperation(
                "ObjectMemory.WriteRef: target slot is not a reference slot".into(),
            ));
        }
        store_field_access(ctx.heap(), rc, access, value)
            .map_err(|_| BuiltinError::InvalidCast("ObjectMemory.WriteRef rejected value".into()))
    }

    // ── NativeMarshal ($native_ptr handle & NativeSizeOf) ────────────────────

    #[builtin(name = "__native_marshal_get_handle")]
    pub(crate) fn native_marshal_get_handle(obj: &Value) -> Result<i64, BuiltinError> {
        let rc = require_heap_object(obj, "NativeMarshal.GetHandle")?;
        let o = rc.borrow();
        let slot = *o
            .type_desc
            .field_index
            .get(NATIVE_PTR_SLOT_NAME)
            .ok_or_else(|| {
                BuiltinError::Argument(format!(
                    "NativeMarshal.GetHandle: type `{}` has no extern field plane",
                    o.type_desc.name
                ))
            })?;
        match o.field_value(slot) {
            Value::I64(addr) => Ok(addr),
            _ => Ok(0),
        }
    }

    #[builtin(name = "__native_marshal_set_handle")]
    pub(crate) fn native_marshal_set_handle(
        ctx: &VmContext,
        obj: &Value,
        handle: i64,
    ) -> Result<(), BuiltinError> {
        let rc = require_heap_object(obj, "NativeMarshal.SetHandle")?;
        let access = {
            let o = rc.borrow();
            let slot = *o
                .type_desc
                .field_index
                .get(NATIVE_PTR_SLOT_NAME)
                .ok_or_else(|| {
                    BuiltinError::Argument(format!(
                        "NativeMarshal.SetHandle: type `{}` has no extern field plane",
                        o.type_desc.name
                    ))
                })?;
            o.field_access_of(slot).ok_or_else(|| {
                BuiltinError::Internal("NativeMarshal.SetHandle: missing $native_ptr cell".into())
            })?
        };
        store_field_access(ctx.heap(), rc, access, &Value::I64(handle)).map_err(|_| {
            BuiltinError::Internal("NativeMarshal.SetHandle: store failed".into())
        })
    }

    #[builtin(name = "__native_marshal_has_handle", pure)]
    pub(crate) fn native_marshal_has_handle(obj: &Value) -> bool {
        let Value::Object(rc) = obj else { return false };
        let o = rc.borrow();
        let Some(&slot) = o.type_desc.field_index.get(NATIVE_PTR_SLOT_NAME) else {
            return false;
        };
        matches!(o.field_value(slot), Value::I64(addr) if addr != 0)
    }

    #[builtin(name = "__pin_root")]
    pub(crate) fn pin_root(ctx: &VmContext, obj: &Value) -> i64 {
        if matches!(obj, Value::Null) {
            return 0;
        }
        ctx.heap().pin_persistent_root(*obj).0 as i64
    }

    #[builtin(name = "__pin_addr")]
    pub(crate) fn pin_addr(obj: &Value) -> Result<i64, BuiltinError> {
        match obj {
            Value::Null => Ok(0),
            Value::Array(arr) => {
                let b = arr.borrow();
                if b.len() == 0 {
                    Ok(0)
                } else {
                    Ok(b.raw_data_ptr() as usize as i64)
                }
            }
            Value::Str(s) => Ok(s.as_bytes().as_ptr() as usize as i64),
            _ => Err(BuiltinError::Argument(
                "pinned target must be an array or string".into(),
            )),
        }
    }

    #[builtin(name = "__pin_release")]
    pub(crate) fn pin_release(ctx: &VmContext, handle: i64) {
        if handle != 0 {
            ctx.heap()
                .unpin_root(crate::gc::RootHandle(handle as u64));
        }
    }

    #[builtin(name = "__native_marshal_native_size_of", pure)]
    pub(crate) fn native_marshal_native_size_of(
        ctx: &VmContext,
        ty: &Value,
    ) -> Result<i64, BuiltinError> {
        if matches!(ty, Value::Null) {
            return Err(BuiltinError::ArgumentNull("type".into()));
        }
        if let Value::Str(full) = type_full_name(ty) {
            if let Some(sz) = primitive_byte_size(&full) {
                return Ok(sz);
            }
            if full.starts_with("Std.Runtime.InteropServices.Ptr<") {
                return Ok(8);
            }
        }
        let td = instantiation_desc(ctx, ty)
            .or_else(|| type_handle_of(ty))
            .ok_or_else(|| {
                BuiltinError::Argument(
                    "NativeMarshal.NativeSizeOf: type has no unmanaged or extern layout".into(),
                )
            })?;
        if let Some(sz) = primitive_byte_size(&td.name) {
            return Ok(sz);
        }
        if td.class_flags & CLASS_FLAG_ENUM != 0 {
            return Ok(8);
        }
        if td.is_struct() {
            if let Some(layout) = td.struct_layout_ref() {
                if layout.ref_offsets.is_empty() {
                    return Ok(layout.size as i64);
                }
            }
            return Err(BuiltinError::Argument(format!(
                "NativeMarshal.NativeSizeOf: struct `{}` is not an unmanaged layout",
                td.name
            )));
        }
        if let Some(sz) = class_native_plane_size(ctx, &td) {
            return Ok(sz);
        }
        Err(BuiltinError::Argument(format!(
            "NativeMarshal.NativeSizeOf: class `{}` has no extern field plane",
            td.name
        )))
    }

    // ── NativeMemory (off-heap zeroed allocation) ────────────────────────────

    #[builtin(name = "__native_mem_alloc_zeroed")]
    pub(crate) fn native_mem_alloc_zeroed(byte_count: i64) -> Result<i64, BuiltinError> {
        let count = byte_count as u64 as usize;
        let payload = count.max(1);
        let total = payload.checked_add(NATIVE_MEM_HEADER_BYTES).ok_or_else(|| {
            BuiltinError::Overflow("NativeMemory.AllocZeroed: allocation size overflow".into())
        })?;
        let layout = Layout::from_size_align(total, NATIVE_MEM_ALIGN).map_err(|_| {
            BuiltinError::Overflow("NativeMemory.AllocZeroed: invalid layout".into())
        })?;
        // SAFETY: `total >= NATIVE_MEM_HEADER_BYTES + 1` > 0 and align is power-of-two 16.
        let raw = unsafe { alloc_zeroed(layout) };
        if raw.is_null() {
            return Err(BuiltinError::InvalidOperation(
                "NativeMemory.AllocZeroed: out of off-heap memory".into(),
            ));
        }
        // SAFETY: header occupies the first 16 bytes (`[total, magic]`).
        unsafe {
            ptr::write(raw.cast::<usize>(), total);
            ptr::write(raw.add(std::mem::size_of::<usize>()).cast::<usize>(), NATIVE_MEM_MAGIC);
            Ok(raw.add(NATIVE_MEM_HEADER_BYTES) as usize as i64)
        }
    }

    #[builtin(name = "__native_mem_free")]
    pub(crate) fn native_mem_free(addr: i64) -> Result<(), BuiltinError> {
        if addr == 0 {
            return Ok(());
        }
        let user_ptr = addr as usize as *mut u8;
        // SAFETY: blocks allocated by `native_mem_alloc_zeroed` carry a 16B header immediately prior.
        unsafe {
            let raw = user_ptr.sub(NATIVE_MEM_HEADER_BYTES);
            let total = ptr::read(raw.cast::<usize>());
            let magic = ptr::read(raw.add(std::mem::size_of::<usize>()).cast::<usize>());
            if magic != NATIVE_MEM_MAGIC || total <= NATIVE_MEM_HEADER_BYTES {
                return Err(BuiltinError::Argument(
                    "NativeMemory.Free: invalid or already-freed pointer".into(),
                ));
            }
            ptr::write(raw.add(std::mem::size_of::<usize>()).cast::<usize>(), 0);
            let layout = Layout::from_size_align_unchecked(total, NATIVE_MEM_ALIGN);
            dealloc(raw, layout);
        }
        Ok(())
    }

    #[builtin(name = "__native_mem_clear")]
    pub(crate) fn native_mem_clear(addr: i64, byte_count: i64) -> Result<(), BuiltinError> {
        let count = byte_count as u64 as usize;
        if count == 0 {
            return Ok(());
        }
        let dst = check_native_addr(addr, 0)? as *mut u8;
        // SAFETY: caller supplies a valid off-heap buffer of at least `count` bytes.
        unsafe { ptr::write_bytes(dst, 0, count) };
        Ok(())
    }

    // ── Ptr<T> declaration stubs (lowered inline by CallEmitter at concrete sites) ──

    #[builtin(name = "__ptr_add")]
    pub(crate) fn ptr_add(_this: &Value, _offset: i64) -> Result<Value, BuiltinError> {
        Err(BuiltinError::Internal("unlowered Ptr<T>.Add call".into()))
    }

    #[builtin(name = "__ptr_read")]
    pub(crate) fn ptr_read(_this: &Value) -> Result<Value, BuiltinError> {
        Err(BuiltinError::Internal("unlowered Ptr<T>.Read call".into()))
    }

    #[builtin(name = "__ptr_write")]
    pub(crate) fn ptr_write(_this: &Value, _val: &Value) -> Result<(), BuiltinError> {
        Err(BuiltinError::Internal("unlowered Ptr<T>.Write call".into()))
    }

    // ── IntPtr / UIntPtr primitive interface builtins (seed-compatible) ──
    #[builtin(name = "__intptr_from_i64", pure)]
    pub(crate) fn intptr_from_i64(v: i64) -> Result<i64, BuiltinError> {
        Ok(v)
    }

    #[builtin(name = "__intptr_equals", pure)]
    pub(crate) fn intptr_equals(a: i64, b: i64) -> Result<bool, BuiltinError> {
        Ok(a == b)
    }

    #[builtin(name = "__intptr_hash", pure)]
    pub(crate) fn intptr_hash(a: i64) -> Result<i64, BuiltinError> {
        Ok(((a ^ (a >> 32)) as i32) as i64)
    }

    #[builtin(name = "__intptr_compare", pure)]
    pub(crate) fn intptr_compare(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok(if a < b { -1 } else if a > b { 1 } else { 0 })
    }

    #[builtin(name = "__intptr_add", pure)]
    pub(crate) fn intptr_add(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok(a.wrapping_add(b))
    }

    #[builtin(name = "__intptr_sub", pure)]
    pub(crate) fn intptr_sub(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok(a.wrapping_sub(b))
    }

    #[builtin(name = "__intptr_mul", pure)]
    pub(crate) fn intptr_mul(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok(a.wrapping_mul(b))
    }

    #[builtin(name = "__intptr_div")]
    pub(crate) fn intptr_div(a: i64, b: i64) -> Result<i64, BuiltinError> {
        if b == 0 {
            return Err(BuiltinError::Exception {
                class: "Std.DivideByZeroException",
                message: "Attempted to divide by zero.".into(),
            });
        }
        Ok(a.wrapping_div(b))
    }

    #[builtin(name = "__intptr_rem")]
    pub(crate) fn intptr_rem(a: i64, b: i64) -> Result<i64, BuiltinError> {
        if b == 0 {
            return Err(BuiltinError::Exception {
                class: "Std.DivideByZeroException",
                message: "Attempted to divide by zero.".into(),
            });
        }
        Ok(a.wrapping_rem(b))
    }

    #[builtin(name = "__uintptr_from_u64", pure)]
    pub(crate) fn uintptr_from_u64(v: i64) -> Result<i64, BuiltinError> {
        Ok(v)
    }

    #[builtin(name = "__uintptr_equals", pure)]
    pub(crate) fn uintptr_equals(a: i64, b: i64) -> Result<bool, BuiltinError> {
        Ok(a == b)
    }

    #[builtin(name = "__uintptr_hash", pure)]
    pub(crate) fn uintptr_hash(a: i64) -> Result<i64, BuiltinError> {
        let u = a as u64;
        Ok(((u ^ (u >> 32)) as i32) as i64)
    }

    #[builtin(name = "__uintptr_compare", pure)]
    pub(crate) fn uintptr_compare(a: i64, b: i64) -> Result<i64, BuiltinError> {
        let (x, y) = (a as u64, b as u64);
        Ok(if x < y { -1 } else if x > y { 1 } else { 0 })
    }

    #[builtin(name = "__uintptr_add", pure)]
    pub(crate) fn uintptr_add(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok((a as u64).wrapping_add(b as u64) as i64)
    }

    #[builtin(name = "__uintptr_sub", pure)]
    pub(crate) fn uintptr_sub(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok((a as u64).wrapping_sub(b as u64) as i64)
    }

    #[builtin(name = "__uintptr_mul", pure)]
    pub(crate) fn uintptr_mul(a: i64, b: i64) -> Result<i64, BuiltinError> {
        Ok((a as u64).wrapping_mul(b as u64) as i64)
    }

    #[builtin(name = "__uintptr_div")]
    pub(crate) fn uintptr_div(a: i64, b: i64) -> Result<i64, BuiltinError> {
        let (x, y) = (a as u64, b as u64);
        if y == 0 {
            return Err(BuiltinError::Exception {
                class: "Std.DivideByZeroException",
                message: "Attempted to divide by zero.".into(),
            });
        }
        Ok((x / y) as i64)
    }

    #[builtin(name = "__uintptr_rem")]
    pub(crate) fn uintptr_rem(a: i64, b: i64) -> Result<i64, BuiltinError> {
        let (x, y) = (a as u64, b as u64);
        if y == 0 {
            return Err(BuiltinError::Exception {
                class: "Std.DivideByZeroException",
                message: "Attempted to divide by zero.".into(),
            });
        }
        Ok((x % y) as i64)
    }

    // ── Compiler-emitted off-heap load / store primitives ────────────────────

    #[builtin(name = "__native_read_i8")]
    pub(crate) fn native_read_i8(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const i8;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_u8")]
    pub(crate) fn native_read_u8(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const u8;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_i16")]
    pub(crate) fn native_read_i16(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const i16;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_u16")]
    pub(crate) fn native_read_u16(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const u16;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_i32")]
    pub(crate) fn native_read_i32(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const i32;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_u32")]
    pub(crate) fn native_read_u32(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const u32;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_i64")]
    pub(crate) fn native_read_i64(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const i64;
        Ok(unsafe { ptr::read_unaligned(p) })
    }

    #[builtin(name = "__native_read_u64")]
    pub(crate) fn native_read_u64(base: i64, off: i64) -> Result<i64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const u64;
        Ok(unsafe { ptr::read_unaligned(p) } as i64)
    }

    #[builtin(name = "__native_read_f32")]
    pub(crate) fn native_read_f32(base: i64, off: i64) -> Result<f64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const f32;
        Ok(unsafe { ptr::read_unaligned(p) } as f64)
    }

    #[builtin(name = "__native_read_f64")]
    pub(crate) fn native_read_f64(base: i64, off: i64) -> Result<f64, BuiltinError> {
        let p = check_native_addr(base, off)? as *const f64;
        Ok(unsafe { ptr::read_unaligned(p) })
    }

    #[builtin(name = "__native_read_bool")]
    pub(crate) fn native_read_bool(base: i64, off: i64) -> Result<bool, BuiltinError> {
        let p = check_native_addr(base, off)? as *const u8;
        Ok(unsafe { ptr::read_unaligned(p) } != 0)
    }

    #[builtin(name = "__native_read_char")]
    pub(crate) fn native_read_char(base: i64, off: i64) -> Result<char, BuiltinError> {
        let p = check_native_addr(base, off)? as *const u32;
        let raw = unsafe { ptr::read_unaligned(p) };
        Ok(char::from_u32(raw).unwrap_or('\u{FFFD}'))
    }

    #[builtin(name = "__native_write_i8")]
    pub(crate) fn native_write_i8(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut i8;
        unsafe { ptr::write_unaligned(p, val as i8) };
        Ok(())
    }

    #[builtin(name = "__native_write_u8")]
    pub(crate) fn native_write_u8(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut u8;
        unsafe { ptr::write_unaligned(p, val as u8) };
        Ok(())
    }

    #[builtin(name = "__native_write_i16")]
    pub(crate) fn native_write_i16(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut i16;
        unsafe { ptr::write_unaligned(p, val as i16) };
        Ok(())
    }

    #[builtin(name = "__native_write_u16")]
    pub(crate) fn native_write_u16(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut u16;
        unsafe { ptr::write_unaligned(p, val as u16) };
        Ok(())
    }

    #[builtin(name = "__native_write_i32")]
    pub(crate) fn native_write_i32(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut i32;
        unsafe { ptr::write_unaligned(p, val as i32) };
        Ok(())
    }

    #[builtin(name = "__native_write_u32")]
    pub(crate) fn native_write_u32(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut u32;
        unsafe { ptr::write_unaligned(p, val as u32) };
        Ok(())
    }

    #[builtin(name = "__native_write_i64")]
    pub(crate) fn native_write_i64(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut i64;
        unsafe { ptr::write_unaligned(p, val) };
        Ok(())
    }

    #[builtin(name = "__native_write_u64")]
    pub(crate) fn native_write_u64(base: i64, off: i64, val: i64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut u64;
        unsafe { ptr::write_unaligned(p, val as u64) };
        Ok(())
    }

    #[builtin(name = "__native_write_f32")]
    pub(crate) fn native_write_f32(base: i64, off: i64, val: f64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut f32;
        unsafe { ptr::write_unaligned(p, val as f32) };
        Ok(())
    }

    #[builtin(name = "__native_write_f64")]
    pub(crate) fn native_write_f64(base: i64, off: i64, val: f64) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut f64;
        unsafe { ptr::write_unaligned(p, val) };
        Ok(())
    }

    #[builtin(name = "__native_write_bool")]
    pub(crate) fn native_write_bool(base: i64, off: i64, val: bool) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut u8;
        unsafe { ptr::write_unaligned(p, u8::from(val)) };
        Ok(())
    }

    #[builtin(name = "__native_write_char")]
    pub(crate) fn native_write_char(base: i64, off: i64, val: char) -> Result<(), BuiltinError> {
        let p = check_native_addr(base, off)? as *mut u32;
        unsafe { ptr::write_unaligned(p, val as u32) };
        Ok(())
    }

    #[builtin(name = "__native_read_struct_into")]
    pub(crate) fn native_read_struct_into(
        ctx: &VmContext,
        base: i64,
        off: i64,
        dst: &Value,
        size: i64,
    ) -> Result<(), BuiltinError> {
        let src = check_native_addr(base, off)? as *const u8;
        let len = usize::try_from(size)
            .map_err(|_| BuiltinError::Internal("negative struct size".into()))?;
        let Value::StructRef { idx, frame_id } = dst else {
            return Err(BuiltinError::Internal(
                "__native_read_struct_into: dst must be StructRef".into(),
            ));
        };
        ctx.exec()
            .with_struct_bytes_mut(*idx, *frame_id, |buf| {
                if len > 0 && buf.len() >= len {
                    unsafe { ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), len) };
                }
            })
            .map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    #[builtin(name = "__native_write_struct")]
    pub(crate) fn native_write_struct(
        ctx: &VmContext,
        base: i64,
        off: i64,
        src_val: &Value,
        size: i64,
    ) -> Result<(), BuiltinError> {
        let dst = check_native_addr(base, off)? as *mut u8;
        let len = usize::try_from(size)
            .map_err(|_| BuiltinError::Internal("negative struct size".into()))?;
        if len == 0 {
            return Ok(());
        }
        match src_val {
            Value::StructRef { idx, frame_id } => ctx
                .exec()
                .with_struct_bytes(*idx, *frame_id, |buf| {
                    if buf.len() >= len {
                        unsafe { ptr::copy_nonoverlapping(buf.as_ptr(), dst, len) };
                    }
                })
                .map_err(|e| BuiltinError::Internal(e.to_string())),
            Value::StructRefHeap { idx, frame_id } => {
                let (bytes, _, _, _) = crate::exec::ops::snapshot_struct_view(ctx, *idx, *frame_id)
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                if bytes.len() >= len {
                    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, len) };
                }
                Ok(())
            }
            Value::BoxedStruct(gc) => {
                let (_, bytes, _) = snapshot_struct_box(gc);
                if bytes.len() >= len {
                    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, len) };
                }
                Ok(())
            }
            other => Err(BuiltinError::Internal(format!(
                "__native_write_struct: expected struct value, got {other:?}"
            ))),
        }
    }
}
