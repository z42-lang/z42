use super::*;
use crate::zpkg::ir::AttributeRef;

// ── Attribute reflection (C3 add-attribute-reflection) ──────────────────────

/// `__type_custom_attributes(typeObj) -> Std.Attribute[]` — live attribute
/// instances for this type's user attributes, in application order.
///
/// Each attribute is built by invoking its compiler-synthesized factory
/// `() => new T(args)` (a normal z42 function) via the registered engine. Attribute
/// construction is thus fully statically known (known class, known constructor,
/// constant args baked into the factory body) — no runtime `Activator`/`Invoke`
/// and no generic instantiation. Re-entering the registered engine keeps each activation in its own frame.
///
/// The VM publishes and invalidates the managed result under the descriptor's
/// publication lock. Factories run outside that lock and keep their results rooted.
pub fn type_custom_attributes(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
    let cached = read_type_slot_of(ty, "__attributeCache");
    if matches!(cached, Value::Array(_)) { return Ok(cached); }
    let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
    let descriptor = type_handle_of(ty);
    let mut roots = ProjectionRoots::new(ctx);
    let attributes = roots.pin(match &descriptor {
        Some(td) if !ctx.loader().assembly_is_collectible(assembly) => {
            call_attribute_factories(ctx, td.custom_attributes()).map_err(BuiltinError::Legacy)?
        }
        _ => ctx.heap().alloc_array(Vec::new()),
    });
    let cache = &ctx.core().runtime().reflection_types;
    if let Some(td) = descriptor.as_ref().filter(|td| ctx.types().get(td.id).is_some()) {
        return ctx.types().with_current(td, || cache.store_attributes(ctx.heap(), ty, Some(td.id), attributes))
            .unwrap_or(Ok(attributes)).map_err(BuiltinError::Legacy);
    }
    cache.store_attributes(ctx.heap(), ty, None, attributes).map_err(BuiltinError::Legacy)
}

pub fn member_attributes(ctx: &VmContext, member: &Value) -> Result<Value, BuiltinError> {
    if reflected_type_key(member).is_some() {
        return type_custom_attributes(ctx, member);
    }
    with_member_attribute_refs(ctx, member, |assembly, refs| {
        let refs = if ctx.loader().assembly_is_collectible(assembly) { &[] } else { refs };
        call_attribute_factories(ctx, refs).map_err(BuiltinError::Legacy)
    })
}

