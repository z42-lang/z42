use super::*;
use crate::object::ReflectedTypeKey;

/// Resolve the declaration that owns a member.
pub(crate) fn member_declaring_type(ctx: &VmContext, this: &Value) -> Value {
    if let Some(ty) = projected_declaring_type(ctx, this) { return ty; }
    let wrap = |td: Arc<TypeDesc>| {
        let ty = make_type_object(ctx, td);
        let assembly = member_assembly_of(this);
        if assembly != AssemblyId::ROOT {
            super::super::assemblyloadcontext::set_type_asm_id(&ty, assembly);
        }
        ty
    };
    let members = &ctx.core().runtime().reflection_members;
    if let Some(key) = members.get(member_handle_of(this)) {
        if let MemberKey::Field { owner, .. } | MemberKey::Property { owner, .. } = key.as_ref() {
            return reflected_owner_desc(ctx, this, owner).map_or(Value::Null, wrap);
        }
    }
    let Some(qualified) = reflected_method_name(ctx, this) else { return Value::Null };
    let Some(owner) = declaration_owner_name(&qualified) else { return Value::Null };
    let td = ctx.loader().reflection_scope(member_assembly_of(this)).resolve_type(owner);
    td.map_or(Value::Null, wrap)
}

// ── Base type & generic arguments ───────────────────────────────────────────

/// `__type_base(typeObj) -> Type | null` — base class Type, including `Std.Array`
/// for synthetic array types and `Std.Object` for classes with no explicit base.
pub(crate) fn type_base(ctx: &VmContext, ty: &Value) -> Value {
    if matches!(reflected_type_key(ty), Some(ReflectedTypeKey::Array(_))) {
        return make_type_from_name(ctx, well_known_names::STD_ARRAY);
    }
    let definition = type_handle_of(ty);
    if let Some(definition) = &definition {
        if let Some(subst) = member_subst(ty) {
            if let Some(base) = projected_base_type(ctx, definition, &subst) {
                return base;
            }
        }
    }
    // Older definitions rely on the specialized descriptor for a closed base name.
    let Some(td) = instantiation_desc(ctx, ty).or(definition) else { return Value::Null };
    match td.nominal_base_name() {
        Some(b) => {
            let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
            if assembly == AssemblyId::ROOT {
                return make_type_from_name(ctx, b);
            }
            SignatureScope::new(ctx, assembly, None, &[]).materialize(b)
        }
        None => {
            if td.name == STD_OBJECT {
                Value::Null
            } else {
                make_type_from_name(ctx, STD_OBJECT)
            }
        }
    }
}

/// `__type_generic_args(typeObj) -> Type[]` — instantiated generic type args
/// (`Box<int>` → `[typeof(int)]`); empty for non-generic / open types.
pub(crate) fn type_generic_args(ctx: &VmContext, ty: &Value) -> Value {
    // The backing array also feeds member substitution. Give callers their
    // own array so a write cannot change the type's projected arguments.
    if let Value::Array(arguments) = read_obj_slot(ty, "__typeArgs") {
        let snapshot = arguments.borrow().iter_boxed().collect();
        return ctx.heap().alloc_array(snapshot);
    }
    // Fallback: `TypeDesc.type_args` — the `new Box<int>()` instance path
    // (`obj.GetType().GetGenericArguments()`), unchanged.
    let td = match type_handle_of(ty) {
        Some(t) => t,
        None => return ctx.heap().alloc_array(Vec::new()),
    };
    let out: Vec<Value> = td
        .type_args()
        .iter()
        .map(|tag| make_type_from_name(ctx, tag))
        .collect();
    ctx.heap().alloc_array(out)
}

/// `__type_is_generic_definition(typeObj) -> bool` — true iff the type is a
/// generic type (has type params) AND is not a constructed instantiation (no
/// attached `__typeArgs`). Mirrors C# `Type.IsGenericTypeDefinition`:
/// `typeof(Box<int>)` → false; its `GetGenericTypeDefinition()` → true.
pub(crate) fn type_is_generic_definition(ty: &Value) -> bool {
    let is_generic = type_handle_of(ty)
        .map(|td| !td.type_params().is_empty() || !td.type_args().is_empty())
        .unwrap_or(false);
    let constructed = matches!(read_obj_slot(ty, "__typeArgs"), Value::Array(_));
    is_generic && !constructed
}

