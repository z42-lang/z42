//! Load-time token resolution for the introduce-method-token spec
//! (Phase 1). Walks every IR instruction in a freshly built
//! `Module` and pre-fills per-function `ResolvedTokens` so the dispatch
//! hot path can index `Vec<Function>` / `Vec<Value>` directly without
//! per-call hashing.
//!
//! Only **load-time-knowable** references are resolved here:
//!
//!   • `Call.func`            → `FnId` (every callee already registered in the
//!                              VM's `FuncTable`; the rest filled on first dispatch)
//!   • `Builtin.name`         → `BuiltinId` (closed set — panic on miss)
//!   • `LoadFn` / `MkClos`    → `FnId` of the target (P1-2 PR 8; same rule as `Call`)
//!   • `ObjNew` class + ctor  → `ObjNewSite` (class descriptor + ctor `FnId`; whatever is
//!                              already registered, the rest filled on first dispatch)
//!   • `StaticGet/Set.field`  → `StaticFieldId` (lazy global ID via
//!                              `StaticFields::resolve`)
//!
//! **Receiver-type-dependent** references (`VCall.method`, `FieldGet/Set
//! .field_name`) are *not* resolved here. They use per-site monomorphic
//! inline caches (`VCallIc` / `FieldIc`) populated on first dispatch.
//!
//! Population timing: called from `vm::assembly::resolve_tokens` after `merge_modules` /
//! `build_type_registry` are done (so all intra-module lookups succeed)
//! and before any dispatch happens (so hot paths see fully-populated
//! `ResolvedTokens`).
//!
//! Resolution consumes only the minimal view in [`ResolveServices`]; the VM
//! composition layer supplies the implementation and owns the load
//! orchestration (`settle_type_loads`), so this module neither receives a
//! `VmContext` nor drives the loader itself.

use crate::object::tokens::UNRESOLVED;
use crate::metadata::Function;
use std::sync::atomic::{AtomicU32, AtomicU64};

/// Per-function lazy-init cache populated by `resolve_module`. Stored on
/// `Function.resolved: OnceLock<ResolvedTokens>`.
///
/// Layout: each token-kind has its own `Vec` indexed by **per-kind site
/// index** (Call sites are numbered 0..N independently of Builtin sites).
/// `site_index[block_idx][instr_idx]` maps a (block, instruction) location
/// to the appropriate site index for that kind.
#[derive(Debug, Default)]
pub struct ResolvedTokens {
    /// `Call` sites: the callee's `FnId` (P1-2), or `UNRESOLVED` until the first
    /// dispatch binds it. When the function runs against the VM's entry module
    /// (`FuncTable::is_entry` — every production run) the token is an id in
    /// `VmCore.funcs`: entry functions are `0..n` (= their `Module.functions`
    /// index), callees in lazily loaded packages the ids after that. Against
    /// any other module (unit tests with a bare `VmContext::new()`), only that
    /// module's own indices are ever stored — the interp reads a token as
    /// `module.functions[t]` when `t` is in range, else `funcs.get(t)`, and the
    /// two readings agree whenever both exist. Filled here by name for every
    /// callee already registered (including calls inside a lazily loaded
    /// package into itself or into any package loaded so far); the rest are
    /// bound on first dispatch (`exec::ops::call::bind_callee`, which both
    /// backends use). The JIT shares the cells: the token is its slot id
    /// (`jit::compile::state`), baked into a compiled call site when already bound and
    /// read from the cell at run time otherwise.
    pub method_tokens: Vec<AtomicU32>,
    /// `Builtin` sites: `BuiltinId` resolved at load (closed set —
    /// panic if a builtin name is unknown).
    pub builtin_tokens: Vec<u32>,
    /// `ObjNew` sites (P1-2 PR 5): the resolved class descriptor and ctor `FnId`, plus the
    /// cache-ctorless-objnew mark — see [`ObjNewSite`]. Used only when the function runs
    /// against the VM's entry module; pre-filled here from what is already registered
    /// (the module's type registry, `FuncTable::id_of`), the rest on first dispatch
    /// (`exec::ops::obj_new`, which both backends use).
    pub obj_new: Vec<ObjNewSite>,
    /// `LoadFn` / `MkClos` sites (P1-2 PR 8, one numbering for both): the target's `FnId` —
    /// the id the created `Value::FuncRef` / closure carries — or `UNRESOLVED` until the first
    /// execution binds it (`exec::ops::call::bind_fn_ref`, which loads the target's package
    /// if needed; both backends use it). Same id space and pre-fill rule as `method_tokens`,
    /// without the arity check (an indirect call is not checked against a signature).
    pub fn_ref_tokens: Vec<AtomicU32>,
    /// `VCall` sites: polymorphic inline cache, `TypeId` → callee `FnId` (same id space
    /// as `method_tokens`; lazily loaded callees included, P1-2 PR 4).
    pub vcall_ic: Vec<VCallIc>,
    /// `FieldGet` / `FieldSet` sites: monomorphic inline cache (TypeId, field slot).
    pub field_ic: Vec<FieldIc>,
    /// `StaticGet` / `StaticSet` sites: cached `StaticFieldId`.
    pub static_field_tokens: Vec<AtomicU32>,
    /// `StructFieldGetPrim` / `StructFieldSetPrim` sites: cached resolved byte offset + space bit.
    pub struct_field_ic: Vec<AtomicU64>,
    /// Per-block starting offsets into [`Self::site_index`].
    pub block_offsets: Box<[u32]>,
    /// Flat per-instruction site index table, indexed via [`Self::site_at`].
    /// Stores the per-kind site index for the instruction at `(block_idx, instr_idx)`,
    /// or `UNRESOLVED` for non-token-bearing instructions.
    pub site_index: Box<[u32]>,
}

