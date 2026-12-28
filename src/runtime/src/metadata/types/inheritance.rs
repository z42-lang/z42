//! Compose inherited storage and dispatch slots during initial linking and
//! after a cross-package base becomes available. The loader owns publication.
use super::embedded_unions::attach_union_refs;
use crate::metadata::ids::type_table::TypeTable;
use crate::object::{FieldSlot, TypeDesc};
use crate::zpkg::index::NameIndex;
use rustc_hash::FxHashMap;
use std::sync::Arc;

/// Merge the resolved base's storage slots and vtable with the class's own
/// fields and methods. An unresolved base contributes an empty view until fixup.
///
/// `own_methods` carries qualified function names
/// only; the vtable slot key (simple name) is derived per entry via
/// `TypeDesc::derive_simple_method_name(class_name, fq)`.
pub(super) fn merge_with_base(
    own_fields:  &[FieldSlot],
    own_methods: &[Box<str>],
    own_static:  &[bool],
    own_iface_slots: &[(Box<str>, Box<str>)],
    class_name:  &str,
    base: Option<&TypeDesc>,
) -> (Vec<FieldSlot>, NameIndex, Vec<(String, String)>, NameIndex) {
    let (fields, field_index) = merge_fields(own_fields, base);
    let (mut vtable, mut vtable_index) = match base {
        Some(base) => (base.vtable.clone(), base.vtable_index.clone()),
        None       => (Vec::new(), NameIndex::new()),
    };

    // Apply own methods: override if base method same simple name, else append.
    // fix-value-type-object-methods ③: skip **static** methods — they are never
    // virtual-dispatch targets, and letting one occupy an instance vtable slot
    // (via its mangle-stripped simple name) wrongly shadows an inherited method
    // (e.g. static `Type.GetType(string)` → simple `GetType` overriding
    // `Object.GetType` → instance `t.GetType()` calls the static extern → null).
    for (i, fq_func_name) in own_methods.iter().enumerate() {
        if own_static.get(i).copied().unwrap_or(false) { continue; }
        let simple_name = TypeDesc::derive_simple_method_name(class_name, fq_func_name);
        if let Some(&slot) = vtable_index.get(simple_name) {
            let (key, target) = &mut vtable[slot];
            // An interface alias can hit a slot whose stored key differs.
            if key != simple_name {
                *key = simple_name.to_owned();
            }
            // Reuse equal-sized targets without retaining excess capacity.
            if target.len() == fq_func_name.len() {
                fq_func_name.as_ref().clone_into(target);
            } else {
                *target = fq_func_name.to_string();
            }
        } else {
            let slot = vtable.len();
            vtable_index.insert(simple_name.to_string(), slot);
            vtable.push((simple_name.to_string(), fq_func_name.to_string()));
        }
    }

    apply_iface_slots(&mut vtable_index, own_iface_slots);

    (fields, field_index, vtable, vtable_index)
}

/// Slots and their index are one layout. Unlike virtual methods, neither
/// inherited fields nor earlier declarations can be replaced by a later one.
fn merge_fields(own: &[FieldSlot], base: Option<&TypeDesc>) -> (Vec<FieldSlot>, NameIndex) {
    let mut fields = Vec::with_capacity(base.map_or(0, |b| b.fields.len()) + own.len());
    let mut index = match base {
        Some(base) if !base.fields.is_empty() => {
            fields.extend_from_slice(&base.fields);
            base.field_index.clone()
        }
        _ => NameIndex::with_capacity(own.len()),
    };
    for field in own {
        if !index.contains_key(&field.name) {
            index.insert(field.name.to_string(), fields.len());
            fields.push(field.clone());
        }
    }
    // Duplicates leave unused slots in an otherwise exact, long-lived allocation.
    fields.shrink_to_fit();
    (fields, index)
}

/// fix-interface-overload-dispatch: make each interface-slot key an **alias of the slot**
/// holding the implementing method. Interface call sites emit the slot key
/// (`Demo.IPlain#Get`), so the call lands on the overload the compiler matched by
/// signature — not on whichever same-named overload owns the bare key. Aliasing the
/// *slot* (not the function) is what keeps overrides working: a subclass that overrides
/// the implementing method replaces that slot's entry, and the inherited alias follows.
///
/// Own aliases are applied after own methods and win over inherited ones with the same
/// key (a subclass that re-implements an interface). An implementing key not in the
/// vtable yet (inherited from a cross-zpkg base that is still unmerged) is skipped here;
/// `try_fixup_inheritance` re-runs this once the base resolves.
fn apply_iface_slots(vtable_index: &mut NameIndex, own_iface_slots: &[(Box<str>, Box<str>)]) {
    for (key, impl_key) in own_iface_slots {
        if let Some(&slot) = vtable_index.get(impl_key) {
            vtable_index.insert(key.to_string(), slot);
        }
    }
}

