use super::*;
use crate::exec::ops::obj_new::alloc_default;

// ── Reflective invocation (add-method-invoke-non-generic, 0.3.12) ────────────

/// make-enum-distinct-type 1.5: unwrap a boxed integer / enum back to its bare scalar
/// for a reflective call argument.
///
/// The reflective boundary is untyped by construction (`object[]`), but the VM's calling
/// convention passes primitive parameters as bare `I64` — a method compiled for `int by`
/// reads reg 1 as a scalar and would otherwise do arithmetic on a heap box. Callers used
/// to get away without this because **assignment never boxed**: `object[] a; a[0] = 5;`
/// stored a bare i64. Now that the array-element store boxes like every other erasure
/// point (the gap this change closed), the unwrap has to happen here — the same call
/// `FieldInfo.SetValue` already makes, for the same reason (`accessors.rs`).
///
/// Uniform rather than driven by the callee's declared parameter types: `param_types` is
/// cold/debug metadata a release build may not carry, and behaviour that changed with
/// debug symbols would be worse than this. The cost is that a genuinely `object`-typed
/// parameter receives the bare scalar instead of the box — exactly what it received
/// before this change, so nothing regresses.
pub(super) fn unbox_reflective_arg(v: Value) -> Value {
    if let Value::BoxedStruct(gc) = &v {
        if let Some(n) = gc.borrow().boxed_prim_i64() {
            return Value::I64(n);
        }
    }
    v
}

/// `__type_get_type(fqn: str) -> Type` — FQN string → `Std.Type` (null if unknown).
///
/// fix-emit-zbc-swallows-diagnostics: honour the documented "null if unknown"
/// contract (`Type.z42`: "Resolve a Type by fully-qualified name …; null if
/// unknown"). `make_type_from_name` never returns Null — on a total miss it
/// synthesises a handle-less `Type` carrying just the name, so a typo'd FQN used
/// to come back as an object whose `GetMethods()` is empty and whose `BaseType`
/// is null, indistinguishable from a real-but-memberless type.
///
/// Only *qualified class names* are held to this: a name containing `.` that is
/// neither an array (`[]`) nor a constructed generic (`<…>`) must resolve to a
/// real `TypeHandle`. Arrays, constructed generics, primitives and unqualified
/// simple names keep their existing synthetic-Type semantics — those are load-
/// bearing (e.g. `typeof(int[])`, cross-package generic type-arg names).
pub(crate) fn type_get_type(ctx: &VmContext, fqn: &crate::object::Str) -> Value {
    let t = make_type_from_name(ctx, fqn);
    let qualified_class = fqn.contains('.') && !fqn.ends_with("[]") && !fqn.contains('<');
    if qualified_class && type_handle_of(&t).is_none() {
        return Value::Null;
    }
    t
}

/// `__method_invoke(method: MethodInfo, obj: object, args: object[]) -> object`.
/// Reflectively invokes the declaration carried by MethodInfo:
/// instance methods take `obj` as receiver (reg 0); static methods ignore it.
/// `args` (an `object[]`) maps to the remaining parameters in order. Returns the
/// method's return value (`void` → null). A `throw` inside the invoked method is
/// propagated with its ORIGINAL type via `BuiltinError::Thrown`, so callers can
/// `try/catch` the real exception.
pub(crate) fn method_invoke(ctx: &VmContext, mi: &Value, this_obj: &Value, args_arr: &Value) -> Result<Value, BuiltinError> {
    method_invoke_mode(ctx, mi, this_obj, args_arr, false)
}

pub(crate) fn method_invoke_async(ctx: &VmContext, mi: &Value, this_obj: &Value, args_arr: &Value) -> Result<Value, BuiltinError> {
    method_invoke_mode(ctx, mi, this_obj, args_arr, true)
}

