//! Runtime type descriptors and inheritance composition.

#![allow(unused_imports)]
use crate::object::*;
use std::sync::Arc;
use crate::object::ArrRef;
use crate::object::header::{BlockType, VarGcRef};

/// Pre-computed runtime type descriptor (CoreCLR MethodTable equivalent).
///
/// Built once per class at module load time; instances reference it via `Arc`.
/// Includes the flattened inheritance chain for both fields and virtual methods.
#[derive(Debug, Clone)]
pub struct TypeDesc {
    /// Fully-qualified class name (e.g. `"Demo.Point"`).
    pub name: String,
    /// Runtime token assigned by `metadata::resolve::resolve_module` (introduce-method-token).
    /// Stable for the lifetime of the loaded module; used by VCallIc / FieldIc
    /// for receiver-type comparison without name hash. Default `TypeId::UNRESOLVED` until
    /// resolver runs (back-compat — pre-resolver code doesn't depend on this).
    pub id: crate::object::tokens::TypeId,
    /// Fully-qualified base class name, if any.
    pub base_name: Option<String>,
    /// Field slots in order (base fields first, then derived).
    ///
    /// **Cross-zpkg subclass note** (fix-cross-pkg-subclass-fields):
    /// `build_type_registry` populates this with base fields from the local
    /// module's registry only — cross-zpkg base classes contribute nothing
    /// until [`crate::metadata::types::try_fixup_inheritance`] runs at
    /// lazy-load time, which rebuilds this vector to include inherited slots.
    pub fields: Vec<FieldSlot>,
    /// Field name to slot. Rebuilt with `fields` during cross-package fixup.
    /// NameIndex selects a linear scan or an ordered map according to width.
    pub field_index: crate::zpkg::NameIndex,
    /// Virtual method table: slot → (simple_method_name, qualified_func_name).
    /// Derived class overrides replace base entries at the same slot index.
    /// Same cross-zpkg fixup semantics as `fields`.
    pub vtable: Vec<(String, String)>,
    /// Method names and interface aliases can refer to the same vtable slot.
    pub vtable_index: crate::zpkg::NameIndex,
    /// add-reflection-type-flags (zbc 1.12): class-shape flags byte
    /// (`bytecode::CLASS_FLAG_*` — abstract/sealed/struct/record). Reflection
    /// only; backs `Type.IsAbstract` / `Type.IsSealed`. A single byte kept hot
    /// (fits existing padding) rather than in the cold box.
    pub class_flags: u8,
    /// complete-class-access-control: class-declaration visibility byte
    /// (0=public / 1=private / 2=protected / 3=internal). Reflection only; backs
    /// `Type.IsPublic` / `IsNotPublic` / `IsNested{Public,Private,Family,Assembly}`.
    pub visibility: u8,
    /// Owning assembly id (`AssemblyId::ROOT` for resident host types; stamped
    /// once with the collectible `AssemblyId` on context publication). Fits in
    /// the existing 6-byte padding after `visibility` at zero size cost, letting
    /// runtime hot paths check type ownership without locking `ContextRegistry`.
    pub owner_assembly: crate::object::identity::AssemblySlot,
    /// review.md E2.P1 Step 1 : five rarely-accessed fields
    /// (own_fields / own_methods / type_params / type_args /
    /// type_param_constraints) live behind an `Option<Box<TypeDescCold>>`.
    /// Hot path (FieldGet IC miss → `field_index`; VCall miss →
    /// `vtable_index`; subclass walk → `base_name`; instance ops →
    /// `fields`) never touches the cold box. Saves 5 × 16 B → 8 B
    /// (Option-niche on Box) ≈ 72 B per non-generic non-inheriting
    /// TypeDesc. Cold box allocated lazily by `cold_mut()` (loader fixup
    /// and tests) and freed when TypeDesc drops.
    ///
    /// Full E2.P1 target (hot 64 B via StringId / TypeId / MethodId
    /// migration + cold further packed) waits on StringId Phase B+.
    pub cold: Option<Box<TypeDescCold>>,
}
#[derive(Debug, Default, Clone)]
pub struct TypeDescCold {
    /// unify-static-init-into-cctor（7.3）：本类型初始化状态的**无锁快路缓存**。
    /// 存的是「在哪一**代**成功初始化过」（`0` = 从未）。与 `CctorRegistry::generation()`
    /// 相等才算有效——`static_fields_clear()` 会清空全部静态槽并**递增代际**，于是所有
    /// 快路标记一次性失效、类型初始化器随之重跑。
    ///
    /// 为什么必须有代际：`static_fields_clear` 早就会把 `__static_init__` 倒回队列重跑
    /// （见 `statics.rs` 里 Sha256 那段实测注释），但对 cctor 状态什么也没做。本变更把
    /// 静态字段初始化器全搬进类型初始化器之后，清零后它们停在 `Done` **永不重跑**
    /// ⇒ 静态字段永远停在 Null/零值（实测：单模块 zbc 里 `C.X` 读到 0 而非 7）。
    ///
    /// 为什么需要它：`CctorRegistry::pending` 那个全局门的前提是「跑完就归零」，
    /// 而**登记是加载期急切的、初始化是惰性的** —— 一个从未被使用的类型永远停在
    /// `NotRun`，门就永远开着。本变更把静态字段初始化器也纳入类型初始化器之后，
    /// 带 cctor 的类型从个位数涨到上百个，门几乎不可能再归零，于是每次静态访问都要
    /// 付「两次 mutex + 两次哈希查表」。
    ///
    /// 它只是**快路提示，不是真相来源** —— `CctorRegistry::map` 仍然是唯一真相：
    /// 只在 map 判定 `Done` 之后才置 1，且**只单调地 0→1**。失败的类型永不置 1，
    /// 因此每次访问都会回到慢路、重新抛出（C# 语义要求如此）。
    /// 同一 VM 为继承修正克隆描述符时共享此原子；包缓存分发给新 VM 时分配独立状态。
    pub init_gen: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// fix-cross-pkg-subclass-fields : the fields **this class
    /// itself declares** (excluding inherited). Preserved so the cross-zpkg
    /// fixup pass can rebuild `fields` = base.fields ++ own_fields once the
    /// base class becomes resolvable via the global type registry.
    pub own_fields: Box<[FieldSlot]>,
    /// Present when a constructed ancestor shares erased storage. The entries
    /// initialize the inherited type-parameter cells that bind to primitives.
    pub inherited_generic_zeros: Option<Box<[(usize, u8)]>>,
    /// fix-cross-pkg-subclass-fields : the **qualified func
    /// names** of methods this class itself defines, in the order they
    /// were discovered by `build_type_registry`. Used by fixup to rebuild
    /// `vtable` (preserving override-vs-append semantics) once the base
    /// class becomes resolvable.
    ///
    /// review.md E5.5 : the simple method name (vtable slot
    /// key) is no longer stored — it's derived at merge time via
    /// [`TypeDesc::derive_simple_method_name`] given the owning class
    /// name. Saves one heap allocation + 16–24 B per method.
    pub own_methods: Box<[Box<str>]>,
    /// Qualified names of instance constructors declared by this type, in lexical order.
    pub own_constructors: Box<[Box<str>]>,
    /// fix-interface-overload-dispatch: this class's own interface-slot table
    /// (`ClassDesc::iface_slots`) — `(slot key, implementing method's vtable key)`.
    /// Kept so the cross-zpkg fixup can re-apply the aliases after rebuilding the vtable
    /// (the implementing method may be inherited from a base that resolves later).
    pub own_iface_slots: Box<[(Box<str>, Box<str>)]>,
    /// fix-value-type-object-methods ③: per-entry `is_static` flag, index-aligned
    /// with `own_methods`. Used by `merge_with_base` to keep **static** methods out
    /// of the instance vtable — a static method (e.g. `Type.GetType(string)`) whose
    /// simple name (`GetType`) collides with an inherited Object method must NOT
    /// override that vtable slot, else instance `t.GetType()` dispatches to the
    /// static extern (receiver mis-passed as the arg → null). Empty (older modules /
    /// synthetic descriptors) → all treated non-static (prior behavior). Reflection
    /// (`GetMethods`) still sees statics via the full `own_methods`.
    pub own_static_flags: Box<[bool]>,
    /// Generic type parameter names: ["T"], ["K", "V"]. Empty for non-generic classes.
    pub type_params: Box<[String]>,
    /// Concrete type arguments for an instantiated generic class: ["int"], ["string", "int"].
    /// Empty for non-generic classes and uninstantiated generic definitions. Interned, so
    /// `ObjNew` hands the same handle to every instance without hashing.
    pub type_args: crate::object::TypeArgs,
    /// L3-G3a: constraint bundle per type parameter (aligned by index with `type_params`).
    /// Empty for non-generic classes; inner bundle may be empty for unconstrained params.
    pub type_param_constraints: Box<[crate::zpkg::ir::ConstraintBundle]>,
    /// C3 add-attribute-reflection: user attributes applied to this class
    /// (carried from the zbc TYPE section). Each is (attribute-type qualified
    /// name, factory-func qualified name). Reflection invokes the factories
    /// each time live attribute instances are requested.
    pub custom_attributes: Box<[crate::zpkg::ir::AttributeRef]>,
    /// add-reflection-static-fields (zbc 1.13): the class's static fields
    /// (separate from hot `TypeDesc::fields`, the instance layout). Reflection
    /// only — surfaced by `Type.GetFields()` with `FieldInfo.IsStatic = true`.
    pub static_fields: Box<[crate::zpkg::ir::FieldDesc]>,
    /// add-static-constructors：本类静态构造器的**发射函数名**（FQ），来自编译期
    /// `$Cctor` 哨兵的载荷；无静态构造器 → `None`。
    ///
    /// 放冷区：只有真有静态构造器的类型才需要它，而那是少数。热路径（`ObjNew`）经
    /// [`TypeDesc::cctor_func`] 读——对没有 cctor 的类型，`cold` 多半是 `None`，
    /// 访问器直接返回 `None`，无额外代价。
    pub cctor_func: Option<Box<str>>,
    /// Attribute factory references indexed by field name.
    /// Reflection only; empty for classes with no field attributes.
    pub field_attributes: Box<[(Box<str>, Box<[crate::zpkg::ir::AttributeRef]>)]>,
    /// add-reflection-get-interfaces (zbc 1.17): the interface names this class
    /// directly declares (bare; e.g. "IFoo"). Reflection only — surfaced by
    /// `Type.GetInterfaces()`, which base-walks the `base_name` chain to also
    /// include inherited interfaces (dedup by name). Empty = none.
    pub interfaces: Box<[Box<str>]>,
    /// add-enum-type-metadata (zbc 1.22): enum member (name, i64 value) pairs.
    /// Reflection only — surfaced by `Enum.GetNames/GetValues/GetName`; presence
    /// mirrors `class_flags & CLASS_FLAG_ENUM` (i.e. `Type.IsEnum`). Empty = non-enum.
    pub enum_members: Box<[(String, i64)]>,
    /// add-interface-member-reflection: the interface's directly-declared method
    /// signatures (zbc 1.28 block). Reflection only — surfaced by
    /// `Type.GetMethods()`; presence mirrors `class_flags & CLASS_FLAG_INTERFACE`.
    /// Empty for non-interface types.
    pub iface_methods: Box<[crate::zpkg::ir::IfaceMethodSig]>,
    /// add-struct-value-semantics (A-use): the value-struct byte + reference
    /// layout (from the zbc TYPE-section struct block, present only when
    /// `class_flags & CLASS_FLAG_STRUCT`). Shared (`Arc`) so `StructAlloc` can
    /// hand it to every blob it allocates without recomputing. `None` for
    /// non-struct types and structs whose module predates the block.
    pub struct_layout: Option<std::sync::Arc<StructTypeLayout>>,
    /// Lazily-computed and three-layer-validated named field layout for boxed `FieldGet`,
    /// reflection `FieldInfo.GetValue`/`SetValue`, and `ValueType.Equals`.
    pub(crate) named_struct_layout:
        std::sync::OnceLock<crate::object::named_struct_layout::ComputedLayout>,
    /// Context-free top-level float byte ranges for `Value::BoxedStruct` equality when
    /// `StructTypeLayout::float_field_ranges` (recursive, loader-populated) is still cold.
    pub top_float_field_ranges: std::sync::OnceLock<Box<[std::ops::Range<usize>]>>,
    /// add-struct-heap-inline (P3b, D1-a): the **composed** inline-struct layout of
    /// this class's instances — `size` = total `ScriptObject::struct_bytes` length,
    /// `ref_offsets`/`ref_kinds` = the object-relative reference bitmap of all inline
    /// struct fields (each leaf's `field_byte_off + leaf_off`, in order). Reuses
    /// `StructTypeLayout` because the object's inline region is exactly a byte blob +
    /// reference side-table, same shape as an arena blob. `None` for classes with no
    /// inline struct fields. Delivered by the zbc 1.32 inline-field table (stage 3);
    /// consumed by `ScriptObject` alloc + `exec_struct` object-base field access.
    pub inline_layout: Option<std::sync::Arc<StructTypeLayout>>,
    /// unify-object-byte-layout (PR-1): the class's **full object field layout** at 8B
    /// reference width (from the zbc 1.34 object block, present for normal reference
    /// classes). Carries per-field (offset/size/kind) + flattened 8B reference bitmap.
    /// **Dormant in PR-1** — carried here but not consumed (field access still goes
    /// through `slots`); PR-2 switches `ScriptObject` field storage to this byte layout.
    /// Holds the parsed descriptor directly (no runtime form yet). `None` for
    /// value/interface/enum/delegate types and modules predating the block.
    pub object_layout: Option<std::sync::Arc<crate::zpkg::ir::ObjectLayoutDesc>>,
    /// unify-object-byte-layout (PR-2): the **composed** runtime object layout —
    /// `object_layout` (own-only) merged with the base class's composed layout via
    /// `compose_object_layout` (`base.composed ++ own`, own region at
    /// `align_up(base.size, 8)`). Built at load time (`build_type_registry` for
    /// local bases, recomputed by `try_fixup_inheritance` for cross-zpkg bases),
    /// mirroring how `fields` is built from `own_fields`. `field_offsets[i]` aligns
    /// by index with `fields[i]`. **Dormant in task 2.0** — carried + unit-tested but
    /// not consumed (field access still via `slots`); task 2.1+ switches storage onto
    /// it. `None` for value/interface/enum/delegate types and modules predating the
    /// zbc 1.34 object block.
    pub composed_object_layout: Option<std::sync::Arc<ObjectLayout>>,
    /// fix-silent-symbol-resolution：`base_name` 有声明，但构建本描述符时那个基类**不在
    /// 当时的注册表里** ⇒ `fields` / `vtable` 退化成「只有自己的」，全部继承成员缺席。
    ///
    /// 这是个**静默错误答案**的源头：继承字段的 `FieldSet` 被丢弃、`FieldGet` 读出 Null。
    /// 标在这里，让 `ObjNew` 能一眼认出「这份描述符的继承视图是残缺的」，去惰性加载器
    /// 取已经 fixup 过的那份；取回来还是残缺的，才是「基类确实不存在」（站点 ④）。
    ///
    /// **沿基链传递**：本地基类自己带旗（它的基类跨包）时子类也带旗——子类的继承切片是从那份
    /// 残缺的基类拷来的。由 `build_type_registry` 置位、`try_fixup_inheritance` 在整条基链都可
    /// 解析时清位。
    pub base_unmerged: bool,
    /// Lazily-cached `Arc<str>` spelling of `TypeDesc::name` so struct allocations and
    /// views share the type name with a refcount bump instead of allocating per slot.
    pub shared_name: std::sync::OnceLock<Arc<str>>,
}