#[cfg(test)]
pub(crate) fn try_fixup_inheritance(
    registry: &mut FxHashMap<String, Arc<TypeDesc>>,
) -> usize {
    try_fixup_inheritance_after_publication(registry, None)
}

/// Reuses comparisons from a converged exact-base pass when both descriptors
/// still match its published versions.
pub(crate) fn try_fixup_inheritance_after_publication(
    registry: &mut FxHashMap<String, Arc<TypeDesc>>,
    checked: Option<&TypeTable>,
) -> usize {
    try_fixup_inheritance_inner(registry, &Default::default(), checked)
}

/// Compose a missing constructed base from its erased layout only after the loader
/// has searched for the exact descriptor. The nominal edge remains unchanged.
pub(crate) fn try_fixup_inheritance_with_erased_bases(
    registry: &mut FxHashMap<String, Arc<TypeDesc>>,
    erased_bases: &rustc_hash::FxHashSet<String>,
) -> usize {
    try_fixup_inheritance_inner(registry, erased_bases, None)
}

/// Plan one pass against a consistent view of the registry, then apply the
/// changes with copy-on-write. A loader can repeat until no layouts change.
fn try_fixup_inheritance_inner(
    registry: &mut FxHashMap<String, Arc<TypeDesc>>,
    erased_bases: &rustc_hash::FxHashSet<String>,
    checked: Option<&TypeTable>,
) -> usize {
    // ── Phase 1: immutable scan — compute new layouts without mutating anything.
    type MergedLayout = (Vec<FieldSlot>, NameIndex, Vec<(String, String)>, NameIndex);
    // unify-object-byte-layout (PR-2): recompose the object byte layout in lockstep
    // with `fields` — a cross-zpkg base contributed nothing at build time (own-only,
    // base_shift 0); once resolvable, recompose `base.composed ++ own`. `None` when
    // this class carries no own object layout (e.g. 0-own-field derived not emitting a
    // block). Convergence rides on the same `needs_fixup` gate as `fields`.
    let mut planned = Vec::<(String, MergedLayout, Option<Arc<crate::object::ObjectLayout>>, _)>::new();
    let mut has_pending_base = false;
    for (name, td) in registry.iter() {
        // A marker base can resolve without a layout change. Record it before
        // skipping unchanged descriptors so convergence still clears its flag.
        has_pending_base = has_pending_base || td.base_unmerged();
        let Some(base) = storage_base(td, registry, erased_bases) else { continue; };
        if checked.is_some_and(|table| table.is_current(td) && table.is_current(base)) {
            continue;
        }
        if !needs_fixup(td, base) {
            continue;
        }
        if td.base_unmerged() && base.base_unmerged()
            && matches!(base_chain(td, registry, erased_bases), BaseChain::Cyclic)
        {
            continue;
        }
        let layout = merge_with_base(
            td.own_fields(),
            td.own_methods(),
            td.own_static_flags(),
            td.own_iface_slots(),
            &td.name,
            Some(base),
        );
        let composed = match td.cold.as_ref().and_then(|c| c.object_layout.as_ref()) {
            Some(own) => {
                let base_composed = base.composed_object_layout();
                // `layout.0` = freshly merged fields (base ++ own) for the access table.
                let mut composed = crate::object::compose_object_layout(
                    base_composed.as_deref(), own, &layout.0, td.type_params(),
                );
                attach_union_refs(&mut composed, &layout.0, own.field_offsets.len(), |name| {
                    registry.get(name).and_then(|td| td.struct_layout_ref()).map_or((None, &[]), |storage| {
                        (storage.union_layout.as_ref(), storage.embedded_unions.as_ref())
                    })
                });
                Some(Arc::new(composed))
            }
            // With no own fields the base's byte layout is the entire object layout.
            None if td.own_fields().is_empty() => base.composed_object_layout(),
            // Older descriptors without an own layout block use the synthetic layout.
            None if !layout.0.is_empty() && (td.class_flags & (4 | 16 | 32 | 64)) == 0 => {
                Some(Arc::new(crate::object::synthesize_object_layout(&layout.0)))
            }
            None => None,
        };
        let defaults = inherited_generic_zeros(td.base_name.as_deref(), base, registry, erased_bases);
        planned.push((name.clone(), layout, composed, defaults));
    }

    // A descendant sees its parent's new prefix only on the next pass. Keep
    // the whole chain flagged until layouts converge, including equal-width
    // replacements. A marker base needs no rebuild and clears in one pass.
    if planned.is_empty() {
        if !has_pending_base {
            return 0;
        }
        let resolved: Vec<_> = registry.iter()
            .filter(|(_, td)| td.base_unmerged()
                && matches!(base_chain(td, registry, erased_bases), BaseChain::Resolved))
            .map(|(name, _)| name.clone())
            .collect();
        for name in resolved {
            if let Some(arc) = registry.get_mut(&name) {
                if let Some(cold) = Arc::make_mut(arc).cold.as_mut() {
                    cold.base_unmerged = false;
                }
            }
        }
        return 0;
    }

    // ── Phase 2: apply mutations.
    let mut newly_fixed = 0;
    for (name, (new_fields, new_field_index, new_vtable, new_vtable_index), new_composed, defaults) in planned {
        let arc = match registry.get_mut(&name) {
            Some(arc) => arc,
            None      => continue, // unreachable in normal use
        };
        // fix-projecthooks-vtable-fixup: clone-on-write via `Arc::make_mut`.
        //
        // The old code used `Arc::get_mut` and, when it failed (strong_count > 1),
        // SKIPPED the fixup and emitted a per-round WARN ("cross-zpkg fields may be
        // silently wrong"). That relied on `seed_types_for_lookup`'s invariant that
        // an eagerly-loaded (hence Arc-shared) TypeDesc is already fully merged, so
        // `needs_fixup` is false and this branch never runs. An eager-but-own-only
        // type VIOLATES that invariant: a `class ProjectHooks : BuildHooks` compiled
        // into an app whose `z42.build` dep is only LAZILY loaded is seeded into this
        // registry (strong_count ≥ 2) yet `needs_fixup` is true (its cross-zpkg base
        // contributed nothing at build time). The result was 25×/run of spurious
        // WARNs for a class that is never dispatched and whose base has NO fields —
        // a pure false alarm that also never actually merged the type.
        //
        // `make_mut` fixes both: with strong_count == 1 (the common, genuinely
        // lazy-loaded case) it mutates in place — byte-for-byte the old `get_mut`
        // path. When shared, it clones the inner `TypeDesc` and gives THIS registry
        // a private, correctly-merged copy, so the lazy-lookup path resolves the full
        // vtable/fields and the type CONVERGES (needs_fixup=false next round → no
        // re-warn). The other Arc holders (the eager main-module registry) keep their
        // own-only copy — that copy is the build-time limitation and is unaffected.
        let td = Arc::make_mut(arc);
        td.fields       = new_fields;
        td.field_index  = new_field_index;
        td.vtable       = new_vtable;
        td.vtable_index = new_vtable_index;
        // unify-object-byte-layout (PR-2): install the recomposed layout.
        if let Some(cold) = td.cold.as_mut() {
            cold.composed_object_layout = new_composed;
            cold.inherited_generic_zeros = defaults;
        }
        newly_fixed += 1;
    }
    newly_fixed
}