fn method_invoke_mode(
    ctx: &VmContext,
    mi: &Value,
    this_obj: &Value,
    args_arr: &Value,
    allow_suspend: bool,
) -> Result<Value, BuiltinError> {
    let mi = mi.clone();
    let this_obj = this_obj.clone();
    let args_arr = args_arr.clone();

    let is_static = matches!(read_obj_slot(&mi, "_isStatic"), Value::Bool(true))
        || matches!(read_obj_slot(&mi, "IsStatic"), Value::Bool(true));

    // Assemble call args: instance receiver first (reg 0), then the object[] elements.
    let mut call_args: Vec<Value> = Vec::new();
    if !is_static {
        call_args.push(this_obj);
    }
    if let Value::Array(rc) = &args_arr {
        for e in rc.borrow().iter_boxed() {
            call_args.push(unbox_reflective_arg(e.clone()));
        }
    }

    let method_type_args = read_type_arg_names(&mi);
    let key = ctx.core().runtime().reflection_members.method(member_handle_of(&mi))
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("MethodInfo.Invoke: missing method declaration")))?;
    match key.declaration {
        MethodDeclarationKey::Function(id) => {
            let function = ctx.funcs().get(id)
                .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("MethodInfo.Invoke: invalid function handle")))?;
            invoke_function_mode(ctx, function, &call_args, &method_type_args, allow_suspend)
        }
        MethodDeclarationKey::Interface(..) => Err(BuiltinError::from_exception(anyhow::anyhow!("MethodInfo.Invoke: interface method has no executable body"))),
        _ if ctx.loader().assembly_is_collectible(key.assembly) => {
            collectible::call(ctx, &mi, key.assembly, &key.declaration, &call_args, allow_suspend)
        }
        declaration => {
            let name = declaration_name(ctx, &declaration, key.assembly)
                .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("MethodInfo.Invoke: missing method declaration")))?;
            let func = ctx.loader().resolve_function(&name).ok_or_else(|| {
                BuiltinError::from_exception(anyhow::anyhow!("reflective invoke: function `{name}` not found"))
            })?;
            invoke_function_mode(ctx, func.as_ref(), &call_args, &method_type_args, allow_suspend)
        }
    }
}

/// add-reflective-invoke: read a constructed generic MethodInfo's `__typeArgs`
/// (Type[]) as FQ type-name strings for `frame.method_type_args`. Empty when the
/// MethodInfo is a definition or non-generic (no `__typeArgs` slot / empty array).
pub(super) fn read_type_arg_names(mi: &Value) -> Vec<String> {
    match read_obj_slot(mi, "__typeArgs") {
        Value::Array(rc) => rc
            .borrow()
            .iter_boxed()
            .map(|t| type_value_arg_name(&t).unwrap_or_default())
            .collect(),
        _ => Vec::new(),
    }
}

/// `__method_generic_arguments(mi: MethodInfo) -> Type[]`. Mirrors C#
/// `MethodInfo.GetGenericArguments()`: a *constructed* generic method (has
/// `__typeArgs`) returns its bound type arguments; a *definition* returns
/// placeholder `Std.Type`s built from the declared type-parameter names
/// (`__typeParamNames`, e.g. `T`/`U`); a non-generic method returns an empty array.
pub(crate) fn method_generic_arguments(ctx: &VmContext, mi: &Value) -> Result<Value, BuiltinError> {
    let mi = mi.clone();
    // Constructed state: the bound Type[] set by MakeGenericMethod.
    if let Value::Array(rc) = read_obj_slot(&mi, "__typeArgs") {
        let elems: Vec<Value> = rc.borrow().iter_boxed().collect();
        if !elems.is_empty() {
            return Ok(ctx.heap().alloc_array(elems));
        }
    }
    // Definition state: placeholder Types from the declared type-param names.
    if let Value::Array(rc) = read_obj_slot(&mi, "__typeParamNames") {
        let placeholders: Vec<Value> = rc
            .borrow()
            .iter_boxed()
            .map(|v| match v {
                Value::Str(s) => make_type_from_name(ctx, &s),
                _ => Value::Null,
            })
            .collect();
        return Ok(ctx.heap().alloc_array(placeholders));
    }
    Ok(ctx.heap().alloc_array(Vec::new()))
}

/// `__method_make_generic(mi: MethodInfo, typeArgs: Type[]) -> MethodInfo`. Mirrors
/// C# `MethodInfo.MakeGenericMethod`: binds method-level type arguments on a generic
/// method *definition* and returns a *constructed* `MethodInfo` (same type, no
/// separate subtype) carrying `__typeArgs`. Non-generic receiver or an arity mismatch
/// raises a catchable `Std.Exception` (the native `Err` is wrapped by
/// `exec_call::builtin`). `Invoke` on the result threads `__typeArgs` into the frame.
pub(crate) fn method_make_generic(ctx: &VmContext, mi: &Value, type_args_arr: &Value) -> Result<Value, BuiltinError> {
    // split-null-sentinel-channels ⑥：显式校验**本 builtin 自身**的 arity 后直接下标。
    // ⚠️ 别与下方的 `invoke_arity_check` 混淆 —— 那个校验的是**被反射调用的 z42 函数**的
    // 形参个数 vs 用户给的实参数组，与本 builtin 收几个参数是两件事。
    let mi = mi.clone();
    // Genericness + arity, validated against the declared type-param names.
    let expected = match (read_obj_slot(&mi, "IsGenericMethodDefinition"), read_obj_slot(&mi, "__typeParamNames")) {
        (Value::Bool(true), Value::Array(rc)) => rc.borrow().len(),
        _ => 0,
    };
    if expected == 0 {
        return Err(BuiltinError::InvalidOperation("MakeGenericMethod: method is not a generic method definition".into()));
    }
    let arguments: Vec<Value> = match type_args_arr {
        Value::Array(rc) => rc.borrow().iter_boxed().collect(),
        _ => Vec::new(),
    };
    let given = arguments.len();
    if given != expected {
        return Err(BuiltinError::Argument(format!("MakeGenericMethod: expected {expected} type argument(s), got {given}")));
    }
    let handle = bind_method_identity(ctx, &mi, &arguments)?;
    project_generic_method(ctx, &mi, handle, Some(arguments))
}

