//! What the type-parameter markers of a shared generic body (`$mta:N` / `$cta:N@Owner`,
//! [`crate::zpkg::index::type_param_markers`]) mean in **one activation**.
//!
//! The carriers are the ones `typeof(T)` already reads, so a body's `o is T`, `new List<T>()`,
//! `catch (Err<T>)` and `typeof(T)` agree on what `T` is:
//! - method-level → the frame's `method_type_args`. Both tiers carry them for direct reads;
//!   marker substitution in compiled bodies still falls back (see `jit::translate::unsupported`);
//! - class-level → the receiver in reg 0, walked to the level that declares the parameter
//!   ([`class_type_arg`], which `__class_type_arg` / `__class_default` resolve through too).
//!
//! Interpreter marker substitution uses the full environment. JIT marker helpers only
//! bind class parameters until the corresponding method-level operations are supported.

use crate::zpkg::index::type_param_markers::{self, Marker};
use crate::exec::ops::object::static_defaults::zero_value_for_type;
use crate::object::{ReflectedTypeKey, TypeArgs, TypeDesc};
use crate::object::Value;
use crate::vm::VmContext;
use std::borrow::Cow;
use std::sync::Arc;

/// Read a method parameter as a reflection Type. Missing arguments retain the
/// synthetic T used by older bytecode.
pub fn method_type_value(ctx: &VmContext, args: &[Arc<str>], index: usize) -> Value {
    match args.get(index) {
        Some(name) => (ctx.core().object_protocol().make_type_from_name)(ctx, name),
        None => (ctx.core().object_protocol().make_constructed_type)(ctx, "T", &[]),
    }
}

/// Read a method parameter's default value, or Null if the argument is missing.
pub fn method_default_value(ctx: &VmContext, args: &[Arc<str>], index: usize) -> Value {
    args.get(index).map_or(Value::Null, |tag| zero_value_for_type(ctx, tag))
}

/// Resolve a class parameter at its declaring class before materializing its default.
pub fn class_default_value(ctx: &VmContext, recv: &Value, index: usize, owner: Option<&str>) -> Value {
    class_type_arg(ctx, recv, index, owner)
        .map_or(Value::Null, |tag| zero_value_for_type(ctx, &tag))
}

#[inline]
fn eval_forward_step<'a>(
    ctx: &VmContext,
    step: &'static crate::object::MtaForwardStep,
    caller_mta: &'a [Arc<str>],
    recv0: Option<&Value>,
) -> Cow<'a, str> {
    use crate::object::MtaForwardStep;
    match step {
        MtaForwardStep::Literal(arc) => Cow::Borrowed(arc.as_ref()),
        MtaForwardStep::Method { index, raw } => caller_mta
            .get(*index)
            .map_or(Cow::Borrowed(raw.as_ref()), |a| Cow::Borrowed(a.as_ref())),
        MtaForwardStep::Class { index, owner, raw } => recv0
            .and_then(|r| class_type_arg(ctx, r, *index, Some(owner)))
            .unwrap_or_else(|| Cow::Borrowed(raw.as_ref())),
        MtaForwardStep::Template(tpl) => TypeParamEnv::new(caller_mta, recv0).substituted(ctx, tpl),
    }
}

fn eval_forward_plan(
    ctx: &VmContext,
    steps: &'static [crate::object::MtaForwardStep],
    caller_mta: &[Arc<str>],
    recv0: Option<&Value>,
) -> &'static [Arc<str>] {
    if steps.len() <= 4 {
        let mut buf: [Cow<'_, str>; 4] = [
            Cow::Borrowed(""),
            Cow::Borrowed(""),
            Cow::Borrowed(""),
            Cow::Borrowed(""),
        ];
        for (slot, step) in buf.iter_mut().zip(steps.iter()) {
            *slot = eval_forward_step(ctx, step, caller_mta, recv0);
        }
        TypeArgs::intern_strs(&buf[..steps.len()]).as_arc_slice()
    } else {
        let resolved: Vec<Cow<'_, str>> = steps
            .iter()
            .map(|step| eval_forward_step(ctx, step, caller_mta, recv0))
            .collect();
        TypeArgs::intern_strs(&resolved).as_arc_slice()
    }
}

