//! Object-construction target resolution with loading and typed failures.
//! Check class completeness and ambiguity on every allocation, including cache
//! hits. The caller runs initialization barriers before constructor resolution.
//! Only complete registered descriptors and valid same-module FnIds are cached.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::metadata::dispatch::{ctorless_hit, ctorless_note, fn_registration_mark, ObjNewSite};
use crate::object::tokens::UNRESOLVED;
use crate::metadata::{Function, Module};
use crate::object::{TypeArgs, TypeDesc, Value};
use crate::exec::symbol_resolution;
use crate::vm::VmContext;

use crate::metadata::dispatch::fn_by_id;
use crate::metadata::dispatch::make_fallback_type_desc;

/// A default-initialised instance of `td` with generic arguments `type_args` — fields zeroed as
/// `ObjNew` zeroes them (type-parameter fields included), arguments installed before the object
/// is published (object model R4). `Null` under strict-OOM refusal.
pub(crate) fn alloc_default(
    ctx: &VmContext, td: &Arc<TypeDesc>, type_args: crate::object::TypeArgs,
    identity: Option<crate::object::ReflectedTypeKey>,
) -> Value {
    let mut inst = crate::object::OwnedObject::of_type(td.clone());
    for (i, f) in td.fields.iter().enumerate() {
        inst.set_field_value(i, &crate::object::default_value_for(&f.type_tag));
    }
    inst.install_type_args(type_args);
    match identity {
        Some(key) => ctx.heap().alloc_private_instance(inst, key),
        None => ctx.heap().alloc_script_object(inst),
    }
}

/// A class descriptor resolved for an `ObjNew` site: `Borrowed` on cache hits (zero `Arc::clone`,
/// pinned by `ObjNewSite::class` + `TypeTable`) and `Owned` on first-time or fallback resolution.
pub enum ResolvedClass<'a> {
    Borrowed(&'a Arc<TypeDesc>),
    Owned(Arc<TypeDesc>),
}

impl ResolvedClass<'_> {
    #[inline]
    pub fn as_type_desc(&self) -> &TypeDesc {
        match self {
            Self::Borrowed(td) => td,
            Self::Owned(td) => td,
        }
    }

    #[inline]
    pub fn into_arc(self) -> Arc<TypeDesc> {
        match self {
            Self::Borrowed(td) => Arc::clone(td),
            Self::Owned(td) => td,
        }
    }
}

/// Allocate a heap instance from a [`ResolvedClass`]: borrowed descriptors cached on `ObjNewSite`
/// take the zero-`Arc` borrowed fast path; fallback / uncached descriptors retain on the heap.
#[inline]
pub fn alloc_heap_instance_resolved(
    ctx: &VmContext, module: &Module, class_name: &str, resolved: ResolvedClass<'_>, type_args: TypeArgs,
) -> Result<Value, Value> {
    let value = match resolved {
        ResolvedClass::Borrowed(td) => {
            // SAFETY: `ObjNewSite::class` only caches descriptors registered in this VM's loader /
            // `TypeTable`, which strictly outlives `ctx.heap()` (`VmCore` drops `heap` first).
            unsafe { ctx.heap().alloc_instance_borrowed(td, type_args) }
        }
        ResolvedClass::Owned(td) => ctx.heap().alloc_instance(td, type_args),
    };
    if matches!(value, Value::Null) {
        return Err(crate::exec::exception::make_oom_exception(
            ctx, module, format!("cannot allocate `{class_name}`: heap limit exceeded"),
        ));
    }
    Ok(value)
}

/// Allocate a heap instance. A strict heap limit makes the allocation return `Null`;
/// that becomes `Std.OutOfMemoryException`, so no constructor ever runs on a `Null`
/// instance. Both engines allocate through here.
#[inline]
pub fn alloc_heap_instance(
    ctx: &VmContext, module: &Module, class_name: &str, type_desc: Arc<TypeDesc>, type_args: TypeArgs,
) -> Result<Value, Value> {
    alloc_heap_instance_resolved(ctx, module, class_name, ResolvedClass::Owned(type_desc), type_args)
}