fn storage_base<'a>(
    td: &TypeDesc,
    registry: &'a FxHashMap<String, Arc<TypeDesc>>,
    erased_bases: &rustc_hash::FxHashSet<String>,
) -> Option<&'a TypeDesc> {
    use crate::zpkg::index::type_names::erased;

    let name = td.base_name.as_deref()?;
    registry.get(name).or_else(|| {
        if !erased_bases.contains(name) { return None; }
        registry.get(erased(name))
    }).map(Arc::as_ref)
}

/// Bind zero values to the inherited slots without changing the erased layout's
/// type-parameter cells. Their offsets and GC representation stay as declared.
pub(super) fn inherited_generic_zeros(
    name: Option<&str>,
    base: &TypeDesc,
    registry: &FxHashMap<String, Arc<TypeDesc>>,
    erased_bases: &rustc_hash::FxHashSet<String>,
) -> Option<Box<[(usize, u8)]>> {
    use crate::object::{is_prim_tag, tag_from_type_name, type_args_from_name};

    let inherited = base.inherited_generic_zeros();
    let Some(base_name) = name.filter(|name| *name != base.name) else {
        return inherited.map(Box::from);
    };
    let mut zeros = inherited.unwrap_or_default().to_vec();
    let mut args = type_args_from_name(base_name);
    let mut current = base;
    for _ in 0..registry.len().max(1) {
        for field in current.own_fields() {
            let field_type = field.type_tag.strip_suffix('?').unwrap_or(&field.type_tag);
            let Some(index) = current.type_params().iter().position(|p| p == field_type) else {
                continue;
            };
            let Some(argument) = args.get(index) else { continue; };
            let tag = tag_from_type_name(argument);
            if is_prim_tag(tag) {
                if let Some(&slot) = base.field_index.get(&field.name) {
                    if !zeros.iter().any(|&(i, _)| i == slot) {
                        zeros.push((slot, tag));
                    }
                }
            }
        }
        let Some(parent) = storage_base(current, registry, erased_bases) else { break; };
        if current.base_name.as_deref() == Some(parent.name.as_str())
            && !parent.type_args().is_empty()
        {
            // A real constructed parent has already bound its storage and defaults.
            break;
        }
        let projected = current.projected_base_name(&args);
        let Some(name) = projected.as_deref().or(current.base_name.as_deref()) else { break; };
        args = type_args_from_name(name);
        current = parent;
    }
    Some(zeros.into_boxed_slice())
}