/// Resolve an open call/vcall site's `method_type_args` against the active frame without heap-allocating
/// transient `Box<Vec<Arc<str>>>` handles. Returns a borrowed slice from `caller_mta`, the receiver's
/// interned `TypeArgs`, `site_mta` itself, or a process-interned [`TypeArgs::as_arc_slice`].
pub(crate) fn bind_forwarded_mta_slice<'a>(
    ctx: &VmContext,
    site_mta: &'a [Arc<str>],
    caller_mta: &'a [Arc<str>],
    recv0: Option<&Value>,
) -> &'a [Arc<str>] {
    use crate::object::{MtaForwardShape, MtaForwardStep};
    if site_mta.is_empty() {
        return &[];
    }
    let open_ta = TypeArgs::lookup_open_tls(site_mta.as_ptr(), site_mta.len()).or_else(|| {
        if !site_mta.iter().any(|s| type_param_markers::has_markers(s)) {
            None
        } else {
            TypeArgs::lookup_open_slow(site_mta.as_ptr(), site_mta.len())
        }
    });
    if let Some(ta) = open_ta {
        match ta.forward_shape() {
            MtaForwardShape::Closed => return ta.as_arc_slice(),
            MtaForwardShape::IdentityMethod(k) if caller_mta.len() >= k => {
                return &caller_mta[..k];
            }
            MtaForwardShape::DirectClass { start, len } => {
                if let Some(Value::Object(rc) | Value::BoxedStruct(rc)) = recv0 {
                    let obj = rc.borrow();
                    let name = obj.type_desc.name.as_str();
                    if !name.contains('<') {
                        if let Some(MtaForwardStep::Class { owner, .. }) =
                            ta.forward_plan().and_then(|p| p.first())
                        {
                            if crate::zpkg::index::type_names::erased(name) == &**owner {
                                let own = obj.type_args_handle().as_arc_slice();
                                if own.len() >= start + len {
                                    return &own[start..start + len];
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(plan) = ta.forward_plan() {
            return eval_forward_plan(ctx, plan, caller_mta, recv0);
        }
    }
    if !site_mta.iter().any(|s| type_param_markers::has_markers(s)) {
        return site_mta;
    }
    let env = TypeParamEnv::new(caller_mta, recv0);
    if site_mta.len() <= 4 {
        let mut buf: [Cow<'_, str>; 4] = [
            Cow::Borrowed(""),
            Cow::Borrowed(""),
            Cow::Borrowed(""),
            Cow::Borrowed(""),
        ];
        for (slot, s) in buf.iter_mut().zip(site_mta.iter()) {
            *slot = env.substituted(ctx, s);
        }
        TypeArgs::intern_strs(&buf[..site_mta.len()]).as_arc_slice()
    } else {
        let resolved: Vec<Cow<'_, str>> = site_mta.iter().map(|s| env.substituted(ctx, s)).collect();
        TypeArgs::intern_strs(&resolved).as_arc_slice()
    }
}

#[derive(Clone, Copy)]
pub struct TypeParamEnv<'m, 't> {
    method_args: &'m [Arc<str>],
    this: Option<&'t Value>,
}

impl<'m, 't> TypeParamEnv<'m, 't> {
    pub fn new(method_args: &'m [Arc<str>], this: Option<&'t Value>) -> Self {
        Self { method_args, this }
    }

    /// The concrete argument a marker stands for here; `None` = not bound in this activation
    /// (a lifted lambda has no method arguments, a static method no receiver). Borrowed from
    /// the frame's argument list or from the receiver's interned arguments whenever those are
    /// the answer.
    fn bound<'s>(&self, ctx: &VmContext, m: Marker<'_>) -> Option<Cow<'s, str>>
    where
        'm: 's,
    {
        match m {
            Marker::Method(i) => self.method_args.get(i).map(|arg| Cow::Borrowed(arg.as_ref())),
            Marker::Class { index, owner } => class_type_arg(ctx, self.this?, index, Some(owner)),
        }
    }

    /// `name` with every bound marker replaced by its argument — the spelling `ObjNew` records
    /// for an instantiation written with concrete arguments.
    pub fn substitute(&self, ctx: &VmContext, name: &str) -> String {
        self.substituted(ctx, name).into_owned()
    }

    /// [`Self::substitute`] keeping what it can: nothing is copied that the activation already
    /// spells out. A name no marker changes is borrowed, and a name that is one whole marker
    /// (`o is T`) is the argument itself.
    pub(crate) fn substituted<'s>(&self, ctx: &VmContext, name: &'s str) -> Cow<'s, str>
    where
        'm: 's,
    {
        type_param_markers::substitute_cow(name, |m| self.bound(ctx, m))
    }

    /// Materialize a type with any activation-local markers in its name resolved.
    pub fn reflect_type(&self, ctx: &VmContext, name: &str, args: &[Arc<str>]) -> Value {
        let name = self.substituted(ctx, name);
        if args.is_empty() {
            (ctx.core().object_protocol().make_constructed_type)(ctx, &name, &[])
        } else {
            let owned: Vec<String> = args.iter().map(|s| s.as_ref().to_owned()).collect();
            (ctx.core().object_protocol().make_constructed_type)(ctx, &name, &owned)
        }
    }

    /// A type-test target (`is` / `as` / cast / `catch`) with its markers substituted. A target
    /// that *is* a type parameter bound to a built-in comes out in keyword spelling (`int`); the
    /// tests name built-ins by their class (`Std.Int32`), as z42c does for a written `o is int`.
    pub fn test_target<'s>(&self, ctx: &VmContext, name: &'s str) -> Cow<'s, str>
    where
        'm: 's,
    {
        let t = self.substituted(ctx, name);
        match crate::zpkg::index::type_names::builtin_fqn(&t) {
            Some(fqn) => Cow::Borrowed(fqn),
            None => t,
        }
    }

    /// An exact closed-type test must not enter the name-only ISA cache when
    /// either side carries private declarations. Other targets use the ordinary
    /// inheritance and interface walk.
    #[inline]
    pub(crate) fn exact_generic_match(
        &self, ctx: &VmContext, value: &Value, declared: &str, bound: Option<&str>,
    ) -> Option<bool> {
        if !ctx.heap().has_private_instances() { return None; }
        self.match_instance_identity(ctx, value, declared, bound)
    }

    fn match_instance_identity(
        &self, ctx: &VmContext, value: &Value, declared: &str, bound: Option<&str>,
    ) -> Option<bool> {
        // Keep ordinary tests on the cached ISA path without scanning either name.
        // A substituted target can carry private arguments even for a root value.
        let receiver;
        let value = if let Value::InterfaceRef(view) = value {
            receiver = view.receiver();
            &receiver
        } else { value };
        let (Value::Object(obj) | Value::BoxedStruct(obj)) = value else { return None };
        let object = obj.borrow();
        let actual = object.instance_identity();
        let binding = match self.this {
            Some(Value::Object(rc) | Value::BoxedStruct(rc)) if bound.is_some() => {
                let recv = rc.borrow();
                match recv.instance_identity() {
                    Some(ReflectedTypeKey::Constructed { arguments, .. }) =>
                        Some((recv.type_desc.name.as_str(), arguments.as_ref())),
                    _ => None,
                }
            }
            _ => None,
        };
        if actual.is_none() && binding.is_none() { return None; }
        self.private_generic_match(ctx, &object.type_desc.name, actual, declared, bound, binding)
    }

    #[cold]
    fn private_generic_match(
        &self, ctx: &VmContext, name: &str, actual: Option<&ReflectedTypeKey>,
        declared: &str, bound: Option<&str>, binding: Option<(&str, &[ReflectedTypeKey])>,
    ) -> Option<bool> {
        use crate::zpkg::index::type_names::erased;
        let target = bound.unwrap_or(declared);
        // A forwarded T may refer to this exact private declaration even
        // when the host also declares the same fully qualified name.
        if !target.contains('<') {
            if !matches!(actual, Some(ReflectedTypeKey::Definition(_))) || name != target { return None; }
        } else if erased(name) != erased(target) { return None; }
        let (owner, arguments) = binding.map_or(("", &[][..]), |(name, args)| (erased(name), args));
        let mut used = false;
        let wanted = forwarded_key(ctx, declared, owner, arguments, self.method_args, &mut used);
        if let Some(actual) = actual {
            return Some(actual == &wanted);
        }
        // A regular root instance cannot supply an unpublished plugin argument.
        let mut private = false;
        if used {
            wanted.visit_definitions(&mut |id| private |= ctx.types().get(id).is_none());
        }
        private.then_some(false)
    }

    /// Preserve private argument identities when a shared class body constructs
    /// another generic. The interned names alone cannot distinguish sibling plugins.
    pub(crate) fn instance_identity(
        &self, ctx: &VmContext, site: TypeArgs, td: &TypeDesc,
    ) -> Option<ReflectedTypeKey> {
        if !site.has_markers() { return None; }
        let (Value::Object(rc) | Value::BoxedStruct(rc)) = self.this? else { return None };
        let recv = rc.borrow();
        let ReflectedTypeKey::Constructed { arguments, .. } = recv.instance_identity()? else { return None };
        let owner = crate::zpkg::index::type_names::erased(&recv.type_desc.name);
        let mut used = false;
        let args = site.iter().map(|name| {
            forwarded_key(ctx, name, owner, arguments, self.method_args, &mut used)
        }).collect::<Vec<_>>();
        used.then(|| ReflectedTypeKey::Constructed {
            definition: declaration_key(td).into(),
            arguments: args.into(),
        })
    }

    /// An `ObjNew` site's type arguments for this activation: unchanged unless they carry
    /// markers (`new List<T>()` in a shared body), else substituted and interned.
    #[inline]
    pub fn instantiate(&self, ctx: &VmContext, site: TypeArgs) -> TypeArgs {
        if !site.has_markers() {
            return site;
        }
        self.instantiate_slow(ctx, site)
    }

    #[inline(never)]
    fn instantiate_slow(&self, ctx: &VmContext, site: TypeArgs) -> TypeArgs {
        if let Some(own) = self.receivers_own_args(site) {
            return own;
        }
        let args: Vec<String> = site.iter().map(|a| self.substitute(ctx, a)).collect();
        TypeArgs::intern(&args)
    }

    /// The common shape — `new Node<T>()` / `new ListEnumerator<T>(this)` inside `Owner<T>`'s
    /// own body: the site's arguments are exactly the receiver's class parameters in order, and
    /// the receiver is an `Owner` itself (not a subclass, whose parameters are its own). Then
    /// the receiver's interned arguments *are* the answer — no walk, no formatting, no lookup.
    fn receivers_own_args(&self, site: TypeArgs) -> Option<TypeArgs> {
        let Some(Value::Object(rc)) = self.this else { return None };
        let obj = rc.borrow();
        let own = obj.type_args_handle();
        if own.len() != site.len() {
            return None;
        }
        let name: &str = &obj.type_desc.name;
        let erased = name.split('<').next().unwrap_or(name);
        for (i, a) in site.iter().enumerate() {
            match type_param_markers::parse_marker(a) {
                Some((Marker::Class { index, owner }, len)) if len == a.len() && index == i && owner == erased => {}
                _ => return None,
            }
        }
        Some(own)
    }
}

fn declaration_key(td: &TypeDesc) -> ReflectedTypeKey {
    if td.id.is_resolved() {
        ReflectedTypeKey::Definition(td.id)
    } else {
        ReflectedTypeKey::Symbol(td.name.as_str().into())
    }
}

fn forwarded_key(
    ctx: &VmContext, name: &str, owner: &str, args: &[ReflectedTypeKey],
    method_args: &[Arc<str>], used: &mut bool,
) -> ReflectedTypeKey {
    use crate::zpkg::index::type_names::{canonical, erased};
    if let Some(element) = name.strip_suffix("[]") {
        return ReflectedTypeKey::Array(Some(forwarded_key(ctx, element, owner, args, method_args, used).into()));
    }
    if let Some((marker, len)) = type_param_markers::parse_marker(name) {
        if len == name.len() {
            match marker {
                Marker::Class { index, owner: declared } if declared == owner => {
                    if let Some(key) = args.get(index) {
                        *used = true;
                        return key.clone();
                    }
                }
                Marker::Method(i) => {
                    if let Some(actual) = method_args.get(i).filter(|s| !type_param_markers::has_markers(s)) {
                        return forwarded_key(ctx, actual, owner, args, &[], used);
                    }
                }
                _ => {}
            }
        }
    }
    let base = canonical(erased(name));
    let definition = ctx.loader().probe_loaded_type(&base)
        .map_or_else(|| ReflectedTypeKey::Symbol(base.into()), |td| declaration_key(&td));
    let nested = crate::object::type_args_from_name(name);
    if nested.is_empty() { return definition; }
    ReflectedTypeKey::Constructed {
        definition: definition.into(),
        arguments: nested.iter().map(|arg| forwarded_key(ctx, arg, owner, args, method_args, used)).collect(),
    }
}

/// The argument at the declaring class of a class-level type parameter.
///
/// Borrowed from the receiver's interned arguments whenever they are the answer
/// ([`own_type_arg`]); an owned spelling when the receiver's name has to be parsed or the
/// argument comes from a base class.
pub(crate) fn class_type_arg(ctx: &VmContext, recv: &Value, idx: usize, owner: Option<&str>) -> Option<Cow<'static, str>> {
    use crate::zpkg::index::type_names::erased;

    if let Some(arg) = own_type_arg(recv, idx, owner) {
        return Some(Cow::Borrowed(arg));
    }
    let (name, own_args) = receiver_parts(ctx, recv)?;
    let from_name = || crate::object::type_args_from_name(&name).get(idx).cloned().map(Cow::Owned);
    let from_args = || own_args.as_slice().get(idx).map(|arg| Cow::Borrowed(arg.as_str()));
    let Some(owner) = owner else {
        return from_args().or_else(from_name);
    };
    let owner = erased(owner);
    if erased(&name) == owner {
        return from_name().or_else(from_args);
    }
    inherited_type_arg(ctx, &name, own_args.as_slice(), owner, idx).map(Cow::Owned)
}

/// The receiver's own interned argument `idx`, when the general path would answer with exactly
/// it: an ordinary object or box whose class declares the parameter and whose name carries no
/// arguments of its own to prefer.
fn own_type_arg(recv: &Value, idx: usize, owner: Option<&str>) -> Option<&'static str> {
    use crate::zpkg::index::type_names::erased;

    let (Value::Object(rc) | Value::BoxedStruct(rc)) = recv else { return None };
    let o = rc.borrow();
    let name: &str = &o.type_desc.name;
    if name.contains('<') {
        return None;
    }
    match owner {
        None => {}
        Some(owner) if erased(name) == erased(owner) => {}
        Some(_) => return None,
    }
    o.type_args_handle().as_slice().get(idx).map(String::as_str)
}

/// The receiver's descriptor name and separately stored type arguments.
/// Struct slots and array element views carry their arguments in the type name.
fn receiver_parts(ctx: &VmContext, recv: &Value) -> Option<(String, TypeArgs)> {
    match recv {
        Value::Object(rc) | Value::BoxedStruct(rc) => {
            let o = rc.borrow();
            Some((o.type_desc.name.to_string(), o.type_args_handle()))
        }
        Value::StackObject { idx, frame_id } => ctx.exec()
            .with_stack_object(*idx, *frame_id, |o| (o.type_desc.name.to_string(), o.type_args_handle()))
            .ok(),
        Value::StructRef { idx, frame_id } => ctx.exec()
            .with_struct_slot(*idx, *frame_id, |slot| (slot.type_name.to_string(), TypeArgs::empty()))
            .ok(),
        Value::StructRefHeap { idx, frame_id } =>
            crate::exec::ops::structs::struct_view_type_name(ctx, *idx, *frame_id)
                .ok().map(|name| (name.to_string(), TypeArgs::empty())),
        _ => None,
    }
}

/// Bind each base from the current class before reading the declaring class's argument.
fn inherited_type_arg(
    ctx: &VmContext,
    recv_name: &str,
    mut own_args: &[String],
    owner: &str,
    idx: usize,
) -> Option<String> {
    use crate::metadata::types::{BaseChainGuard, resolve_base_instance};
    use crate::zpkg::index::type_names::erased;

    let resolve = |name: &str| ctx.loader().resolve_type(name);
    let (first, mut inherited_args) = resolve_base_instance(recv_name, resolve)?;
    let mut guard = BaseChainGuard::new(&first);
    let mut descriptor = &first;
    let mut ancestor;
    loop {
        let args = if !inherited_args.is_empty() {
            &inherited_args
        } else if !descriptor.type_args().is_empty() {
            descriptor.type_args()
        } else {
            own_args
        };
        if erased(&descriptor.name) == owner {
            return args.get(idx).cloned();
        }
        let projected = descriptor.projected_base_name(args);
        let base = projected.as_deref().or(descriptor.base_name.as_deref())?;
        (ancestor, inherited_args) = resolve_base_instance(base, resolve)?;
        if !guard.advance(&ancestor) { return None; }
        descriptor = &ancestor;
        own_args = &[];
    }
}

#[cfg(test)]
#[path = "type_param_env_tests.rs"]
mod type_param_env_tests;
