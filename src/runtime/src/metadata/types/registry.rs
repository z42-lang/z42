use rustc_hash::FxHashMap;
use crate::zpkg::index::NameIndex;
use crate::zpkg::ir::AttributeRef;
use std::sync::Arc;
use crate::object::{FieldSlot, TypeDesc};
use crate::metadata::Module;
use crate::metadata::ids::type_table::TypeTable;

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
/// One pass, a hash probe at each `.` of each name.
fn functions_by_owner(module: &Module) -> FxHashMap<&str, Vec<usize>> {
    let mut owners: FxHashMap<&str, Vec<usize>> = FxHashMap::default();
    for c in &module.classes {
        owners.entry(c.name.as_str()).or_default();
        if let Some(def) = TypeDesc::erased_definition_name(&c.name) {
            owners.entry(def).or_default();
        }
    }
    for (fi, func) in module.functions.iter().enumerate() {
        for (i, _) in func.name.match_indices('.') {
            if let Some(list) = owners.get_mut(&func.name[..i]) {
                list.push(fi);
            }
        }
    }
    owners
}

fn attach_union_refs<'a>(
    composed: &mut crate::object::ObjectLayout, fields: &[FieldSlot], own_count: usize,
    lookup: impl Fn(&str) -> (Option<&'a Arc<crate::zpkg::ir::UnionLayoutDesc>>, &'a [crate::object::EmbeddedUnion]),
) {
    let first = fields.len().saturating_sub(own_count);
    let mut own = Vec::new();
    for (i, field) in fields.iter().enumerate().skip(first) {
        if composed.field_kinds.get(i) != Some(&crate::object::STRUCT_LEAF_STRUCT) { continue; }
        let offset = composed.field_offsets[i];
        let (direct, embedded) = lookup(&field.type_tag);
        if let Some(plan) = direct.filter(|plan| plan.root().reference_count != 0) {
            own.push((offset, plan.clone()));
        }
        own.extend(embedded.iter().map(|region| (offset + region.offset, region.plan.clone())));
    }
    if !own.is_empty() {
        composed.union_refs = composed.union_refs.iter().cloned().chain(own).collect();
    }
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
    let order = topo_sort_classes(module);
    let mut registry: FxHashMap<String, Arc<TypeDesc>> = FxHashMap::default();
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

    let class_by_name: FxHashMap<&str, &crate::zpkg::ClassDesc> =
        module.classes.iter().map(|c| (c.name.as_str(), c)).collect();
    let members = functions_by_owner(module);
    let no_members: Vec<usize> = Vec::new();
    let members_of = |owner: &str| members.get(owner).unwrap_or(&no_members);

    for class_name in &order {
        let desc = match class_by_name.get(class_name.as_str()) {
            Some(d) => *d,
            None    => continue,
        };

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
        if let Some(def) = TypeDesc::erased_definition_name(class_name) {
            let specialized: rustc_hash::FxHashSet<&str> = own_methods.iter()
                .map(|fq| TypeDesc::derive_simple_method_name(class_name, fq))
                .collect();
            let mut shared: Vec<(Box<str>, bool)> = Vec::new();
            for &fi in members_of(def) {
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

// ── fix-cross-pkg-subclass-fields  ─────────────────────────────
//
// Two-phase type loading: `build_type_registry` runs per-module and only
// resolves base-class inheritance against the local module's registry.
// Cross-zpkg subclasses (subclass in zpkg B, base in zpkg A) get an empty
// inherited slice. `try_fixup_inheritance` runs at lazy-load merge time
// from `LazyLoader::load_zpkg_file` to fill them in, using the global
// type_registry that now contains both A's and B's types.

/// Merge the resolved base's storage slots and vtable with the class's own
/// fields and methods. An unresolved base contributes an empty view until fixup.
///
/// review.md E5.5 : `own_methods` carries qualified func names
/// only; the vtable slot key (simple name) is derived per entry via
/// `TypeDesc::derive_simple_method_name(class_name, fq)`.
fn merge_with_base(
    own_fields:  &[FieldSlot],
    own_methods: &[Box<str>],
    own_static:  &[bool],
    own_iface_slots: &[(Box<str>, Box<str>)],
    class_name:  &str,
    base: Option<&TypeDesc>,
) -> (Vec<FieldSlot>, NameIndex, Vec<(String, String)>, NameIndex) {
    let (mut fields, mut vtable, mut vtable_index) = match base {
        Some(base) => (base.fields.clone(), base.vtable.clone(), base.vtable_index.clone()),
        None       => (Vec::new(), Vec::new(), NameIndex::new()),
    };

    // Append own fields skipping name collisions (subclass can't shadow).
    for f in own_fields {
        if !fields.iter().any(|s| s.name == f.name) {
            fields.push(f.clone());
        }
    }
    let field_index: NameIndex = fields.iter().enumerate()
        .map(|(i, f)| (f.name.to_string(), i))
        .collect();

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
            vtable[slot] = (simple_name.to_string(), fq_func_name.to_string());
        } else {
            let slot = vtable.len();
            vtable_index.insert(simple_name.to_string(), slot);
            vtable.push((simple_name.to_string(), fq_func_name.to_string()));
        }
    }

    apply_iface_slots(&mut vtable_index, own_iface_slots);

    (fields, field_index, vtable, vtable_index)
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

/// Walk the global type `registry` and, for any TypeDesc whose base class
/// has become resolvable since its last build, rebuild `fields` /
/// `field_index` / `vtable` / `vtable_index` from the global registry's
/// view of the base.
///
/// Returns the number of types newly fixed up — caller loops until this
/// returns 0 (fixed-point), so multi-level deferred chains converge.
///
/// **Mutation strategy**: types in the global registry are `Arc<TypeDesc>`,
/// but at lazy-load time (well before any instance is created from these
/// types) the registry is the sole strong-Arc holder. We use `Arc::get_mut`
/// to obtain `&mut TypeDesc` and mutate in place. If `get_mut` ever returns
/// `None` (an instance was created before all deps loaded — out-of-order
/// usage that the loader should prevent), we skip the entry and log a
/// warning rather than panic; the entry's `fields` stays as it was.
///
/// **Idempotent**: re-running with the same registry produces the same
/// merged layout; types already correctly fixed up are detected via the
/// `needs_fixup` predicate and skipped.
///
/// **Why one `&mut HashMap` argument (not separate targets + global)**:
/// a "snapshot" clone of the registry would `Arc::clone` every TypeDesc,
/// bumping the strong-count to 2 and breaking `Arc::get_mut` on the
/// mutation side. Instead, we do all reads against the same `registry`
/// in an immutable preprocessing pass, materialise the new layouts into
/// owned `Vec` / `HashMap`s (no shared Arc data), then run a separate
/// mutation pass that only borrows the registry mutably.
///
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
    // fix-silent-symbol-resolution：`base_unmerged` 的清位**不能**挂在 `needs_fixup` 上。
    // 基类一旦可解析，`needs_fixup` 比的是「字段/vtable 条数对不对得上」——基类若**零字段
    // 零非静态方法**（标记基类），条数天然相等 ⇒ needs_fixup 恒 false ⇒ 旗子永远清不掉
    // ⇒ ObjNew 会把一个其实完好的类型误判成「基类缺失」。故单独收一份「基类已可解析」的
    // 清位名单，与 needs_fixup 无关。
    // 旗子沿基链传递（见 `build_type_registry`），清位同样要整条链都可解析：基类自己带旗且
    // 本轮清不掉 ⇒ 子类也不清。按链在同一轮里收敛——标记基类不产生 `newly_fixed`，拖到下一轮
    // 不动点循环就已经停了。
    let clear_flag = clearable_flags(registry, erased_bases);
    for (name, td) in registry.iter() {
        let Some(base) = storage_base(td, registry, erased_bases) else { continue; };
        if checked.is_some_and(|table| table.is_current(td) && table.is_current(base)) {
            continue;
        }
        if !needs_fixup(td, base) {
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

    // ── Phase 2: apply mutations.
    let mut newly_fixed = 0;
    // 先清旗子：`planned` 的那批也在这份名单里，合并动作在下面照做，互不冲突。
    // 清位本身**不**计入 `newly_fixed` —— 那个计数是不动点循环的终止条件，把「只清了
    // 一面旗子」算成「又修了一个」会让循环多转一轮甚至撞上安全上限。
    for name in clear_flag {
        if let Some(arc) = registry.get_mut(&name) {
            if let Some(cold) = Arc::make_mut(arc).cold.as_mut() {
                cold.base_unmerged = false;
            }
        }
    }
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
fn inherited_generic_zeros(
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

/// Types whose `base_unmerged` flag can be cleared now: every class up the base chain is
/// in `registry` and no ancestor keeps its flag. Chain-depth walk per flagged type.
fn clearable_flags(
    registry: &FxHashMap<String, Arc<TypeDesc>>,
    erased_bases: &rustc_hash::FxHashSet<String>,
) -> Vec<String> {
    let chain_resolved = |start: &TypeDesc| -> bool {
        let mut cur = start;
        for _ in 0..=registry.len() {
            if cur.base_name.is_none() { return true; }
            let Some(bt) = storage_base(cur, registry, erased_bases) else { return false; };
            if !bt.base_unmerged() { return true; }
            cur = bt;
        }
        false   // base-class cycle: never resolvable
    };
    registry.iter()
        .filter(|(_, td)| td.base_unmerged() && chain_resolved(td))
        .map(|(name, _)| name.clone())
        .collect()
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

/// True if this TypeDesc's currently-merged view is missing inherited
/// entries that have since become resolvable in `registry`. We compare
/// `fields.len()` against `own_fields.len() + base.fields.len()`; a
/// mismatch means a fixup is needed.
///
/// `own_methods` is allowed to contain multiple entries with the same
/// `simple_name` (arity-overloaded methods like `Foo$1` / `Foo$2` both
/// map to the same vtable slot `Foo`); count *distinct* simple names
/// for the vtable size projection, mirroring [`merge_with_base`].
fn needs_fixup(td: &TypeDesc, base: &TypeDesc) -> bool {
    // Count *distinct* own field names not already in base — mirroring
    // `merge_with_base`, which pushes each own field only if its name isn't
    // already present (dedup against the growing layout). Counting with
    // multiplicity here would permanently disagree with the merged layout for
    // a class carrying duplicate field names (e.g. a copy-pasted declaration),
    // making `needs_fixup` true forever → the caller's fixed-point loop spins.
    let mut seen_f: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let expected_field_count = base.fields.len()
        + td.own_fields().iter()
            .filter(|f| !base.fields.iter().any(|b| b.name == f.name))
            .filter(|f| seen_f.insert(f.name.as_ref()))
            .count();
    // fix-value-type-object-methods ③: skip static own methods here too — they are
    // excluded from the vtable in `merge_with_base`, so the projection must match or
    // `needs_fixup` stays true forever (loader non-convergence).
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let own_static = td.own_static_flags();
    let own_unique_methods = td.own_methods().iter().enumerate()
        .filter(|(i, _)| !own_static.get(*i).copied().unwrap_or(false))
        .map(|(_, fq)| TypeDesc::derive_simple_method_name(&td.name, fq))
        .filter(|simple| !base.vtable_index.contains_key(*simple))
        .filter(|simple| seen.insert(*simple))
        .count();
    let expected_vtable_count = base.vtable.len() + own_unique_methods;
    td.fields.len() != expected_field_count || td.vtable.len() != expected_vtable_count
}

/// Return class names in topological order (base before derived).
fn topo_sort_classes(module: &Module) -> Vec<String> {
    let base_of: rustc_hash::FxHashMap<&str, Option<&str>> = module.classes.iter()
        .map(|c| (c.name.as_str(), c.base_class.as_deref()))
        .collect();
    let mut visited: rustc_hash::FxHashSet<&str> = rustc_hash::FxHashSet::default();
    let mut order: Vec<String> = Vec::new();

    fn visit<'m>(
        name: &'m str,
        base_of: &rustc_hash::FxHashMap<&'m str, Option<&'m str>>,
        visited: &mut rustc_hash::FxHashSet<&'m str>,
        order: &mut Vec<String>,
    ) {
        if !visited.insert(name) { return; }
        if let Some(Some(base)) = base_of.get(name) {
            visit(base, base_of, visited, order);
        }
        order.push(name.to_string());
    }

    for cls in &module.classes {
        visit(&cls.name, &base_of, &mut visited, &mut order);
    }
    order
}