impl TypeDesc {
    #[inline]
    pub fn assembly_id(&self) -> crate::object::identity::AssemblyId {
        self.owner_assembly.get()
    }

    #[inline]
    pub(crate) fn set_assembly_id(&self, id: crate::object::identity::AssemblyId) {
        self.owner_assembly.set(id);
    }

    #[inline]
    pub fn shared_name(&self) -> Arc<str> {
        match self.cold.as_ref() {
            Some(c) => Arc::clone(c.shared_name.get_or_init(|| Arc::from(self.name.as_str()))),
            None => Arc::from(self.name.as_str()),
        }
    }

    #[inline]
    fn cold_slice<T, F: FnOnce(&TypeDescCold) -> &[T]>(&self, f: F) -> &[T] {
        match self.cold.as_ref() {
            Some(c) => f(c),
            None    => &[],
        }
    }

    #[inline] pub fn own_fields(&self)             -> &[FieldSlot]                              { self.cold_slice(|c| &c.own_fields) }
    #[inline] pub(crate) fn own_methods(&self)            -> &[Box<str>]                               { self.cold_slice(|c| &c.own_methods) }
    #[inline] pub(crate) fn own_static_flags(&self)       -> &[bool]                                   { self.cold_slice(|c| &c.own_static_flags) }
    #[inline] pub(crate) fn own_iface_slots(&self)        -> &[(Box<str>, Box<str>)]                   { self.cold_slice(|c| &c.own_iface_slots) }
    #[inline] pub fn type_params(&self)            -> &[String]                                 { self.cold_slice(|c| &c.type_params) }
    #[inline] pub fn type_args(&self)              -> &[String]                                 { self.cold_slice(|c| c.type_args.as_slice()) }
    /// The instantiation's interned type-arguments (empty handle for non-generic / open).
    #[inline] pub fn type_args_handle(&self) -> crate::object::TypeArgs { self.cold.as_ref().map_or_else(crate::object::TypeArgs::empty, |c| c.type_args) }
    #[inline] pub fn type_param_constraints(&self) -> &[crate::zpkg::ir::ConstraintBundle]      { self.cold_slice(|c| &c.type_param_constraints) }
    /// C3 add-attribute-reflection: user attributes applied to this class.
    #[inline] pub fn custom_attributes(&self)      -> &[crate::zpkg::ir::AttributeRef]          { self.cold_slice(|c| &c.custom_attributes) }
    /// add-static-constructors：本类静态构造器的发射函数名；`None` = 没有静态构造器。
    /// 屏障用它短路——没有 cctor 的类型（绝大多数）只付一次 `Option` 判断。
    #[inline] pub fn cctor_func(&self) -> Option<&str> { self.cold.as_ref().and_then(|c| c.cctor_func.as_deref()) }