impl ResolvedTokens {
    /// Look up the per-kind site index for `(block, instr)`, or `None` if out of bounds.
    #[inline]
    pub fn site_at(&self, block: usize, instr: usize) -> Option<u32> {
        let start = *self.block_offsets.get(block)? as usize;
        let end = self
            .block_offsets
            .get(block + 1)
            .map_or(self.site_index.len(), |&v| v as usize);
        let idx = start.checked_add(instr)?;
        (idx < end).then(|| self.site_index[idx])
    }
}

use crate::metadata::dispatch::ic::{FieldIc, ObjNewSite, VCallIc};

/// The minimal resolution view: exactly the services token resolution
/// consumes, nothing more. The VM composition layer implements it
/// (`vm::VmResolveServices`); resolution facts stay here while load
/// orchestration stays with the caller through [`ResolveServices::settle_type_loads`].
pub trait ResolveServices {
    /// Function identity table (read-only lookups: `is_entry` / `id_of` / `get`).
    fn funcs(&self) -> &crate::metadata::ids::func_table::FuncTable;
    /// Builtin name catalog (read-only `id_of`; closed set).
    fn builtins(&self) -> &crate::metadata::builtin_catalog::BuiltinCatalog;
    /// Static field table; `resolve` lazily allocates the cross-zpkg field id.
    fn statics(&self) -> crate::metadata::statics::StaticFields<'_>;
    /// Whether the type's owning package is already loaded (read-only; never loads).
    fn has_loaded_type(&self, class_fq: &str) -> bool;
    /// Settle pending type loads before the resolved tokens are published, so an
    /// observable prepared function also exposes its types and registered cctor
    /// facts. `owners` are the owners newly discovered by this resolution pass.
    fn settle_type_loads(&self, owners: &[String]);
}

/// Walk every Function in `module` and populate its `resolved`
/// `OnceLock<ResolvedTokens>`. Idempotent: once `OnceLock` is
/// initialised on a function, subsequent calls are no-ops (the
/// `let _ = ...` ignores the duplicate-set error).
///
/// `svc` supplies the minimal resolution view (function/builtin/statics
/// identity plus type-load queries); static field IDs are allocated lazily
/// through `StaticFields::resolve` so cross-zpkg static fields can be
/// encountered in any load order.
pub fn resolve_module(module: &crate::metadata::Module, svc: &dyn ResolveServices) {
    for func in &module.functions {
        resolve_function_tokens(func, module, svc);
    }
}