/// `__type_generic_definition(typeObj) -> Std.Type` — the open generic definition
/// of a constructed type (`typeof(Box<int>)` → `Box<>`). Mirrors C#
/// `Type.GetGenericTypeDefinition()`. The handle already points at the definition
/// TypeDesc (the compiler emits the definition name), so a fresh handle-backed
/// Type without `__typeArgs` IS the open definition. Throws
/// `InvalidOperationException` for non-generic types, matching C#.
pub(crate) fn type_generic_definition(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
    match type_handle_of(ty) {
        Some(td) if !td.type_params().is_empty() => {
            let definition = make_type_object(ctx, td);
            crate::corelib::core::assemblyloadcontext::copy_type_asm_id(ty, &definition);
            Ok(definition)
        }
        _ => Err(BuiltinError::InvalidOperation(
            "GetGenericTypeDefinition: type is not a generic type".to_string())),
    }
}

/// `__type_interfaces(typeObj) -> Type[]` — the interfaces this type implements.
/// add-reflection-get-interfaces: interfaces are stored per declaring class (the
/// zbc TYPE section carries each class's directly-declared interface names), so
/// walk the base chain and aggregate each ancestor's interfaces (most-derived
/// first), matching C# `GetInterfaces()` which includes inherited interfaces.
/// Deduplicate by reflected identity and expand inherited interfaces breadth first.
pub(crate) fn type_interfaces(ctx: &VmContext, ty: &Value) -> Value {
    let mut out = Vec::new();
    let mut roots = ctx.heap().pinned_roots();
    visit_interfaces(ctx, ty, |interface| {
        roots.pin(interface);
        out.push(interface);
        false
    });
    ctx.heap().alloc_array(out)
}

/// Stop on the first matching interface when no result array is needed.
fn visit_interfaces(ctx: &VmContext, ty: &Value, mut matches: impl FnMut(Value) -> bool) -> bool {
    // Same as `type_base`: the instantiation descriptor lists its interfaces substituted.
    let td = match instantiation_desc(ctx, ty).or_else(|| type_handle_of(ty)) {
        Some(t) => t,
        None => return false,
    };
    let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
    let private = (assembly != AssemblyId::ROOT).then(|| SignatureScope::new(ctx, assembly, None, &[]));
    let resolve = |name: &str| match &private {
        Some(scope) => scope.resolve(name),
        None => ctx.loader().resolve_type(name),
    };
    // Seed the queue with the interfaces declared along the class base chain
    // (most-derived first), then BFS-expand each interface's own base interfaces
    // (add-reflection-transitive-interfaces) so the result is the transitive
    // closure. Keep the declaring substitution until the type is materialized:
    // converting an argument to a name can bind it to a different assembly.
    let scopes = type_handle_of(ty).filter(|td| !td.type_params().is_empty())
        .map(|definition| MemberScopes::new(ctx, ty, &definition));
    let reflected_args = if td.has_bound_ancestry_metadata() && td.type_args().is_empty() {
        type_value_name(ty).map(|name| crate::object::type_args_from_name(&name))
    } else {
        None
    };
    let mut queue = VecDeque::new();
    let mut cur = Some(td);
    let mut instance_args = reflected_args.unwrap_or_default();
    let mut bases = HashSet::new();
    while let Some(c) = cur {
        if !bases.insert(c.name.clone()) { break; }
        let args = if instance_args.is_empty() { c.type_args() } else { &instance_args };
        let subst = scopes.as_ref().and_then(|scopes| scopes.for_class(&c));
        let owner = subst.map_or(c.as_ref(), |s| s.definition.as_ref());
        let bindings = if subst.is_some() { owner.type_params() } else { args };
        if let Some(names) = owner.bound_interfaces(bindings) {
            queue.extend(names.map(|name| (name.into_owned(), false, subst)));
        } else {
            queue.extend(c.interfaces().iter().map(|name| (name.to_string(), true, None)));
        }
        // add-crosspkg-impl-reflection (unify P1-e): traits added to this class
        // via cross-package `impl Trait for Type` (IMPL section of loaded
        // packages). Same queue → transitive closure + dedup apply uniformly.
        // The global IMPL index is keyed by name and belongs to the root loader.
        let target = crate::zpkg::index::type_names::erased(&c.name);
        if private.as_ref().is_none_or(|scope| scope.definition_assembly(target) == AssemblyId::ROOT) {
            for tr in ctx.loader().impl_traits_for(target) {
                queue.push_back((tr, true, None));
            }
        }
        let projected = c.projected_base_name(args);
        let base = projected.as_deref().or(c.base_name.as_deref());
        match base.and_then(|name| crate::metadata::types::resolve_base_instance(name, resolve)) {
            Some((next, next_args)) => {
                cur = Some(next);
                instance_args = next_args;
            }
            None => break,
        }
    }
    let mut seen = HashSet::new();
    while let Some((name, expand, subst)) = queue.pop_front() {
        let interface = match (subst, &private) {
            (Some(s), _) => {
                let owner = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(&s.reflected_type));
                SignatureScope::new(ctx, owner, Some(s), &[]).materialize(&name)
            }
            (None, Some(scope)) => scope.materialize(&name),
            (None, None) => make_type_from_name(ctx, &name),
        };
        let key = reflected_type_key(&interface).unwrap_or_else(|| ReflectedTypeKey::Symbol(name.as_str().into()));
        if !seen.insert(key) { continue; }
        if matches(interface) { return true; }
        if let Some(itd) = expand.then(|| resolve(&name)).flatten() {
            queue.extend(itd.interfaces().iter().map(|name| (name.to_string(), true, None)));
        }
    }
    false
}