    /// Instantiate the descriptor in a new VM. Only types with a cctor have
    /// an initialization generation that execution can change.
    pub(crate) fn for_new_vm(self: &Arc<Self>) -> Arc<Self> {
        if self.cctor_func().is_none() {
            return Arc::clone(self);
        }
        let mut local = (**self).clone();
        local.cold_mut().init_gen = Default::default();
        Arc::new(local)
    }

    /// unify-static-init-into-cctor（7.3）：本类型的初始化器是否**已确知跑完**。
    /// `true` ⇒ 屏障可直接放行（两次 relaxed load，无锁无查表）。
    /// `false` ⇒ 「不确定」，走慢路复核 —— 不代表没跑过。
    #[inline]
    pub(crate) fn init_done_in(&self, gen: u32) -> bool {
        self.cold.as_ref()
            .is_some_and(|c| c.init_gen.load(std::sync::atomic::Ordering::Relaxed) == gen)
    }
    /// 慢路确认 `Done` 之后打上快路标记。**只单调 0→1**；失败的类型永不置位。
    #[inline]
    pub(crate) fn mark_init_done(&self, gen: u32) {
        if let Some(c) = self.cold.as_ref() {
            c.init_gen.store(gen, std::sync::atomic::Ordering::Relaxed);
        }
    }
    /// fix-silent-symbol-resolution：见 [`TypeDescCold::base_unmerged`]。`false` = 继承视图
    /// 完整（没有基类，或基类已并入）。冷区不在（绝大多数类型）时恒 `false`。
    #[inline] pub(crate) fn base_unmerged(&self) -> bool { self.cold.as_ref().is_some_and(|c| c.base_unmerged) }
    #[inline]
    pub(crate) fn inherited_generic_zeros(&self) -> Option<&[(usize, u8)]> {
        self.cold.as_ref()?.inherited_generic_zeros.as_deref()
    }
    /// add-reflection-static-fields: the class's static fields (reflection only).
    #[inline] pub fn static_fields(&self)          -> &[crate::zpkg::ir::FieldDesc]             { self.cold_slice(|c| &c.static_fields) }
    /// add-interface-member-reflection: the interface's declared method signatures.
    #[inline] pub fn iface_methods(&self)          -> &[crate::zpkg::ir::IfaceMethodSig]        { self.cold_slice(|c| &c.iface_methods) }
    /// add-field-attribute-reflection: per-field attr refs (field name → refs).
    #[inline] pub fn field_attributes(&self)       -> &[(Box<str>, Box<[crate::zpkg::ir::AttributeRef]>)] { self.cold_slice(|c| &c.field_attributes) }
    /// add-reflection-get-interfaces: the class's directly-declared interfaces.
    #[inline] pub fn interfaces(&self)             -> &[Box<str>]                               { self.cold_slice(|c| &c.interfaces) }
    pub(crate) fn has_bound_ancestry_metadata(&self) -> bool {
        self.custom_attributes().iter()
            .any(|attr| matches!(attr.type_name.as_str(), "$InterfaceTemplate" | "$ReflectionBase"))
    }

