use crate::exec::ops::OpError;
use super::*;
use anyhow::ensure;
use crate::object::named_struct_layout;

/// `__property_get_value(prop: PropertyInfo, target: object) -> object`.
/// Reflectively invokes the property's getter. A write-only property raises a
/// catchable exception.
pub(crate) fn property_get_value(ctx: &VmContext, pi: &Value, target: &Value) -> Result<Value, BuiltinError> {
    with_accessor(ctx, pi, true, &[*target], false)
}

/// `__property_set_value(prop: PropertyInfo, target: object, value: object)`.
/// Reflectively invokes the property's setter. A read-only property raises a
/// catchable exception.
pub(crate) fn property_set_value(ctx: &VmContext, pi: &Value, target: &Value, value: &Value) -> Result<(), BuiltinError> {
    with_accessor(ctx, pi, false, &[*target, *value], true).map(|_| ())
}

/// `__property_get_value_indexed(prop, target, index: object[]) -> object` — the
/// indexer arm of `GetValue`: invoke `get_Item(idx..)` with the index arguments
/// appended after the receiver, mirroring `__property_get_value`.
pub(crate) fn property_get_value_indexed(ctx: &VmContext, pi: &Value, target: &Value, index: &Value) -> Result<Value, BuiltinError> {
    let mut args = vec![target.clone()];
    if let Value::Array(a) = index {
        for e in a.borrow().iter_boxed() {
            args.push(unbox_reflective_arg(e));
        }
    }
    with_accessor(ctx, pi, true, &args, false)
}

/// `__property_set_value_indexed(prop, target, index: object[], value: object)` —
/// the indexer arm of `SetValue`: invoke `set_Item(idx.., value)`. The plain arm
/// keeps its boxed-struct value coercion (invoke_property_setter); the indexed
/// arm passes arguments through verbatim.
pub(crate) fn property_set_value_indexed(ctx: &VmContext, pi: &Value, target: &Value, index: &Value, value: &Value) -> Result<(), BuiltinError> {
    let mut args = vec![target.clone()];
    if let Value::Array(a) = index {
        for e in a.borrow().iter_boxed() {
            args.push(unbox_reflective_arg(e));
        }
    }
    args.push(unbox_reflective_arg(value.clone()));
    with_accessor(ctx, pi, false, &args, false).map(|_| ())
}

fn with_accessor(
    ctx: &VmContext, property: &Value, getter: bool, args: &[Value], plain_setter: bool,
) -> Result<Value, BuiltinError> {
    let (assembly, declaration) = property_accessor(ctx, property, getter).ok_or_else(|| {
        BuiltinError::from_exception(anyhow::anyhow!(if getter {
            "PropertyInfo.GetValue: property has no getter (write-only)"
        } else {
            "PropertyInfo.SetValue: property has no setter (read-only)"
        }))
    })?;
    if ctx.loader().assembly_is_collectible(assembly) {
        if plain_setter {
            return collectible::call(ctx, property, assembly, &declaration, &[args[0], unbox_reflective_arg(args[1])], false);
        }
        return collectible::call(ctx, property, assembly, &declaration, args, false);
    }
    let call = |function: &Function| {
        if plain_setter {
            invoke_property_setter(ctx, function, args[0], args[1]).map(|_| Value::Null)
        } else {
            invoke_function(ctx, function, args, &[])
        }
    };
    if let MethodDeclarationKey::Function(id) = declaration {
        let function = ctx.funcs().get(id).ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("invalid property accessor handle")))?;
        return call(function);
    }
    let name = declaration_name(ctx, &declaration, assembly)
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("missing property accessor declaration")))?;
    let function = ctx.loader().resolve_function(&name)
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("reflective invoke: function `{name}` not found")))?;
    call(function.as_ref())
}

fn check_field_receiver(ctx: &VmContext, fi: &Value, target: &Value) -> anyhow::Result<()> {
    if !ctx.loader().assembly_is_collectible(member_assembly_of(fi)) { return Ok(()); }
    let members = &ctx.core().runtime().reflection_members;
    let Some(key) = members.get(member_handle_of(fi)) else { bail!("missing private field") };
    let (MemberKey::Field { owner, is_static: false, .. }, Value::Object(obj)) = (key.as_ref(), target)
        else { bail!("expected private instance field and receiver") };
    ensure!(reflected_owner_desc(ctx, fi, owner).is_some_and(|td| std::ptr::eq(&*td, obj.type_desc())),
        "field and receiver belong to different declarations");
    Ok(())
}

