//! Build the module's descriptors in base-first order from package declarations.
use super::embedded_unions::attach_union_refs;
use super::inheritance::{inherited_generic_zeros, merge_with_base};
use rustc_hash::FxHashMap;
use crate::zpkg::ir::AttributeRef;
use std::sync::Arc;
use crate::object::{FieldSlot, TypeDesc};
use crate::metadata::Module;

// Computed properties have no storage slot. Index their metadata under the same
// reflection key as an auto-property, without adding a field to the object.
fn computed_property_attributes(
    attrs: &[AttributeRef],
) -> impl Iterator<Item = (Box<str>, Box<[AttributeRef]>)> + '_ {
    let mut properties: FxHashMap<&str, Vec<AttributeRef>> = FxHashMap::default();
    for attr in attrs {
        let Some(entry) = attr.type_name.strip_prefix("$Property:") else { continue };
        let Some((name, ty)) = entry.split_once(':') else { continue };
        properties.entry(name).or_default().push(AttributeRef {
            type_name: ty.to_owned(),
            factory_func: attr.factory_func.clone(),
        });
    }
    properties.into_iter().map(|(name, refs)| (format!("__prop_{name}").into(), refs.into()))
}

// ── TypeDesc registry ─────────────────────────────────────────────────────────

/// The member functions of each class (and of each constructed class's erased
/// definition), as indices into `module.functions` in declaration order: a function
/// belongs to every such owner its name starts with followed by `.` — what the
/// registry used to find by scanning every function once per class (runtime-audit S1).
/// Only dots at possible owner byte lengths can terminate a matching prefix.
fn functions_by_owner<'a>(
    names: impl ExactSizeIterator<Item = &'a str>,
    functions: &[crate::metadata::Function],
) -> FxHashMap<&'a str, Vec<usize>> {
    let mut owners: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    // Missing owners already resolve to an empty slice during descriptor assembly.
    if functions.is_empty() || names.len() == 0 {
        return owners;
    }
    owners.reserve(names.len());
    let mut shortest = usize::MAX;
    let mut longest = 0;
    for name in names {
        owners.entry(name).or_default();
        longest = longest.max(name.len());
        if let Some(def) = TypeDesc::erased_definition_name(name) {
            owners.entry(def).or_default();
            shortest = shortest.min(def.len());
        } else {
            shortest = shortest.min(name.len());
        }
    }
    for (fi, func) in functions.iter().enumerate() {
        // The byte offset can fall inside a UTF-8 scalar. Only slice the
        // string at ASCII dots, which are always character boundaries.
        let bytes = func.name.as_bytes();
        let Some(window) = bytes.get(shortest..bytes.len().min(longest + 1)) else { continue };
        for (pos, &byte) in window.iter().enumerate() {
            if byte != b'.' { continue; }
            let i = shortest + pos;
            if let Some(list) = owners.get_mut(&func.name[..i]) {
                list.push(fi);
            }
        }
    }
    owners
}

/// Pre-build a `TypeDesc` for every class in `module.classes` and store the
/// results in `module.type_registry` (by-name HashMap).
///
/// Algorithm (CoreCLR-inspired):
///   1. Topological sort: each class is processed after its base class.
///   2. Field slots: base fields first (already in base TypeDesc), then derived.
///   3. vtable: start with base vtable, override entries where derived defines
///      the same method name, append new methods at the end.
///   4. `TypeId`s come from the process-global allocator — see the comment on
///      `next_type_id` below, and `tokens::alloc_type_id_block`.
#[cfg(test)]
pub(crate) fn build_type_registry(module: &mut Module) {
    build_package_type_registry(module).expect("valid type layout");
}

pub(crate) fn build_package_type_registry(module: &mut Module) -> anyhow::Result<()> {
    let regions = super::embedded_unions::build(&module.classes)?;
    build_registry(module, &regions, None);
    Ok(())
}