/// `__type_members(typeObj) -> MemberInfo[]` — fields, then methods, then
/// properties, then constructors. Built in Rust to sidestep z42 array covariance
/// (the mixed array holds FieldInfo + MethodInfo + PropertyInfo +
/// ConstructorInfo, all `MemberInfo` subclasses). Mirrors C# `GetMembers()`,
/// which surfaces properties alongside their backing `get_`/`set_` accessor
/// methods (the accessors remain in the methods slice) and includes the type's
/// constructors (MemberTypes.Constructor; Name = the class simple name).
pub(crate) fn type_members(ctx: &VmContext, ty: &Value) -> Value {
    let mut out = Vec::new();

    for part in [
        super::fields::type_fields as fn(&VmContext, &Value) -> Result<Value, BuiltinError>,
        super::methods::type_methods,
        super::properties::type_properties,
        super::methods::type_constructors,
    ] {
        if let Value::Array(a) = part(ctx, ty).unwrap_or(Value::Null) {
            out.extend(a.borrow().iter_boxed());
        }
    }
    // add-nested-types: C# GetMembers() surfaces nested types (MemberTypes.NestedType)
    // alongside fields/methods/properties/constructors (Type : MemberInfo, so covariance
    // holds).
    if let Value::Array(n) = type_nested_types(ctx, ty) {
        out.extend(n.borrow().iter_boxed());
    }
    ctx.heap().alloc_array(out)
}

// ── Nested types (add-nested-types) ─────────────────────────────────────────
// Nested types carry a `+` separator in their FQ name (`Ns.Outer+Inner`, source
// spelling `Outer.Inner`). Relationships are derived purely from the name — no
// zbc/zpkg format field — mirroring the array-`[]` and generic-`<>` conventions.

/// `__type_is_nested(typeObj) -> bool` — true if this type is nested (its FQ
/// name carries a `+` declaring-type separator). Handle-less types → false.
pub(crate) fn type_is_nested(ty: &Value) -> bool {
    type_handle_of(ty).map(|td| td.name.contains('+')).unwrap_or(false)
}

/// `__type_declaring_type(typeObj) -> Type | null` — for a nested type, the
/// enclosing type (FQ name minus the trailing `+segment`, resolved back to a
/// real handle); null for a top-level (non-nested) or handle-less type.
pub(crate) fn type_declaring_type(ctx: &VmContext, ty: &Value) -> Value {
    let td = match type_handle_of(ty) {
        Some(t) => t,
        None => return Value::Null,
    };
    match crate::zpkg::index::type_names::last_top(&td.name, '+') {
        Some(i) => make_type_from_name(ctx, &td.name[..i]),
        None => Value::Null,
    }
}

