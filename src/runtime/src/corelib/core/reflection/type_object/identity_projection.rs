use super::*;

pub(in super::super) fn descriptor_from_key(
    ctx: &VmContext, key: &ReflectedTypeKey, assembly: AssemblyId,
) -> Option<(Arc<TypeDesc>, AssemblyId)> {
    match key {
        ReflectedTypeKey::Constructed { definition, .. } => descriptor_from_key(ctx, definition, assembly),
        ReflectedTypeKey::Definition(id) => {
            let loader = ctx.loader();
            if assembly != AssemblyId::ROOT {
                if let Some(module) = loader.assembly_module(assembly) {
                    if let Some(td) = module.type_registry.values().find(|td| td.id == *id) {
                        return Some((td.clone(), assembly));
                    }
                }
            }
            ctx.types().get_arc(*id).map(|td| (td, AssemblyId::ROOT))
                .or_else(|| loader.reflection_type_by_id(*id, assembly))
        }
        ReflectedTypeKey::Symbol(name) => {
            let td = ctx.loader().resolve_type(name)?;
            (declaration_key(&td) == *key).then_some((td, AssemblyId::ROOT))
        }
        _ => None,
    }
}

/// Materialize the same type identity even if a formerly unresolved name can now
/// be bound. Every component is resolved by its recorded identity.
pub(in crate::corelib::core) fn type_from_identity(
    ctx: &VmContext, key: &ReflectedTypeKey, assembly: AssemblyId,
) -> Option<Value> {
    let stamped = |ty, assembly| {
        if assembly != AssemblyId::ROOT {
            super::super::super::assemblyloadcontext::set_type_asm_id(&ty, assembly);
        }
        ty
    };
    match key {
        ReflectedTypeKey::Definition(_) => {
            let (td, assembly) = descriptor_from_key(ctx, key, assembly)?;
            Some(stamped(make_type_object(ctx, td), assembly))
        }
        ReflectedTypeKey::Symbol(name) => Some(descriptor_from_key(ctx, key, assembly).map_or_else(
            || build_type(ctx, &type_simple_name(name), name, type_shape(ctx, None, key.clone())),
            |(td, _)| make_type_object(ctx, td),
        )),
        ReflectedTypeKey::Array(None) => Some(make_type_from_name(ctx, "[]")),
        ReflectedTypeKey::Array(Some(element)) => {
            let element = type_from_identity(ctx, element, assembly)?;
            let name = type_value_arg_name(&element)?;
            Some(make_array_type(ctx, &name, element))
        }
        ReflectedTypeKey::Constructed { definition, arguments } => {
            let (td, name, owner_assembly) = if let ReflectedTypeKey::Symbol(name) = definition.as_ref() {
                (None, name.to_string(), AssemblyId::ROOT)
            } else {
                let (td, owner_assembly) = descriptor_from_key(ctx, definition, assembly)?;
                let name = td.name.clone();
                (Some(td), name, owner_assembly)
            };
            let mut roots = ProjectionRoots::new(ctx);
            let args = arguments.iter().map(|key| {
                type_from_identity(ctx, key, assembly).map(|arg| roots.pin(arg))
            }).collect::<Option<Vec<_>>>()?;
            Some(stamped(build_constructed_type(ctx, td, name, args), owner_assembly))
        }
    }
}

pub(in super::super) fn member_assemblies(ctx: &VmContext, declaring_type: &Value, assembly: AssemblyId) -> NativeData {
    let mut dependencies = Vec::new();
    collect_assemblies(declaring_type, assembly, &mut dependencies);
    dependencies.retain(|&assembly| ctx.loader().assembly_is_collectible(assembly));
    if !dependencies.is_empty() {
        NativeData::MemberProjection { assembly, dependencies: dependencies.into() }
    } else if assembly != AssemblyId::ROOT {
        NativeData::MemberAssembly(assembly)
    } else {
        NativeData::None
    }
}

pub(in crate::corelib::core) fn has_collectible_component(ctx: &VmContext, ty: &Value) -> bool {
    let mut dependencies = Vec::new();
    collect_assemblies(ty, AssemblyId::ROOT, &mut dependencies);
    dependencies.into_iter().any(|id| ctx.loader().assembly_is_collectible(id))
}

fn collect_assemblies(ty: &Value, owner: AssemblyId, dependencies: &mut Vec<AssemblyId>) {
    let assembly = super::super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
    if assembly != AssemblyId::ROOT && assembly != owner && !dependencies.contains(&assembly) {
        dependencies.push(assembly);
    }
    if !matches!(ty, Value::Object(_)) {
        return;
    }
    collect_assemblies(&read_obj_slot(ty, "__elementType"), owner, dependencies);
    if let Value::Array(arguments) = read_obj_slot(ty, "__typeArgs") {
        for argument in arguments.borrow().iter_boxed() {
            collect_assemblies(&argument, owner, dependencies);
        }
    }
}

pub(in super::super) fn projected_declaring_type(ctx: &VmContext, member: &Value) -> Option<Value> {
    let index = &ctx.core().runtime().reflection_members;
    let key = index.get(member_handle_of(member))?;
    let owner = match key.as_ref() {
        MemberKey::Method(key) | MemberKey::Constructor(key) => key.declaring_type.as_ref()?,
        MemberKey::Field { owner, .. } | MemberKey::Property { owner, .. } => owner,
        _ => return None,
    };
    if !matches!(owner, ReflectedTypeKey::Constructed { .. }) {
        return None;
    }
    type_from_identity(ctx, owner, member_assembly_of(member))
}

/// Find the owner portion of a function name. The owner's arity suffix and
/// dots in its type arguments are part of the owner.
pub(in super::super) fn declaration_owner_name(qualified: &str) -> Option<&str> {
    let mut depth = 0;
    let mut separator = None;
    for (offset, ch) in qualified.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            '.' if depth == 0 => separator = Some(offset),
            '$' if depth == 0 => {
                let suffix = &qualified[offset + 1..];
                let arity = suffix.trim_start_matches(|ch: char| ch.is_ascii_digit());
                if arity.is_empty() || arity.starts_with('$') { break; }
            }
            _ => {}
        }
    }
    separator.map(|offset| &qualified[..offset])
}
