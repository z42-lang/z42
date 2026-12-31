//! Type object allocation, weak publication and initialization boundaries.
use super::*;
use std::borrow::Cow;

pub(super) fn finish_type_initialization(ctx: &VmContext) {
    if !ctx.loader().type_load_drain_is_noop(&[]) {
        ctx.loader().drain_pending_type_loads();
    }
}

pub(super) enum TypeProjection<'a> {
    Plain(&'a str),
    Array {
        element: Value,
        element_name: Option<&'a str>,
    },
    Generic {
        base: String,
        arguments: Vec<Value>,
    },
}

impl TypeProjection<'_> {
    fn related_types(&self) -> &[Value] {
        match self {
            Self::Plain(_) => &[],
            Self::Array { element, .. } => std::slice::from_ref(element),
            Self::Generic { arguments, .. } => arguments,
        }
    }

    fn populate(self, ctx: &VmContext, type_td: &TypeDesc, slots: &mut [Value]) {
        // Display names are not part of the cache key. Read related Type
        // objects only on a miss, before moving arguments into the GC array.
        let (simple, full) = match self {
            Self::Plain(full) => (type_simple_name(full), full.to_owned()),
            Self::Array { element, element_name } => {
                if let Some(&i) = type_td.field_index.get("__elementType") {
                    slots[i] = element;
                }
                match element_name {
                    None => ("Array".to_owned(), well_known_names::STD_ARRAY.to_owned()),
                    Some(fallback) => {
                        let array_name = |field| match read_obj_slot(&element, field) {
                            Value::Str(s) => format!("{s}[]"),
                            _ => format!("{fallback}[]"),
                        };
                        (array_name("Name"), array_name("__fullName"))
                    }
                }
            }
            Self::Generic { mut base, arguments } => {
                let simple = type_simple_name(&base);
                base.push('<');
                for (index, argument) in arguments.iter().enumerate() {
                    if index != 0 {
                        base.push(',');
                    }
                    if let Value::Str(name) = type_full_name(argument) {
                        base.push_str(&name);
                    }
                }
                base.push('>');
                if let Some(&i) = type_td.field_index.get("__typeArgs") {
                    slots[i] = ctx.heap().alloc_array(arguments);
                }
                (simple, base)
            }
        };
        // align-type-memberinfo-hierarchy: `Name` is inherited from
        // `Std.Reflection.MemberInfo` (Type's base) — populate that slot so
        // `typeof(C).Name` / `(MemberInfo)typeof(C)).Name` resolve via the
        // shared base field (same as FieldInfo/MethodInfo).
        if let Some(&i) = type_td.field_index.get("Name") {
            slots[i] = Value::Str(simple.into());
        }
        if let Some(&i) = type_td.field_index.get("__fullName") {
            slots[i] = Value::Str(full.into());
        }
    }
}

/// Allocate the managed Type layout and attach its stable native identity.
pub(super) fn build_type(
    ctx: &VmContext,
    native: NativeData,
    projection: TypeProjection<'_>,
) -> Value {
    let related = projection.related_types();
    let _initialization_roots = if !ctx.loader().type_load_drain_is_noop(&[]) {
        let mut roots = ProjectionRoots::new(ctx);
        for argument in related {
            roots.pin(*argument);
        }
        ctx.loader().drain_pending_type_loads();
        Some(roots)
    } else {
        None
    };
    let cache_key = match &native {
        NativeData::TypeHandle(handle) => Some(Cow::Owned(handle.key())),
        NativeData::TypeShape(shape) => Some(Cow::Borrowed(&shape.key)),
        _ => None,
    };
    if let Some(key) = &cache_key {
        if let Some(value) = ctx.core().runtime().reflection_types.get(ctx.heap(), key, related) {
            return value;
        }
    }
    // Only publication needs owned identities. Capture them before populate consumes the projection.
    let cache_key = cache_key.map(Cow::into_owned);
    let mut arguments = Vec::with_capacity(related.len());
    arguments.extend(crate::metadata::reflection::projection_objects(related));
    let type_td = match related.first() {
        // Reuse the Type descriptor without a lazy lookup while fresh
        // reflection objects are held in native locals.
        Some(Value::Object(rc)) if rc.type_desc().name == well_known_names::STD_TYPE => {
            Some(rc.clone_type_desc())
        }
        _ => ctx.loader().try_lookup_type(well_known_names::STD_TYPE),
    };
    let value = match type_td {
        Some(type_td) => {
            let mut slots = vec![Value::Null; type_td.fields.len()];
            if let (Some(&slot), Some(key)) = (type_td.field_index.get("__handle"), &cache_key) {
                slots[slot] = Value::I64(intern_member(ctx, MemberKey::Type(key.clone())));
            }
            let is_array = matches!(projection, TypeProjection::Array { .. });
            if let Some(&i) = type_td.field_index.get("IsArray") {
                slots[i] = Value::Bool(is_array);
            }
            projection.populate(ctx, &type_td, &mut slots);
            if let Some(&i) = type_td.field_index.get("$native_ptr") {
                let def_td = if is_array {
                    None
                } else {
                    match &native {
                        NativeData::TypeHandle(h) => h.resolve(),
                        NativeData::TypeShape(s) => s.definition.as_ref().and_then(ReflectedTypeHandle::resolve),
                        _ => None,
                    }
                };
                let native_ptr = def_td
                    .as_deref()
                    .and_then(|td| ctx.loader().find_type_meta_ptr(td.assembly_id(), &td.name))
                    .map_or(0i64, |p| p as usize as i64);
                slots[i] = Value::I64(native_ptr);
                if let Some(&b) = type_td.field_index.get("_hasNativeMeta") {
                    slots[b] = Value::Bool(native_ptr != 0);
                }
            }
            ctx.heap().alloc_object(type_td, slots, native)
        }
        // z42.core not loaded — return a bare null Type (degraded). Reflection
        // is meaningless without z42.core, so this path is effectively dead.
        None => Value::Null,
    };
    match cache_key {
        Some(key) => ctx
            .core()
            .runtime()
            .reflection_types
            .publish(ctx.heap(), key, arguments, value),
        _ => value,
    }
}