/// `__type_nested_types(typeObj) -> Type[]` — the types directly nested in this
/// type: loaded types whose FQ name is `<this>+<simple>` with no further `+`
/// (direct children only, mirroring C# `GetNestedTypes()` which excludes deeper
/// and inherited nesting). Deterministic (sorted). Handle-less → empty.
pub(crate) fn type_nested_types(ctx: &VmContext, ty: &Value) -> Value {
    let td = match type_handle_of(ty) {
        Some(t) => t,
        None => return ctx.heap().alloc_array(Vec::new()),
    };
    let prefix = format!("{}+", td.name);
    let mut names: Vec<String> = ctx
        .loader().loaded_type_names()
        .into_iter()
        .filter(|n| n.starts_with(&prefix) && !n[prefix.len()..].contains('+'))
        .collect();
    names.sort();
    names.dedup();
    let out: Vec<Value> = names.iter().map(|n| make_type_from_name(ctx, n)).collect();
    ctx.heap().alloc_array(out)
}

// ── Type flags (add-reflection-type-flags, zbc 1.12) ────────────────────────

/// `__type_is_abstract(typeObj) -> bool` — true if the class was declared
/// `abstract`. False for handle-less Types (primitives / arrays).
pub(crate) fn type_is_abstract(ty: &Value) -> bool {
    class_flag_set(ty, crate::zpkg::ir::CLASS_FLAG_ABSTRACT)
}

/// `__type_is_sealed(typeObj) -> bool` — true if the class was declared
/// `sealed`. False for handle-less Types.
pub(crate) fn type_is_sealed(ty: &Value) -> bool {
    class_flag_set(ty, crate::zpkg::ir::CLASS_FLAG_SEALED)
}

/// `__type_is_value_type(typeObj) -> bool` — true for a concrete struct or enum.
pub(crate) fn type_is_value_type(ty: &Value) -> bool {
    type_handle_of(ty).is_some_and(|td| td.is_struct() || td.is_enum())
}

/// `__type_is_record(typeObj) -> bool` — true if the type was declared `record`.
pub(crate) fn type_is_record(ty: &Value) -> bool {
    class_flag_set(ty, crate::zpkg::ir::CLASS_FLAG_RECORD)
}

/// `__type_is_interface(typeObj) -> bool` — true if the reflected type is an
/// `interface` (its minimal TYPE entry carries the interface flag). Handle-less
/// Types (primitive / array) → false. add-reflection-interface-class-predicates.
pub(crate) fn type_is_interface(ty: &Value) -> bool {
    class_flag_set(ty, crate::zpkg::ir::CLASS_FLAG_INTERFACE)
}

/// `__type_is_enum(typeObj) -> bool` — true if the reflected type is an `enum`.
/// Reads CLASS_FLAG_ENUM from the TYPE-section flags byte. add-enum-type-metadata.
pub(crate) fn type_is_enum(ty: &Value) -> bool {
    class_flag_set(ty, crate::zpkg::ir::CLASS_FLAG_ENUM)
}

/// `__type_is_delegate(typeObj) -> bool` — true if the reflected type is a
/// `delegate` (delegate-as-class TYPE entry). Reads CLASS_FLAG_DELEGATE.
/// add-delegate-metadata (unify P1-e).
pub(crate) fn type_is_delegate(ty: &Value) -> bool {
    class_flag_set(ty, crate::zpkg::ir::CLASS_FLAG_DELEGATE)
}

/// `__type_is_union(typeObj) -> bool` — true if the reflected type is a `union`.
pub(crate) fn type_is_union(ty: &Value) -> bool {
    type_handle_of(ty).is_some_and(|td| td.is_union())
}

