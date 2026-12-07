use crate::exec::outcome::ExecOutcome;
use super::*;
use crate::zpkg::ir::AttributeRef;

/// Instantiate the user attributes of a reflected declaration in application order.
pub(crate) fn member_attributes(ctx: &VmContext, member: &Value) -> Result<Value, BuiltinError> {
    with_member_attribute_refs(ctx, member, |assembly, refs| {
        let refs = if ctx.loader().assembly_is_collectible(assembly) { &[] } else { refs };
        call_attribute_factories(ctx, refs).map_err(BuiltinError::Legacy)
    })
}

pub(crate) fn member_has_attribute(ctx: &VmContext, member: &Value, attribute_type: &Value) -> bool {
    let Some(wanted) = reflected_type_key(attribute_type) else { return false };
    with_member_attribute_refs(ctx, member, |assembly, refs| {
        let module = ctx.loader().assembly_module(assembly);
        refs.iter().any(|entry| attribute_matches(ctx, assembly, module.as_deref(), entry, &wanted, false))
    })
}

/// Select candidates from metadata before executing an attribute factory.
fn member_attribute(ctx: &VmContext, member: &Value, attribute_type: &Value) -> Result<Value, BuiltinError> {
    let Some(wanted) = reflected_type_key(attribute_type) else { return Ok(Value::Null) };
    with_member_attribute_refs(ctx, member, |assembly, refs| {
        if ctx.loader().assembly_is_collectible(assembly) { return Ok(Value::Null); }
        let Some(call_module) = ctx.module().cloned() else { return Ok(Value::Null) };
        let module = ctx.loader().assembly_module(assembly);
        for entry in refs.iter().filter(|entry| attribute_matches(ctx, assembly, module.as_deref(), entry, &wanted, true)) {
            let instance = call_attribute_factory(ctx, &call_module, entry).map_err(BuiltinError::Legacy)?;
            if matches!(instance, Value::Null) { continue; }
            // Old packages can identify the generic declaration without the applied arguments.
            // Keep the candidate rooted while asking for its precise runtime type.
            let mut roots = ProjectionRoots::new(ctx);
            let instance = roots.pin(instance);
            let actual = super::super::object::obj_get_type(ctx, &instance)?;
            if reflected_type_key(&actual).as_ref() == Some(&wanted) { return Ok(instance); }
        }
        Ok(Value::Null)
    })
}

fn attribute_matches(
    ctx: &VmContext, assembly: AssemblyId, module: Option<&Module>, entry: &AttributeRef,
    wanted: &ReflectedTypeKey, match_legacy_instances: bool,
) -> bool {
    if !is_user_attribute(entry) { return false; }
    let declaration = module.and_then(|m| m.type_registry.get(&entry.type_name).cloned())
        .or_else(|| ctx.loader().resolve_type(&entry.type_name));
    let Some(declaration) = declaration else { return false };
    let key = declaration_key(&declaration);
    if declaration.type_params().is_empty() { return &key == wanted; }
    with_attribute_data(ctx, assembly, module, entry, |data| {
        if let Some(name) = data.and_then(applied_attribute_type) {
            return SignatureScope::new(ctx, assembly, None, &[]).matches(name, wanted);
        }
        if match_legacy_instances {
            return matches!(wanted, ReflectedTypeKey::Constructed { definition, .. } if **definition == key);
        }
        &key == wanted
    })
}

fn factory_attribute_data(function: &Function) -> Option<&str> {
    function.custom_attributes().iter()
        .find(|entry| entry.type_name == "$AttributeData")
        .map(|entry| entry.factory_func.as_str())
}

fn with_attribute_data<T>(
    ctx: &VmContext, assembly: AssemblyId, module: Option<&Module>, entry: &AttributeRef,
    read: impl FnOnce(Option<&str>) -> T,
) -> T {
    if let Some(module) = module {
        let function = module.func_index.get(&entry.factory_func).and_then(|row| module.functions.get(*row));
        return read(function.and_then(factory_attribute_data));
    }
    let loader = ctx.loader();
    let function = (assembly == AssemblyId::ROOT).then(|| loader.resolve_function(&entry.factory_func)).flatten();
    read(function.as_ref().and_then(|function| factory_attribute_data(function.as_ref())))
}

fn applied_attribute_type(data: &str) -> Option<&str> {
    let (length, rest) = data.strip_prefix('1')?.split_once(':')?;
    let length: usize = length.parse().ok()?;
    if length == 0 { return None; }
    let (offset, last) = rest.char_indices().nth(length - 1)?;
    rest.get(..offset + last.len_utf8())
}

/// Fetch factory metadata in application order without executing a factory.
fn member_attribute_data(ctx: &VmContext, member: &Value) -> Value {
    with_member_attribute_refs(ctx, member, |assembly, refs| {
        let loader = ctx.loader();
        let module = loader.assembly_module(assembly);
        let mut out = Vec::with_capacity(refs.len() * 2);
        for entry in refs.iter().filter(|entry| is_user_attribute(entry)) {
            out.push(Value::Str(entry.type_name.as_str().into()));
            out.push(with_attribute_data(ctx, assembly, module.as_deref(), entry, |data| {
                data.map_or(Value::Null, |data| Value::Str(data.into()))
            }));
        }
        ctx.heap().alloc_array(out)
    })
}

fn is_user_attribute(entry: &AttributeRef) -> bool {
    !entry.type_name.starts_with('$')
}