pub(crate) fn method_generic_definition(ctx: &VmContext, mi: &Value) -> Result<Value, BuiltinError> {
    if matches!(read_obj_slot(mi, "IsGenericMethodDefinition"), Value::Bool(true)) {
        return Ok(*mi);
    }
    let mut key = ctx.core().runtime().reflection_members.method(member_handle_of(mi))
        .filter(|key| key.arguments.is_some())
        .ok_or_else(|| BuiltinError::InvalidOperation("GetGenericMethodDefinition: method is not generic".into()))?;
    key.arguments = None;
    let handle = intern_member(ctx, MemberKey::Method(key));
    project_generic_method(ctx, mi, handle, None)
}

fn project_generic_method(
    ctx: &VmContext, mi: &Value, handle: i64, arguments: Option<Vec<Value>>,
) -> Result<Value, BuiltinError> {
    let native = match mi {
        Value::Object(object) => object.borrow().native().clone(),
        _ => NativeData::None,
    };
    let mut roots = ProjectionRoots::new(ctx);
    let is_definition = arguments.is_none();
    let type_args = arguments.map_or(Value::Null, |args| roots.pin(ctx.heap().alloc_array(args)));
    let def_params = read_obj_slot(&mi, "__parameters");
    let constructed = roots.pin(alloc_member_with_native(
        ctx,
        STD_REFLECTION_METHODINFO,
        &[
            ("Name", read_obj_slot(&mi, "Name")),
            ("ReturnType", read_obj_slot(&mi, "ReturnType")),
            ("$native_ptr", read_obj_slot(&mi, "$native_ptr")),
            ("_hasNativeMeta", read_obj_slot(&mi, "_hasNativeMeta")),
            ("_isStatic", read_obj_slot(&mi, "_isStatic")),
            ("IsStatic", read_obj_slot(&mi, "IsStatic")),
            ("_isVirtual", read_obj_slot(&mi, "_isVirtual")),
            ("IsVirtual", read_obj_slot(&mi, "IsVirtual")),
            ("_isAbstract", read_obj_slot(&mi, "_isAbstract")),
            ("IsAbstract", read_obj_slot(&mi, "IsAbstract")),
            ("_isSealed", read_obj_slot(&mi, "_isSealed")),
            ("IsSealed", read_obj_slot(&mi, "IsSealed")),
            ("MaySuspend", read_obj_slot(&mi, "MaySuspend")),
            ("IsAsync", read_obj_slot(&mi, "IsAsync")),
            ("_isPublic", read_obj_slot(&mi, "_isPublic")),
            ("IsPublic", read_obj_slot(&mi, "IsPublic")),
            ("_isPrivate", read_obj_slot(&mi, "_isPrivate")),
            ("IsPrivate", read_obj_slot(&mi, "IsPrivate")),
            ("IsGenericMethod", Value::Bool(true)),
            ("IsGenericMethodDefinition", Value::Bool(is_definition)),
            ("__typeParamNames", read_obj_slot(&mi, "__typeParamNames")),
            ("__typeArgs", type_args),
            ("__parameters", def_params.clone()),
        ],
        handle,
        native,
    )
    .map_err(BuiltinError::from_exception)?);
    // Parameter wrappers retain the exact method projection that publishes them.
    let owned_params = reown_params(ctx, &def_params, &constructed).map_err(BuiltinError::from_exception)?;
    write_published_slot(ctx, &constructed, "__parameters", &owned_params);
    Ok(constructed)
}

fn bind_method_identity(
    ctx: &VmContext, method: &Value, arguments: &[Value],
) -> Result<i64, BuiltinError> {
    let mut key = ctx.core().runtime().reflection_members.method(member_handle_of(method))
        .ok_or_else(|| BuiltinError::InvalidOperation("MakeGenericMethod: missing method definition".into()))?;
    let arguments = arguments.iter().map(|arg| reflected_type_key(arg).ok_or_else(|| {
        BuiltinError::Argument("MakeGenericMethod: expected a type argument".into())
    })).collect::<Result<Arc<[_]>, _>>()?;
    key.arguments = Some(arguments);
    Ok(intern_member(ctx, MemberKey::Method(key)))
}