/// `__type_is_assignable_from(this, c) -> bool` — true if an instance of `c`
/// can be assigned to a variable of `this` type (mirrors C#
/// `Type.IsAssignableFrom`): `c` is `this`, derives from `this`, or implements
/// interface `this`. Reuses the VM's canonical `is_subclass_or_eq_td` (real
/// TypeDesc FQ-name comparison over `c`'s base chain + interfaces) — no string
/// matching on synthesized Type objects. Handle-less operands (primitive / array
/// synthetic Types) fall back to FullName equality. `null` source → false.
/// add-reflection-assignable-from.
pub(crate) fn type_is_assignable_from(ctx: &VmContext, this: &Value, c: &Value) -> bool {
    if matches!(c, Value::Null) {
        return false;
    }
    let identities = (reflected_type_key(this), reflected_type_key(c));
    if let (Some(target), Some(source)) = &identities {
        if target == source { return true; }
    }
    // Both sides by their canonical runtime name (`type_value_name`): a constructed Type's
    // handle is its generic *definition*, so comparing handle names answered
    // `typeof(Box<string>).IsAssignableFrom(typeof(DInt))` (DInt : Box<int>) with true.
    let (Some(this_name), Some(c_name)) = (type_value_name(this), type_value_name(c)) else {
        return false;
    };
    // Same spelling is not an identity across isolated loading contexts.
    if this_name == c_name && identities.0.is_some() && identities.1.is_some() {
        return false;
    }
    // C# semantics: everything is assignable to `object` — value types box, all reference
    // types / interfaces / arrays derive from it. add-reflection-object-assignable.
    if this_name == STD_OBJECT {
        return match &identities.0 {
            Some(ReflectedTypeKey::Definition(id)) =>
                ctx.types().get(*id).is_some_and(|td| td.name == STD_OBJECT),
            _ => true,
        };
    }
    if this_name == well_known_names::STD_ARRAY && matches!(identities.1, Some(ReflectedTypeKey::Array(_))) {
        return match &identities.0 {
            Some(ReflectedTypeKey::Definition(id)) =>
                ctx.types().get(*id).is_some_and(|td| td.name == well_known_names::STD_ARRAY),
            Some(ReflectedTypeKey::Array(_)) => false,
            _ => true,
        };
    }
    use super::super::assemblyloadcontext::type_asm_id;
    if type_asm_id(std::slice::from_ref(c)) != AssemblyId::ROOT {
        let Some(target) = identities.0.as_ref() else { return false };
        if matches!(identities, (Some(ReflectedTypeKey::Definition(_)), Some(ReflectedTypeKey::Definition(_)))) {
            if let (Some(expected), Some(actual)) = (type_handle_of(this), type_handle_of(c)) {
                if expected.class_flags & crate::zpkg::ir::CLASS_FLAG_INTERFACE == 0
                    && expected.type_params().is_empty() && actual.type_params().is_empty()
                {
                    return ctx.loader().private_assignable(&expected, &actual)
                        || visit_interfaces(ctx, c, |ty| reflected_type_key(&ty).as_ref() == Some(target));
                }
            }
        }
        // A name-only walk through the root module loses the defining assembly and
        // the actual arguments of projected bases. Follow the reflected types instead.
        let mut roots = ctx.heap().pin_all([*this, *c]);
        let mut current = *c;
        let mut seen = HashSet::new();
        while let Some(td) = type_handle_of(&current) {
            if !seen.insert(td.id) { break; }
            current = type_base(ctx, &current);
            if matches!(current, Value::Null) { break; }
            if reflected_type_key(&current).as_ref() == Some(target) { return true; }
            roots.pin(current);
        }
        return visit_interfaces(ctx, c, |ty| reflected_type_key(&ty).as_ref() == Some(target));
    }
    if type_asm_id(std::slice::from_ref(this)) != AssemblyId::ROOT { return false; }
    match (type_handle_of(this), type_handle_of(c)) {
        (Some(_), Some(_)) => match ctx.module() {
            Some(m) => crate::exec::ops::is_subclass_or_eq_td(
                ctx, &m.type_registry, &c_name, &this_name,
            ),
            None => c_name == this_name,
        },
        // Handle-less (array / unresolved synthetic): no base chain — same identity only.
        _ => c_name == this_name,
    }
}

