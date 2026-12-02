use super::*;

// ── Method reflection ───────────────────────────────────────────────────────

/// `__type_methods(typeObj) -> MethodInfo[]` — vtable (virtual/inherited) plus
/// declared non-virtual methods, deduped by qualified name.
pub fn type_methods(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
    let Some(td) = type_handle_of(ty) else { return Ok(ctx.heap().alloc_array(Vec::new())) };
    let mut out = Vec::new();
    let scopes = MemberScopes::new(ctx, ty, &td);
    let owner = MethodOwner::of_type(ty);
    let mut roots = ProjectionRoots::new(ctx);
    visit_method_candidates(ctx, &td, owner, |candidate| {
        let info = candidate.materialize(ctx, owner, &scopes)?;
        out.push(if scopes.has_inherited() { roots.pin(info) } else { info });
        Ok(())
    })?;
    Ok(ctx.heap().alloc_array(out))
}

pub fn type_get_method(
    ctx: &VmContext, ty: &Value, name: &str, parameter_types: &Value,
) -> Result<Value, BuiltinError> {
    let Value::Array(parameters) = parameter_types else {
        return Err(BuiltinError::Argument("GetMethod: expected a parameter type array".into()));
    };
    let parameter_keys = parameters.borrow().iter_boxed().map(|ty| {
        reflected_type_key(&ty).ok_or_else(|| BuiltinError::Argument("GetMethod: expected a parameter Type".into()))
    }).collect::<Result<Vec<_>, _>>()?;
    let Some(td) = type_handle_of(ty) else { return Ok(Value::Null) };
    let scopes = MemberScopes::new(ctx, ty, &td);
    let owner = MethodOwner::of_type(ty);
    let mut selected = None;
    visit_method_candidates(ctx, &td, owner, |candidate| {
        if candidate.source_name() == name && candidate.has_signature(ctx, owner, &scopes, &parameter_keys) {
            if selected.is_some() {
                return Err(BuiltinError::InvalidOperation(format!("GetMethod: ambiguous signature for `{name}`")));
            }
            selected = Some(candidate);
        }
        Ok(())
    })?;
    match selected {
        Some(candidate) => candidate.materialize(ctx, owner, &scopes),
        None => Ok(Value::Null),
    }
}

enum MethodCandidate<'a> {
    Function { simple: &'a str, qualified: &'a str, is_virtual: bool },
    Interface { declaration: Arc<TypeDesc>, row: usize },
}

impl MethodCandidate<'_> {
    fn source_name(&self) -> &str {
        let simple = match self {
            Self::Function { simple, .. } => simple,
            Self::Interface { declaration, row, .. } => declaration.iface_methods()[*row].name.as_str(),
        };
        simple.split('$').next().unwrap_or(simple)
    }

    fn has_signature(
        &self, ctx: &VmContext, owner: MethodOwner, scopes: &MemberScopes<'_>, wanted: &[ReflectedTypeKey],
    ) -> bool {
        let matches = |tags: &[String], subst: Option<&MemberSubst>, shadowed: &[String]| {
            let signature = SignatureScope::new(ctx, owner.assembly(), subst, shadowed);
            tags.len() == wanted.len()
                && tags.iter().zip(wanted).all(|(tag, key)| signature.matches(tag, key))
        };
        match self {
            Self::Function { qualified, .. } => owner.with_function(ctx, qualified, |function| {
                let Some(function) = function else { return false };
                let start = usize::from(!function.is_static);
                let Some(tags) = function.param_types().get(start..function.param_count) else { return false };
                let subst = scopes.for_method(qualified).or_else(|| scopes.leaf());
                matches(tags, subst, function.type_params())
            }),
            Self::Interface { declaration, row, .. } => {
                let sig = &declaration.iface_methods()[*row];
                let subst = scopes.for_class(declaration);
                matches(&sig.param_types, subst, &[])
            }
        }
    }

    fn materialize(
        self, ctx: &VmContext, owner: MethodOwner, scopes: &MemberScopes<'_>,
    ) -> Result<Value, BuiltinError> {
        match self {
            Self::Function { simple, qualified, is_virtual } => {
                let subst = scopes.for_method(qualified).or_else(|| scopes.leaf());
                build_method_info_ex(ctx, simple, qualified, is_virtual, owner, subst)
            }
            Self::Interface { declaration, row } => {
                let subst = scopes.for_class(&declaration);
                let declaring_type = subst.map_or(Value::Null, |scope| scope.reflected_type);
                let identity = method_identity(ctx, MethodDeclarationKey::Interface(declaration.id, row), owner.assembly(), &declaring_type);
                build_iface_method_info(ctx, &declaration.name, &declaration.iface_methods()[row], subst, identity, owner.assembly())
            }
        }.map_err(BuiltinError::Legacy)
    }
}

