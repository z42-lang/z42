//! 泛型实例类型实参的**驻留句柄**（与 [`crate::object::ElemType`] 同一套路）。
//!
//! 每个带实参的泛型实例都要记住构造时的类型实参（`default(T)`、`GetType().GetGenericArguments()`、
//! `__class_type_arg`、型参字段的零值都读它）。此前是每个对象一个 `ObjExtras` 盒子装
//! `Box<[String]>`：闭合 `Box<int>` 一个对象就多三次 malloc（盒子、切片、`"int"`），约 55 B。
//! 而实参列表是**有限集**（已加载代码里 `ObjNew` 指令带的实参、实例化描述符名字里解析出的实参，
//! 外加少量反射构造的实例化），于是进程级驻留一次、永不释放：
//!
//! - [`TypeArgs`] = 指向驻留条目的 **8 B 细指针**，`Copy`，同内容恒同址；
//! - 条目持有 `Box<[String]>`，[`TypeArgs::as_slice`] 给出 `&'static [String]`，
//!   所有读者照旧拿 `&[String]`，可见行为逐字不变；
//! - 驻留在 VM 函数站点侧表首次建立或类型注册时完成；IR 只保存名称，
//!   建对象的热路径只拷一个指针，不查表、不哈希。
//!
//! 进程级而非 VM 级：包按需惰性加载、多个 VM 可以并存，句柄要在它们之间共享（同 `ElemType`）。
//! 擦除代码里的 `new Node<T>()` 实参是字面 `"T"`，也照样驻留成一个条目，所有这类实例共用它。

use std::cell::Cell;
use std::sync::{Arc, OnceLock, RwLock};

use rustc_hash::FxHashMap;

use crate::object::ElemKind;
use crate::zpkg::index::type_param_markers::{self, Marker};

/// Pre-parsed forwarding step for one element of an open [`TypeArgs`] entry.
#[derive(Debug)]
pub(crate) enum MtaForwardStep {
    /// Element without any `$mta:` / `$cta:` markers.
    Literal(Arc<str>),
    /// Element is a whole method-level marker `$mta:index`.
    Method { index: usize, raw: Arc<str> },
    /// Element is a whole class-level marker `$cta:index@owner` (`owner` already erased).
    Class {
        index: usize,
        owner: Box<str>,
        raw: Arc<str>,
    },
    /// Composite type spelling containing embedded markers (e.g. `Std.Collections.List<$mta:0>`).
    Template(Box<str>),
}

/// Structural classification of an interned [`TypeArgs`] entry for zero-allocation `mta` forwarding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MtaForwardShape {
    /// No `$mta:` / `$cta:` markers anywhere (`open == false`).
    Closed,
    /// Prefix identity `[$mta:0, ..., $mta:(k-1)]`: can borrow `&caller_mta[..k]` directly.
    IdentityMethod(usize),
    /// Contiguous receiver slice `[$cta:start@O, ..., $cta:(start+len-1)@O]` for one erased owner `O`.
    DirectClass { start: usize, len: usize },
    /// General combination of markers, literals, or composite templates.
    General,
}