/// `__field_get_value(field: FieldInfo, target: object) -> object` — read an
/// instance field's value straight off the target object's slot (by the field's
/// `Name` → the object's own `field_index`). Unlike `PropertyInfo.GetValue`
/// there is no accessor: a field IS a slot. Powers reflective (de)serialization.
pub(crate) fn field_get_value(ctx: &VmContext, fi: &Value, target: &Value) -> anyhow::Result<Value> {
    check_field_receiver(ctx, fi, target)?;
    let fi = fi.clone();
    let target = target.clone();
    let name = match read_obj_slot(&fi, "Name") {
        Value::Str(s) => s.to_string(),
        _ => bail!("FieldInfo.GetValue: receiver is not a FieldInfo"),
    };
    match &target {
        // add-boxed-struct-identity (P4b): reflect a value struct's own fields off its
        // shared box object — the field data lives byte-packed in `struct_bytes` +
        // reference-leaf side-table `struct_refs`, not in `slots`.
        Value::BoxedStruct(gc) => crate::exec::ops::boxed_struct_field_get(ctx, gc, &name),
        Value::Object(rc) => {
            // add-object-inline-struct-reflection (P4b-B): an inline value-struct field
            // (`class C { Point pt; }`) has a dead placeholder slot — its bytes live in the
            // object's `struct_bytes`/`struct_refs`. Read those before the plain-slot path.
            if let Some(v) = object_inline_struct_field_get(ctx, rc, &name)? {
                return Ok(v);
            }
            match rc.type_desc().field_index.get(&name).copied() {
                Some(i) => Ok(rc.borrow().field_value(i)),
                None => bail!("FieldInfo.GetValue: field `{name}` not present on target instance"),
            }
        }
        _ => bail!("FieldInfo.GetValue: target is not an object instance"),
    }
}

/// add-object-inline-struct-reflection (P4b-B): read an inline value-struct field off a heap
/// object (`class C { Point pt; }`). The field's slot is a dead `Null` placeholder (P3b); the
/// real value is byte-packed in the object's `struct_bytes` + `struct_refs` at an
/// object-relative offset recovered by replicating the **class** inline layout
/// (`named_struct_layout::compute_class_inline`, validated against the delivered `inline_layout`).
/// Returns `Ok(None)` when `name` is not an inline struct field → caller reads the plain slot.
pub(super) fn object_inline_struct_field_get(
    ctx: &VmContext, rc: &crate::object::ObjRef, name: &str,
) -> Result<Option<Value>> {
    if let Some(&slot) = rc.type_desc().field_index.get(name) {
        if rc.borrow().field_access_of(slot).is_some_and(|access| {
            access.cell == crate::object::FieldCell::Struct && access.width == 0
        }) {
            return crate::exec::ops::load_named(ctx, rc, name)
                .map(Some).map_err(OpError::into_anyhow);
        }
    }
    let class_name = rc.type_desc().name.to_string();
    let resolve = |n: &str| ctx.loader().resolve_type(n);
    // `struct_field_fq` returns the field type's **fully-qualified** struct name (or
    // `None` for a primitive / reference field → ordinary slot path).
    let struct_type = match named_struct_layout::struct_field_fq(&resolve, &class_name, name) {
        Some(fq) => fq,
        None => return Ok(None),
    };
    if crate::object::value::is_storage_name(&struct_type) {
        bail!("FieldInfo.GetValue: union field reflection requires runtime type metadata");
    }
    // unify-object-byte-layout (PR-2): the struct field's blob lives in the object's
    // `bytes` at its composed offset (`field_access[slot]`); interior reference leaves
    // resolve through the composed object ref bitmap. Snapshot into a fresh box (value
    // semantics — mutating the returned box doesn't touch the parent).
    let slot = rc.type_desc().field_index.get(name).copied().ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.GetValue: inline struct field `{name}` not on `{class_name}`")
    })?;
    let col = rc.type_desc().composed_object_layout().ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.GetValue: class `{class_name}` has an inline struct field `{name}` but no object layout")
    })?;
    let fa = *col.field_access.get(slot).ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.GetValue: field `{name}` slot {slot} not in object layout")
    })?;
    let nested = named_struct_layout::compute(&resolve, &struct_type)?;
    // The inline struct keeps its standalone blob layout: reference leaves are reference words
    // at `fa.offset + nested.ref_offsets` (all of them in the composed `ref_cells`).
    if let Some(&nro) = nested.ref_offsets.iter().find(|&&nro| !col.is_ref_cell(fa.offset + nro)) {
        bail!("object inline struct ref leaf offset {} not in composed layout", fa.offset + nro);
    }
    let storage = resolve(&struct_type).and_then(|td| td.struct_layout())
        .ok_or_else(|| anyhow::anyhow!("missing nested layout for `{struct_type}`"))?;
    ensure!(storage.size == fa.width as usize, "inline struct field size differs for `{struct_type}`");
    let (bytes, refs) = rc.borrow().read_struct_blob(fa.offset as usize, &storage);
    Ok(Some(crate::exec::ops::box_struct_blob(ctx, &struct_type, &bytes, &refs)?))
}