fn visit_method_candidates<'a>(
    ctx: &VmContext, td: &'a Arc<TypeDesc>, owner: MethodOwner,
    mut visit: impl FnMut(MethodCandidate<'a>) -> Result<(), BuiltinError>,
) -> Result<(), BuiltinError> {
    let mut seen = HashSet::new();
    // Virtual / inherited methods carry their simple name in the vtable.
    for (simple, qualified) in &td.vtable {
        if seen.insert(qualified.clone()) {
            visit(MethodCandidate::Function { simple, qualified, is_virtual: true })?;
        }
    }
    // Declared non-virtual methods (qualified names only). Constructors are not among
    // them — `build_type_registry` keeps them out of `own_methods` (fix-nested-ctor-key).
    for qualified in td.own_methods() {
        if seen.insert(qualified.to_string()) {
            visit(MethodCandidate::Function { simple: simple_method_name(qualified), qualified, is_virtual: false })?;
        }
    }
    // add-interface-member-reflection: an interface carries its declared method
    // signatures in `iface_methods` (its vtable/own_methods are empty — interface
    // methods have no backing Function). Build MethodInfo straight from the sigs so
    // `typeof(IFoo).GetMethods()` surfaces the interface contract.
    for (index, sig) in td.iface_methods().iter().enumerate() {
        let q = format!("{}.{}", td.name, sig.name);
        if seen.insert(q) {
            visit(MethodCandidate::Interface { declaration: td.clone(), row: index })?;
        }
    }
    // add-reflection-transitive-interface-methods: for an interface, also surface
    // the methods of its (transitive) base interfaces — `interface IBar : IFoo`
    // makes `typeof(IBar).GetMethods()` include IFoo's methods (mirrors C#, whose
    // GetMethods on an interface returns the members of the whole interface set).
    // Only for interfaces: a class already carries its concrete interface-method
    // impls in the vtable, so it must not pull in the abstract sigs as extra
    // MethodInfos. BFS the base-interface closure (same walk as GetInterfaces),
    // qualifying each method by its *declaring* interface so dedup is per-source.
    if td.class_flags & crate::zpkg::ir::CLASS_FLAG_INTERFACE != 0 {
        let module = ctx.loader().assembly_module(owner.assembly());
        let resolve = |name: &str| match &module {
            Some(module) => module.type_registry.get(name).cloned(),
            None => ctx.loader().resolve_type(name),
        };
        let mut queue: VecDeque<String> =
            td.interfaces().iter().map(|s| s.to_string()).collect();
        let mut seen_ifaces: HashSet<String> = HashSet::new();
        while let Some(name) = queue.pop_front() {
            if !seen_ifaces.insert(name.clone()) {
                continue;
            }
            if let Some(itd) = resolve(&name) {
                for (index, sig) in itd.iface_methods().iter().enumerate() {
                    let q = format!("{}.{}", itd.name, sig.name);
                    if seen.insert(q) {
                        visit(MethodCandidate::Interface { declaration: itd.clone(), row: index })?;
                    }
                }
                for bi in itd.interfaces() {
                    queue.push_back(bi.to_string());
                }
            }
        }
    }
    Ok(())
}