pub fn member_has_attribute(ctx: &VmContext, member: &Value, attribute_type: &Value) -> bool {
    let Some(wanted) = reflected_type_key(attribute_type) else { return false };
    with_member_attribute_refs(ctx, member, |assembly, refs| {
        let module = ctx.loader().assembly_module(assembly);
        refs.iter().any(|entry| {
            if !is_user_attribute(entry) {
                return false;
            }
            let declaration = module.as_ref().and_then(|m| m.type_registry.get(&entry.type_name).cloned())
                .or_else(|| ctx.loader().resolve_type(&entry.type_name));
            declaration.is_some_and(|declaration| {
                if declaration.type_params().is_empty() {
                    return declaration_key(&declaration) == wanted;
                }
                with_attribute_data(ctx, assembly, module.as_deref(), entry, |data| match data.and_then(applied_attribute_type) {
                    Some(name) => SignatureScope::new(ctx, assembly, None, &[]).matches(name, &wanted),
                    None => declaration_key(&declaration) == wanted,
                })
            })
        })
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
            let host = read_type_slot_of(member, "__method");
            let has_receiver = !matches!(read_type_slot_of(&host, "IsStatic"), Value::Bool(true));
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

/// `__method_custom_attributes(qualified) -> Std.Attribute[]` — live attribute
/// instances for the method with the given qualified function name. C3b: the
/// z42 `MethodInfo` passes its hidden `__qualified` name; the builtin resolves
/// the backing `Function` (`RuntimeLoader::resolve_function`) and calls each
/// of its attribute factories. Same factory-call mechanism as the class path.
pub fn method_custom_attributes(ctx: &VmContext, _this: &Value, qualified: &crate::object::string::vstr::Str) -> Result<Value, BuiltinError> {
    let qualified = qualified.to_string();
    let attrs: Vec<crate::zpkg::ir::AttributeRef> = ctx
        .loader().resolve_function(&qualified)
        .map(|f| f.as_ref().custom_attributes().to_vec())
        .unwrap_or_default();
    call_attribute_factories(ctx, &attrs).map_err(BuiltinError::Legacy)
}

/// `__field_custom_attributes(qualified) -> Std.Attribute[]` — live attribute
/// instances for the field named by "<Class>.<Field>" (FieldInfo passes its
/// hidden `__qualified`). Instance fields can be listed on a derived class,
/// so use the declaring class's attribute table before calling each factory.
pub fn field_custom_attributes(ctx: &VmContext, _this: &Value, qualified: &crate::object::string::vstr::Str) -> Result<Value, BuiltinError> {
    let qualified = qualified.to_string();
    // Split "<Class>.<Field>" at the last dot.
    let dot = match qualified.rfind('.') {
        Some(d) => d,
        None => return Ok(ctx.heap().alloc_array(Vec::new())),
    };
    let (class, field) = (&qualified[..dot], &qualified[dot + 1..]);
    let resolve = |name: &str| {
        ctx.loader().resolve_type(name)
    };
    let mut current = resolve(class);
    let mut seen = HashSet::new();
    while let Some(td) = current {
        if let Some((_, refs)) = td.field_attributes().iter().find(|(name, _)| name.as_ref() == field) {
            return call_attribute_factories(ctx, refs).map_err(BuiltinError::Legacy);
        }
        let Some(base) = td.base_name.as_deref().filter(|name| *name != STD_OBJECT) else {
            break;
        };
        if td.own_fields().iter().any(|slot| slot.name.as_ref() == field)
            || td.static_fields().iter().any(|slot| slot.name == field)
            || !seen.insert(td.name.clone())
        {
            break;
        }
        current = resolve(base);
    }
    Ok(ctx.heap().alloc_array(Vec::new()))
}

/// `__property_custom_attributes(qualified) -> Std.Attribute[]` — live attribute
/// instances for the property named by "<Class>.<Property>". An auto-property desugars
/// to a private backing field `__prop_<Property>`; the compiler (ClassDescBuilder)
/// attaches the property's attributes to that backing field, so this looks them up in
/// `cold.field_attributes` under the `__prop_<Property>` name (reusing the existing
/// field-attribute format — no wire-format bump). Computed properties (no backing
/// field) carry no attributes. add-json-serde.
pub fn property_custom_attributes(ctx: &VmContext, _this: &Value, qualified: &crate::object::string::vstr::Str) -> Result<Value, BuiltinError> {
    let qualified = qualified.to_string();
    // Accept the accessor-qualified name "<Class>.get_<Prop>" / "<Class>.set_<Prop>"
    // (z42 JsonReflect passes PropertyInfo.__getterQualified directly — avoids z42-side
    // string manipulation on the cross-package field). Split at the last dot, strip the
    // get_/set_ accessor prefix → the property name → its backing field `__prop_<Prop>`.
    let dot = match qualified.rfind('.') {
        Some(d) => d,
        None => return Ok(ctx.heap().alloc_array(Vec::new())),
    };
    let class = &qualified[..dot];
    let accessor = &qualified[dot + 1..];
    let prop = accessor
        .strip_prefix("get_")
        .or_else(|| accessor.strip_prefix("set_"))
        .unwrap_or(accessor);
    let backing = format!("__prop_{prop}");
    let td = ctx.loader().resolve_type(class);
    let attrs: Vec<crate::zpkg::ir::AttributeRef> = td
        .as_ref()
        .map(|td| {
            td.field_attributes()
                .iter()
                .find(|(n, _)| n.as_ref() == backing.as_str())
                .map(|(_, refs)| refs.to_vec())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    call_attribute_factories(ctx, &attrs).map_err(BuiltinError::Legacy)
}

/// `__param_custom_attributes(qualified, position) -> Std.Attribute[]` — live
/// attribute instances for parameter `position` (source index, excluding the
/// implicit `this`) of the method/function named by `qualified`. The z42
/// `ParameterInfo` passes its hidden `__qualified` + `__position`. The backing
/// `Function`'s `param_attributes` are SIGS-aligned (include the `this` slot),
/// so the wire index = position + (is_static ? 0 : 1). add-parameter-attribute-reflection.
pub fn param_custom_attributes(ctx: &VmContext, _this: &Value, qualified: &crate::object::string::vstr::Str, position: i64) -> Result<Value, BuiltinError> {
    let qualified = qualified.to_string();
    if position < 0 {
        return Ok(ctx.heap().alloc_array(Vec::new()));
    }
    let position = position as usize;
    // Resolve the backing Function (`RuntimeLoader::resolve_function`) and read
    // its SIGS-aligned per-param attrs. wire_index = position + (this offset).
    let lookup = |f: &crate::metadata::Function| {
        let wire_index = position + if f.is_static { 0 } else { 1 };
        f.param_attributes().get(wire_index).map(|a| a.to_vec())
    };
    let attrs: Vec<crate::zpkg::ir::AttributeRef> = ctx
        .loader().resolve_function(&qualified)
        .and_then(|f| lookup(f.as_ref()))
        .unwrap_or_default();
    call_attribute_factories(ctx, &attrs).map_err(BuiltinError::Legacy)
}

/// Build live attribute instances by invoking each synthesized factory function
/// (`() => new T(args)`) via the registered engine. Shared by the class
/// (`__type_custom_attributes`) and method (`__method_custom_attributes`) paths.
/// Cross-zpkg factories resolve via the lazy loader. Re-entering the registered engine keeps each activation in its own frame.
pub(super) fn call_attribute_factories(
    ctx: &VmContext,
    attrs: &[crate::zpkg::ir::AttributeRef],
) -> Result<Value> {
    if attrs.is_empty() {
        return Ok(ctx.heap().alloc_array(Vec::new()));
    }
    let module = match ctx.module() {
        Some(m) => m.clone(),
        None => return Ok(ctx.heap().alloc_array(Vec::new())),
    };
    let mut roots = ProjectionRoots::new(ctx);
    let mut out = Vec::with_capacity(attrs.len());
    for a in attrs {
        // attribute-handler-registry: internal sentinels use a `$` prefix that cannot
        // collide with real attribute type names (`$` is not a valid identifier char):
        // `$Deprecated` (PR5), `$Default` (PR6), `$Caller:*` (PR6b). They carry compiler
        // metadata, not user attributes, and have no factory function — skip them so
        // `GetCustomAttributes()` doesn't surface a bogus `Null` element for each.
        if !is_user_attribute(a) {
            continue;
        }
        let outcome = match ctx.loader().resolve_function(&a.factory_func) {
            Some(func) => Some(crate::exec::invoke(ctx, &module, func.as_ref(), &[])?),
            None => None,
        };
        let instance = match outcome {
            Some(crate::exec::outcome::ExecOutcome::Returned(v)) => v,
            // An attribute constructor threw: propagate it with its own type
            // through the builtin error channel (`exec_call::builtin` takes it),
            // instead of flattening it into a `Std.Exception` message.
            Some(crate::exec::outcome::ExecOutcome::Thrown(v)) => {
                ctx.exec().set_pending_thrown(v);
                anyhow::bail!("attribute constructor threw an exception");
            }
            None => None,
        };
        out.push(roots.pin(instance.unwrap_or(Value::Null)));
    }
    Ok(ctx.heap().alloc_array(out))
}

/// 反射 attribute 查询迁 builtin ABI v2(P1-8 批次 5)。attribute factory 是**用户写的
/// z42 构造函数**(`call_attribute_factories` 重入解释器),全部标 `reenters`(压轻帧,
/// factory 抛的异常栈与旧表一致)。
#[z42_macros::builtins]
pub mod typed {
    use super::*;

    #[builtin(name = "__member_attributes", reenters)]
    pub fn member_attrs(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        member_attributes(ctx, this)
    }

    #[builtin(name = "__member_attribute_data", reenters)]
    pub fn attribute_data(ctx: &VmContext, this: &Value) -> Value {
        member_attribute_data(ctx, this)
    }

    #[builtin(name = "__member_has_attribute", reenters)]
    pub fn has_attribute(ctx: &VmContext, this: &Value, attribute_type: &Value) -> bool {
        member_has_attribute(ctx, this, attribute_type)
    }

    #[builtin(name = "__type_custom_attributes", reenters)]
    pub fn type_attrs(ctx: &VmContext, ty: &Value) -> Result<Value, BuiltinError> {
        type_custom_attributes(ctx, ty)
    }

    #[builtin(name = "__method_custom_attributes", reenters)]
    pub fn method_attrs(ctx: &VmContext, this: &Value, qualified: &crate::object::string::vstr::Str) -> Result<Value, BuiltinError> {
        method_custom_attributes(ctx, this, qualified)
    }

    #[builtin(name = "__field_custom_attributes", reenters)]
    pub fn field_attrs(ctx: &VmContext, this: &Value, qualified: &crate::object::string::vstr::Str) -> Result<Value, BuiltinError> {
        field_custom_attributes(ctx, this, qualified)
    }

    #[builtin(name = "__property_custom_attributes", reenters)]
    pub fn property_attrs(ctx: &VmContext, this: &Value, qualified: &crate::object::string::vstr::Str) -> Result<Value, BuiltinError> {
        property_custom_attributes(ctx, this, qualified)
    }

    #[builtin(name = "__param_custom_attributes", reenters)]
    pub fn param_attrs(ctx: &VmContext, this: &Value, qualified: &crate::object::string::vstr::Str, position: i64) -> Result<Value, BuiltinError> {
        param_custom_attributes(ctx, this, qualified, position)
    }
}