/// `__type_is_class(typeObj) -> bool` — true for a reference class type
/// (incl. `record`). Value types, interfaces and synthetic array Types report false.
pub(crate) fn type_is_class(ty: &Value) -> bool {
    type_handle_of(ty).is_some_and(|td| {
        !td.is_struct() && !td.is_enum()
            && td.class_flags & crate::zpkg::ir::CLASS_FLAG_INTERFACE == 0
    })
}

/// add-reflection-generic-predicates: true if the type name is a primitive
/// (keyword form like `int`/`bool`/`char`, or its BCL `Std.*` struct name).
/// `string` is NOT primitive (matches C# `typeof(string).IsPrimitive == false`).
pub(super) fn is_primitive_type_name(name: &str) -> bool {
    matches!(
        name,
        // source-keyword forms (reflection normalizes i32→int etc.)
        "int" | "long" | "short" | "byte" | "sbyte"
            | "uint" | "ulong" | "ushort" | "nint" | "nuint"
            | "float" | "double" | "bool" | "char"
            // BCL PascalCase struct names (well_known_names)
            | "Std.Int32" | "Std.Int64" | "Std.Int16" | "Std.SByte" | "Std.Byte"
            | "Std.UInt16" | "Std.UInt32" | "Std.UInt64" | "Std.IntPtr" | "Std.UIntPtr"
            | "Std.Single" | "Std.Double" | "Std.Boolean" | "Std.Char"
    )
}

/// `__type_is_generic(typeObj) -> bool` — true if the type has type parameters
/// (`Box<T>`). Mirrors C# `Type.IsGenericType`. Derived from already-loaded
/// metadata; no wire change. NB: z42 `typeof(Box<int>)` currently resolves to
/// the definition `TypeDesc` (the compiler drops instantiation args), so the
/// open-definition-vs-instantiation distinction (`IsGenericTypeDefinition`) is
/// not yet expressible and is deferred — see reflection.md.
pub(crate) fn type_is_generic(ty: &Value) -> bool {
    type_handle_of(ty)
        .map(|td| !td.type_params().is_empty() || !td.type_args().is_empty())
        .unwrap_or(false)
}

/// `__type_is_primitive(typeObj) -> bool` — true if the reflected type is a
/// primitive (see `is_primitive_type_name`). Primitive Types are name-only (no
/// `TypeDesc` handle), so read the `Name` / `__fullName` slots written by
/// `build_type` rather than going through a handle.
pub(crate) fn type_is_primitive(ty: &Value) -> bool {
    matches!(read_obj_slot(ty, "Name"),
             Value::Str(ref s) if is_primitive_type_name(s))
        || matches!(type_full_name(ty),
                    Value::Str(ref s) if is_primitive_type_name(s))
}

/// Is the given class-flag bit set on the reflected Type's `TypeDesc`?
/// Handle-less Types (primitive / array, `NativeData::None`) → false (lenient).
pub(super) fn class_flag_set(ty: &Value, bit: u8) -> bool {
    type_handle_of(ty).map(|td| td.class_flags & bit != 0).unwrap_or(false)
}

// ── complete-class-access-control: class visibility reflection (Type.Visibility) ──
// The zbc 1.33 visibility byte (0=public/1=private/2=protected/3=internal), stored
// on `TypeDesc::visibility`. A single `__type_visibility` builtin surfaces it as an
// int; z42 `Type.Visibility` wraps it in the `TypeVisibility` enum, and callers pair
// it with `Type.IsNested` (the orthogonal axis) to reconstruct C#'s top-level vs
// nested distinction. Handle-less Types (primitive / array) → Public (0): primitives
// behave as public top-level types, mirroring C#.

/// `__type_visibility(typeObj) -> int` — the reflected Type's declaration
/// visibility byte (0=public/1=private/2=protected/3=internal). Handle-less Types
/// (primitive / array) → 0 (Public).
pub(crate) fn type_visibility(ty: &Value) -> i64 {
    type_handle_of(ty).map(|td| td.visibility as i64).unwrap_or(0)
}