/// `__type_constructors(typeObj) -> ConstructorInfo[]` enumerates the declaration's
/// constructor keys from its runtime descriptor, including lazily loaded root packages.
pub fn type_constructors(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
    // Only types registered in the executing VM may use its qualified function lookup.
    // A Type from a collectible assembly can share a name with an unrelated root type.
    let td = type_handle_of(ty).and_then(|td| ctx.types().get(td.id));
    let Some(td) = td else { return Ok(ctx.heap().alloc_array(Vec::new())); };

    let subst = member_subst(ty);
    let owner = type_value_name(ty).unwrap_or_else(|| td.name.clone());
    let mut out = Vec::with_capacity(td.own_constructors().len());
    for key in td.own_constructors() {
        out.push(build_ctor_info(ctx, key, &owner, subst.as_ref()).map_err(BuiltinError::Legacy)?);
    }
    Ok(ctx.heap().alloc_array(out))
}

/// Build a `ConstructorInfo` for the constructor function `qualified`
/// (`<ClassFQN>.<SimpleName>[$N]`). Reuses `build_param_infos`; a constructor is never
/// static, has no return type, and its user-facing `Name` is the class simple name.
pub(super) fn build_ctor_info(
    ctx: &VmContext, qualified: &str, owner: &str, subst: Option<&MemberSubst>,
) -> Result<Value> {
    let simple_full = simple_method_name(qualified);
    let simple = simple_full.split('$').next().unwrap_or(simple_full);
    let resolved = ctx.loader().resolve_function(qualified);
    let function = resolved.as_ref().map(AsRef::as_ref);
    let declaring_type = subst.map_or(Value::Null, |scope| scope.reflected_type);
    let handle = intern_member(ctx, MemberKey::Constructor(MethodProjectionKey {
        declaration: MethodOwner::Root.declaration(ctx, qualified, function),
        declaring_type: reflected_type_key(&declaring_type),
        arguments: None,
        assembly: AssemblyId::ROOT,
    }));
    let signature = SignatureScope::new(ctx, AssemblyId::ROOT, subst, &[]);
    let (params, _is_static, _ret, _vis, _mf, _sig_found) =
        build_param_infos_ex(ctx, function, qualified, false, &signature)?;
    let params_arr = ctx.heap().alloc_array(params);
    let ctor = alloc_member(
        ctx,
        STD_REFLECTION_CONSTRUCTORINFO,
        &[
            ("Name", Value::Str(simple.to_string().into())),
            ("IsStatic", Value::Bool(false)),
            ("__parameters", params_arr),
            ("__declaringType", declaring_type),
        ],
        handle,
        AssemblyId::ROOT,
    )?;
    write_legacy_name(ctx, &ctor, "__qualified", || Value::Str(qualified.into()));
    write_legacy_name(ctx, &ctor, "__owner", || Value::Str(owner.into()));
    stamp_param_methods(ctx, &params_arr, &ctor);
    Ok(ctor)
}

