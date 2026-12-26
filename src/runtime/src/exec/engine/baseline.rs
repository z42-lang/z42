//! Baseline engine contract (`BaselineEngine`, `BaselineTier`) and test holder.

use anyhow::{bail, Result};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use crate::exec::call::{args::CallArgs, outcome::ExecOutcome};
use super::Engine;

/// A continuation always resumes on the baseline engine, including after JIT suspension.
pub(crate) trait BaselineEngine: Engine {
    /// A private plan cache using this same VM's engine services and thread.
    fn private_tier(&self) -> Result<BaselineTier> {
        bail!("baseline backend does not support collectible code")
    }

    #[cfg(feature = "interp")]
    fn resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        current: &crate::object::ObjRef,
        meta: &crate::object::ContinuationInfo,
        incoming: crate::tasks::async_cont::StepInput,
    ) -> Result<ExecOutcome>;

    /// Reclaim prepared baseline bytecode programs for functions promoted to native code
    /// once no active interpreter frame references them. Returns reclaimed program count.
    fn reclaim_plans(&self, _ir_ids: &[u64]) -> usize {
        0
    }
}

/// Engine-agnostic baseline tier client wrapping a pure C ABI [`BaselineEngineApi`]
/// instance (e.g. `z42-interp`). Core holds no interpreter dispatch loop or frame internals.
pub(crate) struct BaselineTier {
    api: z42_abi::component::BaselineEngineApi,
    handle: z42_abi::types::EngineHandle,
    instance: z42_abi::types::InstanceHandle,
    config: z42_abi::component::AbiBaselineConfig,
}

// SAFETY: `BaselineEngineApi` contract requires thread-safe concurrent access on `handle`;
// `EngineRegistry` keeps the component's `code_leases` alive until after `baseline` drops.
unsafe impl Send for BaselineTier {}
unsafe impl Sync for BaselineTier {}

impl Drop for BaselineTier {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy_engine)(self.handle) };
            self.handle = core::ptr::null_mut();
        }
    }
}

impl BaselineTier {
    pub(crate) fn create(
        api: z42_abi::component::BaselineEngineApi,
        instance: z42_abi::types::InstanceHandle,
        config: z42_abi::component::AbiBaselineConfig,
    ) -> Result<Self> {
        let mut handle: z42_abi::types::EngineHandle = core::ptr::null_mut();
        let st = unsafe { (api.create_engine)(instance, &config, &mut handle) };
        if st != z42_abi::component::ComponentStatus::OK || handle.is_null() {
            bail!("baseline engine create_engine failed: status {}", st.0);
        }
        Ok(Self { api, handle, instance, config })
    }
}

struct ActiveModuleGuard<'a> {
    ctx: &'a VmContext,
    prev: Option<*mut Module>,
}

impl<'a> ActiveModuleGuard<'a> {
    #[inline(always)]
    fn enter(ctx: &'a VmContext, module: &Module) -> Self {
        let prev = if ctx.module().is_none() {
            Some(ctx.exec().swap_active_module_override(module as *const Module))
        } else {
            None
        };
        Self { ctx, prev }
    }
}

impl Drop for ActiveModuleGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(prev) = self.prev {
            self.ctx.exec().swap_active_module_override(prev);
        }
    }
}

impl Engine for BaselineTier {
    fn invoke(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        args: CallArgs<'_>,
        type_args: &[std::sync::Arc<str>],
    ) -> Result<ExecOutcome> {
        let _mod_guard = ActiveModuleGuard::enter(ctx, module);
        let abi_args = crate::exec::services::encode_call_args(args);
        let mta = z42_abi::types::AbiOpaqueSpan {
            ptr: type_args.as_ptr().cast::<core::ffi::c_void>(),
            len: type_args.len(),
        };
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.invoke)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                &abi_args,
                mta,
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("baseline engine invoke failed: status {}", st.0);
        }
        crate::exec::services::decode_outcome(ctx, out)
    }
}

impl BaselineEngine for BaselineTier {
    fn private_tier(&self) -> Result<BaselineTier> {
        Self::create(self.api, self.instance, self.config)
    }