/// 类型查询迁 builtin ABI v2(P1-8 批次 1):纯查询、不执行 z42 代码——不压轻帧,
/// 也不标 `reenters`。`__type_get_type`(`GetType` 的 receiver 版)仍走 type_object
/// 的旧表(批次 2)。
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__type_get_method", reenters)]
    pub(crate) fn get_method(
        ctx: &VmContext, ty: &Value, name: &crate::object::Str, parameters: &Value,
    ) -> Result<Value, BuiltinError> {
        type_get_method(ctx, ty, name, parameters)
    }

    #[builtin(name = "__memberinfo_declaring_type", this = "__declaringTypeOf", reenters)]
    pub(crate) fn member_declaring_type_of(ctx: &VmContext, this: &Value) -> Value { member_declaring_type(ctx, this) }

    #[builtin(name = "__type_base", reenters)]
    pub(crate) fn base(ctx: &VmContext, ty: &Value) -> Value { type_base(ctx, ty) }

    #[builtin(name = "__type_generic_args")]
    pub(crate) fn generic_args(ctx: &VmContext, ty: &Value) -> Value { type_generic_args(ctx, ty) }

    #[builtin(name = "__type_is_generic_definition")]
    pub(crate) fn is_generic_definition(ty: &Value) -> bool { type_is_generic_definition(ty) }

    #[builtin(name = "__type_generic_definition")]
    pub(crate) fn generic_definition(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
        type_generic_definition(ctx, ty)
    }

    #[builtin(name = "__type_interfaces")]
    pub(crate) fn interfaces(ctx: &VmContext, ty: &Value) -> Value { type_interfaces(ctx, ty) }

    #[builtin(name = "__type_members")]
    pub(crate) fn members(ctx: &VmContext, ty: &Value) -> Value { type_members(ctx, ty) }

    #[builtin(name = "__type_is_nested")]
    pub(crate) fn is_nested(ty: &Value) -> bool { type_is_nested(ty) }

    #[builtin(name = "__type_declaring_type")]
    pub(crate) fn declaring_type(ctx: &VmContext, ty: &Value) -> Value { type_declaring_type(ctx, ty) }

    #[builtin(name = "__type_nested_types")]
    pub(crate) fn nested_types(ctx: &VmContext, ty: &Value) -> Value { type_nested_types(ctx, ty) }

    #[builtin(name = "__type_is_abstract")]
    pub(crate) fn is_abstract(ty: &Value) -> bool { type_is_abstract(ty) }

    #[builtin(name = "__type_is_sealed")]
    pub(crate) fn is_sealed(ty: &Value) -> bool { type_is_sealed(ty) }

    #[builtin(name = "__type_is_value_type")]
    pub(crate) fn is_value_type(ty: &Value) -> bool { type_is_value_type(ty) }

    #[builtin(name = "__type_is_record")]
    pub(crate) fn is_record(ty: &Value) -> bool { type_is_record(ty) }

    #[builtin(name = "__type_is_interface")]
    pub(crate) fn is_interface(ty: &Value) -> bool { type_is_interface(ty) }

    #[builtin(name = "__type_is_enum")]
    pub(crate) fn is_enum(ty: &Value) -> bool { type_is_enum(ty) }

    #[builtin(name = "__type_is_delegate")]
    pub(crate) fn is_delegate(ty: &Value) -> bool { type_is_delegate(ty) }

    #[builtin(name = "__type_is_union")]
    pub(crate) fn is_union(ty: &Value) -> bool { type_is_union(ty) }

    #[builtin(name = "__type_is_assignable_from")]
    pub(crate) fn is_assignable_from(ctx: &VmContext, this: &Value, c: &Value) -> bool {
        type_is_assignable_from(ctx, this, c)
    }

    #[builtin(name = "__type_is_class")]
    pub(crate) fn is_class(ty: &Value) -> bool { type_is_class(ty) }

    #[builtin(name = "__type_is_generic")]
    pub(crate) fn is_generic(ty: &Value) -> bool { type_is_generic(ty) }

    #[builtin(name = "__type_is_primitive")]
    pub(crate) fn is_primitive(ty: &Value) -> bool { type_is_primitive(ty) }

    #[builtin(name = "__type_visibility")]
    pub(crate) fn visibility(ty: &Value) -> i64 { type_visibility(ty) }
}