/// `receiverless`: the caller knows the function takes no receiver (a free / top-level
/// function — `Assembly.GetFunctions`). Its `Function.is_static` is not set (the flag is
/// written for static *class* methods only), so without this the first parameter would be
/// mistaken for `this` and the MethodInfo would report `IsStatic == false`.
fn build_param_infos_ex(
    ctx: &VmContext,
    function: Option<&Function>,
    qualified: &str,
    receiverless: bool,
    signature: &SignatureScope<'_>,
) -> Result<(Vec<Value>, bool, String, u8, u8, bool)> {
    match function {
        Some(f) => {
            let fn_is_static = f.is_static || receiverless;
            // Instance methods / constructors carry `this` at param 0 — skip it.
            let start = if fn_is_static { 0 } else { 1 };
            // PR6: parameter defaults now persist as the `$Default` param attr-ref
            // sentinel (a ConstBlob), superseding the retired SIGS `default_kind` tuple
            // (z42c now writes kind 0 for all params). Read it per physical param; the
            // legacy `param_defaults` match stays as a fallback for zpkgs built by an
            // older z42c (which wrote kinds but no `$Default`).
            let param_attrs = f.param_attributes();
            let param_types = f.param_types();
            let sigs_names = f.param_names();
            let use_debug_names = sigs_names.len() != f.param_count
                || sigs_names.iter().all(String::is_empty);
            let debug_names = use_debug_names.then(|| debug_parameter_names(f));
            let param_defaults = f.param_defaults();
            let mut params = Vec::new();
            for i in start..f.param_count {
                let tag = param_types.get(i).map(|s| s.as_str()).unwrap_or("?");
                let pos = (i - start) as i64;   // logical position (0-based, excludes `this`)
                // Keep the logical position as the fallback name.
                let name = match &debug_names {
                    Some(names) => names.get(i).copied(),
                    None => sigs_names.get(i).map(String::as_str),
                };
                let name = name.filter(|name| !name.is_empty())
                    .map_or_else(|| format!("arg{pos}"), str::to_owned);
                // add-param-metadata: IsOptional / IsParams (logical position) + DefaultValue.
                let is_optional = (pos as u16) >= f.min_arg;
                let is_params = f.params_from != 0xFF && pos as u8 == f.params_from;
                let default_value = param_default_from_blob(param_attrs, i).unwrap_or_else(|| {
                    // Fallback: legacy SIGS default_kind tuple (only nonzero for zpkgs
                    // built by a pre-PR6 z42c; current z42c writes kind 0 everywhere).
                    match param_defaults.get(i) {
                        Some((1, _, _)) => Value::Null,
                        Some((2, iv, _)) => Value::I64(*iv),
                        Some((3, iv, _)) => Value::F64(f64::from_bits(*iv as u64)),
                        Some((4, iv, _)) => Value::Bool(*iv != 0),
                        Some((5, _, sv)) => Value::Str(sv.clone().into()),
                        _ => Value::Null, // kind 0 = no (foldable) default
                    }
                });
                let parameter = alloc_named(
                    ctx,
                    STD_REFLECTION_PARAMINFO,
                    &[
                        ("Name", Value::Str(name.into())),
                        ("ParameterType", signature.materialize(tag)),
                        ("Position", Value::I64(pos)),
                        ("IsOptional", Value::Bool(is_optional)),
                        ("IsParams", Value::Bool(is_params)),
                        ("DefaultValue", default_value),
                    ],
                )?;
                write_legacy_name(ctx, &parameter, "__qualified", || Value::Str(qualified.into()));
                params.push(parameter);
            }
            Ok((params, fn_is_static, f.ret_type.clone(), f.visibility, f.method_flags, true))
        }
        None => Ok((Vec::new(), false, "void".to_string(), 0, 0, false)),
    }
}

/// Build a `MethodInfo` by resolving the backing `Function` for its signature.
/// Missing Function (extern/native or unresolved) → name-only MethodInfo.
pub(crate) fn build_method_info(
    ctx: &VmContext,
    simple: &str,
    qualified: &str,
    is_virtual: bool,
) -> Result<Value> {
    build_method_info_ex(ctx, simple, qualified, is_virtual, MethodOwner::Root, None)
}

/// MethodInfo for a free (top-level) function: no receiver, `IsStatic == true`.
pub(crate) fn build_free_function_info(
    ctx: &VmContext, simple: &str, qualified: &str, assembly: AssemblyId,
) -> Result<Value> {
    build_method_info_ex(ctx, simple, qualified, false, MethodOwner::FreeFunction(assembly), None)
}

#[derive(Clone, Copy)]
pub(super) enum MethodOwner {
    Root,
    AssemblyType(AssemblyId),
    FreeFunction(AssemblyId),
}

impl MethodOwner {
    fn of_type(ty: &Value) -> Self {
        let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
        if assembly == AssemblyId::ROOT { Self::Root } else { Self::AssemblyType(assembly) }
    }

    fn assembly(self) -> AssemblyId {
        match self {
            Self::Root => AssemblyId::ROOT,
            Self::AssemblyType(assembly) | Self::FreeFunction(assembly) => assembly,
        }
    }