pub(super) fn invoke_property_setter(
    ctx: &VmContext, setter: &Function, receiver: Value, value: Value,
) -> Result<(), BuiltinError> {
    use crate::zpkg::IrType;

    let value = if matches!(value, Value::BoxedStruct(_)) {
        let integer = match setter.reg_types.get(1).copied() {
            Some(ty) if ty != IrType::Unknown => ty.is_integer(),
            _ => setter.param_types().get(1)
                .and_then(|tag| primitive_fqn(tag))
                .and_then(well_known_names::int_wrapper_scalar_spec)
                .is_some(),
        };
        if integer { unbox_reflective_arg(value) } else { value }
    } else {
        value
    };
    invoke_function(ctx, setter, &[receiver, value], &[]).map(|_| ())
}

pub(super) fn invoke_function(
    ctx: &VmContext,
    func: &crate::metadata::Function,
    call_args: &[Value],
    method_type_args: &[String],
) -> Result<Value, BuiltinError> {
    invoke_function_mode(ctx, func, call_args, method_type_args, false)
}

fn ensure_callee_inits(
    ctx: &VmContext,
    module: &crate::metadata::Module,
    func: &crate::metadata::Function,
) -> Result<(), BuiltinError> {
    let init = crate::exec::Initialization::new(ctx);
    if let Err(msg) = init
        .ensure_module_inits(Some(&func.name))
        .and_then(|()| init.ensure_callee_owner_init(&func.name, &func.owner_init))
    {
        return Err(BuiltinError::Thrown(
            crate::exec::make_type_init_exception(ctx, module, &msg),
        ));
    }
    Ok(())
}

fn ensure_type_inits(
    ctx: &VmContext,
    module: &crate::metadata::Module,
    td: &crate::object::TypeDesc,
) -> Result<(), BuiltinError> {
    let init = crate::exec::Initialization::new(ctx);
    if let Err(msg) = init
        .ensure_module_inits(Some(&td.name))
        .and_then(|()| init.ensure_type_init(td))
    {
        return Err(BuiltinError::Thrown(
            crate::exec::make_type_init_exception(ctx, module, &msg),
        ));
    }
    Ok(())
}

fn invoke_function_mode(
    ctx: &VmContext,
    func: &crate::metadata::Function,
    call_args: &[Value],
    method_type_args: &[String],
    allow_suspend: bool,
) -> Result<Value, BuiltinError> {
    let module_arc = ctx
        .core()
        .runtime().module
        .as_ref()
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("reflective invoke: VmCore.module is None")))?
        .clone();
    let module = module_arc.as_ref();

    invoke_arity_check(&func.name, func.param_count, call_args.len()).map_err(BuiltinError::from_exception)?;
    ensure_callee_inits(ctx, module, func)?;

    let mta_arc: Vec<Arc<str>> = method_type_args.iter().map(|s| Arc::from(s.as_str())).collect();
    let invoke = |args: &[Value]| {
        exec::invoke_args(ctx, module, func, CallArgs::Values(args), &mta_arc)
    };
    #[cfg_attr(not(feature = "interp"), allow(unused_mut))]
    let mut outcome = if exec::indirect_return::needs_boxed_return(func, call_args.len()) {
        exec::indirect_return::with_boxed_return(
            ctx, module, func, ctx.exec().next_frame_id(), "MethodInfo.Invoke", |slot| {
                let mut args = Vec::with_capacity(call_args.len() + 1);
                args.extend_from_slice(call_args);
                args.push(slot);
                invoke(&args)
            },
        )
    } else {
        invoke(call_args)
    }.map_err(BuiltinError::from_exception)?;
    if matches!(outcome, ExecOutcome::Suspended) {
        if allow_suspend {
            return Ok(Value::Null);
        }
        #[cfg(feature = "interp")]
        {
            outcome = crate::tasks::async_cont::block_on_continuation(ctx, module)
                .map_err(BuiltinError::from_exception)?;
        }
    }

    match outcome {
        ExecOutcome::Returned(value) => Ok(value.unwrap_or(Value::Null)),
        ExecOutcome::Thrown(val) => Err(BuiltinError::Thrown(val)),
        ExecOutcome::Suspended => Err(BuiltinError::from_exception(anyhow::anyhow!(
            "MethodInfo.Invoke: `{}` remained suspended",
            func.name
        ))),
    }
}
/// `__invoke_static(fqn: str) -> object` — invoke a free / static function by its
/// fully-qualified name with NO arguments (no receiver). This is the path the
/// reflective test runner uses for `[Test]` / `[Benchmark]` / `[Setup]` /
/// `[Teardown]` methods, which the compiler emits as zero-arg free functions
/// (`<Namespace>.<func>`) — not class instance methods. A `throw` inside the
/// invoked function is propagated with its ORIGINAL type via
/// `BuiltinError::Thrown`, so the runner can `try/catch` the real exception.
/// Returns the function's return value (`void` → null).
pub(crate) fn invoke_static(ctx: &VmContext, fqn: &crate::object::Str) -> Result<Value, BuiltinError> {
    let qualified = fqn.to_string();
    let module_arc = ctx
        .core()
        .runtime().module
        .as_ref()
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("__invoke_static: VmCore.module is None")))?
        .clone();
    let module = module_arc.as_ref();

    let f = ctx.loader().resolve_function(&qualified).ok_or_else(|| {
        BuiltinError::from_exception(anyhow::anyhow!("__invoke_static: function `{qualified}` not found"))
    })?;
    let f = f.as_ref();
    invoke_arity_check(&qualified, f.param_count, 0).map_err(BuiltinError::from_exception)?;
    ensure_callee_inits(ctx, module, f)?;
    let outcome = exec::outcome::invoke_blocking(ctx, module, || {
        exec::invoke(ctx, module, f, &[])
    }).map_err(BuiltinError::from_exception)?;

    match outcome {
        ExecOutcome::Returned(Some(v)) => Ok(v),
        ExecOutcome::Returned(None) => Ok(Value::Null),
        ExecOutcome::Thrown(val) => Err(BuiltinError::Thrown(val)),
        ExecOutcome::Suspended => Err(BuiltinError::from_exception(anyhow::anyhow!(
            "__invoke_static: `{qualified}` remained suspended"
        ))),
    }
}

