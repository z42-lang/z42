use super::*;

// ── Field reflection ────────────────────────────────────────────────────────

/// True if `name` is a compiler-synthesized auto-property backing field
/// (`__prop_<PropName>`, emitted by the IrGen auto-property stubs). These are
/// hidden from `GetFields()` — the property surfaces via `GetProperties()`,
/// mirroring C#'s hidden `<Name>k__BackingField`.
pub(super) fn is_autoprop_backing(name: &str) -> bool {
    name.starts_with("__prop_") || name.starts_with('$')
}

/// `__type_fields(typeObj) -> FieldInfo[]` — instance fields (incl. inherited;
/// base-first), each `FieldInfo { Name, FieldType: Type }`. Auto-property
/// backing fields (`__prop_*`) are excluded.
pub(crate) fn type_fields(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
    let td = match type_handle_of(ty) {
        Some(t) => t,
        None => return Ok(ctx.heap().alloc_array(Vec::new())),
    };
    let scopes = MemberScopes::new(ctx, ty, &td);
    let inst = instantiation_desc(ctx, ty);
    let assembly = scopes.resolution().assembly();
    let resolve_base = |c: &TypeDesc| scopes.resolution().resolve_type(c.base_name.as_deref()?);
    // Field layout is base-first. Use declaration tags for exact substitution,
    // and keep the existing specialized layout fallback for legacy packages.
    let mut field_scopes = Vec::new();
    for scope in scopes.iter().rev() {
        for (row, declared) in scope.definition.own_fields().iter().enumerate() {
            if let Some(&index) = td.field_index.get(declared.name.as_ref()) {
                if field_scopes.is_empty() {
                    field_scopes.resize(td.fields.len(), None);
                }
                if field_scopes[index].is_none() {
                    field_scopes[index] = Some((declared, scope, row));
                }
            }
        }
    }
    let field_type = |i: usize, f: &crate::object::FieldSlot| {
        if let Some(Some((declared, scope, _))) = field_scopes.get(i) {
            if let Some(projected) = projected_member_type(ctx, &declared.type_tag, scope, &[]) {
                return projected;
            }
        }
        if let Some(g) = inst.as_ref().and_then(|d| d.fields.get(i)).filter(|g| g.name == f.name) {
            return make_type_from_name(ctx, &g.type_tag);
        }
        match scopes.leaf().filter(|_| field_scopes.get(i).is_none_or(Option::is_none)) {
            Some(subst) => inherited_member_type(ctx, &f.type_tag, subst, &[]),
            None => make_type_from_name(ctx, &f.type_tag),
        }
    };
    let mut roots = ProjectionRoots::new(ctx);
    let mut out = Vec::with_capacity(td.fields.len() + td.static_fields().len());
    // Declaring class per instance field: the flattened `td.fields` has no per-slot
    // owner marker, but `own_fields()` along the base chain identifies each slot's
    // declarer. Root-first fill so a base slot keeps its base attribution (the
    // flattened slot IS the base's; a derived same-name shadow does not retarget
    // it) — mirrors the `field_scopes` base-first first-wins fill above. Statics
    // below already walk the same chain per declaring class.
    let mut declarers = std::collections::HashMap::new();
    {
        let mut chain: Vec<Arc<TypeDesc>> = Vec::new();
        let mut cur = Some(td.clone());
        while let Some(c) = cur {
            chain.push(c.clone());
            cur = resolve_base(&c);
        }
        for c in chain.iter().rev() {
            for (row, declared) in c.own_fields().iter().enumerate() {
                declarers.entry(declared.name.clone()).or_insert_with(|| (c.clone(), row));
            }
        }
    }
    // Instance fields (already base-first — cross-zpkg fixup merges inherited
    // instance fields into `td.fields`; IsStatic = false). Auto-property backing
    // fields (compiler-synthesized `__prop_<Name>`, see IrGen auto-prop stubs) are
    // hidden from GetFields, mirroring C# which never surfaces the backing field —
    // the property is visible via GetProperties instead.
    for (i, f) in td.fields.iter().enumerate() {
        if is_autoprop_backing(&f.name) {
            continue;
        }
        let (declaring, row, scope) = match field_scopes.get(i).copied().flatten() {
            Some((_, scope, row)) => (&scope.definition, row, Some(scope)),
            None => {
                let (owner, row) = declarers.get(&f.name).map(|(owner, row)| (owner, *row)).unwrap_or((&td, i));
                (owner, row, None)
            }
        };
        let info = build_field_info(ctx, declaring, (&f.name, f.visibility), field_type(i, f), (row, false), assembly, scope)
            .map_err(BuiltinError::from_exception)?;
        out.push(if scopes.has_inherited() { roots.pin(info) } else { info });
    }
    // add-reflection-inherited-static-fields: static fields are stored per
    // declaring class (no instance-field-style fixup), so walk the base chain
    // and aggregate each ancestor's static fields (most-derived first), matching
    // C# `GetFields()` which includes inherited public statics. Each FieldInfo's
    // Dedup by name (a derived `new`-style shadow wins).
    let mut seen = std::collections::HashSet::new();
    let mut cur = Some(td.clone());
    while let Some(c) = cur {
        for (row, f) in c.static_fields().iter().enumerate() {
            if is_autoprop_backing(&f.name) {
                continue;
            }
            if seen.insert(f.name.clone()) {
                let scope = scopes.for_class(&c);
                let projected = scope
                    .and_then(|subst| projected_member_type(ctx, &f.type_tag, subst, &[]));
                let ftype = projected.unwrap_or_else(|| make_type_from_name(ctx, &f.type_tag));
                let declaring = scope.map_or(&c, |scope| &scope.definition);
                let info = build_field_info(ctx, declaring, (&f.name, f.visibility), ftype, (row, true), assembly, scope)
                    .map_err(BuiltinError::from_exception)?;
                out.push(if scopes.has_inherited() { roots.pin(info) } else { info });
            }
        }
        cur = resolve_base(&c);
    }
    Ok(ctx.heap().alloc_array(out))
}