    fn declaration(self, ctx: &VmContext, name: &str, function: Option<&Function>) -> MethodDeclarationKey {
        match self {
            Self::Root => function.and_then(|f| f.id.get()).map(MethodDeclarationKey::Function),
            Self::AssemblyType(assembly) | Self::FreeFunction(assembly) => ctx.loader()
                .assembly_function_index(assembly, name).map(MethodDeclarationKey::AssemblyFunction),
        }.unwrap_or_else(|| MethodDeclarationKey::Symbol(name.into()))
    }

    fn with_function<R>(self, ctx: &VmContext, name: &str, read: impl FnOnce(Option<&Function>) -> R) -> R {
        if let Some(module) = ctx.loader().assembly_module(self.assembly()) {
            let function = module.func_index.get(name).and_then(|&row| module.functions.get(row));
            return read(function);
        }
        let linked = ctx.loader().resolve_function(name);
        read(linked.as_ref().map(AsRef::as_ref))
    }
}

pub(super) fn declaration_name(
    ctx: &VmContext, declaration: &MethodDeclarationKey, assembly: AssemblyId,
) -> Option<Arc<str>> {
    match declaration {
        MethodDeclarationKey::Function(id) => Some(ctx.funcs().get(*id)?.name.as_str().into()),
        MethodDeclarationKey::AssemblyFunction(row) => {
            let module = ctx.loader().assembly_module(assembly)?;
            Some(module.functions.get(*row)?.name.as_str().into())
        }
        MethodDeclarationKey::Symbol(name) => Some(name.clone()),
        MethodDeclarationKey::Interface(id, row) => {
            let td = ctx.types().get_arc(*id).or_else(|| {
                let module = ctx.loader().assembly_module(assembly)?;
                module.type_registry.values().find(|td| td.id == *id).cloned()
            })?;
            Some(format!("{}.{}", td.name, td.iface_methods().get(*row)?.name).into())
        }
    }
}

pub(super) fn reflected_method_name(ctx: &VmContext, method: &Value) -> Option<Arc<str>> {
    let members = &ctx.core().runtime().reflection_members;
    let key = members.method(member_handle_of(method))?;
    declaration_name(ctx, &key.declaration, key.assembly)
}

fn method_identity(
    ctx: &VmContext, declaration: MethodDeclarationKey, assembly: AssemblyId, declaring_type: &Value,
) -> i64 {
    intern_member(ctx, MemberKey::Method(MethodProjectionKey {
        declaration, declaring_type: reflected_type_key(declaring_type), arguments: None, assembly,
    }))
}

pub(super) fn build_method_info_ex(
    ctx: &VmContext,
    simple: &str,
    qualified: &str,
    is_virtual: bool,
    owner: MethodOwner,
    subst: Option<&MemberSubst>,
) -> Result<Value> {
    owner.with_function(ctx, qualified, |function| {
        materialize_function(ctx, simple, qualified, is_virtual, owner, subst, function)
    })
}