/// `__field_set_value(field: FieldInfo, target: object, value: object)` — write
/// an instance field's slot directly (by `Name` → `field_index`). Powers
/// reflective deserialization (binding JSON members onto plain public fields).
pub(crate) fn field_set_value(ctx: &VmContext, fi: &Value, target: &Value, value: &Value) -> anyhow::Result<()> {
    check_field_receiver(ctx, fi, target)?;
    let fi = fi.clone();
    let target = target.clone();
    let value = value.clone();
    let name = match read_obj_slot(&fi, "Name") {
        Value::Str(s) => s.to_string(),
        _ => bail!("FieldInfo.SetValue: receiver is not a FieldInfo"),
    };
    match &target {
        // add-boxed-struct-identity (P4b): write through to the shared box object. Because
        // a boxed struct now has reference identity (a shared `ScriptObject`), the mutation
        // is visible to every holder of the box — matching C# `FieldInfo.SetValue(box, v)`.
        Value::BoxedStruct(gc) => boxed_struct_field_set(ctx, &target, gc, &name, &value).map(|_| ()),
        Value::Object(rc) => {
            // add-object-inline-struct-reflection (P4b-B): an inline value-struct field
            // writes through to the object's shared `struct_bytes`/`struct_refs`, not a slot.
            if object_inline_struct_field_set(ctx, &target, rc, &name, &value)?.is_some() {
                return Ok(());
            }
            match rc.type_desc().field_index.get(&name).copied() {
                Some(i) => {
                    // Preserve primitive-store errors and complete the insertion barrier:
                    // an old object must keep its newly stored young child alive.
                    crate::object::store_field_slot(ctx.heap(), rc, i, &value)?;
                    Ok(())
                }
                None => bail!("FieldInfo.SetValue: field `{name}` not present on target instance"),
            }
        }
        _ => bail!("FieldInfo.SetValue: target is not an object instance"),
    }
}