/// The class to allocate without cloning `Arc<TypeDesc>` on cache hits.
#[inline]
pub fn resolve_class_ref<'a>(
    ctx: &VmContext, module: &Module, class_name: &str, site: Option<&'a ObjNewSite>,
) -> Result<ResolvedClass<'a>, Value> {
    if let Some(td) = site.and_then(|s| s.class.get()) {
        // runtime-ambiguous-use-site: a second package declaring the class may load at any
        // time, so this stays per allocation (one relaxed load while none was ever seen).
        if let Some(exc) = symbol_resolution::ambiguous_type_exception(ctx, module, class_name) {
            return Err(exc);
        }
        return Ok(ResolvedClass::Borrowed(td));
    }
    resolve_class_slow(ctx, module, class_name, site).map(ResolvedClass::Owned)
}

/// The class to allocate. `Err` carries the exception to throw (missing type, ambiguous
/// type, missing base). Hit: the cached descriptor, no hashing.
#[inline]
pub fn resolve_class(
    ctx: &VmContext, module: &Module, class_name: &str, site: Option<&ObjNewSite>,
) -> Result<Arc<TypeDesc>, Value> {
    resolve_class_ref(ctx, module, class_name, site).map(ResolvedClass::into_arc)
}

#[inline(never)]
fn resolve_class_slow(
    ctx: &VmContext, module: &Module, class_name: &str, site: Option<&ObjNewSite>,
) -> Result<Arc<TypeDesc>, Value> {
    let resolved = ctx.loader().resolve_module_type(module, class_name);
    let (type_desc, cacheable) = match resolved {
        Some(td) => (td, true),
        None => {
            // 站点 ② fix-silent-symbol-resolution：合成空描述符是**静默数据损坏**的温床（没有
            // 字段槽 ⇒ 构造器的 FieldSet 被丢弃、后续 FieldGet 全读 Null）。`missing_type_exception`
            // 判定确定不存在就抛；回落描述符只留给它的正当用途（合并模块带 ClassDesc / 编译器
            // 合成的本地类）。回落描述符每次现建，不进缓存（与此前行为一致）。
            if let Some(exc) = symbol_resolution::missing_type_exception(ctx, module, class_name) {
                return Err(exc);
            }
            let fallback = if ctx.funcs().is_entry(module) {
                ctx.type_queries()
                    .cached_entry_fallback(ctx.types(), module, class_name)
            } else {
                Arc::new(make_fallback_type_desc(module, class_name))
            };
            (fallback, false)
        }
    };
    // runtime-ambiguous-use-site：**用**一个被两个包各自声明的类型 → 报错。
    if let Some(exc) = symbol_resolution::ambiguous_type_exception(ctx, module, class_name) {
        return Err(exc);
    }
    // 站点 ④ fix-silent-symbol-resolution：惰性解析都走完了还是残缺 ⇒ 基类确定不存在。
    if let Some(exc) = symbol_resolution::missing_base_exception(ctx, module, &type_desc) {
        return Err(exc);
    }
    // Only a complete descriptor the registries hold is cached: a fallback one is rebuilt
    // per allocation as before, and an unmerged one may still be fixed up in place.
    if cacheable && !type_desc.base_unmerged() {
        if let Some(s) = site {
            s.class.get_or_init(|| {
                publish_plain_alloc_meta(ctx, s, &type_desc);
                Arc::clone(&type_desc)
            });
        }
    }
    Ok(type_desc)
}

fn publish_plain_alloc_meta(ctx: &VmContext, site: &ObjNewSite, td: &TypeDesc) {
    if let Some((payload, footprint, size_class)) = ctx.heap().plain_object_alloc_meta(td) {
        let packed = ObjNewSite::pack_plain_alloc_meta(payload, footprint, size_class);
        if packed != 0 {
            site.plain_alloc_meta.store(packed, Ordering::Release);
        }
    }
}