/// Build a field projection from its declaration row.
pub(super) fn build_field_info(
    ctx: &VmContext,
    class: &TypeDesc,
    (name, visibility): (&str, u8),
    ftype: Value,
    (index, is_static): (usize, bool),
    assembly: AssemblyId,
    scope: Option<&MemberSubst>,
) -> Result<Value> {
    let declaring_type = scope.map_or(Value::Null, |scope| scope.reflected_type);
    let owner = reflected_type_key(&declaring_type).unwrap_or_else(|| declaration_key(class));
    let handle = intern_member(ctx, MemberKey::Field { owner, index, is_static });
    let native_ptr = ctx
        .loader()
        .find_field_meta_ptr(assembly, &class.name, index, is_static)
        .map_or(0i64, |p| p as usize as i64);
    alloc_member(
        ctx,
        STD_REFLECTION_FIELDINFO,
        &[
            ("Name", Value::Str(name.into())),
            ("FieldType", ftype),
            ("$native_ptr", Value::I64(native_ptr)),
            ("_hasNativeMeta", Value::Bool(native_ptr != 0)),
            ("_isStatic", Value::Bool(is_static)),
            ("IsStatic", Value::Bool(is_static)),
            // add-member-visibility (unify P1-b): 0=public / 1=private /
            // 2=protected. `protected` reports neither (mirrors C# IsFamily).
            ("_isPublic", Value::Bool(visibility == 0)),
            ("IsPublic", Value::Bool(visibility == 0)),
            ("_isPrivate", Value::Bool(visibility == 1)),
            ("IsPrivate", Value::Bool(visibility == 1)),
        ],
        handle,
        assembly,
        &declaring_type,
    )
}

/// Field enumeration can resolve generic ancestors through the lazy loader.
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__type_fields", reenters)]
    pub(crate) fn fields_of(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
        type_fields(ctx, ty)
    }

    #[builtin(name = "__fieldof")]
    pub(crate) fn field_of(ctx: &VmContext, qualified: &crate::object::Str) -> Result<Value, BuiltinError> {
        fieldof(ctx, qualified)
    }
}

/// `__fieldof("<declaring FQN>.<Field>") -> Std.Reflection.FieldInfo`
/// (add-field-property-reference, the field/property sibling of `__methodof`).
///
/// The compiler resolves the member **entirely at bind time** (most-derived
/// declaration wins, mirroring how field access resolves) and emits that one
/// name, so this builtin does no lookup policy: resolve the class, find the
/// field, materialise the reflection object. Auto-property backing fields
/// (`__prop_*`) are skipped exactly like `GetFields()`.
///
/// Like `__methodof`, a miss here is a **compiler bug, not user error** — loud
/// `Internal`, never a half-populated FieldInfo. The base-chain walk is
/// belt-and-suspenders: the compiler already names the declaring class
/// (inherited instance fields arrive in a derived class's `Fields` map as
/// flattened copies), so the walk normally ends at the first class.
pub(crate) fn fieldof(ctx: &VmContext, qualified: &crate::object::Str) -> Result<Value, BuiltinError> {
    let qualified = qualified.to_string();
    let (class, field) = match qualified.rsplit_once('.') {
        Some((c, f)) => (c, f),
        None => (qualified.as_str(), ""),
    };
    let td = ctx.loader().resolve_type(class);
    let td = match td {
        Some(t) => t,
        None => {
            return Err(BuiltinError::Internal(format!(
                "__fieldof: no type named `{class}` — the compiler emitted a field reference \
                 that does not resolve (this is a z42c bug, not a source error)"
            )));
        }
    };
    // Own instance fields first, then statics
    // (stored per declaring class — same ordering as `type_fields`), then up
    // the base chain. Dedup is implicit: first hit wins, most-derived first.
    let mut cur = Some(td);
    while let Some(c) = cur {
        if let Some((row, f)) = c.own_fields().iter().enumerate().find(|(_, f)| f.name.as_ref() == field && !is_autoprop_backing(&f.name)) {
            // No substitution: fieldof references the definition (no type
            // arguments accepted), mirroring the shared field layout.
            let ftype = make_type_from_name(ctx, &f.type_tag);
            return build_field_info(ctx, &c, (&f.name, f.visibility), ftype, (row, false), AssemblyId::ROOT, None)
                .map_err(BuiltinError::from_exception);
        }
        if let Some((row, f)) = c.static_fields().iter().enumerate().find(|(_, f)| &*f.name == field && !is_autoprop_backing(&f.name)) {
            let ftype = make_type_from_name(ctx, &f.type_tag);
            return build_field_info(ctx, &c, (&f.name, f.visibility), ftype, (row, true), AssemblyId::ROOT, None)
                .map_err(BuiltinError::from_exception);
        }
        cur = c.base_name.as_ref().and_then(|b| {
            ctx.loader().resolve_type(b)
        });
    }
    Err(BuiltinError::Internal(format!(
        "__fieldof: no field named `{field}` on `{class}` or its base chain — the compiler \
         emitted a field reference that does not resolve (this is a z42c bug, not a source error)"
    )))
}