/// add-object-inline-struct-reflection (P4b-B): write a boxed value struct into an inline
/// struct field of a heap object, in place on the object's shared byte region (visible to
/// every holder — C# reference identity). Returns `Ok(None)` when `name` is not an inline
/// struct field → caller writes the plain slot.
pub(super) fn object_inline_struct_field_set(
    ctx: &VmContext, target: &Value,
    rc: &crate::object::ObjRef, name: &str, value: &Value,
) -> Result<Option<()>> {
    let td = rc.type_desc();
    if let Some(&slot) = td.field_index.get(name) {
        if rc.borrow().field_access_of(slot).is_some_and(|access| {
            access.cell == crate::object::FieldCell::Struct && access.width == 0
        }) && check_empty_struct_write(ctx, name, &td.fields[slot].type_tag, value)? {
            return Ok(Some(()));
        }
    }
    let class_name = rc.type_desc().name.to_string();
    let resolve = |n: &str| ctx.loader().resolve_type(n);
    // `struct_field_fq` returns the field type's fully-qualified struct name.
    let struct_type = match named_struct_layout::struct_field_fq(&resolve, &class_name, name) {
        Some(fq) => fq,
        None => return Ok(None), // primitive / reference field → ordinary slot
    };
    let src = match value {
        Value::BoxedStruct(s) => s,
        other => bail!(
            "FieldInfo.SetValue: inline field `{name}` is a value struct; expected a boxed struct, got {other:?}"
        ),
    };
    // 🔴 fix-reflect-struct-field-type-check：上面那个 `match` 只问「**是不是**一个装箱
    // struct」，不问「**是哪个** struct」。而 `SetValue(obj, 42)` 里的 `42` 作为 `object`
    // 传参时会被**装箱成 `Std.Int32`** —— 它是个合法的 `BoxedStruct`，于是通过了那道门，
    // 接着下面按字段区域宽度把它的字节拷进去 ⇒ 实测把 `Point pt` 的 `pt.x` **静默改成 42**、
    // `pt.y` 不动，得到一个**半写坏的 struct**、零报错。
    //
    // 与 #892 是同一个形状：**「校验过了」要问清那个谓词回答的是哪个问题** ——
    // 「它是装箱 struct 吗」与「它是一个 Point 吗」不是同一件事。
    //
    // ⚠️ 判据用**全限定名逐字相等**：`struct_field_fq` 返的就是字段类型的 FQ 名，
    // 装箱 struct 的 `type_desc().name` 也是 FQ ⇒ 不做短名回退（短名回退会让
    // `a.Point` 冒充 `b.Point`，那是把一个静默错值换成另一个）。
    {
        let got = src.type_desc().name.to_string();
        if got != struct_type {
            bail!(
                "FieldInfo.SetValue: inline field `{name}` is `{struct_type}`, but the value is \
                 a boxed `{got}` — a struct field only accepts a box of its own type \
                 (writing the raw bytes would partially overwrite the struct)"
            );
        }
    }
    // unify-object-byte-layout (PR-2): copy the boxed struct into the object's `bytes`
    // at the field's composed offset, in place (visible to every holder — C# reference
    // identity); interior reference leaves are reference words at the composed offsets,
    // each stored reference followed by a write barrier.
    let slot = rc.type_desc().field_index.get(name).copied().ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.SetValue: inline struct field `{name}` not on `{class_name}`")
    })?;
    let col = rc.type_desc().composed_object_layout().ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.SetValue: class `{class_name}` has an inline struct field `{name}` but no object layout")
    })?;
    let fa = *col.field_access.get(slot).ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.SetValue: field `{name}` slot {slot} not in object layout")
    })?;
    let nested = named_struct_layout::compute(&resolve, &struct_type)?;
    if nested.ref_offsets.iter().any(|&nro| !col.is_ref_cell(fa.offset + nro)) {
        bail!("FieldInfo.SetValue: inline struct `{name}` ref leaf not in the composed layout");
    }
    if crate::object::value::is_storage_name(&struct_type) {
        bail!("FieldInfo.SetValue: union field reflection requires runtime type metadata");
    }
    let storage = resolve(&struct_type).and_then(|td| td.struct_layout())
        .ok_or_else(|| anyhow::anyhow!("missing nested layout for `{struct_type}`"))?;
    ensure!(storage.size == fa.width as usize, "inline struct field size differs for `{struct_type}`");
    let (src_bytes, src_refs) = src.borrow().boxed_blob();
    let mut stored: Vec<Value> = Vec::new();
    rc.borrow().write_struct_blob(
        fa.offset as usize, &storage, &src_bytes, &src_refs,
        &mut |v| stored.push(*v),
    )?;
    for v in &stored {
        ctx.heap().write_barrier_field(target, slot, v);
    }
    Ok(Some(()))
}