pub(super) fn with_member_attribute_refs<T>(
    ctx: &VmContext, member: &Value, read: impl FnOnce(AssemblyId, &[AttributeRef]) -> T,
) -> T {
    if let Some(td) = type_handle_of(member) {
        let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(member));
        return read(assembly, td.custom_attributes());
    }
    let assembly = member_assembly_of(member);
    let index = &ctx.core().runtime().reflection_members;
    let handle = member_handle_of(member);
    if let Some(key) = index.method(handle) {
        return with_method_attribute_refs(ctx, &key, None, read);
    }
    let Some(key) = index.get(handle) else { return read(assembly, &[]) };
    match key.as_ref() {
        MemberKey::Field { owner, index, is_static } => {
            let Some(td) = reflected_owner_desc(ctx, member, owner) else { return read(assembly, &[]) };
            let name = if *is_static {
                td.static_fields().get(*index).map(|f| f.name.as_str())
            } else {
                td.own_fields().get(*index).map(|f| f.name.as_ref())
            };
            read(assembly, name.map_or(&[], |name| field_attribute_refs(&td, name)))
        }
        MemberKey::Property { owner, name, .. } => {
            let Some(td) = reflected_owner_desc(ctx, member, owner) else { return read(assembly, &[]) };
            read(assembly, field_attribute_refs(&td, &format!("__prop_{name}")))
        }
        MemberKey::Parameter { owner, position } => {
            let Some(key) = index.method(*owner) else { return read(assembly, &[]) };
            let host = read_obj_slot(member, "__method");
            let has_receiver = !matches!(read_obj_slot(&host, "IsStatic"), Value::Bool(true));
            with_method_attribute_refs(ctx, &key, Some(position + usize::from(has_receiver)), read)
        }
        _ => read(assembly, &[]),
    }
}

fn field_attribute_refs<'a>(td: &'a TypeDesc, name: &str) -> &'a [AttributeRef] {
    td.field_attributes().iter()
        .find(|(field, _)| field.as_ref() == name).map_or(&[], |(_, refs)| refs.as_ref())
}

fn with_method_attribute_refs<T>(
    ctx: &VmContext, key: &MethodProjectionKey, position: Option<usize>, read: impl FnOnce(AssemblyId, &[AttributeRef]) -> T,
) -> T {
    match &key.declaration {
        MethodDeclarationKey::Function(id) => {
            if let Some(f) = ctx.funcs().get(*id) {
                return read(key.assembly, function_attribute_refs(f, position));
            }
        }
        MethodDeclarationKey::AssemblyFunction(row) => {
            if let Some(module) = ctx.loader().assembly_module(key.assembly) {
                if let Some(f) = module.functions.get(*row) {
                    return read(key.assembly, function_attribute_refs(f, position));
                }
            }
        }
        MethodDeclarationKey::Symbol(name) if key.assembly == AssemblyId::ROOT => {
            if let Some(f) = ctx.loader().resolve_function(name) {
                return read(key.assembly, function_attribute_refs(f.as_ref(), position));
            }
        }
        _ => {}
    }
    read(key.assembly, &[])
}

fn function_attribute_refs(function: &Function, position: Option<usize>) -> &[AttributeRef] {
    match position {
        None => function.custom_attributes(),
        Some(position) => function.param_attributes().get(position).map_or(&[], |refs| refs.as_ref()),
    }
}

/// Build live attribute instances by invoking each synthesized factory function
/// (`() => new T(args)`) via the registered engine. Cross-zpkg factories
/// resolve via the lazy loader. Each nested activation has its own frame.
fn call_attribute_factories(ctx: &VmContext, attrs: &[AttributeRef]) -> Result<Value> {
    if attrs.is_empty() {
        return Ok(ctx.heap().alloc_array(Vec::new()));
    }
    let module = match ctx.module() {
        Some(m) => m.clone(),
        None => return Ok(ctx.heap().alloc_array(Vec::new())),
    };
    let mut roots = ProjectionRoots::new(ctx);
    let mut out = Vec::with_capacity(attrs.len());
    // Internal `$`-prefixed metadata entries have no user attribute factory.
    for entry in attrs.iter().filter(|entry| is_user_attribute(entry)) {
        out.push(roots.pin(call_attribute_factory(ctx, &module, entry)?));
    }
    Ok(ctx.heap().alloc_array(out))
}

fn call_attribute_factory(ctx: &VmContext, module: &Module, entry: &AttributeRef) -> Result<Value> {
    let Some(factory) = ctx.loader().resolve_function(&entry.factory_func) else { return Ok(Value::Null) };
    match crate::exec::invoke(ctx, module, factory.as_ref(), &[])? {
        ExecOutcome::Returned(value) => Ok(value.unwrap_or(Value::Null)),
        ExecOutcome::Thrown(value) => {
            // Preserve the exception from the attribute constructor through the builtin boundary.
            ctx.exec().set_pending_thrown(value);
            anyhow::bail!("attribute constructor threw an exception");
        }
    }
}

/// 反射 attribute 查询迁 builtin ABI v2(P1-8 批次 5)。attribute factory 是**用户写的
/// z42 构造函数**(`call_attribute_factories` 重入解释器),全部标 `reenters`(压轻帧,
/// factory 抛的异常栈与旧表一致)。
#[z42_macros::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__member_attributes", reenters)]
    pub(crate) fn member_attrs(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        member_attributes(ctx, this)
    }

    #[builtin(name = "__member_attribute", reenters)]
    pub(crate) fn single_attribute(ctx: &VmContext, this: &Value, attribute_type: &Value) -> Result<Value, BuiltinError> {
        member_attribute(ctx, this, attribute_type)
    }

    #[builtin(name = "__member_attribute_data", reenters)]
    pub(crate) fn attribute_data(ctx: &VmContext, this: &Value) -> Value {
        member_attribute_data(ctx, this)
    }

    #[builtin(name = "__member_has_attribute", reenters)]
    pub(crate) fn has_attribute(ctx: &VmContext, this: &Value, attribute_type: &Value) -> bool {
        member_has_attribute(ctx, this, attribute_type)
    }
}