/// Compose the same field layout and virtual slots as a local base, but
/// never publish imported descriptors as declarations of the derived module.
pub(crate) fn link_private_bases(
    module: &mut Module, imports: &crate::metadata::private_imports::PrivateImports,
) -> anyhow::Result<()> {
    if module.classes.iter().any(|c| c.base_class.as_deref().is_some_and(|b| imports.type_target(TypeDesc::erased_definition_name(b).unwrap_or(b)).is_some())) {
        let regions = super::embedded_unions::build(&module.classes)?;
        build_registry(module, &regions, Some(imports));
        super::verify_constraints(module)?;
    }
    Ok(())
}

fn build_registry(
    module: &mut Module, regions: &super::embedded_unions::Regions,
    imports: Option<&crate::metadata::private_imports::PrivateImports>,
) {
    let class_by_name: FxHashMap<&str, &crate::zpkg::ClassDesc> =
        module.classes.iter().map(|c| (c.name.as_str(), c)).collect();
    let order = topo_sort_classes(module, &class_by_name);
    let mut registry: FxHashMap<String, Arc<TypeDesc>> = FxHashMap::default();
    // External bases only appear in order. Each validated imported layout
    // contributes a region entry, so exclude those before sizing the live map.
    let local_count = if regions.is_empty() {
        class_by_name.len()
    } else {
        class_by_name.keys().filter(|name| !name.starts_with(super::embedded_unions::IMPORTED_LAYOUT)).count()
    };
    registry.reserve(local_count);
    // introduce-method-token: assign TypeId in topo order so that
    // each TypeDesc has a stable id. VCallIc / FieldIc compare receiver TypeId
    // via single u32 equality (no name hash).
    //
    // fix-crosspkg-typeid-collision: the block is drawn from the
    // **process-global** allocator, not restarted at 0 per module. Those ICs key
    // on the bare u32 and nothing renumbers a TypeDesc when it crosses a zpkg
    // boundary, so per-module numbering made two zpkgs' classes collide and
    // dispatch into each other. See `tokens::alloc_type_id_block`.
    let mut next_type_id: u32 = crate::object::tokens::alloc_type_id_block(order.len() as u32);

    let members = functions_by_owner(class_by_name.keys().copied(), &module.functions);
    let no_members: Vec<usize> = Vec::new();
    let members_of = |owner: &str| members.get(owner).unwrap_or(&no_members);

    for name in order {
        let desc = match class_by_name.get(name) {
            Some(d) => *d,
            None    => continue,
        };
        let class_name = &desc.name;

        if class_name.starts_with(super::embedded_unions::IMPORTED_LAYOUT) { continue; }
        check_struct_field_table_coverage(class_name, desc);

        // ── Own fields (this class's own declarations) ────────────────────
        // fix-cross-pkg-subclass-fields : preserved separately
        // so the lazy-loader fixup pass can rebuild merged `fields` once
        // the cross-zpkg base resolves.
        let own_fields: Vec<FieldSlot> = desc.fields.iter().map(|f| FieldSlot {
            name: f.name.clone().into(),
            type_tag: f.type_tag.clone().into(),
            visibility: f.visibility,
        }).collect();

        // ── Own methods (this class's own declarations) ───────────────────
        // review.md E5.5 : store qualified func names only;
        // the simple vtable-slot name is re-derived at merge time via
        // `TypeDesc::derive_simple_method_name`.
        let mut own_methods: Vec<Box<str>> = Vec::new();
        let mut own_constructors: Vec<Box<str>> = Vec::new();
        // fix-value-type-object-methods ③: index-aligned is_static per own method,
        // so `merge_with_base` can keep statics out of the instance vtable.
        let mut own_static: Vec<bool> = Vec::new();
        for &fi in members_of(class_name) {
            let func = &module.functions[fi];
            let method = &func.name[class_name.len() + 1..];
            // Keep constructors in their own index, outside the vtable. Skip __static_init__.
            //
            // fix-nested-ctor-key: the ctor test is `TypeDesc::is_ctor_member`, shared with
            // reflection's `GetConstructors()`. It used to be spelled out here as
            // `method == class_name.split('.').next_back()`, which missed two shapes and
            // let them through as if they were ordinary methods:
            //   · the 2nd..Nth **overload** of a ctor, which carries a `$N$types` mangle
            //     suffix (`TwoCtors$1$str` != `TwoCtors`) — reflection then handed it out
            //     from `GetMethods()`, `Invoke`-able on an *existing* object, re-running
            //     the constructor body over its fields;
            //   · **every** ctor of a nested type, whose FQN separates the declaring type
            //     with `+` (`Outer+Inner` is not the simple name `Inner`).
            if TypeDesc::is_ctor_member(class_name, method) {
                if !func.is_static {
                    own_constructors.push(func.name.clone().into_boxed_str());
                }
                continue;
            }
            if method.starts_with("__") { continue; }
            own_methods.push(func.name.clone().into_boxed_str());
            own_static.push(func.is_static);
        }
        own_constructors.sort_unstable();
        own_constructors.dedup();

        // fix-generic-subclass-of-base: a constructed instantiation (`Demo.G<int>`) declares
        // **every** member its definition declares, but only the layout-specialized ones are
        // emitted under its own name — the rest exist solely under the erased definition
        // (`Demo.G.Who`). Collect those too (a specialized body of the same key wins), or the
        // merged vtable is the base's alone: `PB b = new G<int>(); b.Who()` hit the inherited
        // `PB.Who` slot and never reached the override (a base-less generic class shows the
        // same through `Std.Object`: its `ToString` override was ignored).
        if let Some((def, candidates)) = TypeDesc::erased_definition_name(class_name)
            .map(|def| (def, members_of(def)))
            .filter(|(_, candidates)| !candidates.is_empty())
        {
            let specialized: rustc_hash::FxHashSet<&str> = own_methods.iter()
                .map(|fq| TypeDesc::derive_simple_method_name(class_name, fq))
                .collect();
            let mut shared: Vec<(Box<str>, bool)> = Vec::new();
            for &fi in candidates {
                let func = &module.functions[fi];
                let method = &func.name[def.len() + 1..];
                if TypeDesc::is_ctor_member(def, method) || method.starts_with("__") { continue; }
                if specialized.contains(method) { continue; }
                shared.push((func.name.clone().into_boxed_str(), func.is_static));
            }
            for (fq, is_static) in shared {
                own_methods.push(fq);
                own_static.push(is_static);
            }
        }

        // fix-interface-overload-dispatch: the class's interface-slot table (compiler-matched
        // by signature) — applied as `vtable_index` aliases by `merge_with_base`.
        let own_iface_slots: Box<[(Box<str>, Box<str>)]> = desc.iface_slots.iter()
            .map(|(k, v)| (k.as_str().into(), v.as_str().into()))
            .collect();

        let base = desc.base_class.as_deref().and_then(|name| {
            registry.get(name).or_else(|| {
                let imports = imports?;
                let key = TypeDesc::erased_definition_name(name).unwrap_or(name);
                let td = imports.type_target(key)?.module.type_registry.get(key)?;
                crate::metadata::private_binding::base_arguments(name, td)?;
                Some(td)
            })
        });
        // Private imports are fixed before publication. Host lazy packages
        // can still need try_fixup_inheritance when a dependency arrives.
        let (fields, field_index, vtable, vtable_index) =
            merge_with_base(&own_fields, &own_methods, &own_static, &own_iface_slots, class_name,
                base.map(Arc::as_ref));

        let type_id = crate::object::tokens::TypeId(next_type_id);
        next_type_id += 1;
        // add-field-attribute-reflection: index per-field attr refs (instance +
        // static fields with attributes) by field name for reflection.
        let field_attributes: Box<[(Box<str>, Box<[AttributeRef]>)]> =
            desc.fields.iter()
                .chain(desc.static_fields.iter())
                .filter(|f| !f.attributes.is_empty())
                .map(|f| (f.name.as_str().into(), f.attributes.clone()))
                .chain(computed_property_attributes(&desc.attributes))
                .collect();
        let cold_inner = crate::object::TypeDescCold {
            // unify-static-init-into-cctor（7.3）：初始为 0（未知）；慢路确认 Done 后置 1。
            init_gen:               Default::default(),
            shared_name:            std::sync::OnceLock::new(),
            own_fields:             own_fields.into(),
            inherited_generic_zeros: imports.and_then(|_| {
                inherited_generic_zeros(desc.base_class.as_deref(), base?, &registry, &Default::default())
            }),
            own_methods:            own_methods.into(),
            own_constructors:       own_constructors.into(),
            own_static_flags:       own_static.into(),
            own_iface_slots,
            type_params:            desc.type_params.clone(),
            // complete-generic-class-identity P1: the name of a constructed instantiation
            // *is* its argument list (`Demo.Box<int>`), and the compiler ships no separate
            // copy alongside it. Parse it here — `build_type_registry` is the one funnel all
            // modules (eager + cross-zpkg lazy) go through, so every consumer of
            // `type_args()` sees them without a second source of truth.
            type_args:              crate::object::TypeArgs::intern(
                &crate::object::type_args_from_name(class_name)),
            type_param_constraints: desc.type_param_constraints.clone(),
            // C3 add-attribute-reflection: carry the class's user attributes.
            custom_attributes:      desc.attributes.clone(),
            // fix-silent-symbol-resolution：基类有声明但当时不在注册表里 ⇒ 这份合并视图
            // 是「只有自己的」，全部继承成员缺席。见 `TypeDescCold::base_unmerged`。
            // 旗子**沿基链传递**：本地基类自己残缺（它的基类跨包）时，这里从它拷来的继承切片
            // 同样残缺——`C : B(本地) : CrossPkgBase` 的 C 不置位，ObjNew 就拿这份缺了
            // 祖先字段的描述符，祖先构造器的 FieldSet 全被丢弃。
            base_unmerged: desc.base_class.is_some() && base.is_none_or(|bt| bt.base_unmerged()),
            // add-static-constructors：从类级 `$Cctor` 哨兵取静态构造器的发射函数名。
            // build_type_registry 是**所有**模块（急切 + 跨包惰性）的统一漏斗，
            // 在这里读一次，就不必在每个 type-registry 插入点各挂一遍钩子。
            cctor_func:             desc.attributes.iter()
                                        .find(|a| a.type_name == crate::metadata::statics::CCTOR_SENTINEL)
                                        .map(|a| a.factory_func.as_str().into()),
            // add-reflection-static-fields: carry the class's static fields.
            static_fields:          desc.static_fields.clone(),
            // add-field-attribute-reflection: per-field attr refs by name.
            field_attributes,
            // add-reflection-get-interfaces: carry the class's declared interfaces.
            interfaces:             desc.interfaces.iter().map(|s| s.as_str().into()).collect(),
            // add-enum-type-metadata: carry the enum's (name, value) members.
            enum_members:           desc.enum_members.clone(),
            // add-interface-member-reflection: carry the interface's method sigs.
            iface_methods:          desc.iface_methods.clone(),
            // add-struct-value-semantics: carry the value-struct byte+ref layout
            // (from the zbc TYPE-section struct block). `map` → shared `Arc`.
            struct_layout:          desc.struct_layout.as_ref().map(|l| {
                // symbolic-struct-field-access P2 (T1)：`struct_field_table` 的**唯一**
                // 使用约定是「**同序平行于 `fields`**」（zbc 1.45 写端注释）——P2 的索引路径
                // 靠它把「第 i 个字段的偏移」和「第 i 个字段的**类型名**」对上：偏移来自这张表，
                // 而下一跳的类型名只能来自 `TypeDesc.fields[i].type_tag`。
                //
                // 在 P0 里这条约定是**一句注释**；接通 P2 之后它是**正确性前提** —— 不平行就是
                // 沿着错的类型继续解析路径，产出一个看起来合法的错偏移（静默错值）。
                // 所以把注释变成一道会响的门。政策同 `__box_prim` / `prim_value_mismatch`：
                // 不是用户的错（只有编译器/写端能违反）⇒ **debug 响、release 放行**。
                //
                // ⚠️ 只在表在场时校验：`class_flags2` bit0 没置位 ⇒ 表为空，那是合法的「没带表」。
                debug_assert!(
                    desc.struct_field_table.is_empty()
                        || desc.struct_field_table.len() == desc.fields.len(),
                    "type `{}`: struct_field_table has {} entry(ies) but the type has {} \
                     instance field(s) — the zbc 1.45 contract is that the table is \
                     index-parallel to `fields`, and symbolic field access (P2) resolves a \
                     path's next hop through `fields[i].type_tag` while taking the offset \
                     from this table. A length mismatch means the two lists are not the same \
                     ordering, so a path would follow the wrong type and produce a \
                     plausible-looking wrong offset.",
                    class_name, desc.struct_field_table.len(), desc.fields.len(),
                );
                std::sync::Arc::new(crate::object::StructTypeLayout { union_layout: desc.union_layout.clone(), float_field_ranges: Default::default(),
                    embedded_unions: regions.get(class_name).cloned().unwrap_or_default(),
                    size:        l.size as usize,
                    ref_offsets: l.ref_offsets.clone(),
                    ref_kinds:   l.ref_kinds.clone(),
                    // symbolic-struct-field-access P0：逐字段表来自 zbc 1.45 的 TYPE 段
                    // （`class_flags2` bit0 门控，#903 落地）。没带表的类型 ⇒ 空。
                    fields:      desc.struct_field_table.iter()
                        .map(|e| crate::object::StructFieldLayout {
                            offset: e.offset, size: e.size, kind: e.kind,
                        })
                        .collect(),
                })
            }),
            // add-struct-heap-inline (P3b): the class's composed inline-struct layout
            // (zbc 1.32 inline block). `map` → shared `Arc`, same as struct_layout.
            inline_layout:          desc.inline_layout.as_ref().map(|l| {
                std::sync::Arc::new(crate::object::StructTypeLayout { union_layout: None, float_field_ranges: Default::default(),
                    embedded_unions: Box::new([]),
                    size:        l.size as usize,
                    ref_offsets: l.ref_offsets.clone(),
                    ref_kinds:   l.ref_kinds.clone(),
                    // ⚠️ **刻意留空**：`struct_field_table` 描述的是这个 struct **类型自身**的
                    // 字段布局；`inline_layout` 是「该 class 把 struct 内联进对象之后」的
                    // 合成布局，两者的偏移基准不同（对象起始 vs blob 起始）。拿前者填后者
                    // 会得到一张**偏移全错**的表 —— 而它一旦被 P2 消费就是静默错值。
                    fields:      Box::new([]),
                })
            }),
            // unify-object-byte-layout (PR-1): carry the full object field layout
            // (zbc 1.34 object block) as-is — dormant metadata, not consumed yet.
            // Empty layouts (0-field classes) correlate with empty own_fields, so they
            // drop naturally with the cold-emptiness check below (not added to it).
            object_layout:          desc.object_layout.as_ref().map(|l| std::sync::Arc::new(l.clone())),
            // unify-object-byte-layout (PR-2, task 2.0): compose the own-only object
            // layout with the base's composed layout (`base.composed ++ own`). Topo
            // order means a local base is already in `registry`; a cross-zpkg base is
            // unresolved here (→ own-only, base_shift 0) and recomposed by
            // `try_fixup_inheritance` once it resolves, mirroring `fields`. Dormant.
            composed_object_layout: match desc.object_layout.as_ref() {
                Some(own) => {
                    let base_composed = base
                        .and_then(|b| b.composed_object_layout());
                    let mut composed = crate::object::compose_object_layout(
                        base_composed.as_deref(), own, &fields, &desc.type_params,
                    );
                    attach_union_refs(&mut composed, &fields, own.field_offsets.len(), |name| {
                        let direct = crate::object::value::is_storage_name(name)
                            .then(|| class_by_name.get(name).and_then(|child| child.union_layout.as_ref()))
                            .flatten();
                        (direct, regions.get(name).map_or(&[], Box::as_ref))
                    });
                    Some(Arc::new(composed))
                }
                // unify-object-byte-layout (PR-2): a normal reference class with fields
                // but no zbc object block (module predating zbc 1.34, or synthetic) —
                // synthesize a self-consistent byte layout from the merged fields so
                // `alloc_object` / `field_value` have a layout to consume.
                None if !fields.is_empty()
                        && (desc.class_flags & (4 | 16 | 32 | 64)) == 0 => {
                    Some(std::sync::Arc::new(
                        crate::object::synthesize_object_layout(&fields),
                    ))
                }
                None => None,
            },
        };
        let cold = if cold_inner.own_fields.is_empty()
            && cold_inner.inherited_generic_zeros.is_none()
            && cold_inner.own_methods.is_empty()
            && cold_inner.own_constructors.is_empty()
            && cold_inner.own_iface_slots.is_empty()
            && cold_inner.type_params.is_empty()
            // An instantiation's interned arguments live here too (`type_args_handle`).
            && cold_inner.type_args.is_empty()
            && cold_inner.type_param_constraints.is_empty()
            && cold_inner.custom_attributes.is_empty()
            && cold_inner.static_fields.is_empty()
            && cold_inner.field_attributes.is_empty()
            && cold_inner.interfaces.is_empty()
            && cold_inner.enum_members.is_empty()
            && cold_inner.iface_methods.is_empty()
            // add-struct-heap-inline (P3b): keep cold if it carries an inline layout
            // (an inline-field class always has own_fields too, but guard explicitly).
            && cold_inner.inline_layout.is_none()
            // 🔴 symbolic-struct-field-access P0：**同一个条件里漏了这一张表**。
            // 相邻两条（`inline_layout` / `composed_object_layout`）都显式守着，理由写在上一条
            // 注释里 ——「值 struct 总有 own_fields，但还是显式守一下」/「别把正确性押在那个
            // 巧合上」。`struct_layout` 此前没跟：冷区只剩它时会被整条裁掉，
            // `TypeDesc::struct_layout()` 于是返 `None`。
            // P0 之后代价更大：**字段表就住在 struct_layout 里**，冷区一丢，字段表跟着丢 ——
            // 而那会在 P2 接通后表现为「符号化解析拿不到偏移」，离现场很远。
            && cold_inner.struct_layout.is_none()
            // unify-object-byte-layout (PR-2): keep cold if it carries a composed
            // object layout — a derived class with 0 own fields still needs the
            // inherited layout (base region) for byte-storage field access.
            && cold_inner.composed_object_layout.is_none()
            // add-static-constructors：冷区只剩 cctor 名时也必须保留（当前 $Cctor 哨兵
            // 本身就在 custom_attributes 里、已经能保住冷区，但别把正确性押在那个巧合上）。
            && cold_inner.cctor_func.is_none()
            // fix-silent-symbol-resolution：`class Empty : CrossPkgBase {}` 的冷区可能
            // 什么都不剩，但这面旗子必须活着——丢了它，ObjNew 就认不出残缺描述符。
            && !cold_inner.base_unmerged
        {
            None
        } else {
            Some(Box::new(cold_inner))
        };
        let arc = Arc::new(TypeDesc {
            name: class_name.clone(),
            base_name: desc.base_class.clone(),
            fields,
            field_index,
            vtable,
            vtable_index,
            // add-reflection-type-flags (zbc 1.12): carry the class-shape flags.
            class_flags: desc.class_flags,
            // complete-class-access-control: carry the class visibility byte.
            visibility: desc.visibility,
            cold,
            id: type_id,
        });
        registry.insert(class_name.clone(), arc);
    }

    module.type_registry = registry;
}