fn build_forward_plan(
    arc_args: &[Arc<str>],
    open: bool,
) -> (MtaForwardShape, Option<Box<[MtaForwardStep]>>) {
    if !open {
        return (MtaForwardShape::Closed, None);
    }
    let steps: Vec<MtaForwardStep> = arc_args
        .iter()
        .map(|arg| {
            if !type_param_markers::has_markers(arg) {
                return MtaForwardStep::Literal(Arc::clone(arg));
            }
            if let Some((marker, parsed_len)) = type_param_markers::parse_marker(arg) {
                if parsed_len == arg.len() {
                    return match marker {
                        Marker::Method(index) => MtaForwardStep::Method {
                            index,
                            raw: Arc::clone(arg),
                        },
                        Marker::Class { index, owner } => MtaForwardStep::Class {
                            index,
                            owner: crate::zpkg::index::type_names::erased(owner).into(),
                            raw: Arc::clone(arg),
                        },
                    };
                }
            }
            MtaForwardStep::Template(arg.as_ref().into())
        })
        .collect();

    let is_identity_method = !steps.is_empty()
        && steps
            .iter()
            .enumerate()
            .all(|(i, s)| matches!(s, MtaForwardStep::Method { index, .. } if *index == i));
    if is_identity_method {
        return (
            MtaForwardShape::IdentityMethod(steps.len()),
            Some(steps.into_boxed_slice()),
        );
    }

    if let Some(MtaForwardStep::Class {
        index: start,
        owner: first_owner,
        ..
    }) = steps.first()
    {
        let start = *start;
        let same_contig = steps.iter().enumerate().all(|(off, s)| {
            matches!(
                s,
                MtaForwardStep::Class { index, owner, .. }
                    if *index == start + off && owner == first_owner
            )
        });
        if same_contig {
            return (
                MtaForwardShape::DirectClass {
                    start,
                    len: steps.len(),
                },
                Some(steps.into_boxed_slice()),
            );
        }
    }

    (MtaForwardShape::General, Some(steps.into_boxed_slice()))
}

/// 一个驻留条目（进程生命期，泄漏）。对齐 ≥ 8，`ScriptObject` 的元信息字借它的低位做标签。
#[derive(Debug)]
pub struct TypeArgsInfo {
    args: Box<[String]>,
    /// Canonical interned `Arc<str>` representation shared by lowered `IrCallSite` / `IrVCallSite`
    /// and zero-allocation `bind_forwarded_mta` / `vcall_mta_frame` slices.
    arc_args: Box<[Arc<str>]>,
    /// M13: 每个实参名按 [`ElemKind::of_type_param`] 折好的打包种类（基元宽度或 `Mixed`），
    /// 驻留时算一次——`new T[n]` 的分配点读它，不重复字符串 match。
    kinds: Box<[ElemKind]>,
    /// 实参里有没有型参标记（`$mta:N` / `$cta:N@Owner`，见 `zpkg::index::type_param_markers`）——
    /// 共享泛型体里 `new List<T>()` 的站点实参。驻留时判一次，建对象的热路径只读这一位。
    open: bool,
    /// 进程内唯一的条目编号（`empty()` 为 0），给以实参为键的缓存用，不拿地址做键。
    id: u32,
    /// 每个实参都是具体类型：没有型参标记，也没有未绑定的形参（`new List<T>()` 记下的字面
    /// `"T"`）。这样的实参列表不随后续登记而变，答案是稳定事实，可以按 id 记忆。
    concrete: bool,
    forward_shape: MtaForwardShape,
    forward_plan: Option<Box<[MtaForwardStep]>>,
}

fn next_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// 驻留的类型实参列表：8 B 细指针，`Copy`。`Deref<Target = [String]>`，所以既有的
/// `.is_empty()` / `.iter()` / `.get(i)` / `&ta[..]` 用法照旧。驻留保证同内容同址，
/// 相等直接比指针。
#[derive(Clone, Copy)]
pub struct TypeArgs(&'static TypeArgsInfo);

enum TypeArgsBucket {
    One(TypeArgs),
    Many(Vec<TypeArgs>),
}

impl TypeArgsBucket {
    #[inline]
    fn find<S: AsRef<str>>(&self, args: &[S]) -> Option<TypeArgs> {
        let eq = |t: &TypeArgs| {
            let slice = t.as_slice();
            slice.len() == args.len() && slice.iter().zip(args).all(|(a, b)| a == b.as_ref())
        };
        match self {
            Self::One(t) => eq(t).then_some(*t),
            Self::Many(list) => list.iter().copied().find(eq),
        }
    }

    fn push(&mut self, entry: TypeArgs) {
        match self {
            Self::One(prev) => *self = Self::Many(vec![*prev, entry]),
            Self::Many(list) => list.push(entry),
        }
    }
}

#[inline]
fn hash_strs<S: AsRef<str>>(args: &[S]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    args.len().hash(&mut h);
    for s in args {
        s.as_ref().hash(&mut h);
    }
    h.finish()
}

fn table() -> &'static RwLock<FxHashMap<u64, TypeArgsBucket>> {
    static T: OnceLock<RwLock<FxHashMap<u64, TypeArgsBucket>>> = OnceLock::new();
    T.get_or_init(|| RwLock::new(FxHashMap::default()))
}