fn materialize_function(
    ctx: &VmContext, simple: &str, qualified: &str, is_virtual: bool, owner: MethodOwner,
    subst: Option<&MemberSubst>, function: Option<&Function>,
) -> Result<Value> {
    // stabilize-dispatch-keys (方案A): dispatch keys now carry a
    // full `$N$types` mangle suffix for every method (vtable slots + own_methods
    // keys included), so the derived `simple` name may be e.g. `Foo$1$int`.
    // Reflection presents the source-level name — strip the mangle suffix for
    // the user-facing `MethodInfo.Name` (dispatch still uses `qualified`).
    let simple = simple.split('$').next().unwrap_or(simple);
    let type_param_names = function.map_or(&[][..], |f| f.type_params());
    let receiverless = matches!(owner, MethodOwner::FreeFunction(..));
    let signature = SignatureScope::new(ctx, owner.assembly(), subst, type_param_names);
    let (params, is_static, ret_tag, visibility, method_flags, sig_found) =
        build_param_infos_ex(ctx, function, qualified, receiverless, &signature)?;
    let declaring_type = subst.filter(|scope| scope.applies_to(qualified))
        .map_or(Value::Null, |scope| scope.reflected_type);
    let identity = method_identity(ctx, owner.declaration(ctx, qualified, function), owner.assembly(), &declaring_type);
    // add-method-modifiers (unify P1-c): IsVirtual authoritative from the flag
    // (bit0) WHEN a SIGS entry was resolved — z42 lists every method (virtual or
    // not) in the vtable, so vtable-presence alone over-reports. Fall back to the
    // vtable-presence hint only for methods with no resolvable SIGS (synthesized).
    // IsAbstract from bit1.
    let is_virtual_flag = if sig_found {
        (method_flags & crate::zpkg::ir::METHOD_FLAG_VIRTUAL) != 0
    } else {
        is_virtual
    };
    let is_abstract_flag = (method_flags & crate::zpkg::ir::METHOD_FLAG_ABSTRACT) != 0;
    // impl-sealed-semantics-devirt: MethodInfo.IsSealed from METHOD_FLAG_SEALED (bit2).
    let is_sealed_flag = (method_flags & crate::zpkg::ir::METHOD_FLAG_SEALED) != 0;
    // add-reflective-invoke: method-level generic type parameters (definition state).
    // A freshly-reflected MethodInfo is a generic method *definition* iff it declares
    // type params; MakeGenericMethod produces a *constructed* MethodInfo (sets __typeArgs
    // + clears IsGenericMethodDefinition). __typeParamNames backs GetGenericArguments()
    // for the definition (placeholder Types built from the names).
    let is_generic_method = !type_param_names.is_empty();
    let tp_name_values: Vec<Value> = type_param_names
        .iter()
        .map(|n| Value::Str(n.clone().into()))
        .collect();
    let tp_names_arr = ctx.heap().alloc_array(tp_name_values);
    let params_arr = ctx.heap().alloc_array(params);
    let method = alloc_member(
        ctx,
        STD_REFLECTION_METHODINFO,
        &[
            ("Name", Value::Str(simple.to_string().into())),
            ("ReturnType", signature.materialize(&ret_tag)),
            ("IsStatic", Value::Bool(is_static)),
            ("IsVirtual", Value::Bool(is_virtual_flag)),
            // add-method-modifiers (unify P1-c): abstract methods (bit1).
            ("IsAbstract", Value::Bool(is_abstract_flag)),
            // impl-sealed-semantics-devirt: sealed methods (bit2).
            ("IsSealed", Value::Bool(is_sealed_flag)),
            // add-member-visibility (unify P1-b): 0=public / 1=private /
            // 2=protected. `protected` reports neither (mirrors C# IsFamily).
            ("IsPublic", Value::Bool(visibility == 0)),
            ("IsPrivate", Value::Bool(visibility == 1)),
            // add-reflective-invoke: generic-method reflection (definition state).
            ("IsGenericMethod", Value::Bool(is_generic_method)),
            ("IsGenericMethodDefinition", Value::Bool(is_generic_method)),
            ("__typeParamNames", tp_names_arr),
            ("__parameters", params_arr),
            ("__declaringType", declaring_type),
        ],
        identity,
        owner.assembly(),
    )?;
    write_legacy_name(ctx, &method, "__qualified", || Value::Str(qualified.into()));
    stamp_param_methods(ctx, &params_arr, &method);
    Ok(method)
}