/// Resolve an `ObjNew` constructor after the initialization barriers for an ordinary `new`.
/// The reserved compiler key for `default(T)` requests zero-initialization without either constructor.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn prepare_ctor<'a>(
    ctx: &'a VmContext, module: &'a Module, type_desc: &TypeDesc,
    class_name: &str, ctor_name: &str, phys_argc: usize, ctor_known: bool,
    site: Option<&ObjNewSite>, holder: &'a mut Option<Arc<Function>>,
) -> Result<Option<(&'a Function, Option<usize>)>, Value> {
    if ctor_name == "@default" {
        return Ok(None);
    }
    // A temporary descriptor must neither consume nor publish the initialization
    // proof for a registered class that can appear under the same name.
    let class_site = site.filter(|s| s.class.get().is_some_and(|td| std::ptr::eq(td.as_ref(), type_desc)));
    let settled = class_site.is_some_and(|s| {
        let epoch = ctx.core().runtime().cctors.barrier_epoch();
        epoch != 0 && s.init_ready.load(Ordering::Acquire) == epoch
    });
    if !settled {
        let epoch = ctx.core().runtime().cctors.barrier_epoch_acquire();
        ctx.initialization().ensure_module_inits(Some(type_desc.name.as_str()))
            .and_then(|()| ctx.initialization().ensure_type_init(type_desc))
            .map_err(|message| crate::exec::make_type_init_exception(ctx, module, &message))?;
        if let Some(s) = class_site {
            if s.plain_alloc_meta.load(Ordering::Relaxed) == 0 {
                publish_plain_alloc_meta(ctx, s, type_desc);
            }
            if epoch != 0 && ctx.initialization().type_barrier_settled(type_desc) {
                s.init_ready.store(epoch, Ordering::Release);
            }
        }
    }

    // Binding may load another package, so complete it before allocating the unrooted object.
    resolve_ctor(ctx, module, class_name, ctor_name, phys_argc, ctor_known, site, holder)
}

/// The constructor to run: `Ok(Some((ctor, id)))`, or `Ok(None)` for a class without one
/// (the object stays default-initialised). `id` is the ctor's `FnId` under `module` (its
/// JIT slot id); `None` only for a lazily loaded ctor when `module` is not the entry
/// module. `phys_argc` counts `this`. `Err` carries the exception to throw.
///
/// Hit: the cached `FnId` read back lock-free (`fn_by_id`), or a still-valid ctorless
/// mark. The arity check ran when the id was cached and is not repeated (as for `Call`).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn resolve_ctor<'a>(
    ctx: &'a VmContext, module: &'a Module,
    class_name: &str, ctor_name: &str, phys_argc: usize, ctor_known: bool,
    site: Option<&ObjNewSite>,
    holder: &'a mut Option<Arc<Function>>,
) -> Result<Option<(&'a Function, Option<usize>)>, Value> {
    if let Some(s) = site {
        let id = s.ctor.load(Ordering::Relaxed);
        if id != UNRESOLVED {
            if let Some(f) = fn_by_id((ctx).funcs(), module, id) {
                return Ok(Some((f, Some(id as usize))));
            }
        } else if ctorless_hit(Some(&s.ctorless), fn_registration_mark()) {
            // cache-ctorless-objnew: this site proved the ctor resolves nowhere (module and
            // loader) and nothing has been registered since. A ctor in the module would have
            // been cached above instead, so the module need not be probed first.
            return Ok(None);
        }
    }
    bind_ctor(ctx, module, class_name, ctor_name, phys_argc, ctor_known, site, holder)
}

/// The cold half of [`resolve_ctor`]: bind `ctor_name` by name — the module's `func_index`
/// first (TypeChecker already overload-resolved it; no name inference), then the lazy
/// loader (L3-G4d: a stdlib / cross-package ctor) — check the arity, cache the `FnId`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn bind_ctor<'a>(
    ctx: &'a VmContext, module: &'a Module,
    class_name: &str, ctor_name: &str, phys_argc: usize, ctor_known: bool,
    site: Option<&ObjNewSite>,
    holder: &'a mut Option<Arc<Function>>,
) -> Result<Option<(&'a Function, Option<usize>)>, Value> {
    let mark = fn_registration_mark();
    let target = super::call::bind_target(
        ctx, module, ctor_name, phys_argc, site.map(|s| &s.ctor), holder,
    )?;
    if target.is_none() {
        if let Some(exc) = symbol_resolution::missing_ctor_exception(
            ctx, module, class_name, ctor_name, phys_argc - 1, ctor_known,
        ) {
            return Err(exc);
        }
        // Read the mark before resolution so a racing registration invalidates it.
        ctorless_note(site.map(|s| &s.ctorless), mark);
    }
    Ok(target)
}

#[cfg(test)]
#[path = "obj_new_tests.rs"]
mod obj_new_tests;