pub(super) fn invoke_arity_check(qualified: &str, expected: usize, got: usize) -> Result<()> {
    if expected != got {
        bail!("MethodInfo.Invoke: `{qualified}` expects {expected} argument(s) (incl. receiver), got {got}");
    }
    Ok(())
}

/// What a reflective construction of the type named `name` (canonical) allocates — the same
/// representation `new` gives that type: its instantiation descriptor when a loaded package
/// declares one (with the arguments the descriptor carries), else its definition descriptor
/// plus the arguments as per-instance type args (an imported generic). Non-generic `name` →
/// its descriptor. `None` when nothing by that name is loaded.
pub(super) fn construction_target(
    ctx: &VmContext, name: &str,
) -> Option<(Arc<TypeDesc>, crate::object::TypeArgs)> {
    let lookup = |n: &str| {
        ctx.loader().resolve_type(n)
    };
    if let Some(td) = lookup(name) {
        let args = td.type_args_handle();
        return Some((td, args));
    }
    let def = crate::zpkg::index::type_names::erased(name);
    if def.len() == name.len() {
        return None;
    }
    let td = lookup(def)?;
    let args = crate::object::type_args_from_name(name);
    Some((td, crate::object::TypeArgs::intern(&args)))
}

// A root specialization with the same display name may bind a different plugin.
fn collectible_construction(ctx: &VmContext, ty: &Value) -> Result<Option<ReflectedTypeKey>, BuiltinError> {
    let owner = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(ty));
    if ctx.loader().assembly_is_collectible(owner) {
        return Err(BuiltinError::InvalidOperation("private type cannot use the root constructor".into()));
    }
    if !has_collectible_component(ctx, ty) {
        return Ok(None);
    }
    match reflected_type_key(ty) {
        Some(key @ ReflectedTypeKey::Constructed { .. }) => Ok(Some(key)),
        _ => Err(BuiltinError::InvalidOperation("missing constructed type identity".into())),
    }
}

fn instance_args(ty: &Value) -> crate::object::TypeArgs {
    let names = type_value_name(ty).map(|n| crate::object::type_args_from_name(&n)).unwrap_or_default();
    crate::object::TypeArgs::intern(&names)
}