/// add-interface-member-reflection: build a `MethodInfo` for an interface-declared
/// method straight from its signature (`IfaceMethodSig`). Interface methods have
/// NO backing `Function` (no body — not in SIGS/FUNC), so unlike `build_method_info`
/// this reads the return/param types from the signature block. Interface methods
/// are implicitly public, instance, abstract, and virtual. Parameters carry types
/// but no source names (`arg{n}`) — the block records types only.
pub(super) fn build_iface_method_info(
    ctx: &VmContext,
    iface_fqn: &str,
    sig: &crate::zpkg::ir::IfaceMethodSig,
    subst: Option<&MemberSubst>,
    identity: i64,
    assembly: AssemblyId,
) -> Result<Value> {
    let simple = sig.name.split('$').next().unwrap_or(&sig.name);
    let qualified = format!("{iface_fqn}.{}", sig.name);
    let legacy_name = || Value::Str(qualified.as_str().into());
    let declaring_type = subst.map_or(Value::Null, |scope| scope.reflected_type);
    let signature = SignatureScope::new(ctx, assembly, subst, &[]);
    let mut params = Vec::with_capacity(sig.param_types.len());
    for (i, ptype) in sig.param_types.iter().enumerate() {
        let pos = i as i64;
        let parameter = alloc_named(
            ctx,
            STD_REFLECTION_PARAMINFO,
            &[
                ("Name", Value::Str(format!("arg{pos}").into())),
                ("ParameterType", signature.materialize(ptype)),
                ("Position", Value::I64(pos)),
                ("IsOptional", Value::Bool(false)),
                ("IsParams", Value::Bool(false)),
                ("DefaultValue", Value::Null),
            ],
        )?;
        write_legacy_name(ctx, &parameter, "__qualified", legacy_name);
        params.push(parameter);
    }
    let params_arr = ctx.heap().alloc_array(params);
    let method = alloc_member(
        ctx,
        STD_REFLECTION_METHODINFO,
        &[
            ("Name", Value::Str(simple.to_string().into())),
            ("ReturnType", signature.materialize(&sig.ret_type)),
            ("IsStatic", Value::Bool(false)),
            ("IsVirtual", Value::Bool(true)),
            ("IsAbstract", Value::Bool(true)),
            // impl-sealed-semantics-devirt: interface methods are never sealed.
            ("IsSealed", Value::Bool(false)),
            ("IsPublic", Value::Bool(true)),
            ("IsPrivate", Value::Bool(false)),
            ("__parameters", params_arr),
            ("__declaringType", declaring_type),
        ],
        identity,
        assembly,
    )?;
    write_legacy_name(ctx, &method, "__qualified", legacy_name);
    stamp_param_methods(ctx, &params_arr, &method);
    Ok(method)
}

/// Stamp every `ParameterInfo` in `params_arr` with `__method = method` so
/// `ParameterInfo.Method` answers without re-resolving the qualified name.
/// Parameters are published *before* their owner — a method object lists
/// `__parameters` while each parameter lists the method (chicken-and-egg) — so
/// every build site stamps right after its `alloc_named`. VM-made values only
/// (the `write_published_slot` contract); the objects are fresh nursery
/// allocations, making the barrier cheap.
pub(super) fn stamp_param_methods(ctx: &VmContext, params_arr: &Value, method: &Value) {
    let Value::Array(arr) = params_arr else { return };
    for (position, param) in arr.borrow().iter_boxed().enumerate() {
        stamp_parameter(ctx, &param, method, position);
    }
}

pub(super) fn stamp_parameter(ctx: &VmContext, parameter: &Value, owner: &Value, position: usize) {
    let handle = member_handle_of(owner);
    if handle != 0 {
        let handle = intern_member(ctx, MemberKey::Parameter { owner: handle, position });
        write_published_slot(ctx, parameter, "__handle", &Value::I64(handle));
    }
    write_published_slot(ctx, parameter, "__method", owner);
}

/// `MakeGenericMethod` must not alias the definition's `ParameterInfo` objects:
/// copy each one into a fresh object repointing `__method` to the constructed
/// `MethodInfo` (the definition's own parameters keep their original owner).
/// Signature slots are copied verbatim — parameter types are NOT re-projected
/// through the bound arguments (pre-existing sharing semantics).
pub(super) fn reown_params(ctx: &VmContext, def_params: &Value, method: &Value) -> Result<Value> {
    let Value::Array(arr) = def_params else { return Ok(def_params.clone()) };
    let mut out = Vec::with_capacity(arr.borrow().len());
    for def in arr.borrow().iter_boxed() {
        out.push(alloc_named(
            ctx,
            STD_REFLECTION_PARAMINFO,
            &[
                ("Name", read_type_slot_of(&def, "Name")),
                ("ParameterType", read_type_slot_of(&def, "ParameterType")),
                ("Position", read_type_slot_of(&def, "Position")),
                ("IsOptional", read_type_slot_of(&def, "IsOptional")),
                ("IsParams", read_type_slot_of(&def, "IsParams")),
                ("DefaultValue", read_type_slot_of(&def, "DefaultValue")),
                ("__qualified", read_type_slot_of(&def, "__qualified")),
                ("__method", method.clone()),
            ],
        )?);
    }
    let params = ctx.heap().alloc_array(out);
    stamp_param_methods(ctx, &params, method);
    Ok(params)
}