enum BaseChain { Resolved, Missing, Cyclic }

/// A missing ancestor still permits composing a partial layout. A cycle has
/// no stable base prefix and must stay unresolved without scheduling rebuilds.
fn base_chain(
    start: &TypeDesc,
    registry: &FxHashMap<String, Arc<TypeDesc>>,
    erased_bases: &rustc_hash::FxHashSet<String>,
) -> BaseChain {
    let mut cur = start;
    for _ in 0..=registry.len() {
        if cur.base_name.is_none() { return BaseChain::Resolved; }
        let Some(bt) = storage_base(cur, registry, erased_bases) else { return BaseChain::Missing; };
        if !bt.base_unmerged() { return BaseChain::Resolved; }
        cur = bt;
    }
    BaseChain::Cyclic
}

/// Names of types still reporting `needs_fixup` — used only to make the
/// loader's non-convergence safety-cap error message actionable.
pub(crate) fn unconverged_type_names(registry: &FxHashMap<String, Arc<TypeDesc>>) -> Vec<String> {
    registry.iter()
        .filter(|(_, td)| td.base_name.as_deref().and_then(|name| registry.get(name))
            .is_some_and(|base| needs_fixup(td, base)))
        .map(|(name, _)| name.clone())
        .collect()
}

/// Verify the base prefix while the chain is unresolved. An inherited field
/// can replace a same-named declaration without changing the field count.
/// Then consume the distinct own slots in declaration order. The already
/// matched part of the index doubles as the set of seen declarations.
fn fields_need_fixup(td: &TypeDesc, base: &TypeDesc) -> bool {
    let inherited = base.fields.len();
    if td.fields.len() < inherited { return true; }
    if td.base_unmerged() && td.fields.iter().zip(&base.fields).any(|(actual, expected)| {
        actual.name != expected.name || actual.type_tag != expected.type_tag
            || actual.visibility != expected.visibility
    }) {
        return true;
    }

    let mut next = inherited;
    for field in td.own_fields() {
        if base.field_index.contains_key(&field.name) { continue; }
        if td.fields.get(next).is_some_and(|slot| slot.name == field.name) {
            next += 1;
        } else if !td.field_index.get(&field.name).is_some_and(|slot| (inherited..next).contains(slot)) {
            return true;
        }
    }
    next != td.fields.len()
}

/// Overloads can map to the same vtable slot. Count distinct simple names
/// for the vtable size projection, mirroring [`merge_with_base`].
fn needs_fixup(td: &TypeDesc, base: &TypeDesc) -> bool {
    if fields_need_fixup(td, base) { return true; }
    let Some(extra) = td.vtable.len().checked_sub(base.vtable.len()) else {
        return true;
    };
    if td.own_methods().is_empty() { return extra != 0; }
    // fix-value-type-object-methods ③: skip static own methods here too — they are
    // excluded from the vtable in `merge_with_base`, so the projection must match or
    // `needs_fixup` stays true forever (loader non-convergence).
    let own_static = td.own_static_flags();
    let mut names = td.own_methods().iter().enumerate()
        .filter(|(i, _)| !own_static.get(*i).copied().unwrap_or(false))
        .map(|(_, fq)| TypeDesc::derive_simple_method_name(&td.name, fq))
        .filter(|simple| !base.vtable_index.contains_key(*simple));
    // Validate the current slot count. Zero or one extra slot needs no temporary set.
    match extra {
        0 => names.next().is_some(),
        1 => match names.next() {
            None => true,
            Some(first) => names.any(|name| name != first),
        },
        _ => {
            let mut seen = rustc_hash::FxHashSet::default();
            names.filter(|name| seen.insert(*name)).count() != extra
        }
    }
}

#[cfg(test)]
#[path = "inheritance_tests.rs"]
mod tests;