/// `__activator_create(type: Type) -> object` — no-arg reflective construction.
/// Mirrors the interpreter's `ObjNew`: alloc with per-field defaults, then run the
/// no-arg ctor (`<Class>` bare or `<Class>$0` overload-mangled) if one exists. A
/// ctor `throw` propagates with its original type via the callback exception handoff.
/// Only no-arg construction (test-class instantiation for the reflective test runner);
/// parameterised CreateInstance is deferred.
pub(crate) fn activator_create(ctx: &VmContext, t: &Value) -> Result<Value, BuiltinError> {
    let assembly = super::super::assemblyloadcontext::type_asm_id(std::slice::from_ref(t));
    if ctx.loader().assembly_is_collectible(assembly) {
        let td = type_handle_of(t).ok_or_else(|| BuiltinError::InvalidOperation("Missing private type".into()))?;
        return collectible::construct(ctx, t, assembly, td, None, &[]);
    }
    let identity = collectible_construction(ctx, t)?;
    let args = [*t];
    let args: &[Value] = &args;
    let td = match type_handle(args) {
        Some(td) => td,
        None => return Err(BuiltinError::from_exception(anyhow::anyhow!("Activator.CreateInstance: type has no runtime handle (primitive/array/synthetic?)"))),
    };
    if td.class_flags & crate::zpkg::ir::CLASS_FLAG_ABSTRACT != 0 {
        return Err(BuiltinError::from_exception(anyhow::anyhow!("Activator.CreateInstance: cannot instantiate abstract type `{}`", td.name)));
    }

    // fix-new-prim-value: 构造一个基元 = 它的零值，不是「一个 0 字段的 ScriptObject」。
    //
    // 这是 `new T()`（T 为方法级型参）在 T 绑到基元时走到的路径——编译期发
    // `MethodTypeArgInsn` + 本 builtin，类型直到运行期才知道，所以折叠只能在这里做
    // （非泛型的 `new int()` 由 `ConstructTyper._bindNew` 在编译期折成同样的零值）。
    //
    // ⚠️ 上面那句 bail 的括注「primitive/array/synthetic?」**说反了**：`Std.Int32` 是真
    // struct 类型、runtime handle 一直在，于是基元从不落那条 bail，而是照常 alloc 出一个
    // 空对象 —— `int`/`double`/`char` 崩在不相干的地方，`bool` 更糟：产出的东西 `if` 判真、
    // 却 `== true` 与 `== false` 同时为假。
    //
    // `default_value_for` 已经认 FQ 包装名（`fix-type-reflection-names` 加的），与
    // `MethodDefaultInsn`（`default(T)`）读的是同一张表 ⇒ `new T()` 与 `default(T)` 对基元
    // 恒等，由构造保证。`Std.String` 是唯一的分歧：`default(string)` 是 null，而
    // `new string()` 是「构造一个」⇒ 空串（User 裁决）。
    if td.name == crate::zpkg::index::STD_STRING {
        return Ok(Value::Str("".into()));
    }
    if crate::zpkg::index::is_scalar_prim_wrapper(&td.name) {
        return Ok(crate::object::default_value_for(&td.name));
    }
    // plan-generic-reflection G1: a constructed generic Type (typeof(Box<int>) or
    // MakeGenericType(...)) builds an instance of *that* instantiation, the same one `new`
    // builds (`construction_target`) — so it passes `is Box<int>` and reports its own Type.
    let (td, type_args) = if identity.is_some() {
        (td, instance_args(t))
    } else {
        type_value_name(t).and_then(|n| construction_target(ctx, &n))
            .unwrap_or_else(|| (td, crate::object::TypeArgs::empty()))
    };
    let class_name = td.name.clone();
    let module_arc = ctx
        .core()
        .runtime().module
        .as_ref()
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("Activator.CreateInstance: VmCore.module is None")))?
        .clone();
    let module = module_arc.as_ref();
    ensure_type_inits(ctx, module, &td)?;

    let obj = alloc_default(ctx, &td, type_args, identity);
    if matches!(obj, Value::Null) {
        return Err(BuiltinError::from_exception(anyhow::anyhow!("Activator.CreateInstance: allocation failed for `{class_name}`")));
    }
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(obj);

    let simple = crate::object::TypeDesc::ctor_member_name(class_name.as_str());
    let def_name = crate::zpkg::index::type_names::erased(&class_name);
    let cands = [
        format!("{class_name}.{simple}"), format!("{class_name}.{simple}$0"),
        format!("{def_name}.{simple}"), format!("{def_name}.{simple}$0"),
    ];
    run_first_noarg_ctor(ctx, module, &cands, &obj)?;
    Ok(boxed_if_struct(&td, obj))
}


/// [`activator_create`] 的构造函数执行段(fnlines 拆分):按 `<FQ>.<Simple>` →
/// `<FQ>.<Simple>$0` 的次序找第一个**零参**(param_count ≤ 1,含 this)构造函数并跑它;
/// 都不存在则什么也不跑(默认字段分配即构造)。构造器 `throw` 经 `BuiltinError::Thrown` 原样传播。
fn run_first_noarg_ctor(
    ctx: &VmContext, module: &crate::metadata::Module, cands: &[String], obj: &Value,
) -> Result<(), BuiltinError> {
    let arity_ok = |f: &crate::metadata::Function| f.param_count <= 1;   // param_count includes `this`
    for cand in cands {
        let cand = cand.as_str();
        // A definition the entry module has under this name decides alone, whatever its arity.
        let outcome = match ctx.loader().resolve_function(cand) {
            Some(f) if arity_ok(f.as_ref()) => {
                let _no_suspend = ctx.exec().enter_no_suspend();
                Some(exec::invoke(ctx, module, f.as_ref(), &[obj.clone()]).map_err(BuiltinError::from_exception)?)
            }
            _ => None,
        };
        if let Some(o) = outcome {
            synchronous_result(ctx, o, "constructor")?;
            break; // ran the first matching ctor
        }
    }
    Ok(())
}