    #[cfg(feature = "interp")]
    fn resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        cur: &crate::object::ObjRef,
        meta: &crate::object::ContinuationInfo,
        incoming: crate::tasks::async_cont::StepInput,
    ) -> Result<ExecOutcome> {
        crate::exec::indirect_return::with_struct_scratch(ctx, || {
            if meta.writebacks.is_empty() {
                self.restore_and_resume(ctx, module, cur, meta, incoming)
            } else {
                // Rebound references precede the restored frame's own arena mark.
                ctx.exec().with_transient_scratch(|| self.restore_and_resume(ctx, module, cur, meta, incoming))
            }
        })
    }

    fn reclaim_plans(&self, ir_ids: &[u64]) -> usize {
        if ir_ids.is_empty() || self.handle.is_null() {
            return 0;
        }
        unsafe { (self.api.reclaim_plans)(self.handle, ir_ids.as_ptr(), ir_ids.len()) }
    }
}

#[cfg(feature = "interp")]
impl BaselineTier {
    fn restore_and_resume(
        &self,
        ctx: &VmContext,
        module: &Module,
        cur: &crate::object::ObjRef,
        meta: &crate::object::ContinuationInfo,
        incoming: crate::tasks::async_cont::StepInput,
    ) -> Result<ExecOutcome> {
        use crate::tasks::async_cont::{resolve_continuation_fn, StepInput};
        use crate::object::{for_each_continuation_live_value, ObjRef};
        use smallvec::SmallVec;

        let mut pins = ctx.heap().pinned_roots();
        pins.pin(Value::Object(*cur));
        let (StepInput::Value(v) | StepInput::Thrown(v)) = incoming;
        pins.pin(v);

        let mut lazy_holder = None;
        let func = resolve_continuation_fn(ctx, module, meta, &mut lazy_holder)?;
        let mut restored_len = func.body().max_reg as usize;
        if let Some(&max_live) = meta.live_regs.iter().max() {
            restored_len = restored_len.max(max_live as usize + 1);
        }
        restored_len = restored_len.max(meta.dst_reg as usize + 1);
        let mut regs: SmallVec<[z42_abi::types::AbiValue; 32]> =
            smallvec::smallvec![z42_abi::types::AbiValue::NULL; restored_len];
        let mut frame_id: u32 = 0;

        let mut unboxed_cache: SmallVec<[(ObjRef, Value); 4]> = SmallVec::new();
        let unbox_for_resume = |val: Value,
                                fid: &mut u32,
                                cache: &mut SmallVec<[(ObjRef, Value); 4]>|
         -> Result<Value> {
            match val {
                Value::BoxedStruct(gc) | Value::Object(gc) => {
                    if let Some(&(_, existing)) =
                        cache.iter().find(|&&(k, _)| ObjRef::ptr_eq(&k, &gc))
                    {
                        return Ok(existing);
                    }
                    if *fid == 0 {
                        *fid = ctx.exec().next_frame_id();
                    }
                    let slot = crate::exec::ops::structs::unbox_struct(ctx, *fid, &gc)?;
                    cache.push((gc, slot));
                    Ok(slot)
                }
                Value::StructRef { .. } => Ok(val),
                other => bail!("expected boxed struct in resumed continuation, got {other:?}"),
            }
        };

        let has_structs = meta.has_struct_regs();
        let has_struct_views = meta.struct_views.is_some();
        for_each_continuation_live_value(cur, |i, val| {
            let Some(&reg_u16) = meta.live_regs.get(i) else {
                return Ok(());
            };
            let placed = if has_structs && meta.is_struct_reg(i) {
                unbox_for_resume(val, &mut frame_id, &mut unboxed_cache)?
            } else if has_struct_views {
                if let Some(view) = meta.struct_view(i) {
                    if frame_id == 0 {
                        frame_id = ctx.exec().next_frame_id();
                    }
                    match view {
                        crate::object::ResumedStructView::Element { index } => {
                            let Value::Array(arr) = val else {
                                bail!("expected backing array for resumed StructRefHeap, got {val:?}");
                            };
                            ctx.exec().alloc_struct_elem(
                                frame_id,
                                crate::object::StructArrayElem { arr, index: *index },
                            )
                        }
                        crate::object::ResumedStructView::Inline { offset, descriptor } => {
                            ctx.exec().alloc_struct_view(
                                frame_id,
                                crate::exec::call::transient_arena::StructView::Inline {
                                    owner: val,
                                    offset: *offset,
                                    descriptor: std::sync::Arc::clone(descriptor),
                                },
                            )
                        }
                    }
                } else {
                    val
                }
            } else {
                val
            };
            regs[reg_u16 as usize] = crate::exec::services::val_to_abi(placed);
            Ok(())
        })?;

        let (start_block, start_instr, is_throw, thrown_val) = match incoming {
            StepInput::Value(v) => {
                let delivered = if meta.expects_sret {
                    let existing = crate::exec::services::abi_to_val(regs[meta.dst_reg as usize]);
                    if matches!(existing, Value::StructRef { .. }) {
                        let source = match v {
                            Value::Object(gc) => Value::BoxedStruct(gc),
                            other => other,
                        };
                        crate::exec::indirect_return::copy_return(
                            ctx,
                            &existing,
                            source,
                            "async resume sret",
                        )?;
                        existing
                    } else {
                        unbox_for_resume(v, &mut frame_id, &mut unboxed_cache)?
                    }
                } else {
                    v
                };
                regs[meta.dst_reg as usize] = crate::exec::services::val_to_abi(delivered);
                (
                    meta.resume_block,
                    meta.resume_instr,
                    0u8,
                    z42_abi::types::AbiValue::NULL,
                )
            }
            StepInput::Thrown(exc) => (
                meta.resume_block,
                0u32,
                1u8,
                crate::exec::services::val_to_abi(exc),
            ),
        };
        let mut refs = Vec::with_capacity(meta.writebacks.len());
        for (i, (reg, target)) in meta.writebacks.iter().enumerate() {
            use crate::object::{continuation_meta, continuation_next, continuation_values, RefKind, RefTarget};
            let owner = || -> Result<Value> {
                let values = continuation_values(cur).ok_or_else(|| anyhow::anyhow!("missing ref owner"))?;
                Ok(values.borrow().get_boxed(meta.live_regs.len() + i))
            };
            let kind = match target {
                RefTarget::Local(slot) => {
                    let parent = continuation_next(cur).ok_or_else(|| anyhow::anyhow!("missing ref caller"))?;
                    let caller = continuation_meta(&parent).ok_or_else(|| anyhow::anyhow!("invalid ref caller"))?;
                    anyhow::ensure!(caller.writable_locals, "caller locals are frozen");
                    let idx = caller.live_regs.iter().position(|&r| u32::from(r) == *slot)
                        .ok_or_else(|| anyhow::anyhow!("missing caller register {slot}"))?;
                    let gc_ref = continuation_values(&parent).ok_or_else(|| anyhow::anyhow!("missing caller locals"))?;
                    RefKind::Array { gc_ref, idx }
                }
                RefTarget::Element(idx) => {
                    let Value::Array(gc_ref) = owner()? else { bail!("invalid suspended array ref") };
                    RefKind::Array { gc_ref, idx: *idx }
                }
                RefTarget::Field(name) => {
                    let Value::Object(gc_ref) = owner()? else { bail!("invalid suspended field ref") };
                    RefKind::Field { gc_ref, field_name: name.clone() }
                }
            };
            if frame_id == 0 { frame_id = ctx.exec().next_frame_id(); }
            let Value::Ref { idx, frame_id } = ctx.exec().alloc_ref(frame_id, kind) else { unreachable!() };
            refs.push(z42_abi::types::AbiRefWriteback { reg: *reg, idx, frame_id });
        }
        drop(pins);

        let mta = z42_abi::types::AbiOpaqueSpan {
            ptr: meta.method_type_args().as_ptr().cast::<core::ffi::c_void>(),
            len: meta.method_type_args().len(),
        };
        let _mod_guard = ActiveModuleGuard::enter(ctx, module);
        let mut eff_start_block = start_block;
        let mut eff_start_instr = start_instr;
        let mut eff_is_throw = is_throw;
        let mut eff_thrown_val = thrown_val;
        if refs.is_empty() {
            #[cfg(feature = "debugger-hooks")]
            let debug_active = super::debug::debugger_backend(ctx).is_some_and(|d| d.is_enabled());
            #[cfg(not(feature = "debugger-hooks"))]
            let debug_active = false;
            if !debug_active {
                if eff_is_throw != 0 && !crate::exec::stack_guard::is_fatal(ctx) {
                    let ir = func.body();
                    if !ir.exception_table().is_empty() {
                        let exc_val = crate::exec::services::abi_to_val(eff_thrown_val);
                        let recv0 = regs.first().map(|v| crate::exec::services::abi_to_val(*v));
                        let env = crate::exec::type_param_env::TypeParamEnv::new(
                            meta.method_type_args(),
                            recv0.as_ref(),
                        );
                        for (ei, entry) in ir.exception_table().iter().enumerate() {
                            let Some(range) = crate::metadata::protected_range(ir, entry) else {
                                continue;
                            };
                            let b = eff_start_block as usize;
                            if b < range.start || b >= range.end {
                                continue;
                            }
                            let matched = match entry.catch_type.as_deref() {
                                None | Some("*") => true,
                                Some(target) => crate::exec::ops::exception::matches_typed_catch(
                                    ctx,
                                    &module.type_registry,
                                    &exc_val,
                                    target,
                                    func.catch_key(ei),
                                    env,
                                ),
                            };
                            if matched {
                                if let Some(cb) = ir.block_index.get(entry.catch_label.as_str()).copied() {
                                    let catch_reg = entry.catch_reg as usize;
                                    if catch_reg < regs.len() {
                                        crate::exec::exception::populate_stack_trace(
                                            &exc_val, ctx, module,
                                        );
                                        crate::exec::exception::record_catch(ctx, &exc_val, 1);
                                        regs[catch_reg] = eff_thrown_val;
                                        eff_start_block = cb as u32;
                                        eff_start_instr = 0;
                                        eff_is_throw = 0;
                                        eff_thrown_val = z42_abi::types::AbiValue::NULL;
                                    }
                                }
                                break;
                            }
                        }
                    }
                }
                if eff_is_throw == 0 {
                    if let Some(tier) = ctx
                        .core()
                        .exec()
                        .engines
                        .tier()
                        .and_then(super::ActiveTier::backend::<super::OptimizingTier>)
                    {
                        if std::ptr::eq(tier.module_ptr(), module) {
                            if let Some(res) = tier.try_resume_frame(
                                ctx,
                                func,
                                eff_start_block,
                                eff_start_instr,
                                &regs,
                                frame_id,
                                mta,
                            ) {
                                return res;
                            }
                        }
                    }
                }
            }
        }
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.resume_frame)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                regs.as_ptr(),
                regs.len(),
                frame_id,
                mta,
                eff_start_block,
                eff_start_instr,
                eff_is_throw,
                eff_thrown_val,
                refs.as_ptr(),
                refs.len(),
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("baseline engine resume_frame failed: status {}", st.0);
        }
        crate::exec::services::decode_outcome(ctx, out)
    }
}