/// 字段表**覆盖门**：blob struct 只要有实例字段，就必须带着逐字段布局表。
///
/// 🔴 它要堵的是一个**验证缺口**，不是一个新想到的不变式。P0（#915）在编译器侧
/// 有两条发描述符的路径 —— **声明**（`ClassDescBuilder:325`）与**实例化**
/// （`:585`）—— 而 P0 只给声明那条填了表。当时表是休眠元数据（无消费方），
/// 漏了**没有任何东西会响**；P2 接通消费方后立刻以
/// 「field index 0 out of range for struct `Demo.Pair<int,long>` (0 field(s))」
/// 的形式炸出来，8 个泛型 e2e 全红，烧了三轮 CI。
///
/// ⭐⭐⭐ 更要命的是**我当时的反向对照粒度不够**：T1 验的是「每条程序都加载了
/// **某个**带表的 struct」，而不是「**每个需要的**类型都有表」。前者在只漏了
/// 实例化路径时照样全绿 —— 声明路径的表还在。这道门问的才是后者。
///
/// 判据成立的前提（都已核实）：
/// - **格式严格钉死**：`FormatVersionMismatch` 的文档写明「the only one it reads」
///   ⇒ 载进来的一定是当前 zbc，不存在「1.45 之前的产物合法地没带表」这一档。
/// - **写端两条路径都以 `li.FieldCount > 0` 置 bit0** ⇒ 有字段就该有表。
///
/// 政策同 `__box_prim`(#837) / `prim_value_mismatch`(#908)：**只有编译器/写端能
/// 违反，不是用户的错** ⇒ debug 响、release 放行。
///
/// ⚠️ 覆盖面的准确说法：e2e golden **默认**跑构建树的 debug VM
/// （`scripts/src/test/e2e/goldens.z42:52` 的 `_activeVm(root, "debug")`），这道门在那条路上有覆盖；
/// 但选了 `--toolchain` 时跑的是工具链里的 **release** VM ⇒ **那条路上它不响**。
/// 别把「默认路径有覆盖」说成「语料全覆盖」。
#[inline]
fn check_struct_field_table_coverage(
    class_name: &str,
    desc: &crate::zpkg::ir::ClassDesc,
) {
    use crate::zpkg::ir::CLASS_FLAG_STRUCT;
    // 判据取**并集**（旗子 or 交付了 struct 块），不是二选一：漏掉任一侧都会把门做成
    // 恒不响的摆设 —— 声明路径按 `c.Kind == "struct"` 置旗、实例化路径硬写 `Flags = 4`，
    // 但 struct 块本身还额外受 `Layouts.IsStructType(layoutKey)` 门控。
    let is_value_struct =
        desc.class_flags & CLASS_FLAG_STRUCT != 0 || desc.struct_layout.is_some();
    if !is_value_struct || desc.fields.is_empty() {
        return;
    }
    // 先报缺布局：它是更根本的一档（表就住在布局里），且缺布局时「表为空」只是它的后果。
    debug_assert!(
        desc.struct_layout.is_some(),
        "value struct `{class_name}` declares {} instance field(s) but ships no struct byte \
         layout block. The per-field table lives inside that block, so field access into this \
         type can only fail with `type has no struct layout`. The writer emits the block only \
         when `Layouts.IsStructType(<short name>)` holds — a miss here is usually the layout \
         key being looked up under the wrong spelling (FQ vs short name).",
        desc.fields.len(),
    );
    debug_assert!(
        !desc.struct_field_table.is_empty(),
        "value struct `{class_name}` declares {} instance field(s) but ships an empty \
         per-field layout table (zbc `class_flags2` bit0 not set). Symbolic field access \
         resolves `(root_type, field index)` through that table, so every access into this \
         type will fail with `field index N out of range ... (0 field(s))`. The writer sets \
         the bit whenever `StructLayoutInfo.FieldCount > 0` — an empty table here means one \
         of `ClassDescBuilder`'s two emit paths (declaration / instantiation) did not fill it. \
         (struct block size = {:?}, class_flags = {:#x}, class_flags2 = {:#x} — a size of 0 \
         alongside declared fields means the layout was never computed at all, i.e. \
         `Layouts.IsStructType` missed this type, and the block you see is the empty one the \
         writer emits unconditionally for `class_flags` bit2.)",
        desc.fields.len(),
        desc.struct_layout.as_ref().map(|l| l.size),
        desc.class_flags,
        desc.class_flags2,
    );
}

/// Preserve declaration order between independent chains. External bases still
/// participate in the TypeId reservation, but are skipped when building descriptors.
fn topo_sort_classes<'m>(
    module: &'m Module,
    class_by_name: &FxHashMap<&str, &'m crate::zpkg::ClassDesc>,
) -> Vec<&'m str> {
    let mut visited = rustc_hash::FxHashSet::default();
    visited.reserve(class_by_name.len());
    let mut order = Vec::with_capacity(module.classes.len());
    for class in &module.classes {
        let start = order.len();
        let mut name = class.name.as_str();
        while visited.insert(name) {
            order.push(name);
            let Some(base) = class_by_name.get(name).and_then(|c| c.base_class.as_deref()) else {
                break;
            };
            name = base;
        }
        // Single inheritance makes each new DFS path linear. Reverse only that
        // suffix to emit bases first without recursion or an auxiliary stack.
        order[start..].reverse();
    }
    order
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