/// Populate one `Function`'s `ResolvedTokens` against `module` + `svc`.
///
/// Extracted from `resolve_module` (perf-lazy-resolve-tokens) so
/// **lazily-loaded** functions — whose owning zpkg is never passed through
/// `resolve_module` (only the entry module is, in `vm::assembly::resolve_tokens`) — can populate
/// their per-site caches too. Before this, every function in a lazily-loaded
/// package (e.g. all of z42c.semantics / z42c.syntax during a self-compile)
/// ran with `resolved == None`, so its VCall PIC / FieldIc / builtin-id /
/// static-field-id / call-token caches were all dead and every dispatch fell
/// back to string-keyed hashing.
///
/// **Module identity invariant**: `module` MUST be the same `Module` the
/// function will execute against at runtime (always the entry module — lazy
/// callees are invoked with the caller's `module`, which threads down from the
/// entry). `method_tokens` are read against `module` (see the field doc) and `obj_new`
/// is only pre-filled for the entry module; resolving against a *different*
/// module would mint wrong targets. Callees in packages not loaded yet resolve
/// to `UNRESOLVED` here and are bound on first dispatch.
///
/// Idempotent: `OnceLock::set` no-ops if another path (or a concurrent thread)
/// already populated this function.
pub fn resolve_function_tokens(
    func: &Function,
    module: &crate::metadata::Module,
    svc: &dyn ResolveServices,
) {
    {
        // Skip if already populated (idempotent).
        if func.resolved.get().is_some() {
            return;
        }

        // ─── Pass 1: enumerate token-bearing sites ────────────────────────
        // Per-kind site lists. Each entry: the source-string at that site,
        // captured for pass-2 resolution. site_index[block][instr] = the
        // appropriate per-kind site_idx (or UNRESOLVED for non-token instructions).
        let mut method_site_names:   Vec<&str>   = Vec::new();
        // fix-call-arity-skew: parallel to `method_site_names` — the physical argument
        // count each `Call` site passes (receiver + args + sret slot, exactly as emitted).
        let mut method_site_argc:    Vec<usize>  = Vec::new();
        let mut builtin_site_names:  Vec<&str>   = Vec::new();
        // ObjNew sites: (class name, ctor name, physical argc incl. `this`).
        let mut obj_new_sites:       Vec<(&str, &str, usize)> = Vec::new();
        let mut static_site_names:   Vec<&str>   = Vec::new();
        let mut fn_ref_site_names:   Vec<&str>   = Vec::new();
        // One entry per `VCall` site: whether its key is a template.
        let mut vcall_template_sites: Vec<bool> = Vec::new();
        let mut field_site_count:    u32 = 0;
        let mut struct_field_count:  u32 = 0;

        let ir = func.body();
        let total_instrs: usize = ir.blocks.iter().map(|b| b.instructions.len()).sum();
        let mut block_offsets: Vec<u32> = Vec::with_capacity(ir.blocks.len());
        let mut site_index: Vec<u32> = Vec::with_capacity(total_instrs);

        for block in &ir.blocks {
            block_offsets.push(site_index.len() as u32);
            for instr in &block.instructions {
                use crate::zpkg::Instruction;
                let site_idx = match instr {
                    Instruction::Call(insn) => {
                        let s = method_site_names.len() as u32;
                        method_site_names.push(&insn.func);
                        method_site_argc.push(insn.args.len());
                        s
                    }
                    Instruction::Builtin(insn) => {
                        let s = builtin_site_names.len() as u32;
                        builtin_site_names.push(&insn.name);
                        s
                    }
                    Instruction::ObjNew(insn) => {
                        let s = obj_new_sites.len() as u32;
                        obj_new_sites.push((&insn.class_name, &insn.ctor_name, insn.args.len() + 1));
                        s
                    }
                    Instruction::LoadFn(insn) => {
                        let s = fn_ref_site_names.len() as u32;
                        fn_ref_site_names.push(&insn.func);
                        s
                    }
                    Instruction::MkClos(insn) => {
                        let s = fn_ref_site_names.len() as u32;
                        fn_ref_site_names.push(&insn.fn_name);
                        s
                    }
                    // Every call site gets its cell. A caller type argument can select a
                    // different overload on the same receiver TypeId, so a template-key site
                    // never fills the receiver entries of its cell; the cell carries the
                    // site's template memory instead (`VCallIc::template_hit`).
                    Instruction::VCall(insn) => {
                        let s = vcall_template_sites.len() as u32;
                        let template =
                            crate::metadata::dispatch::vcall::iface_slot_method_template(&insn.method).is_some();
                        vcall_template_sites.push(template);
                        s
                    }
                    Instruction::FieldGet(_) | Instruction::FieldSet(_) => {
                        let s = field_site_count;
                        field_site_count += 1;
                        s
                    }
                    Instruction::StaticGet(insn) => {
                        let s = static_site_names.len() as u32;
                        static_site_names.push(&insn.field);
                        s
                    }
                    Instruction::StaticSet(insn) => {
                        let s = static_site_names.len() as u32;
                        static_site_names.push(&insn.field);
                        s
                    }
                    Instruction::StructFieldGetPrim(_) | Instruction::StructFieldSetPrim(_) => {
                        let s = struct_field_count;
                        struct_field_count += 1;
                        s
                    }
                    _ => UNRESOLVED, // non-token-bearing instruction
                };
                site_index.push(site_idx);
            }
        }

        // ─── Pass 2: resolve names → tokens ───────────────────────────────
        // fix-call-arity-skew: a site whose argument count the bound function's signature
        // cannot take is **not** pre-filled. This is the merged-module path — and `z42.core`
        // is eagerly merged into the main module, so this is where a skew against the stdlib
        // (compiled against one version, running another) would otherwise be baked in
        // silently. Leaving it `UNRESOLVED` sends both backends (JIT tier 1 reads these
        // same tokens) to the cold path, which re-resolves and throws there. A load-time
        // pass over every site, once — the per-call hot path is untouched.
        //
        // P1-2: names resolve through the VM's `FuncTable` when `module` is its entry module —
        // entry module first, then every lazily loaded function registered so far (`id_of`, the
        // same precedence as the call path's cold resolve). That is what lets a lazily loaded
        // package's calls into itself start out bound. Same signature check as the call path's
        // first binding (`exec_call::call`): a callee that cannot take this site's argument count
        // stays `UNRESOLVED` so the call path raises there. Lookups only — nothing is loaded here.
        let funcs = svc.funcs();
        let by_fn_id = funcs.is_entry(module);
        let method_tokens: Vec<AtomicU32> = method_site_names.iter().zip(method_site_argc.iter())
            .map(|(name, &argc)| {
                let bound = if by_fn_id {
                    funcs.id_of(name).and_then(|id| Some((id.0, funcs.get(id)?)))
                } else {
                    module.function_row(name).map(|(idx, f)| (idx as u32, f))
                };
                AtomicU32::new(match bound {
                    Some((tok, f)) if crate::metadata::dispatch::functions::call_arity(f).accepts(argc) => tok,
                    _ => UNRESOLVED,
                })
            })
            .collect();

        // P1-2 PR 8: function-reference targets, bound by the same lookup (no arity check;
        // nothing loaded — a target in a package not loaded yet binds on first execution).
        let fn_ref_tokens: Vec<AtomicU32> = fn_ref_site_names.iter()
            .map(|&name| {
                let bound = if by_fn_id {
                    funcs.id_of(name).map(|id| id.0)
                } else {
                    module.function_row(name).map(|(idx, _)| idx as u32)
                };
                AtomicU32::new(bound.unwrap_or(UNRESOLVED))
            })
            .collect();

        let builtin_tokens: Vec<u32> = builtin_site_names.iter()
            .map(|name| {
                // A name not in `BUILTINS` stays `UNRESOLVED` rather than panicking (this
                // can run at JIT compile time, where a panic aborts the VM); the call
                // site then resolves it by name and throws `MissingSymbolException`.
                svc.builtins().id_of(name)
                    .map_or(crate::object::tokens::UNRESOLVED, |b| b.0)
            })
            .collect();

        // P1-2 PR 5: ObjNew sites start out bound to whatever the first dispatch would pick
        // from what is registered now — entry module only (the cache is read only there).
        // Class: the module registry's descriptor unless its inheritance is still unmerged
        // (that one goes through the loader on first use). Ctor: `id_of` (entry first, then
        // lazily loaded) with the same arity check as the first binding. Nothing is loaded.
        let obj_new: Vec<ObjNewSite> = obj_new_sites.iter()
            .map(|&(class_name, ctor_name, argc)| {
                let site = ObjNewSite::default();
                if by_fn_id {
                    if let Some(td) = module.type_registry.get(class_name).filter(|td| !td.base_unmerged()) {
                        let _ = site.class.set(td.clone());
                    }
                    let ctor = funcs.id_of(ctor_name).filter(|&id| funcs.get(id)
                        .is_some_and(|f| crate::metadata::dispatch::functions::call_arity(f).accepts(argc)));
                    if let Some(id) = ctor {
                        site.ctor.store(id.0, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                site
            })
            .collect();
        let vcall_ic: Vec<VCallIc> = vcall_template_sites.into_iter()
            .map(|template| if template { VCallIc::for_template_site() } else { VCallIc::default() })
            .collect();
        let field_ic: Vec<FieldIc> = (0..field_site_count).map(|_| FieldIc::default()).collect();
        let struct_field_ic: Vec<AtomicU64> =
            (0..struct_field_count).map(|_| AtomicU64::new(0)).collect();

        // Static fields: lazy allocate through the VmContext so cross-zpkg
        // ordering doesn't matter. Resolution is "always succeed" — if the
        // name was first seen in this module, this is the allocation site.
        let static_field_tokens: Vec<AtomicU32> = static_site_names.iter()
            .map(|name| AtomicU32::new(if module.private.is_some() { UNRESOLVED } else { svc.statics().resolve(name).0 }))
            .collect();

        // defer-class-initialization (T3): 静态字段引用是「首次主动使用」的一种，
        // 必须触发所属类的初始化。热路径 `static_get_by_id` 无法区分「未初始化」与
        // 「值就是 null」（`Value::Null` 是合法值），故触发点前移到这里——名字在此可得，
        // 且每个名字每模块只走一次。所属类 = 字段 FQN 去掉最后一段。
        // defer-class-initialization (T3): 静态字段引用是「首次主动使用」的一种，
        // 所属包必须先加载（类型才登记得上，cctor 屏障才有东西可查）。
        // 已在 type registry 里的类说明其所属包已加载，无需入队。
        //
        // ⚠️ unify-static-init-into-cctor（7.3）：这里**只负责"加载"，不负责"初始化"**。
        // 初始化时机归访问点的屏障（`static_get` 顶部的 `ensure_owner_type_init` 等），
        // 否则会在函数解析期就跑掉类型初始化器，破坏「首次使用前」语义。
        let mut pending_type_loads: Vec<String> = Vec::new();
        for name in &static_site_names {
            if module.private.is_some() { break; }
            let Some((class_fq, _field)) = name.rsplit_once('.') else { continue };
            if svc.has_loaded_type(class_fq) { continue; }
            pending_type_loads.push(class_fq.to_string());
        }

        let resolved = ResolvedTokens {
            method_tokens,
            builtin_tokens,
            obj_new,
            fn_ref_tokens,
            vcall_ic,
            field_ic,
            static_field_tokens,
            struct_field_ic,
            block_offsets: block_offsets.into_boxed_slice(),
            site_index: site_index.into_boxed_slice(),
        };

        // Publish tokens only after their queued type owners have been resolved.
        // Observing a prepared function must also expose its types and registered
        // cctor facts. Managed initialization still runs at execution barriers.
        // The load request list is handed to the caller-supplied service —
        // resolution states facts, the composition layer owns the loading.
        svc.settle_type_loads(&pending_type_loads);

        // OnceLock idempotent set — Err means already set (race or repeat call).
        let _ = func.resolved.set(resolved);
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