/// Owned per-`EngineRegistry` baseline engine for Core unit tests (`VmContext::new()` without
/// `prepare_program`), backed by `z42_interp::z42_interp_init` over Core services.
/// Each VM gets its own `BaselineEngine` instance (distinct monotonic `engine_id`) so TLS plan
/// caches never alias stack-allocated test modules across separate `VmContext`s.
#[cfg(all(test, feature = "interp"))]
pub(super) struct TestBaselineHolder {
    // Field order matters: `tier` destroys the engine before `Drop` destroys `instance`.
    tier: Option<BaselineTier>,
    instance: z42_abi::types::InstanceHandle,
    destroy: Option<z42_abi::component::DestroyVmFn>,
}

#[cfg(all(test, feature = "interp"))]
unsafe impl Send for TestBaselineHolder {}
#[cfg(all(test, feature = "interp"))]
unsafe impl Sync for TestBaselineHolder {}

#[cfg(all(test, feature = "interp"))]
impl Drop for TestBaselineHolder {
    fn drop(&mut self) {
        self.tier.take();
        if let Some(destroy) = self.destroy {
            if !self.instance.is_null() {
                unsafe { destroy(self.instance) };
            }
        }
    }
}

#[cfg(all(test, feature = "interp"))]
impl TestBaselineHolder {
    pub(super) fn new() -> Self {
        use z42_abi::component::{
            ApiHeader, BaselineEngineApi, ComponentInterface, ComponentStatus, InterfaceId,
            AbiInterfaceRef, ServiceLocator,
        };
        use z42_abi::types::{InstanceHandle, VmHandle};

        unsafe extern "C" fn test_get_service(
            _vm: VmHandle,
            id: InterfaceId,
            version: u32,
            out: *mut AbiInterfaceRef,
        ) -> ComponentStatus {
            if out.is_null() {
                return ComponentStatus::INVALID_ARGUMENT;
            }
            unsafe { *out = AbiInterfaceRef::NONE };
            match crate::exec::services::lookup(id, version) {
                Some(api) => {
                    unsafe {
                        *out = AbiInterfaceRef {
                            api,
                            context: core::ptr::null_mut(),
                        };
                    }
                    ComponentStatus::OK
                }
                None => ComponentStatus::UNAVAILABLE,
            }
        }

        unsafe extern "C" fn test_query_component(
            _vm: VmHandle,
            _component: z42_abi::component::ComponentId,
            _id: InterfaceId,
            _version: u32,
            out: *mut AbiInterfaceRef,
        ) -> ComponentStatus {
            if !out.is_null() {
                unsafe { *out = AbiInterfaceRef::NONE };
            }
            ComponentStatus::UNAVAILABLE
        }

        static TEST_LOCATOR: ServiceLocator = ServiceLocator {
            header: ApiHeader::of::<ServiceLocator>(1),
            get_service: test_get_service,
            query_component: test_query_component,
        };

        unsafe {
            let desc = &*z42_interp::z42_interp_init();
            let mut instance: InstanceHandle = core::ptr::null_mut();
            let create = desc.create_vm.expect("z42_interp create_vm");
            assert_eq!(
                create(&TEST_LOCATOR, core::ptr::null_mut(), &mut instance),
                ComponentStatus::OK
            );
            let query = desc.query_interface.expect("z42_interp query_interface");
            let mut iface = AbiInterfaceRef::NONE;
            assert_eq!(
                query(
                    instance,
                    BaselineEngineApi::ID,
                    BaselineEngineApi::VERSION,
                    &mut iface
                ),
                ComponentStatus::OK
            );
            let api = *iface.api.cast::<BaselineEngineApi>();
            let tier = BaselineTier::create(
                api,
                iface.context,
                z42_abi::component::AbiBaselineConfig::default(),
            )
            .expect("test BaselineTier::create");
            Self {
                tier: Some(tier),
                instance,
                destroy: desc.destroy_vm,
            }
        }
    }