/// Copy a boxed value-struct `src` into a heap object's nested/inline struct field region
/// (`parent` layout, struct `leaf`). Primitive bytes copy verbatim; each reference leaf is
/// written as a reference word **with a write barrier** (a reference
/// stored into a heap node must be tracked for cross-gen GC). Shared by the
/// boxed-struct nested-field write (P4b) and the object-inline struct-field write (P4b-B).
pub(super) fn write_struct_leaf(
    ctx: &VmContext, base_val: &Value,
    gc: &crate::object::ObjRef,
    parent: &named_struct_layout::ComputedLayout,
    leaf: &named_struct_layout::FieldLeaf,
    src: &crate::object::ObjRef,
) -> Result<()> {
    if crate::object::value::is_storage_name(&leaf.type_name) {
        bail!("FieldInfo.SetValue: union field reflection requires runtime type metadata");
    }
    let resolve = |n: &str| ctx.loader().resolve_type(n);
    let nested = named_struct_layout::compute(&resolve, &leaf.type_name)?;
    if nested.ref_offsets.iter().any(|&nro| parent.ref_index(leaf.byte_off + nro).is_none()) {
        bail!("struct field reflection: nested ref leaf offset not in parent bitmap");
    }
    // Snapshot the source blob first (avoid holding two borrows).
    let storage = resolve(&leaf.type_name).and_then(|td| td.struct_layout())
        .ok_or_else(|| anyhow::anyhow!("missing nested layout for `{}`", leaf.type_name))?;
    ensure!(storage.size == leaf.size as usize, "inline struct field size differs for `{}`", leaf.type_name);
    let (src_bytes, src_refs) = src.borrow().boxed_blob();
    let mut stored: Vec<Value> = Vec::new();
    gc.borrow().write_struct_blob(
        leaf.byte_off as usize, &storage, &src_bytes, &src_refs,
        &mut |v| stored.push(*v),
    )?;
    // Write barriers after releasing the mutable borrow.
    for v in &stored {
        ctx.heap().write_barrier_field(base_val, leaf.byte_off as usize, v);
    }
    Ok(())
}

/// A zero-width field has no payload to mutate, but still requires its exact value type.
fn check_empty_struct_write(ctx: &VmContext, field: &str, name: &str, value: &Value) -> Result<bool> {
    use crate::zpkg::index::type_names::{canonical, erased};
    let name = canonical(name);
    let Some(td) = ctx.loader().resolve_type(erased(&name)) else { return Ok(false) };
    if !td.is_zero_payload_struct() {
        return Ok(false);
    }
    anyhow::ensure!(
        crate::object::empty_struct_matches(value, &name),
        "FieldInfo.SetValue: field `{field}` requires an empty struct of type `{name}`"
    );
    Ok(true)
}