/// Factories and default constructors must finish before their objects are published.
/// Reflective method invocation has its own explicit continuation bridge.
pub(super) fn synchronous_result(
    ctx: &VmContext, outcome: ExecOutcome, callback: &str,
) -> Result<Value, BuiltinError> {
    match outcome {
        ExecOutcome::Returned(value) => Ok(value.unwrap_or(Value::Null)),
        ExecOutcome::Thrown(value) => Err(BuiltinError::Thrown(value)),
        ExecOutcome::Suspended => Err(BuiltinError::from_exception(
            exec::outcome::reject_suspension(ctx, callback),
        )),
    }
}

/// A reflectively constructed **value type** leaves as a boxed struct: the same object block,
/// tagged `Value::BoxedStruct` instead of `Value::Object`. That is the representation every
/// boxed-struct path keys on — `is` / `as` / `GetType` / the unboxing `AsCast` at a generic
/// call site (`T mk<T>() { return new T(); }` called as `mk<Vec2>()` comes back through it).
fn boxed_if_struct(td: &crate::object::TypeDesc, obj: Value) -> Value {
    if td.is_struct() {
        if let Value::Object(gc) = obj { return Value::BoxedStruct(gc); }
    }
    obj
}

/// `__ctor_invoke(ci: ConstructorInfo, args: object[]) -> object` (add-reflective-invoke).
/// Parameterised construction (mirrors C# `ConstructorInfo.Invoke`): resolve the class
/// from the constructor's declaration, allocate a default-field instance, then run the
/// constructor with the new object as the reg-0 receiver plus the supplied arguments.
/// Arity mismatch → catchable `Std.Exception`. A ctor `throw` propagates with
/// its original type via `BuiltinError::Thrown`.
pub(crate) fn ctor_invoke(ctx: &VmContext, ci: &Value, args_arr: &Value) -> Result<Value, BuiltinError> {
    let ci = ci.clone();
    let args_arr = args_arr.clone();
    let key = ctx.core().runtime().reflection_members.method(member_handle_of(&ci))
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: missing constructor declaration")))?;
    if ctx.loader().assembly_is_collectible(key.assembly) {
        let td = key.declaring_type.as_ref().and_then(|k| reflected_owner_desc(ctx, &ci, k))
            .ok_or_else(|| BuiltinError::InvalidOperation("Missing private constructor type".into()))?;
        let args: Vec<_> = match args_arr {
            Value::Array(a) => a.borrow().iter_boxed().map(unbox_reflective_arg).collect(),
            _ => Vec::new(),
        };
        return collectible::construct(ctx, &ci, key.assembly, td, Some(&key.declaration), &args);
    }
    let linked = match key.declaration {
        MethodDeclarationKey::Function(id) => ctx.funcs().get(id),
        _ => None,
    };
    let qualified = linked.map(|f| f.name.as_str().into())
        .or_else(|| declaration_name(ctx, &key.declaration, key.assembly))
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: missing constructor declaration")))?;
    let qualified = qualified.to_string();
    // Class FQN = ctor func name minus its last `.` segment (the constructor's own name).
    let class_name = declaration_owner_name(&qualified)
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: malformed constructor name {qualified}")))?;
    // A constructor projected from a constructed Type builds that instantiation.
    let projected = projected_declaring_type(ctx, &ci);
    let identity = match &projected {
        Some(ty) => collectible_construction(ctx, ty)?,
        None => None,
    };
    let (td, type_args) = if let (Some(ty), Some(_)) = (&projected, &identity) {
        let td = type_handle_of(ty).ok_or_else(|| BuiltinError::InvalidOperation("missing generic definition".into()))?;
        (td, instance_args(ty))
    } else {
        let owner = projected.as_ref().and_then(type_value_name).unwrap_or_else(|| class_name.to_string());
        construction_target(ctx, &owner)
            .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: type `{owner}` not found")))?
    };
    // An instantiation with its own (layout-specialised) constructor runs that one.
    let specialized = if td.name != class_name {
        let name = format!("{}{}", td.name, &qualified[class_name.len()..]);
        ctx.loader().resolve_function(&name)
    } else {
        None
    };
    let fallback = if specialized.is_none() && linked.is_none() { ctx.loader().resolve_function(&qualified) } else { None };
    let function = specialized.as_ref().map(AsRef::as_ref).or(linked)
        .or_else(|| fallback.as_ref().map(AsRef::as_ref))
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: constructor `{qualified}` not found")))?;
    let module_arc = ctx
        .core()
        .runtime().module
        .as_ref()
        .ok_or_else(|| BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: VmCore.module is None")))?
        .clone();
    let module = module_arc.as_ref();
    ensure_type_inits(ctx, module, &td)?;
    invoke_arity_check(&function.name, function.param_count, 1 + match &args_arr {
        Value::Array(rc) => rc.borrow().len(),
        _ => 0,
    }).map_err(BuiltinError::from_exception)?;
    ensure_callee_inits(ctx, module, function)?;
    let obj = alloc_default(ctx, &td, type_args, identity);
    if matches!(obj, Value::Null) {
        return Err(BuiltinError::from_exception(anyhow::anyhow!("ConstructorInfo.Invoke: allocation failed for `{class_name}`")));
    }
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(obj);
    // Assemble call args: new object as reg-0 receiver, then the object[] elements.
    let mut call_args: Vec<Value> = vec![obj.clone()];
    if let Value::Array(rc) = &args_arr {
        for e in rc.borrow().iter_boxed() {
            call_args.push(unbox_reflective_arg(e));
        }
    }
    let outcome = {
        let _no_suspend = ctx.exec().enter_no_suspend();
        exec::invoke_args(ctx, module, function, CallArgs::Values(&call_args), &[])
            .map_err(BuiltinError::from_exception)?
    };
    synchronous_result(ctx, outcome, "constructor")?;
    Ok(boxed_if_struct(&td, obj))
}

/// 反射合成类迁 builtin ABI v2(P1-8 批次 5):`GetType`(FQN 解析)、
/// `GetGenericArguments`、`MakeGenericMethod` 都是纯合成,不执行 z42 代码。
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__method_qualified_name", this = "QualifiedName")]
    pub(crate) fn qualified_name(ctx: &VmContext, method: &Value) -> Value {
        reflected_method_name(ctx, method).map_or(Value::Null, |name| Value::Str((&*name).into()))
    }

    #[builtin(name = "__type_get_type")]
    pub(crate) fn get_type(ctx: &VmContext, fqn: &crate::object::Str) -> Value { type_get_type(ctx, fqn) }

    #[builtin(name = "__method_generic_arguments")]
    pub(crate) fn generic_args(ctx: &VmContext, mi: &Value) -> Result<Value, BuiltinError> {
        method_generic_arguments(ctx, mi)
    }

    #[builtin(name = "__method_generic_definition")]
    pub(crate) fn generic_definition(ctx: &VmContext, mi: &Value) -> Result<Value, BuiltinError> {
        method_generic_definition(ctx, mi)
    }

    #[builtin(name = "__method_make_generic")]
    pub(crate) fn make_generic(ctx: &VmContext, mi: &Value, type_args: &Value) -> Result<Value, BuiltinError> {
        method_make_generic(ctx, mi, type_args)
    }

    /// 重入类(P1-8 批次 6):可能执行用户 z42 代码,标 `reenters` 压轻帧;
    /// 被调代码抛出的 z42 异常经 `BuiltinError::Thrown` 原样传播。
    #[builtin(name = "__method_invoke", reenters)]
    pub(crate) fn invoke_method(ctx: &VmContext, this: &Value, obj: &Value, args: &Value) -> Result<Value, BuiltinError> {
        method_invoke(ctx, this, obj, args)
    }

    #[builtin(name = "__method_validate_collectible_body")]
    pub(crate) fn validate_collectible_body(ctx: &VmContext, this: &Value) -> Result<(), BuiltinError> {
        let invalid = BuiltinError::InvalidOperation;
        let key = ctx.core().runtime().reflection_members.method(member_handle_of(this))
            .ok_or_else(|| invalid("Missing method declaration".into()))?;
        let module = ctx.loader().active_plugin_module(key.assembly)
            .ok_or_else(|| invalid("Expected an active collectible assembly".into()))?;
        let name = declaration_name(ctx, &key.declaration, key.assembly)
            .ok_or_else(|| invalid("Missing declaration".into()))?;
        let (row, _) = module.function_row(&name)
            .ok_or_else(|| invalid("Missing private method".into()))?;
        crate::metadata::private_dispatch::check_body(&module, row).map_err(invalid)
    }

    #[builtin(name = "__method_invoke_async", reenters)]
    pub(crate) fn invoke_method_async(ctx: &VmContext, this: &Value, obj: &Value, args: &Value) -> Result<Value, BuiltinError> {
        method_invoke_async(ctx, this, obj, args)
    }

    #[builtin(name = "__invoke_static", reenters)]
    pub(crate) fn invoke_static_fn(ctx: &VmContext, fqn: &crate::object::Str) -> Result<Value, BuiltinError> {
        invoke_static(ctx, fqn)
    }

    #[builtin(name = "__activator_create", reenters)]
    pub(crate) fn activator(ctx: &VmContext, t: &Value) -> Result<Value, BuiltinError> {
        activator_create(ctx, t)
    }

    #[builtin(name = "__ctor_invoke", reenters)]
    pub(crate) fn ctor(ctx: &VmContext, this: &Value, args: &Value) -> Result<Value, BuiltinError> {
        ctor_invoke(ctx, this, args)
    }
}