    pub(super) fn tier(&self) -> &BaselineTier {
        self.tier.as_ref().expect("TestBaselineHolder live")
    }
}

#[cfg(all(test, feature = "interp"))]
pub(crate) fn test_baseline_tier(ctx: &VmContext) -> &BaselineTier {
    ctx.core()
        .exec()
        .engines
        .test_baseline
        .get_or_init(TestBaselineHolder::new)
        .tier()
}

#[cfg(all(test, feature = "interp"))]
impl BaselineTier {
    pub(crate) fn resume_raw(
        &self,
        ctx: &VmContext,
        module: &Module,
        func: &Function,
        regs: &[z42_abi::types::AbiValue],
        mta: z42_abi::types::AbiOpaqueSpan,
        start_block: u32,
        start_instr: u32,
        is_throw: u8,
        thrown_val: z42_abi::types::AbiValue,
    ) -> Result<ExecOutcome> {
        let _mod_guard = ActiveModuleGuard::enter(ctx, module);
        let mut out = z42_abi::types::AbiExecOutcome::VOID;
        let st = unsafe {
            (self.api.resume_frame)(
                self.handle,
                (ctx as *const VmContext).cast::<core::ffi::c_void>(),
                (module as *const Module).cast::<core::ffi::c_void>(),
                (func as *const Function).cast::<core::ffi::c_void>(),
                regs.as_ptr(),
                regs.len(),
                0,
                mta,
                start_block,
                start_instr,
                is_throw,
                thrown_val,
                core::ptr::null(),
                0,
                &mut out,
            )
        };
        if st != z42_abi::component::ComponentStatus::OK {
            bail!("baseline engine resume_frame failed: status {}", st.0);
        }
        crate::exec::services::decode_outcome(ctx, out)
    }
}