    pub(crate) fn base_type_template(&self) -> Option<&str> {
        self.custom_attributes().iter().find(|attr| attr.type_name == "$ReflectionBase")
            .map(|attr| attr.factory_func.as_str())
    }

    /// Resolve a generic base name without using the erased layout name as its identity.
    pub(crate) fn projected_base_name(&self, arguments: &[String]) -> Option<String> {
        use crate::zpkg::index::{type_names, type_param_markers};
        let params = self.type_params();
        if params.is_empty() || arguments.len() != params.len()
            || arguments.iter().any(|arg| type_param_markers::has_markers(arg))
        {
            return None;
        }
        self.base_type_template().map(|template| type_names::substitute(template, params, arguments))
    }

    /// Complete interface closure when the descriptor carries sufficient information.
    pub(crate) fn bound_interfaces<'a>(
        &'a self, arguments: &'a [String],
    ) -> Option<impl Iterator<Item = std::borrow::Cow<'a, str>>> {
        use crate::zpkg::index::type_param_markers::{Marker, has_markers, substitute};
        let bound = !arguments.is_empty() && arguments.len() == self.type_params().len()
            && !arguments.iter().any(|arg| has_markers(arg));
        let mut names = self.custom_attributes().iter().filter_map(move |attr| {
            let name = attr.factory_func.as_str();
            match attr.type_name.as_str() {
                "$ClosedInterface" => Some(std::borrow::Cow::Borrowed(name)),
                "$InterfaceTemplate" if bound => Some(std::borrow::Cow::Owned(substitute(name, |marker| {
                    match marker {
                        Marker::Class { index, owner } if owner == Self::erased_definition_name(&self.name).unwrap_or(&self.name) =>
                            arguments.get(index).cloned(),
                        _ => None,
                    }
                }))),
                _ => None,
            }
        }).peekable();
        names.peek()?;
        Some(names)
    }

    /// add-enum-type-metadata: enum member (name, value) pairs (reflection only).
    #[inline] pub fn enum_members(&self)           -> &[(String, i64)]                          { self.cold_slice(|c| &c.enum_members) }
    /// make-enum-distinct-type 1.5: the declared member name for `raw` — C#
    /// `Enum.ToString()`. `None` if this type is not an enum, so callers can use it
    /// as the enum test too. An undefined value (out-of-range cast) renders as the
    /// number, same as C#.
    ///
    /// Lives on `TypeDesc`, not `ScriptObject`, so the hot callers reach it straight
    /// through `ArrRef::type_desc()`.
    pub(crate) fn enum_member_name(&self, raw: i64) -> Option<String> {
        if self.class_flags & crate::zpkg::ir::CLASS_FLAG_ENUM == 0 {
            return None;
        }
        Some(
            self.enum_members()
                .iter()
                .find(|(_, v)| *v == raw)
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| raw.to_string()),
        )
    }
    /// add-struct-value-semantics: the value-struct byte + reference layout, if
    /// this is a struct with a delivered TYPE-section struct block. Cloned `Arc`
    /// (cheap) so `StructAlloc` can share one layout across all blobs of the type.
    #[inline] pub fn struct_layout(&self) -> Option<std::sync::Arc<StructTypeLayout>> {
        self.cold.as_ref().and_then(|c| c.struct_layout.clone())
    }
    /// The same layout **borrowed** — no `Arc` clone (GC walks of boxed structs).
    #[inline] pub(crate) fn struct_layout_ref(&self) -> Option<&StructTypeLayout> {
        self.cold.as_ref().and_then(|c| c.struct_layout.as_deref())
    }
    #[inline] pub(crate) fn struct_layout_arc_ref(&self) -> Option<&std::sync::Arc<StructTypeLayout>> {
        self.cold.as_ref().and_then(|c| c.struct_layout.as_ref())
    }
    /// add-struct-heap-inline (P3b, D1-a): the composed inline-struct layout of this
    /// class's instances (object-relative byte size + reference bitmap). `None`
    /// unless the class declares inline struct fields. Cloned `Arc` (cheap).
    #[inline] pub fn inline_layout(&self) -> Option<std::sync::Arc<StructTypeLayout>> {
        self.cold.as_ref().and_then(|c| c.inline_layout.clone())
    }
    /// unify-object-byte-layout (PR-2): the composed runtime object byte layout of
    /// this reference class's instances (`base.composed ++ own`, own at
    /// `align_up(base.size, 8)`). `None` for value/interface/enum/delegate types and
    /// modules predating the zbc 1.34 object block. Cloned `Arc` (cheap). **Dormant
    /// in task 2.0** — not yet consumed for field storage.
    #[inline] pub fn composed_object_layout(&self) -> Option<std::sync::Arc<ObjectLayout>> {
        self.cold.as_ref().and_then(|c| c.composed_object_layout.clone())
    }
    /// The same layout **borrowed** — no `Arc` clone. For callers that only read it and do
    /// not outlive the `TypeDesc`, which is every GC-side caller: the sweep runs this per
    /// dead object, and an atomic pair per object is not free at that rate.
    #[inline] pub(crate) fn composed_object_layout_ref(&self) -> Option<&ObjectLayout> {
        self.cold.as_ref().and_then(|c| c.composed_object_layout.as_deref())
    }
    /// Byte length of a fresh instance's field area (the cells behind the object header) — every
    /// field cell, references included (object model R3: no reference side table). Single sizing
    /// site for every object construction (`OwnedObject::of_type`, `Heap::alloc_instance`).
    ///
    /// - **Boxed value struct** (`is_struct`): the payload IS the struct blob — the struct
    ///   layout's `size` (reference leaves are 8 B words inside it).
    /// - **Normal reference class**: the composed object layout's `bytes_len()` (the compiler's
    ///   `size` plus one payload word per type-parameter cell).
    /// - **No layout** (synthetic / Rust-constructed / fallback): the synthesized layout's
    ///   `bytes_len()`; `0` for a field-less type.
    #[inline]
    pub(crate) fn object_bytes_len(&self) -> usize {
        if self.is_struct() {
            return self.struct_layout_ref().map_or(0, |sl| sl.size);
        }
        if let Some(col) = self.composed_object_layout_ref() {
            return col.bytes_len();
        }
        if self.fields.is_empty() { return 0; }
        synthesize_object_layout(&self.fields).bytes_len()
    }

    /// add-struct-value-semantics: whether this type is a value struct (Type.IsValueType).
    /// Language base type used for type tests and reflection. Value shapes do not
    /// use inherited fields or vtables for their storage.
    pub(crate) fn nominal_base_name(&self) -> Option<&str> {
        use crate::zpkg::index::{STD_ENUM, STD_VALUE_TYPE};
        if self.is_enum() {
            return Some(STD_ENUM);
        }
        if self.is_struct() {
            return Some(STD_VALUE_TYPE);
        }
        self.base_name.as_deref()
    }

    /// Same nominal type as `other`. Resolved ids decide; a descriptor without an id
    /// (a transient fallback) still compares by name.
    #[inline]
    pub(crate) fn same_type(&self, other: &TypeDesc) -> bool {
        if self.id.is_resolved() && other.id.is_resolved() { self.id == other.id } else { self.name == other.name }
    }

    #[inline] pub(crate) fn is_struct(&self)             -> bool { self.class_flags & crate::zpkg::ir::CLASS_FLAG_STRUCT != 0 }
    /// A delivered zero-width layout whose instance fields are themselves zero-width structs.
    pub(crate) fn is_zero_payload_struct(&self) -> bool {
        self.is_struct() && self.struct_layout_ref().is_some_and(|layout| {
            layout.size == 0 && layout.ref_offsets.is_empty()
                && layout.fields.len() == self.fields.len()
                && layout.fields.iter().all(|field| field.kind == 3 && field.size == 0)
                // Public union declarations carry cases, not instance fields. Their
                // storage belongs to a separate descriptor, never a zero-width slot.
                && !self.is_union()
        })
    }

    /// Whether this type was declared as a `union` (`Type.IsUnion`).
    #[inline]
    pub(crate) fn is_union(&self) -> bool {
        self.custom_attributes().iter().any(|attr| attr.type_name == "$UnionCases")
    }

    /// add-enum-type-metadata: whether this type is an enum (Type.IsEnum).
    #[inline] pub(crate) fn is_enum(&self)                -> bool { self.class_flags & crate::zpkg::ir::CLASS_FLAG_ENUM != 0 }
    #[inline] pub(crate) fn is_delegate(&self)            -> bool { self.class_flags & crate::zpkg::ir::CLASS_FLAG_DELEGATE != 0 }

    /// Lazy-init the cold side-table for mutation.
    #[inline]
    pub fn cold_mut(&mut self) -> &mut TypeDescCold {
        self.cold.get_or_insert_with(|| Box::new(TypeDescCold::default()))
    }

    /// The type's declared constructor keys, independent of how its package was loaded.
    pub(crate) fn own_constructors(&self) -> &[Box<str>] {
        self.cold.as_ref().map_or(&[], |cold| &cold.own_constructors)
    }

    /// A class's **constructor member name**: its simple name in source spelling, which is
    /// what constructors are named (`Demo.Outer+Inner` → `Inner`). Strips the namespace
    /// (`.`), the declaring type of a nested type (`+`) and a constructed generic's type
    /// args (`Demo.Box<P2>` → `Box`, since the ctor key carries none).
    ///
    /// fix-nested-ctor-key: the ONE spelling of "what is this class's ctor called", after
    /// four sites each derived it themselves as `rsplit('.')` — which leaves a nested type's
    /// declaring-type prefix attached, so every key built from it missed. Symptoms:
    /// `GetConstructors()` on a nested type returned 0 (`ConstructorInfo.Invoke` /
    /// `Activator.CreateInstance` could not run its ctor), its ctors instead surfaced from
    /// `GetMethods()`, and `where T : new()` answered "yes" for the wrong reason.
    #[inline]
    pub(crate) fn ctor_member_name(class_name: &str) -> &str {
        let base = class_name.split('<').next().unwrap_or(class_name);
        base.rsplit(['.', '+']).next().unwrap_or(base)
    }

    /// True iff `member` names a **constructor** of `class_name`. `member` is the part of a
    /// function key after `"<ClassFQN>."`, so it may carry the `$N$types` overload-mangle
    /// suffix that the 2nd..Nth ctor gets — which is why this is a prefix test and not the
    /// exact equality the loader used to do (that let every ctor overload through as a
    /// method).
    #[inline]
    pub(crate) fn is_ctor_member(class_name: &str, member: &str) -> bool {
        member.split('$').next() == Some(Self::ctor_member_name(class_name))
    }

    /// review.md E5.5 : derive the simple method name (vtable
    /// slot key) from a qualified function name in `own_methods`. Strips
    /// the owning class's `"<ClassName>."` prefix, then the arity suffix
    /// `"$N"` (so `Foo.Bar.Method$2` → `Method`).
    ///
    /// An instantiation's own methods may also live under its **erased definition**
    /// (`Demo.Box.Get` for `Demo.Box<int>`, see [`TypeDesc::erased_definition_name`]);
    /// that prefix is stripped the same way.
    ///
    /// Returns the input unchanged when neither prefix matches — a defensive fallback
    /// that should never fire in practice because `build_type_registry` only inserts
    /// entries with a matching prefix.
    #[inline]
    pub fn derive_simple_method_name<'a>(class_name: &str, fq: &'a str) -> &'a str {
        if let Some(m) = Self::member_after(class_name, fq) {
            return m;
        }
        Self::erased_definition_name(class_name)
            .and_then(|def| Self::member_after(def, fq))
            .unwrap_or(fq)
    }

    /// The generic **definition** a constructed instantiation's members are emitted under:
    /// `Demo.Box<int>` → `Demo.Box`, `Demo.GBox$1<int>` → `Demo.GBox$1` (arity-keyed when a
    /// same-named non-generic class coexists). `None` for a non-instantiated name.
    ///
    /// Identity is per instantiation, code is shared: the compiler re-emits members under
    /// the instantiated name only when the instantiation's layout differs from the
    /// definition's; every other member exists solely under this erased spelling. Same
    /// split as `type_args_from_name` (everything from the first `<` is the argument list).
    #[inline]
    pub(crate) fn erased_definition_name(class_name: &str) -> Option<&str> {
        if !class_name.ends_with('>') { return None; }
        class_name.find('<').map(|lt| &class_name[..lt])
    }

    /// `fq` minus the `"<class_name>."` prefix, or `None` when `fq` is not a member of it.
    #[inline]
    fn member_after<'a>(class_name: &str, fq: &'a str) -> Option<&'a str> {
        let dot = class_name.len();
        if fq.len() <= dot + 1
            || !fq.is_char_boundary(dot)
            || !fq.as_bytes().get(dot).is_some_and(|&b| b == b'.')
            || &fq[..dot] != class_name
        {
            return None;
        }
        let after_prefix = &fq[dot + 1..];
        // stabilize-instance-dispatch-keys (H4): return the FULL method key (do NOT strip
        // `$…`). Under primary/non-primary keying one class can have `F` (primary, bare =
        // canonical slot) + `F$1$string` + `F$2$i32$i32` (non-primary, full keys). Stripping
        // to the simple name "F" collapsed all three onto one method-table/vtable slot →
        // last-wins → a resolved call `o.F(5)` mis-dispatched to whichever sibling won the
        // "F" slot (observed: F(int) call → F(string) body). Keeping the full key gives each
        // overload its own slot; the bare primary keeps "F" for polymorphic/canonical
        // dispatch, and base/derived overrides align by identical full key.
        Some(after_prefix)
    }
}

// ── NativeData — native backing for built-in class types ────────────────────
//
// Analogous to CoreCLR's inline data in String/Array objects.
// Provides a native backing store for classes that wrap VM primitives.