fn open_by_ptr() -> &'static parking_lot::RwLock<FxHashMap<usize, TypeArgs>> {
    static M: OnceLock<parking_lot::RwLock<FxHashMap<usize, TypeArgs>>> = OnceLock::new();
    M.get_or_init(|| parking_lot::RwLock::new(FxHashMap::default()))
}

const OPEN_MTA_FRONT_SLOTS: usize = 32;

thread_local! {
    static OPEN_MTA_FRONT: [Cell<Option<(usize, TypeArgs)>>; OPEN_MTA_FRONT_SLOTS] =
        const { [const { Cell::new(None) }; OPEN_MTA_FRONT_SLOTS] };
}

#[inline]
fn open_mta_slot(addr: usize) -> usize {
    (((addr >> 4) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 59) as usize
        & (OPEN_MTA_FRONT_SLOTS - 1)
}

impl TypeArgs {
    /// 驻留任意 `&[impl AsRef<str>]`（如 `&[Arc<str>]`）；命中只做一次哈希与切片比对，零堆分配。
    pub fn intern_strs<S: AsRef<str>>(args: &[S]) -> Self {
        if args.is_empty() {
            return Self::empty();
        }
        let hash = hash_strs(args);
        if let Some(t) = table()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&hash)
            .and_then(|b| b.find(args))
        {
            return t;
        }
        let mut w = table().write().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = w.get(&hash).and_then(|b| b.find(args)) {
            return t;
        }
        let owned: Box<[String]> = args.iter().map(|s| s.as_ref().to_owned()).collect();
        let arc_args: Box<[Arc<str>]> = owned
            .iter()
            .map(|s| crate::zpkg::index::intern_symbol(s))
            .collect();
        let kinds = owned.iter().map(|n| ElemKind::of_type_param(n)).collect();
        let open = owned.iter().any(|n| type_param_markers::has_markers(n));
        let concrete = owned.iter().all(|n| type_param_markers::is_concrete(n));
        let (forward_shape, forward_plan) = build_forward_plan(&arc_args, open);
        let info: &'static TypeArgsInfo = Box::leak(Box::new(TypeArgsInfo {
            args: owned,
            arc_args,
            kinds,
            open,
            id: next_id(),
            concrete,
            forward_shape,
            forward_plan,
        }));
        let t = TypeArgs(info);
        if open {
            open_by_ptr()
                .write()
                .insert(info.arc_args.as_ptr() as usize, t);
        }
        w.entry(hash)
            .and_modify(|b| b.push(t))
            .or_insert(TypeArgsBucket::One(t));
        t
    }

    /// 驻留 `args`，返回其句柄（同内容恒同址）。命中只拿读锁；首见才分配并泄漏一个条目。
    /// 空列表走 [`Self::empty`]，不碰表。
    #[inline]
    pub fn intern(args: &[String]) -> Self {
        Self::intern_strs(args)
    }

    /// 空实参列表（非泛型 / 未实例化）。
    pub fn empty() -> Self {
        static E: OnceLock<TypeArgs> = OnceLock::new();
        *E.get_or_init(|| {
            TypeArgs(Box::leak(Box::new(TypeArgsInfo {
                args: Box::new([]),
                arc_args: Box::new([]),
                kinds: Box::new([]),
                open: false,
                id: 0,
                concrete: true,
                forward_shape: MtaForwardShape::Closed,
                forward_plan: None,
            })))
        })
    }

    /// 本条目的进程内唯一编号（[`Self::empty`] 为 0）：同内容同号，给以实参为键的缓存用。
    #[inline]
    pub fn id(self) -> u32 {
        self.0.id
    }

    /// 每个实参都是具体类型（没有型参标记，也没有未绑定的形参）。见 [`TypeArgsInfo::concrete`]。
    #[inline]
    pub fn is_concrete(self) -> bool {
        self.0.concrete
    }

    #[inline]
    pub fn as_slice(self) -> &'static [String] {
        &self.0.args
    }

    /// Canonical `'static` slice of interned `Arc<str>` arguments for zero-allocation `mta` spans.
    #[inline]
    pub fn as_arc_slice(self) -> &'static [Arc<str>] {
        &self.0.arc_args
    }

    #[inline]
    pub(crate) fn forward_shape(self) -> MtaForwardShape {
        self.0.forward_shape
    }

    #[inline]
    pub(crate) fn forward_plan(self) -> Option<&'static [MtaForwardStep]> {
        self.0.forward_plan.as_deref()
    }

    /// Lock-free TLS lookup of an open [`TypeArgs`] entry by its `as_arc_slice()` data pointer.
    #[inline]
    pub(crate) fn lookup_open_tls(ptr: *const Arc<str>, len: usize) -> Option<Self> {
        if ptr.is_null() || len == 0 {
            return None;
        }
        let addr = ptr as usize;
        let slot = open_mta_slot(addr);
        OPEN_MTA_FRONT.with(|s| {
            s[slot]
                .get()
                .and_then(|(cached, ta)| (cached == addr && ta.0.arc_args.len() == len).then_some(ta))
        })
    }

    /// Fallback map lookup populating [`Self::lookup_open_tls`] on first sight of an open site.
    pub(crate) fn lookup_open_slow(ptr: *const Arc<str>, len: usize) -> Option<Self> {
        if ptr.is_null() || len == 0 {
            return None;
        }
        let addr = ptr as usize;
        let hit = open_by_ptr()
            .read()
            .get(&addr)
            .copied()
            .filter(|ta| ta.0.arc_args.len() == len)?;
        let slot = open_mta_slot(addr);
        OPEN_MTA_FRONT.with(|s| s[slot].set(Some((addr, hit))));
        Some(hit)
    }

    /// 第 `i` 个实参的打包种类（M13;越界 → `Mixed`）。驻留时算好,分配点一次数组读。
    #[inline]
    pub(crate) fn elem_kind(self, i: usize) -> ElemKind {
        self.0.kinds.get(i).copied().unwrap_or(ElemKind::Mixed)
    }

    /// 是否含型参标记（站点实参要按运行期型参代换，见 `exec::call::type_param_env`）。
    #[inline]
    pub fn has_markers(self) -> bool {
        self.0.open
    }

    /// JIT 把句柄当一个指针常量烤进代码；helper 用 [`Self::from_raw`] 还原。
    #[inline]
    pub fn as_raw(self) -> *const TypeArgsInfo {
        self.0
    }

    /// # Safety
    /// `p` 必须来自 [`Self::as_raw`]（驻留条目泄漏、永不释放）。
    #[inline]
    pub unsafe fn from_raw(p: *const TypeArgsInfo) -> Self {
        // SAFETY: caller contract — `p` came from `as_raw` on a leaked `'static` entry.
        TypeArgs(unsafe { &*p })
    }
}

impl Default for TypeArgs {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl std::ops::Deref for TypeArgs {
    type Target = [String];
    #[inline]
    fn deref(&self) -> &[String] {
        &self.0.args
    }
}

impl PartialEq for TypeArgs {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        // 驻留 ⇒ 同内容同址；`empty()` 不进表，但空列表之间按内容也相等。
        std::ptr::eq(self.0, other.0) || (self.0.args.is_empty() && other.0.args.is_empty())
    }
}
impl Eq for TypeArgs {}

impl std::fmt::Debug for TypeArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_slice(), f)
    }
}

#[cfg(test)]
#[path = "type_args_tests.rs"]
mod type_args_tests;