/// With no authoritative SIGS names, use the last DBUG name at each argument register.
fn debug_parameter_names(f: &Function) -> Vec<&str> {
    let mut names = vec![""; f.param_count];
    for local in f.local_vars() {
        if let Some(name) = names.get_mut(local.reg as usize) {
            *name = local.name.as_str();
        }
    }
    names
}

/// PR6: read the `$Default` param attr-ref sentinel (a ConstBlob) for physical
/// parameter `idx` and decode it into a reflection `DefaultValue`. Returns `None`
/// when the param has no `$Default` (→ caller falls back to the legacy kind tuple).
fn param_default_from_blob(
    param_attrs: &[Box<[crate::zpkg::ir::AttributeRef]>],
    idx: usize,
) -> Option<Value> {
    let attrs = param_attrs.get(idx)?;
    attrs
        .iter()
        .find(|a| a.type_name == "$Default")
        .and_then(|a| decode_const_blob_scalar(&a.factory_func))
}

/// Decode a scalar `ConstBlob` (mirrors the z42 `ConstBlob` encoder in
/// `ConstBlob.z42`) into a reflection value. Scalars `n`/`b`/`i`/`c`/`f`/`s` are
/// materialized; aggregates `e` (enum) / `a` (array) / `t` (struct) reflect as
/// `Null` (Deferred — only scalars are surfaced). Malformed → `None`.
fn decode_const_blob_scalar(blob: &str) -> Option<Value> {
    // Char-indexed to match z42's char-based `_seg` length prefix.
    let chars: Vec<char> = blob.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let mut pos = 0usize;
    let tag = chars[pos];
    pos += 1;
    // Read a `<len>:<content>` segment (len = char count of content).
    fn read_seg(chars: &[char], pos: &mut usize) -> Option<String> {
        let mut colon = *pos;
        while colon < chars.len() && chars[colon] != ':' {
            colon += 1;
        }
        if colon >= chars.len() {
            return None;
        }
        let len: usize = chars[*pos..colon].iter().collect::<String>().parse().ok()?;
        *pos = colon + 1;
        if *pos + len > chars.len() {
            return None;
        }
        let content: String = chars[*pos..*pos + len].iter().collect();
        *pos += len;
        Some(content)
    }
    match tag {
        'n' => Some(Value::Null),
        'b' => chars.get(pos).map(|c| Value::Bool(*c == '1')),
        'i' => read_seg(&chars, &mut pos)
            .and_then(|s| s.parse::<i64>().ok())
            .map(Value::I64),
        'c' => read_seg(&chars, &mut pos)
            .and_then(|s| s.parse::<u32>().ok())
            .and_then(char::from_u32)
            .map(Value::Char),
        'f' => read_seg(&chars, &mut pos)
            .and_then(|s| s.parse::<f64>().ok())
            .map(Value::F64),
        's' => read_seg(&chars, &mut pos).map(|s| Value::Str(s.into())),
        // Aggregates: present but Deferred → Null (don't fall through to kind).
        'e' | 'a' | 't' => Some(Value::Null),
        _ => None,
    }
}

/// 成员列举迁 builtin ABI v2(P1-8 批次 5):纯合成(FieldInfo / MethodInfo /
/// ConstructorInfo / PropertyInfo 数组),不执行 z42 代码,不压轻帧。
#[z42_macros::builtins]
pub mod typed {
    use super::*;

    #[builtin(name = "__type_methods", reenters)]
    pub fn methods_of(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
        type_methods(ctx, ty)
    }

    #[builtin(name = "__type_constructors")]
    pub fn ctors_of(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
        type_constructors(ctx, ty)
    }
}