/// add-boxed-struct-identity (P4b): write `value` into field `name` of a boxed value struct,
/// in place on the shared box object. Primitive → `encode_prim` into `struct_bytes`;
/// reference → the `struct_refs` side-table (+ write barrier); nested struct → copy the
/// supplied box's bytes/refs into the parent's field region.
pub(super) fn boxed_struct_field_set(
    ctx: &VmContext, base_val: &Value,
    gc: &crate::object::ObjRef, name: &str, value: &Value,
) -> Result<Value> {
    use crate::object::prim_width;
    let type_name = gc.type_desc().name.to_string();
    let resolve = |n: &str| ctx.loader().resolve_type(n);
    let comp = named_struct_layout::compute(&resolve, &type_name)?;
    if let Some(sl) = gc.type_desc().struct_layout() {
        comp.validate_against(&sl, &type_name)?;
    } else {
        bail!("FieldInfo.SetValue: type `{type_name}` has no delivered struct layout");
    }
    let leaf = comp.field(name).ok_or_else(|| {
        anyhow::anyhow!("FieldInfo.SetValue: field `{name}` not present on `{type_name}`")
    })?.clone();
    if leaf.is_struct {
        if leaf.size == 0 && check_empty_struct_write(ctx, name, &leaf.type_name, value)? {
            return Ok(Value::Null);
        }
        // Nested value-struct field ← the supplied box's blob (shared with the object path).
        let src = match value {
            Value::BoxedStruct(s) => s,
            other => bail!("FieldInfo.SetValue: field `{name}` is a value struct; expected a boxed struct, got {other:?}"),
        };
        // 🔴 fix-reflect-struct-field-type-check：与对象内联那条路**逐字同款**的洞 ——
        // 上面只问「是不是装箱 struct」，而 `SetValue(box, 42)` 的 `42` 会被装箱成
        // `Std.Int32`（一个合法的 `BoxedStruct`）⇒ 通过该门后按叶子宽度拷字节，
        // 实测把 `Line.a` 从 `(11,22)` **静默改成 `(42,22)`**。
        // 期望类型经同一个 `struct_field_fq` 取（`FieldLeaf` 只有 `is_struct`、不带类型名）。
        let want = named_struct_layout::struct_field_fq(&resolve, &type_name, name)
            .ok_or_else(|| anyhow::anyhow!(
                "FieldInfo.SetValue: field `{name}` on `{type_name}` is a value struct but its \
                 type could not be resolved"
            ))?;
        let got = src.type_desc().name.to_string();
        if got != want {
            bail!(
                "FieldInfo.SetValue: field `{name}` is `{want}`, but the value is a boxed \
                 `{got}` — a struct field only accepts a box of its own type (writing the raw \
                 bytes would partially overwrite the struct)"
            );
        }
        write_struct_leaf(ctx, base_val, gc, &comp, &leaf, src)?;
        Ok(Value::Null)
    } else if leaf.is_ref {
        let wrote = gc.borrow().set_struct_ref_leaf(leaf.byte_off, value)?;
        // Write barrier: a reference stored into a heap object (the shared box).
        wrote.with_barrier_value(value, |s| ctx.heap().write_barrier_field(base_val, leaf.byte_off as usize, s));
        Ok(Value::Null)
    } else {
        // The `object value` arg arrives boxed for value-type primitives (int → Std.Int32
        // box); `encode_prim` needs the raw primitive. Transparently unbox.
        // unify Phase 2 R3: 基元盒现是 `BoxedStruct`（整数标量存 struct_bytes）→ `boxed_prim_i64`
        // 拆回裸标量；非整数盒（None）保持原值（不该到此——标量 leaf 收基元）。
        let unboxed;
        let raw: &Value = match value {
            Value::BoxedStruct(s) => match s.borrow().boxed_prim_i64() {
                Some(n) => { unboxed = Value::I64(n); &unboxed }
                None => value,
            },
            other => other,
        };
        let w = prim_width(leaf.tag)?;
        let o = gc.borrow();
        o.set_prim_leaf(leaf.byte_off as usize, w, leaf.tag, raw)?;
        Ok(Value::Null)
    }
}

/// 反射字段 / 属性读写迁 builtin ABI v2(P1-8 批次 6):getter / setter 是用户 z42
/// 代码,标 `reenters`;其抛出的 z42 异常经 `BuiltinError::Thrown` 原样传播。
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__property_get_value_indexed", reenters)]
    pub(crate) fn prop_get_at(ctx: &VmContext, this: &Value, obj: &Value, index: &Value) -> Result<Value, BuiltinError> {
        property_get_value_indexed(ctx, this, obj, index)
    }

    #[builtin(name = "__property_set_value_indexed", reenters)]
    pub(crate) fn prop_set_at(ctx: &VmContext, this: &Value, obj: &Value, index: &Value, value: &Value) -> Result<(), BuiltinError> {
        property_set_value_indexed(ctx, this, obj, index, value)
    }

    #[builtin(name = "__property_get_value", reenters)]
    pub(crate) fn prop_get(ctx: &VmContext, this: &Value, obj: &Value) -> Result<Value, BuiltinError> {
        property_get_value(ctx, this, obj)
    }

    #[builtin(name = "__property_set_value", reenters)]
    pub(crate) fn prop_set(ctx: &VmContext, this: &Value, obj: &Value, value: &Value) -> Result<(), BuiltinError> {
        property_set_value(ctx, this, obj, value)
    }

    #[builtin(name = "__field_get_value", reenters)]
    pub(crate) fn field_get(ctx: &VmContext, this: &Value, obj: &Value) -> Result<Value, BuiltinError> {
        field_get_value(ctx, this, obj).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__field_set_value", reenters)]
    pub(crate) fn field_set(ctx: &VmContext, this: &Value, obj: &Value, value: &Value) -> Result<(), BuiltinError> {
        field_set_value(ctx, this, obj, value).map_err(BuiltinError::from_exception)
    }
}
