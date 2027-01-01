//! P1-2 PR 4: the `VCall` PIC payload is the callee's `FnId`, so a virtual call whose
//! target lives in a lazily loaded package is cached and dispatched like a module-local one.

use super::*;
use crate::metadata::dispatch::vcall::vcall_ic_hit;
use crate::zpkg::ir::{BasicBlock, Instruction, Terminator};
use crate::zpkg::index::name::NameIndex;
use crate::object::tokens::{alloc_type_id_block, FnId, TypeId};
use crate::zpkg::ir::ExecMode;
use crate::object::{NativeData, TypeDesc};
use crate::metadata::Function;
use std::sync::Arc;

fn test_vcall(
    ctx: &VmContext,
    module: &Module,
    regs: &mut [Value],
    caller_mta: &[String],
    dst: u32,
    obj: u32,
    method: &str,
    args: &[u32],
    ic: Option<&VCallIc>,
    call_mta: &[String],
) -> anyhow::Result<Option<Value>> {
    use z42_abi::component::ComponentInterface;
    use z42_rs::engine::layout::NativeFrame;
    use z42_rs::engine::services::{AbiRegBuffer, DispatchService};
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue};
    let svc = unsafe {
        &*crate::exec::services::lookup(DispatchService::ID, DispatchService::VERSION)
            .expect("DispatchService")
            .cast::<DispatchService>()
    };
    let caller_mta: Vec<Arc<str>> = caller_mta.iter().map(|s| Arc::from(s.as_str())).collect();
    let call_mta: Vec<Arc<str>> = call_mta.iter().map(|s| Arc::from(s.as_str())).collect();
    let mut nf = NativeFrame {
        regs: AbiRegBuffer { ptr: regs.as_mut_ptr().cast(), len: regs.len(), cap: regs.len() },
        ret: AbiValue::NULL,
        has_ret: 0,
        _pad: [0; 3],
        frame_id: 0,
        method_type_args: AbiOpaqueSpan { ptr: caller_mta.as_ptr().cast(), len: caller_mta.len() },
    };
    let mut out_callee = std::ptr::null();
    let mut out_this = AbiValue::NULL;
    let req = z42_rs::engine::services::AbiVCallReq {
        dst,
        obj,
        caller_offset: 0,
        _pad: 0,
        method: AbiStr::from_str(method),
        args_ptr: args.as_ptr(),
        argc: args.len(),
        ic_ptr: ic.map_or(std::ptr::null(), |c| (c as *const VCallIc).cast()),
        mta: AbiOpaqueSpan { ptr: call_mta.as_ptr().cast(), len: call_mta.len() },
    };
    let rc = unsafe {
        (svc.vcall_interp)(
            &mut nf,
            (ctx as *const VmContext).cast(),
            (module as *const Module).cast(),
            &req,
            &mut out_callee,
            &mut out_this,
        )
    };
    match rc {
        0 => Ok(None),
        1 => {
            if let Some(msg) = crate::exec::stack_guard::take_report(ctx) {
                anyhow::bail!("{msg}");
            }
            Ok(ctx.exec().take_exception())
        }
        2 => Ok(Some(Value::Null)),
        3 => {
            let callee = unsafe { &*out_callee.cast::<Function>() };
            let this_val = crate::exec::services::abi_to_val(out_this);
            let mut full_args = Vec::with_capacity(1 + args.len());
            full_args.push(this_val);
            for &r in args {
                full_args.push(regs[r as usize]);
            }
            match crate::exec::engine::invoke_args(
                ctx,
                module,
                callee,
                crate::exec::args::CallArgs::Values(&full_args),
                &call_mta,
            )? {
                crate::exec::outcome::ExecOutcome::Returned(v) => {
                    regs[dst as usize] = v.unwrap_or(Value::Null);
                    Ok(None)
                }
                crate::exec::outcome::ExecOutcome::Thrown(e) => Ok(Some(e)),
                crate::exec::outcome::ExecOutcome::Suspended => Ok(Some(Value::Null)),
            }
        }
        other => anyhow::bail!("unexpected vcall_interp return code {other}"),
    }
}


/// An instance method returning `val` (receiver in reg 0).
fn method(name: &str, val: i32) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 1,
        ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::ConstI32 { dst: 1, val }],
            terminator: Terminator::Ret { reg: Some(1) },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 4,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn module(name: &str, functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: name.to_string(),
        string_pool: vec![],
        classes: vec![],
        func_index,
    }, functions, rustc_hash::FxHashMap::default())
}

fn derived(name: &str, base: &str) -> crate::zpkg::ClassDesc {
    crate::zpkg::ClassDesc {
        name: name.into(),
        base_class: Some(base.into()),
        ..Default::default()
    }
}

#[test]
fn virtual_walk_checks_the_external_tail_after_all_local_classes() {
    let mut entry = module("Entry", vec![method("External.Run", 1)]);
    entry.classes = vec![derived("Leaf", "Middle"), derived("Middle", "External")];
    assert_eq!(resolve_virtual(&entry, "Leaf", "Run").unwrap().name, "External.Run");
    assert!(resolve_virtual(&entry, "Leaf", "Missing").is_err());
}

#[test]
fn specialized_virtual_walk_respects_the_ordinary_override() {
    let ctx = VmContext::new();
    let mut entry = module("Entry", vec![
        method("Base.Bump:P2", 1), method("Base.Bump", 2),
        method("Leaf.Bump", 3), method("Box.Bump", 4),
    ]);
    entry.classes = vec![
        crate::zpkg::ClassDesc { name: "Base".into(), ..Default::default() },
        derived("Leaf", "Base"), derived("Box", "Base"), derived("Plain", "Base"),
    ];
    crate::metadata::types::build_type_registry(&mut entry);
    let make = |name: &str| ctx.heap().alloc_object(
        entry.type_registry[name].clone(), Vec::new(), NativeData::None,
    );
    let inherited = make("Leaf");
    let local = object(&ctx, "Leaf", "Other", "Leaf.Other");
    let erased = object(&ctx, "Box<int>", "Other", "Box.Other");
    for (obj, expected) in [(&inherited, "Leaf.Bump"), (&local, "Leaf.Bump"), (&erased, "Box.Bump")] {
        let ic = VCallIc::default();
        let err = resolve_vcall(&ctx, &entry, obj, "Bump:P2", 0, Some(&ic))
            .err().expect("inherited a layout-specific method");
        assert!(err.to_string().contains("Bump:P2` not found"));
        assert_eq!(vcall_ic_hit(Some(&ic), obj), None);
        let ordinary = resolve_vcall(&ctx, &entry, obj, "Bump", 0, None).unwrap();
        assert_eq!(target_name(&ordinary), expected);
    }
    let plain = make("Plain");
    let hit = resolve_vcall(&ctx, &entry, &plain, "Bump:P2", 0, None).unwrap();
    assert_eq!(target_name(&hit), "Base.Bump:P2");
}

#[test]
fn specialized_virtual_walk_skips_static_names_before_caching() {
    let ctx = VmContext::new();
    let mut shadow = method("Leaf.Bump:P2", 3);
    shadow.is_static = true;
    let mut entry = module("Entry", vec![
        method("Base.Bump", 1), method("Base.Bump:P2", 2), shadow,
    ]);
    entry.classes = vec![
        crate::zpkg::ClassDesc { name: "Base".into(), ..Default::default() },
        derived("Leaf", "Base"),
    ];
    crate::metadata::types::build_type_registry(&mut entry);
    let obj = ctx.heap().alloc_object(
        entry.type_registry["Leaf"].clone(), Vec::new(), NativeData::None,
    );
    let ic = VCallIc::default();
    let hit = resolve_vcall(&ctx, &entry, &obj, "Bump:P2", 0, Some(&ic)).unwrap();
    assert_eq!(target_name(&hit), "Base.Bump:P2");
    assert_eq!(vcall_ic_hit(Some(&ic), &obj), Some(1));
}

#[test]
fn static_specializations_on_definition_and_declaring_base_are_not_virtual() {
    let ctx = VmContext::new();
    let mut shadow = method("Box.Bump:P2", 1);
    shadow.is_static = true;
    let mut base = method("Base.Bump:P2", 2);
    base.is_static = true;
    let entry = module("Entry", vec![shadow, base]);
    let obj = object(&ctx, "Box<int>", "Bump", "Base.Bump");
    let ic = VCallIc::default();
    assert!(resolve_vcall(&ctx, &entry, &obj, "Bump:P2", 0, Some(&ic)).is_err());
    assert_eq!(vcall_ic_hit(Some(&ic), &obj), None);
}

#[test]
fn specialized_virtual_walk_keeps_exact_and_erased_receiver_implementations() {
    let ctx = VmContext::new();
    let entry = module("Entry", vec![
        method("Box<int>.Bump:P2", 1),
        method("Box.Bump:P2", 2),
    ]);
    for (name, expected, id) in [("Box<int>", "Box<int>.Bump:P2", 0), ("Box<bool>", "Box.Bump:P2", 1)] {
        let obj = object(&ctx, name, "Other", "Box.Other");
        let ic = VCallIc::default();
        let hit = resolve_vcall(&ctx, &entry, &obj, "Bump:P2", 0, Some(&ic)).unwrap();
        assert_eq!(target_name(&hit), expected);
        assert_eq!(vcall_ic_hit(Some(&ic), &obj), Some(id));
    }
}

#[test]
fn virtual_walk_stops_on_cycles_without_caching_a_miss() {
    let ctx = VmContext::new();
    let mut entry = module("Entry", vec![method("Base.Run", 1)]);
    entry.classes = vec![
        derived("SelfLoop", "SelfLoop"),
        derived("Leaf", "Base"),
        derived("Base", "Leaf"),
    ];
    assert_eq!(resolve_virtual(&entry, "Leaf", "Run").unwrap().name, "Base.Run");
    for name in ["SelfLoop", "Leaf"] {
        let obj = object(&ctx, name, "Other", "Other.Run");
        let ic = VCallIc::default();
        let result = resolve_vcall(&ctx, &entry, &obj, "Missing", 0, Some(&ic));
        let error = result.err().expect("missing virtual method");
        assert_eq!(error.to_string(), format!("VCall: function `{name}.Missing` not found"));
        assert_eq!(vcall_ic_hit(Some(&ic), &obj), None);
    }
}

fn register_lazy(ctx: &VmContext, f: Function) -> Arc<Function> {
    let f = Arc::new(f);
    let mut state = ctx.core().loader().lazy_loader.write();
    assert!(state.as_mut().unwrap().insert_function(f.name.clone(), Arc::clone(&f)));
    f
}

/// An instance of class `class` whose vtable binds `slot_name` → `target`.
fn object(ctx: &VmContext, class: &str, slot_name: &str, target: &str) -> Value {
    let mut vtable_index = NameIndex::new();
    vtable_index.insert(slot_name.to_string(), 0);
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: class.to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: vec![(slot_name.to_string(), target.to_string())],
        owner_assembly: Default::default(), vtable_index,
        cold: None,
        id: TypeId(alloc_type_id_block(1)),
    });
    ctx.heap().alloc_object(td, Vec::new(), NativeData::None)
}

fn local(target: &VCallTarget<'_>) -> (*const Function, Option<usize>) {
    match target {
        VCallTarget::Local { func, id } => (*func as *const Function, *id),
        _ => panic!("expected a function target"),
    }
}

#[test]
fn private_vcall_uses_only_the_receivers_assembly_and_leaves_host_pic_empty() {
    let ctx = VmContext::with_module(module("Host", vec![method("Demo.Entry.Run$0", 1)]));
    let mut private = module("Plugin", vec![method("Demo.Entry.Run$0", 7)]);
    let receiver = object(&ctx, "Demo.Entry", "Run", "Demo.Entry.Run$0");
    let Value::Object(obj) = receiver else { unreachable!() };
    private.type_registry.insert("Demo.Entry".into(), obj.clone_type_desc());
    private.prepare_private_statics(crate::object::identity::AssemblyId(1));
    let ic = VCallIc::default();
    let r = resolve_frame_vcall(&ctx, &private, &receiver, "Run", 0, Some(&ic), &[], None).unwrap();
    assert_eq!(local(&r.target), (&private.functions[0] as *const Function, Some(0)));
    assert_eq!(vcall_ic_hit(Some(&ic), &receiver), None);

    use crate::metadata::private_dispatch::instance_target;
    assert!(instance_target(&private, obj.type_desc(), "Run", 1).is_err());
    assert!(instance_target(&private, obj.type_desc(), "Missing", 0).is_err());
    let foreign = object(&ctx, "Demo.Entry", "Run", "Demo.Entry.Run$0");
    let Value::Object(other) = foreign else { unreachable!() };
    assert!(instance_target(&private, other.type_desc(), "Run", 0).is_err());
}

/// Resolution hands back the lazily loaded callee with its `FnId` and installs that id
/// in the PIC; the hit reads the same function back through the `FuncTable`.
#[test]
fn lazy_target_is_installed_in_the_pic_by_fn_id() {
    let ctx = VmContext::with_module(module("Entry", vec![method("Entry.Other.Run$0", 1)]));
    ctx.loader().install_lazy_loader(None, 0);
    let run = register_lazy(&ctx, method("Pkg.Foo.Run$0", 7));
    let id = run.id.get().expect("registered").0 as usize;
    assert_eq!(id, 1, "lazy ids follow the entry module's");
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = object(&ctx, "Pkg.Foo", "Run$0", "Pkg.Foo.Run$0");
    let ic = VCallIc::default();

    let r = resolve_vcall(&ctx, &entry, &obj, "Run$0", 0, Some(&ic)).unwrap();
    assert_eq!(local(&r.target), (Arc::as_ptr(&run), Some(id)));
    assert_eq!(vcall_ic_hit(Some(&ic), &obj), Some(id), "the lazy FnId entered the PIC");
    let back = crate::metadata::dispatch::functions::fn_by_id((&ctx).funcs(), &entry, id as u32).unwrap();
    assert!(std::ptr::eq(back, &*run));
}

/// The interpreter's `VCall` runs the lazy target and, from the second call on, takes it
/// straight off the PIC — no name lookup: after the loader forgets the name the call
/// still dispatches (slots and ids outlive a loader's name space).
#[test]
fn interp_vcall_hits_the_pic_for_a_lazy_target() {
    let ctx = VmContext::with_module(module("Entry", vec![method("Entry.Other.Run$0", 1)]));
    ctx.loader().install_lazy_loader(None, 0);
    register_lazy(&ctx, method("Pkg.Foo.Run$0", 7));
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = object(&ctx, "Pkg.Foo", "Run$0", "Pkg.Foo.Run$0");
    let ic = VCallIc::default();

    let mut regs = [Value::Null; 4];
    regs[0] = obj.clone();
    let thrown = test_vcall(&ctx, &entry, &mut regs, &[], 1, 0, "Run$0", &[], Some(&ic), &[]).unwrap();
    assert!(thrown.is_none());
    assert!(matches!(regs[1], Value::I64(7)));

    // Fresh name space, seen from a context without a per-ctx lookup cache (shares the
    // core, so the same `FuncTable`): `Pkg.Foo.Run$0` no longer resolves by name.
    ctx.loader().install_lazy_loader(None, 0);
    let ctx2 = VmContext::new_with_core(ctx.core_arc());
    assert!(ctx2.loader().try_lookup_function("Pkg.Foo.Run$0").is_none());
    let mut regs = [Value::Null; 4];
    regs[0] = obj;
    let thrown = test_vcall(&ctx2, &entry, &mut regs, &[], 1, 0, "Run$0", &[], Some(&ic), &[]).unwrap();
    assert!(thrown.is_none());
    assert!(matches!(regs[1], Value::I64(7)), "dispatched off the PIC by FnId");
}

/// An entry-module target still caches its `module.functions` index (= its `FnId`).
#[test]
fn entry_target_payload_is_its_index() {
    let ctx = VmContext::with_module(module("Entry", vec![
        method("Entry.Other.Run$0", 1), method("Entry.Foo.Run$0", 5),
    ]));
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = object(&ctx, "Entry.Foo", "Run$0", "Entry.Foo.Run$0");
    let ic = VCallIc::default();
    let r = resolve_vcall(&ctx, &entry, &obj, "Run$0", 0, Some(&ic)).unwrap();
    assert_eq!(local(&r.target), (&entry.functions[1] as *const Function, Some(1)));
    assert_eq!(vcall_ic_hit(Some(&ic), &obj), Some(1));
    assert_eq!(entry.functions[1].id.get(), Some(FnId(1)));
}

/// A target whose signature cannot take the call is resolved (so the arity check throws)
/// but never cached — lazy targets included.
#[test]
fn arity_mismatch_is_not_cached() {
    let ctx = VmContext::with_module(module("Entry", vec![method("Entry.Other.Run$0", 1)]));
    ctx.loader().install_lazy_loader(None, 0);
    register_lazy(&ctx, method("Pkg.Foo.Run$0", 7));   // takes the receiver only
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = object(&ctx, "Pkg.Foo", "Run$0", "Pkg.Foo.Run$0");
    let ic = VCallIc::default();
    let r = resolve_vcall(&ctx, &entry, &obj, "Run$0", 2, Some(&ic)).unwrap();
    assert!(matches!(r.target, VCallTarget::Thrown(_)));
    assert_eq!(vcall_ic_hit(Some(&ic), &obj), None);
}

/// Against a module that is not the VM's entry module (bare `VmContext::new()`), a lazy
/// target has no `FnId` under that module (its id could equal one of the module's
/// indices): it runs, but is never cached.
#[test]
fn non_entry_module_never_caches_a_lazy_target() {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    let run = register_lazy(&ctx, method("Pkg.Foo.Run$0", 7));
    assert_eq!(run.id.get(), Some(FnId(0)), "same number as the module's first function");
    let m = module("M", vec![method("M.Other.Run$0", 1)]);
    let obj = object(&ctx, "Pkg.Foo", "Run$0", "Pkg.Foo.Run$0");
    let ic = VCallIc::default();

    let r = resolve_vcall(&ctx, &m, &obj, "Run$0", 0, Some(&ic)).unwrap();
    assert_eq!(local(&r.target), (Arc::as_ptr(&run), None));
    assert_eq!(vcall_ic_hit(Some(&ic), &obj), None, "not cached");

    let mut regs = [Value::Null; 4];
    regs[0] = obj;
    test_vcall(&ctx, &m, &mut regs, &[], 1, 0, "Run$0", &[], Some(&ic), &[]).unwrap();
    assert!(matches!(regs[1], Value::I64(7)));
    assert_eq!(vcall_ic_hit(Some(&ic), &regs[0]), None);
}

/// A null receiver resolves to the objops `NullReferenceException` (never an internal
/// "expected object" error) and is never cached. Without the stdlib exception classes (bare
/// module) both engines get the same `<class>: <msg>` text.
#[test]
fn null_receiver_is_a_null_reference_and_not_cached() {
    let ctx = VmContext::with_module(module("Entry", vec![method("Entry.Foo.Run$0", 1)]));
    let entry = Arc::clone(ctx.module().unwrap());
    let ic = VCallIc::default();
    let err = match resolve_vcall(&ctx, &entry, &Value::Null, "get_Name", 0, Some(&ic)) {
        Err(e) => e,
        Ok(_) => panic!("a null receiver must not resolve"),
    };
    assert_eq!(err.to_string(),
        "Std.NullReferenceException: cannot read property `Name` of a null reference");
    assert_eq!(vcall_ic_hit(Some(&ic), &Value::Null), None);
}

// ── fix-interface-overload-dispatch ─────────────────────────────────────────────────

#[test]
fn iface_slot_key_parts() {
    assert_eq!(iface_slot_method("Demo.IFoo<string>#Get"), Some("Get"));
    assert_eq!(iface_slot_method("Get$1$string"), None, "ordinary keys never carry `#`");
    assert_eq!(erased_iface_slot_key("Demo.IFoo<string>#Get").as_deref(), Some("Demo.IFoo#Get"));
    assert_eq!(erased_iface_slot_key("Demo.IFoo<Demo.Box<int>,int>#Get").as_deref(), Some("Demo.IFoo#Get"));
    assert_eq!(erased_iface_slot_key("Demo.IPlain#Get"), None, "no type arguments to drop");
}

/// An object of `Demo.W` whose vtable holds `Get` (the bare-keyed `Get(int)`) and
/// `Get$1$string`, with interface-slot aliases pointing at the specified slots.
fn w_object(ctx: &VmContext, aliases: &[(&str, usize)]) -> Value {
    let mut vtable_index = NameIndex::new();
    vtable_index.insert("Get".to_string(), 0);
    vtable_index.insert("Get$1$string".to_string(), 1);
    for &(key, slot) in aliases { vtable_index.insert(key.to_string(), slot); }
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "Demo.W".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: vec![("Get".to_string(), "Demo.W.Get".to_string()),
                     ("Get$1$string".to_string(), "Demo.W.Get$1$string".to_string())],
        owner_assembly: Default::default(), vtable_index,
        cold: None,
        id: TypeId(alloc_type_id_block(1)),
    });
    ctx.heap().alloc_object(td, Vec::new(), NativeData::None)
}

fn w_module() -> Module {
    w_module_with(Vec::new())
}

/// `w_module` with `extra` functions appended after the two `Demo.W` methods.
fn w_module_with(mut extra: Vec<Function>) -> Module {
    let mut get_int = method("Demo.W.Get", 1);
    get_int.param_count = 2;
    let mut get_str = method("Demo.W.Get$1$string", 2);
    get_str.param_count = 2;
    let mut functions = vec![get_int, get_str];
    functions.append(&mut extra);
    module("Entry", functions)
}

fn target_name(r: &ResolvedVCall<'_>) -> String {
    match &r.target {
        VCallTarget::Local { func, .. } => func.name.clone(),
        _ => panic!("expected a function target"),
    }
}

#[test]
fn primitive_and_boxed_candidates_keep_distinct_precedence() {
    let ctx = VmContext::with_module(module("Entry", vec![
        method("Std.Int32.Run", 1),
        method("Std.Int32.Run$0", 2),
        method("Std.Object.Run", 3),
        method("Std.Object.Run$0", 4),
    ]));
    let entry = ctx.module().unwrap();
    let ic = VCallIc::default();
    let scalar = Value::I64(42);
    let resolved = resolve_vcall(&ctx, entry, &scalar, "Run", 0, Some(&ic)).unwrap();
    assert_eq!(target_name(&resolved), "Std.Int32.Run");
    assert_eq!(vcall_ic_hit(Some(&ic), &scalar), Some(0));
    let boxed = resolve_by_candidates(&ctx, entry, "Std.Int32", "Run", 0, true, None, None).unwrap();
    assert_eq!(local(&boxed).1, Some(1));
    let inherited = resolve_by_candidates(&ctx, entry, "Other", "Run", 0, true, None, None).unwrap();
    assert_eq!(local(&inherited).1, Some(3));
    assert!(resolve_by_candidates(&ctx, entry, "Other", "Missing", 0, false, None, None).is_none());
}

#[test]
fn primitive_bare_slot_precedes_object_and_lazy_lookup_precedes_next_spelling() {
    let ctx = VmContext::with_module(module("Entry", vec![
        method("Std.Int32.Run", 1),
        method("Std.Object.Run$0", 2),
        method("Std.Int32.Other$0", 3),
    ]));
    let entry = ctx.module().unwrap();
    let scalar = Value::I64(42);
    let bare = resolve_vcall(&ctx, entry, &scalar, "Run$0", 0, None).unwrap();
    assert_eq!(target_name(&bare), "Std.Int32.Run");
    ctx.loader().install_lazy_loader(None, 0);
    register_lazy(&ctx, method("Std.Int32.Other", 4));
    let lazy = resolve_vcall(&ctx, entry, &scalar, "Other", 0, None).unwrap();
    assert_eq!(target_name(&lazy), "Std.Int32.Other");
}

/// The interface call reaches the overload the slot alias names, not the one holding the
/// bare method name — exact key, and the erased key for a site with type arguments.
#[test]
fn iface_slot_key_dispatches_through_the_alias() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = w_object(&ctx, &[("Demo.IPlain#Get", 1), ("Demo.IFoo#Get", 1)]);

    let r = resolve_vcall(&ctx, &entry, &obj, "Demo.IPlain#Get", 1, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get$1$string");
    let r = resolve_vcall(&ctx, &entry, &obj, "Demo.IFoo<string>#Get", 1, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get$1$string", "falls back to the erased slot key");
}

#[test]
fn private_interface_requires_an_exact_slot_and_never_populates_the_host_pic() {
    let ctx = VmContext::with_module(w_module());
    let mut private = w_module();
    let key = "Demo.IFoo<string>#Get";
    let receiver = w_object(&ctx, &[("Demo.IFoo#Get", 0), (key, 1)]);
    let Value::Object(obj) = receiver else { unreachable!() };
    private.type_registry.insert("Demo.W".into(), obj.clone_type_desc());
    private.prepare_private_statics(crate::object::identity::AssemblyId(1));
    let ic = VCallIc::default();
    let resolved = resolve_frame_vcall(&ctx, &private, &receiver, key, 1, Some(&ic), &[], None).unwrap();
    assert_eq!(local(&resolved.target), (&private.functions[1] as *const Function, Some(1)));
    assert_eq!(vcall_ic_hit(Some(&ic), &receiver), None);
    for missing in ["Demo.IFoo<int>#Get", "Demo.IPlain#Get"] {
        assert!(crate::metadata::private_dispatch::instance_target(&private, obj.type_desc(), missing, 1).is_err());
    }
}

#[test]
fn private_interface_body_checks_the_local_contract_before_execution() {
    use crate::zpkg::ir::{CLASS_FLAG_INTERFACE, IfaceMethodSig, VCallInsn};
    let ctx = VmContext::with_module(w_module());
    let Value::Object(obj) = w_object(&ctx, &[]) else { unreachable!() };
    let mut contract = obj.clone_type_desc();
    let td = Arc::make_mut(&mut contract);
    td.name = "Demo.IFoo".into();
    td.class_flags = CLASS_FLAG_INTERFACE;
    let cold = td.cold_mut();
    cold.type_params = vec!["T".into()].into();
    cold.iface_methods = vec![IfaceMethodSig {
        name: "Get".into(), ret_type: "int".into(), param_types: vec!["T".into()].into(), is_static: false,
    }].into();
    for (key, argc, valid) in [
        ("Demo.IFoo<string>#Get", 1, true),
        ("Demo.IFoo<Worker>#Get", 1, true),
        ("Demo.IFoo#Get", 1, false),
        ("Demo.IFoo<@$mta:0>#Get", 1, false),
        ("Demo.IFoo<string>#Get", 0, false),
        ("Demo.IFoo<string>#Unknown", 1, false),
        ("External.IFoo<string>#Get", 1, false),
    ] {
        let mut body = method("Demo.W.Call", 0);
        body.blocks[0].instructions.push(Instruction::VCall(Box::new(VCallInsn {
            dst: 1, obj: 0, method: key.into(), args: vec![2; argc].into(), method_type_args: Box::new([]),
        })));
        let mut private = module("Plugin", vec![body]);
        private.type_registry.insert(contract.name.clone(), contract.clone());
        private.prepare_private_statics(crate::object::identity::AssemblyId(1));
        assert_eq!(crate::metadata::private_dispatch::check_body(&private, 0).is_ok(), valid, "{key}");
    }
}

/// A receiver type without a slot table (compiled before slots existed) still dispatches by
/// the bare interface method name.
#[test]
fn iface_slot_key_without_a_table_falls_back_to_the_bare_name() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = w_object(&ctx, &[]);
    let r = resolve_vcall(&ctx, &entry, &obj, "Demo.IPlain#Get", 1, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get");
}

#[test]
fn interface_view_uses_its_exact_source_slot_with_or_without_a_target_slot() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let object = w_object(&ctx, &[
        ("Demo.IFoo<@int>#Get", 0),
        ("Demo.IFoo<@string>#Get", 1),
        ("Demo.IFoo#Get", 0),
    ]);
    let Value::Object(receiver) = object else { panic!("object") };
    let make_view = |source| {
        let key = ctx.heap().alloc_str(source);
        Value::InterfaceRef(crate::object::InterfaceRef::new(ctx.heap(), receiver, key).unwrap())
    };
    let left = make_view("Demo.IFoo<@int>");
    let right = make_view("Demo.IFoo<@string>");
    assert_eq!(left, right);
    assert!(crate::corelib::core::object::obj_ref_eq(&left, &object));
    assert!(crate::corelib::core::object::obj_ref_eq(&object, &right));

    let ic = VCallIc::default();
    vcall_ic_install(&ic, receiver.type_desc().id.0, 0);
    assert!(vcall_ic_hit(Some(&ic), &object).is_some());
    assert!(vcall_ic_hit(Some(&ic), &right).is_none());
    for method in ["Demo.IFoo<@int>#Get", "Demo.IFoo<@object>#Get"] {
        let l = resolve_vcall(&ctx, &entry, &left, method, 1, Some(&ic)).unwrap();
        let r = resolve_vcall(&ctx, &entry, &right, method, 1, Some(&ic)).unwrap();
        assert_eq!(target_name(&l), "Demo.W.Get");
        assert_eq!(target_name(&r), "Demo.W.Get$1$string");
        assert!(matches!(l.this, Value::Object(_)));
        assert!(matches!(r.this, Value::Object(_)));

        for (view, expected) in [(left, 1), (right, 2)] {
            let mut regs = [Value::Null; 4];
            regs[0] = view;
            regs[1] = Value::I64(0);
            let thrown = test_vcall(
                &ctx, &entry, &mut regs, &[], 2, 0, method, &[1], Some(&ic), &[],
            ).unwrap();
            assert!(thrown.is_none());
            assert_eq!(regs[2], Value::I64(expected));
        }
    }

    let missing = make_view("Demo.IFoo<@Missing>");
    assert!(resolve_vcall(&ctx, &entry, &missing, "Demo.IFoo<@int>#Get", 1, None).is_err());
}

// ── template-key sites (fix-generic-iface-slot-dispatch) ──────────────────────

/// A template-key site (`Demo.IFoo<@$mta:0>#Get`): the callee follows the bound argument, and
/// each (receiver type, binding) the site resolved is answered from memory afterwards.
#[test]
fn template_slot_dispatch_is_remembered_per_binding() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = w_object(&ctx, &[("Demo.IFoo<@int>#Get", 0), ("Demo.IFoo<@string>#Get", 1)]);
    let receiver = receiver_type_id(&obj).unwrap();
    let ic = VCallIc::default();
    let site = "Demo.IFoo<@$mta:0>#Get";
    let ints = [Arc::from("int")];
    let strings = [Arc::from("string")];

    let r = resolve_frame_vcall(&ctx, &entry, &obj, site, 1, Some(&ic), &ints, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get");
    assert_eq!(local(&r.target), (&entry.functions[0] as *const Function, Some(0)));
    assert_eq!(ic.template_hit(receiver, "int"), Some(0));
    assert_eq!(ic.template_hit(receiver, "string"), None, "another binding is not answered yet");

    let r = resolve_frame_vcall(&ctx, &entry, &obj, site, 1, Some(&ic), &strings, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get$1$string");
    assert_eq!(ic.template_hit(receiver, "string"), Some(1));

    // The memory is what the site answers from: an entry nobody resolved makes the call.
    ic.template_install(receiver, "bool", 1);
    let bools = [Arc::from("bool")];
    let r = resolve_frame_vcall(&ctx, &entry, &obj, site, 1, Some(&ic), &bools, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get$1$string", "no slot names a `bool` argument");
    assert!(matches!(r.this, Value::Object(_)));
}

/// A class-level marker of the site is bound from the caller's receiver, like a method-level one.
#[test]
fn template_slot_dispatch_binds_class_arguments_from_the_caller() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = w_object(&ctx, &[("Demo.IFoo<@string>#Get", 1)]);
    let receiver = receiver_type_id(&obj).unwrap();
    let owner = w_object_with(&ctx, &[], &["string"]);
    let ic = VCallIc::default();
    let site = "Demo.IFoo<@$cta:0@Demo.W>#Get";

    let r = resolve_frame_vcall(&ctx, &entry, &obj, site, 1, Some(&ic), &[], Some(&owner)).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get$1$string");
    assert_eq!(ic.template_hit(receiver, "string"), Some(1));
}

/// A call the resolved definition cannot take throws, and nothing is remembered for it.
#[test]
fn template_slot_dispatch_remembers_only_a_plain_target() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let obj = w_object(&ctx, &[("Demo.IFoo<@int>#Get", 0)]);
    let receiver = receiver_type_id(&obj).unwrap();
    let ic = VCallIc::default();
    let ints = [Arc::from("int")];

    let r = resolve_frame_vcall(&ctx, &entry, &obj, "Demo.IFoo<@$mta:0>#Get", 2, Some(&ic), &ints, None).unwrap();
    assert!(matches!(r.target, VCallTarget::Thrown(_)));
    assert_eq!(ic.template_hit(receiver, "int"), None);
    // Without a site cache the call resolves exactly as before.
    let r = resolve_frame_vcall(&ctx, &entry, &obj, "Demo.IFoo<@$mta:0>#Get", 1, None, &ints, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get");
}

/// The site keeps a bounded number of bindings; past it the oldest-chosen one gives way.
#[test]
fn template_slot_memory_is_bounded() {
    let ic = VCallIc::default();
    for i in 0..8 {
        ic.template_install(7, &format!("a{i}"), i);
    }
    ic.template_install(7, "a8", 8);
    assert_eq!(ic.template_hit(7, "a0"), None, "evicted");
    assert_eq!(ic.template_hit(7, "a1"), Some(1));
    assert_eq!(ic.template_hit(7, "a8"), Some(8));
    assert_eq!(ic.template_hit(8, "a1"), None, "another receiver type");
    ic.template_install(7, "a1", 9);
    assert_eq!(ic.template_hit(7, "a1"), Some(9), "a binding seen again is replaced in place");
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_template_bindings() {
    use std::hint::black_box;
    const N: usize = 200_000;
    for (label, count, width, spread) in [
        ("mono", 1, 8, 0), ("full", 8, 8, 0), ("rotate", 9, 8, 0),
        ("mixed", 9, 8, 7), ("long", 9, 128, 0), ("skew", 9, 4, 512),
    ] {
        let keys: Vec<_> = (0..count).map(|i| {
            let extra = if i == 0 { spread } else { 0 };
            format!("{}{}", "T".repeat(width + extra), i)
        }).collect();
        let ic = VCallIc::for_template_site();
        let probe = |i: usize| {
            let key = black_box(keys[i].as_str());
            ic.template_hit(7, key).unwrap_or_else(|| {
                ic.template_install(7, key, i);
                i
            })
        };
        for i in 0..count {
            assert_eq!(probe(i), i);
        }
        let start = std::time::Instant::now();
        for i in 0..N {
            black_box(probe(i % count));
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    }
}

#[test]
fn template_eviction_replaces_receiver_bytes_and_target_across_wraps() {
    let ic = VCallIc::for_template_site();
    let keys = ["甲", "乙", "long.name<甲>", "", "xyz"];
    for (round, &key) in keys.iter().enumerate() {
        let receiver = 7 + round as u32;
        let id = round * 8;
        ic.template_install(receiver, key, id);
        assert_eq!(ic.template_hit(receiver, key), Some(id));
        if round > 0 {
            let previous = keys[round - 1];
            assert_eq!(ic.template_hit(receiver - 1, previous), None);
            assert_eq!(ic.template_hit(receiver - 1, key), None);
            assert_eq!(ic.template_hit(receiver, previous), None);
        }
        for i in 1..8 {
            ic.template_install(receiver, &format!("arg{i}"), id + i);
        }
        assert_eq!(ic.template_hit(receiver, key), Some(id));
    }
}

/// `Demo.W` carrying interned type arguments, as `ObjNew` fills them in.
fn w_object_with(ctx: &VmContext, aliases: &[(&str, usize)], targs: &[&str]) -> Value {
    let mut vtable_index = NameIndex::new();
    vtable_index.insert("Get".to_string(), 0);
    vtable_index.insert("Get$1$string".to_string(), 1);
    for &(key, slot) in aliases { vtable_index.insert(key.to_string(), slot); }
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "Demo.W".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: vec![("Get".to_string(), "Demo.W.Get".to_string()),
                     ("Get$1$string".to_string(), "Demo.W.Get$1$string".to_string())],
        owner_assembly: Default::default(), vtable_index,
        cold: None,
        id: TypeId(alloc_type_id_block(1)),
    });
    let args = targs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    ctx.heap().alloc_instance(td, crate::object::TypeArgs::intern(&args))
}

/// A function holding a template-key call and a plain one.
fn caller() -> Function {
    let call = |method: &str, mta: &[&str]| Instruction::VCall(Box::new(crate::zpkg::ir::VCallInsn {
        dst: 2,
        obj: 1,
        method: method.into(),
        args: vec![3].into_boxed_slice(),
        method_type_args: mta.iter().map(|s| Arc::from(*s)).collect(),
    }));
    Function::new(crate::zpkg::ir::Function {
        name: "Entry.Caller".to_string(),
        param_count: 1,
        ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                call("Demo.IFoo<@$mta:0>#Get", &["$mta:0"]),
                call("Demo.IPlain#Get", &[]),
            ],
            terminator: Terminator::Ret { reg: Some(2) },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 4,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

/// The resolver gives every call site a cell and marks the template one; a call through that
/// cell leaves the dispatch in it, and the next call with the same binding is served from there.
#[test]
fn resolved_template_site_dispatches_the_interpreter_call_from_its_cell() {
    let ctx = VmContext::with_module(w_module_with(vec![caller()]));
    let entry = Arc::clone(ctx.module().unwrap());
    crate::metadata::resolve::resolve_module(&entry, &ctx.resolve_services());
    let sites = &entry.functions[2].resolved.get().expect("resolved").vcall_ic;
    assert_eq!(sites.len(), 2, "every call site has a cell");
    assert!(sites[0].is_template_site());
    assert!(!sites[1].is_template_site());

    let obj = w_object(&ctx, &[("Demo.IFoo<@int>#Get", 0), ("Demo.IFoo<@string>#Get", 1)]);
    let receiver = receiver_type_id(&obj).unwrap();
    let ints = ["int".to_string()];
    let strings = ["string".to_string()];
    let mut regs = [Value::Null; 6];
    regs[1] = obj.clone();
    regs[3] = Value::I64(0);
    // The binding comes from the calling activation, as it does in interpreted code.
    let thrown = test_vcall(
        &ctx, &entry, &mut regs, &ints, 2, 1, "Demo.IFoo<@$mta:0>#Get", &[3], Some(&sites[0]), &ints,
    ).unwrap();
    assert!(thrown.is_none());
    assert_eq!(regs[2], Value::I64(1));
    assert_eq!(sites[0].template_hit(receiver, "int"), Some(0));
    assert!(vcall_ic_hit(Some(&sites[0]), &obj).is_none(), "the receiver entries stay empty");

    let thrown = test_vcall(
        &ctx, &entry, &mut regs, &strings, 2, 1, "Demo.IFoo<@$mta:0>#Get", &[3], Some(&sites[0]), &strings,
    ).unwrap();
    assert!(thrown.is_none());
    assert_eq!(regs[2], Value::I64(2), "the other binding picks the other overload");
}

/// An interface reference on a template-key site is remembered by its underlying object and the
/// interface it was projected through: that source, not the caller's binding, names the slot.
#[test]
fn template_slot_dispatch_remembers_an_interface_reference_by_its_source() {
    let ctx = VmContext::with_module(w_module());
    let entry = Arc::clone(ctx.module().unwrap());
    let object = w_object(&ctx, &[("Demo.IFoo<@int>#Get", 0), ("Demo.IFoo<@string>#Get", 1)]);
    let Value::Object(receiver) = object else { panic!("object") };
    let make_view = |source: &str| {
        let key = ctx.heap().alloc_str(source);
        Value::InterfaceRef(crate::object::InterfaceRef::new(ctx.heap(), receiver, key).unwrap())
    };
    let ic = VCallIc::default();
    let site = "Demo.IFoo<@$mta:0>#Get";
    let id = receiver.type_desc().id.0;

    let int_view = make_view("Demo.IFoo<@int>");
    let ints = [Arc::from("int")];
    let r = resolve_frame_vcall(&ctx, &entry, &int_view, site, 1, Some(&ic), &ints, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get");
    assert!(is_receiver_itself(&r.this, &object), "the callee takes the underlying object");
    assert_eq!(ic.template_hit(id, "Demo.IFoo<@int>"), Some(0));
    assert_eq!(ic.template_hit(id, "int"), None, "the binding is not what selects the slot here");

    let string_view = make_view("Demo.IFoo<@string>");
    let strings = [Arc::from("string")];
    let r = resolve_frame_vcall(&ctx, &entry, &string_view, site, 1, Some(&ic), &strings, None).unwrap();
    assert_eq!(target_name(&r), "Demo.W.Get$1$string");
    assert_eq!(ic.template_hit(id, "Demo.IFoo<@string>"), Some(1));
}

#[test]
fn erased_interface_slots_follow_the_published_definition() {
    let ctx = VmContext::new();
    let old = object(&ctx, "Demo.Box", "Old", "Demo.Box.Old");
    let Value::Object(old) = old else { panic!("expected object") };
    let mut caller = module("Caller", vec![]);
    let mut definition = old.type_desc().clone();
    caller.type_registry.insert(definition.name.clone(), Arc::new(definition.clone()));
    definition.vtable_index.insert("Demo.I#Get".to_owned(), 0);
    definition.vtable[0] = ("Current".into(), "Demo.Box.Current".into());
    let published = Arc::new(definition);
    ctx.types().publish(&published);

    let closed = object(&ctx, "Demo.Box<int>", "Other", "Demo.Box.Other");
    assert_eq!(resolve_iface_slot::<true>(&ctx, &caller, &closed, "Demo.I#Get").as_deref(), Some("Current"));
    let own = object(&ctx, "Demo.Box<int>", "Demo.I#Get", "Demo.Box.Local");
    assert_eq!(resolve_iface_slot::<true>(&ctx, &caller, &own, "Demo.I#Get").as_deref(), Some("Demo.I#Get"));
}

#[cfg(feature = "interp")]
#[test]
fn imported_receiver_uses_the_bound_virtual_slot_without_caching_a_host_id() {
    use crate::metadata::private_imports::SharedTarget;
    let ctx = VmContext::with_module(module("Host", vec![method("Demo.Entry.Run$0", 1)]));
    ctx.loader().install_lazy_loader(None, 0);
    let receiver = object(&ctx, "Demo.Entry", "Run", "Demo.Entry.Run$0");
    let Value::Object(obj) = receiver else { unreachable!() };
    let mut run = method("Demo.Entry.Run$0", 7);
    run.param_types = Box::new(["Demo.Entry".into()]);
    let mut dep = module("Library", vec![run]);
    dep.type_registry.insert("Demo.Entry".into(), obj.clone_type_desc());
    let assembly = ctx.loader().load_reflection_fixture(dep);
    let target = SharedTarget { assembly, module: ctx.loader().assembly_module(assembly).unwrap() };
    let mut caller = module("Caller", vec![]);
    caller.prepare_private_statics(crate::object::identity::AssemblyId(23));
    let imports = &mut caller.private.as_mut().unwrap().imports;
    imports.bind("lib.zbin".into(), target, Value::Null);
    imports.fixture_symbol("lib.zbin", "Demo.Entry");
    let ic = VCallIc::default();
    let mut regs = [receiver, Value::Null];
    for _ in 0..2 {
        assert!(test_vcall(&ctx, &caller, &mut regs, &[], 1, 0, "Run", &[], Some(&ic), &[]).unwrap().is_none());
        assert!(matches!(regs[1], Value::I64(7)));
        assert_eq!(vcall_ic_hit(Some(&ic), &receiver), None);
    }
}

#[test]
fn private_inheritance_rejects_missing_cyclic_and_unrelated_declarations() {
    use crate::metadata::private_dispatch::{constructible, instance_target};
    let ctx = VmContext::new();
    let Value::Object(obj) = object(&ctx, "Demo.Leaf", "Run", "Demo.Other.Run") else { unreachable!() };
    let mut leaf = obj.type_desc().clone();
    leaf.base_name = Some("Demo.Base".into());
    let mut dep = module("Library", vec![method("Demo.Other.Run", 7)]);
    let leaf = Arc::new(leaf);
    dep.type_registry.insert(leaf.name.clone(), leaf.clone());
    assert!(!constructible(&dep, &leaf));
    let mut base = (*leaf).clone();
    base.name = "Demo.Base".into();
    base.base_name = Some(leaf.name.clone());
    dep.type_registry.insert(base.name.clone(), Arc::new(base.clone()));
    assert!(!constructible(&dep, &leaf));
    base.base_name = Some("Std.Object".into());
    dep.type_registry.insert(base.name.clone(), Arc::new(base.clone()));
    assert!(constructible(&dep, &leaf));
    assert!(!constructible(&dep, &(*leaf).clone()));
    base.name = "Demo.Other".into();
    dep.type_registry.insert(base.name.clone(), Arc::new(base));
    dep.prepare_private_statics(crate::object::identity::AssemblyId(23));
    assert!(instance_target(&dep, &leaf, "Run", 0).unwrap_err().contains("Invalid private method owner"));
}

#[test]
fn shared_slots_require_a_declared_member_and_compatible_override() {
    use crate::metadata::private_imports::SharedTarget;
    use crate::object::identity::AssemblyId;
    use crate::zpkg::ir::{METHOD_FLAG_SEALED, METHOD_FLAG_VIRTUAL};
    let ctx = VmContext::new();
    let Value::Object(base) = object(&ctx, "Base", "Run", "Base.Run") else { unreachable!() };
    let Value::Object(child) = object(&ctx, "Child", "Run", "Child.Run") else { unreachable!() };
    let mut td = child.type_desc().clone();
    td.base_name = Some("Base".into());
    td.vtable_index.insert("Extra".into(), 1);
    td.vtable.push(("Extra".into(), "Child.Extra".into()));
    let td = Arc::new(td);
    for (flags, child_flags, ret, expected) in [
        (0, 0, "int", Some("Base.Run")),
        (METHOD_FLAG_VIRTUAL, 0, "int", Some("Base.Run")),
        (METHOD_FLAG_VIRTUAL, METHOD_FLAG_VIRTUAL, "int", Some("Child.Run")),
        (METHOD_FLAG_VIRTUAL, METHOD_FLAG_VIRTUAL, "string", None),
        (METHOD_FLAG_VIRTUAL | METHOD_FLAG_SEALED, METHOD_FLAG_VIRTUAL, "int", None),
    ] {
        let mut declared = method("Base.Run", 1);
        declared.param_types = Box::new(["Base".into()]);
        declared.method_flags = flags;
        let mut implementation = method("Child.Run", 2);
        implementation.param_types = Box::new(["Child".into()]);
        implementation.ret_type = ret.into();
        implementation.method_flags = child_flags;
        let mut library = module("Shared", vec![declared, implementation, method("Child.Extra", 3)]);
        library.type_registry.insert("Base".into(), base.clone_type_desc());
        library.type_registry.insert("Child".into(), td.clone());
        let target = SharedTarget { assembly: AssemblyId(1), module: Arc::new(library) };
        let mut caller = module("Caller", vec![]);
        caller.prepare_private_statics(AssemblyId(2));
        let imports = &mut caller.private.as_mut().unwrap().imports;
        imports.bind("lib.zbin".into(), target.clone(), Value::Null);
        imports.fixture_symbol("lib.zbin", "Base");
        let bound = target.bind_virtual(&caller, &td, "Run");
        assert_eq!(bound.as_ref().ok().map(|c| c.function().name.as_str()), expected);
        assert!(target.bind_virtual(&caller, &td, "Extra").is_err());
        caller.private.as_mut().unwrap().imports.fixture_symbol("lib.zbin", "Child");
        if child_flags == 0 {
            assert!(target.bind_virtual(&caller, &td, "Run").unwrap_err().contains("Ambiguous"));
        }
    }
}

#[test]
fn receiver_slot_precedes_definition_and_exact_only_skips_erasure() {
    let ctx = VmContext::new();
    let mut caller = module("Caller", vec![]);
    let key = "Demo.IFoo<string>#Get";
    let erased = "Demo.IFoo#Get";
    let Value::Object(def) = object(&ctx, "Demo.Box", key, "Demo.Box.Current") else { panic!() };
    caller.type_registry.insert("Demo.Box".into(), Arc::new(def.type_desc().clone()));
    let closed = object(&ctx, "Demo.Box<int>", erased, "Demo.Box.Local");
    assert_eq!(resolve_iface_slot::<true>(&ctx, &caller, &closed, key).as_deref(), Some(erased));
    assert_eq!(resolve_iface_slot::<false>(&ctx, &caller, &closed, key).as_deref(), Some(key));
    let both = w_object(&ctx, &[(key, 1), (erased, 0)]);
    assert_eq!(resolve_iface_slot::<true>(&ctx, &caller, &both, key).as_deref(), Some("Get$1$string"));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_interface_slots() {
    use std::hint::black_box;
    let ctx = VmContext::new();
    let mut caller = w_module();
    let key = "Demo.IFoo<Demo.Box<int>,string>#Get";
    let erased = "Demo.IFoo#Get";
    let Value::Object(def) = object(&ctx, "Demo.Box", erased, "Demo.Box.Get") else { panic!() };
    caller.type_registry.insert("Demo.Box".into(), Arc::new(def.type_desc().clone()));
    let closed = object(&ctx, "Demo.Box<int>", "Other", "Demo.Box.Other");
    let exact = w_object(&ctx, &[(key, 1), (erased, 0)]);
    let fallback = w_object(&ctx, &[(erased, 0)]);
    for (label, obj, slot, allow, expected) in [
        ("exact", &exact, key, true, Some("Get$1$string")),
        ("erased", &fallback, key, true, Some("Get")),
        ("definition", &closed, key, true, Some(erased)),
        ("missing", &fallback, "Demo.IMissing<int>#Get", true, None),
        ("plain", &fallback, erased, true, Some("Get")),
        ("strict", &fallback, key, false, None),
    ] {
        let probe = || if black_box(allow) {
            resolve_iface_slot::<true>(&ctx, &caller, black_box(obj), black_box(slot))
        } else {
            resolve_iface_slot::<false>(&ctx, &caller, black_box(obj), black_box(slot))
        };
        assert_eq!(probe().as_deref(), expected);
        let start = std::time::Instant::now();
        for _ in 0..500_000 {
            black_box(probe());
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 2_000.0);
    }
}

fn projected_receiver(ctx: &VmContext, obj: Value, source: &str, legacy: &str) -> Value {
    let heap = ctx.heap();
    Value::InterfaceRef(crate::object::InterfaceRef::project(
        heap, obj, heap.alloc_str(source), heap.alloc_str(legacy), heap.alloc_str("Demo.IFoo<@object>"),
    ).unwrap())
}

#[test]
fn projected_slot_keeps_the_original_legacy_owner_after_reprojection() {
    let ctx = VmContext::with_module(w_module());
    let _guard = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let entry = ctx.module().unwrap();
    let obj = w_object(&ctx, &[("Demo.IFoo<string>#Get", 1), ("Demo.IFoo<@object>#Get", 0)]);
    let first = projected_receiver(&ctx, obj, "Demo.IFoo<@string>", "Demo.IFoo<string>");
    let heap = ctx.heap();
    let view = crate::object::InterfaceRef::project(
        heap, first, heap.alloc_str("Demo.IFoo<@object>"), heap.alloc_str("Demo.IFoo<object>"),
        heap.alloc_str("Demo.IFoo<@dynamic>"),
    ).unwrap();
    assert!(view.matches_target("Demo.IFoo<@object>"));
    let second = Value::InterfaceRef(view);
    for key in ["Demo.IFoo<@string>#Get", "Demo.IFoo<string>#Get", "Demo.IFoo<@object>#Get"] {
        let result = resolve_vcall(&ctx, entry, &second, key, 1, None).unwrap();
        assert_eq!(target_name(&result), "Demo.W.Get$1$string");
        assert!(is_receiver_itself(&result.this, &obj));
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_projected_slots() {
    use std::hint::black_box;
    let ctx = VmContext::with_module(w_module());
    let entry = ctx.module().unwrap();
    let obj = w_object(&ctx, &[("Demo.IFoo<@string>#Get", 1), ("Demo.IFoo<@object>#Get", 0)]);
    let source = projected_receiver(&ctx, obj, "Demo.IFoo<@string>", "Demo.IFoo<string>");
    let old = w_object(&ctx, &[("Demo.IFoo<string>#Get", 1), ("Demo.IFoo<@object>#Get", 0)]);
    let legacy = projected_receiver(&ctx, old, "Demo.IFoo<@string>", "Demo.IFoo<string>");
    for (label, view, key, expected) in [
        ("same", source, "Demo.IFoo<@string>#Get", "Demo.W.Get$1$string"),
        ("different", source, "Demo.IFoo<@object>#Get", "Demo.W.Get$1$string"),
        ("legacy", legacy, "Demo.IFoo<@object>#Get", "Demo.W.Get$1$string"),
        ("legacy_same", legacy, "Demo.IFoo<string>#Get", "Demo.W.Get$1$string"),
        ("unrelated", source, "Demo.IBar<int>#Get", "Demo.W.Get"),
        ("bare", source, "Get", "Demo.W.Get"),
    ] {
        let probe = || resolve_vcall(&ctx, entry, black_box(&view), black_box(key), 1, None).unwrap();
        assert_eq!(target_name(&probe()), expected);
        let start = std::time::Instant::now();
        for _ in 0..200_000 {
            black_box(probe());
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 5_000.0);
    }
}

#[test]
fn projected_slot_borrows_identical_keys_and_preserves_the_member_suffix() {
    let method = "例.容器<@甲>#取值$1$string";
    let (interface, _) = method.rsplit_once('#').unwrap();
    let mut scratch = String::new();
    let key = projected_slot_key(method, interface, interface, &mut scratch);
    assert!(std::ptr::eq(key, method));
    assert_eq!(scratch.capacity(), 0);
    assert_eq!(projected_slot_key(method, interface, "例.容器<@乙>", &mut scratch), "例.容器<@乙>#取值$1$string");
    let capacity = scratch.capacity();
    assert_eq!(projected_slot_key(method, interface, "例.容器", &mut scratch), "例.容器#取值$1$string");
    assert_eq!(scratch.capacity(), capacity);
}

#[test]
fn template_slot_normalizes_nested_and_multiple_arguments_before_lookup() {
    let ctx = VmContext::with_module(w_module());
    let entry = ctx.module().unwrap();
    let obj = w_object(&ctx, &[("例.接口<@Pair<int,string[]>,long?>#Get", 1), ("例.接口#Get", 0)]);
    let site = "例.接口<@$mta:0,$mta:1>#Get";
    let args = [Arc::from("Pair<Std.Int32, str[]>"), Arc::from("i64?")];
    let call = |args: &[Arc<str>]| resolve_frame_vcall(&ctx, entry, &obj, site, 1, None, args, None).unwrap();
    assert_eq!(target_name(&call(&args)), "Demo.W.Get$1$string");
    assert_eq!(target_name(&call(&[])), "Demo.W.Get");
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_template_keys() {
    use std::hint::black_box;
    const N: usize = 200_000;
    let ctx = VmContext::with_module(w_module());
    let entry = ctx.module().unwrap();
    let obj = w_object(&ctx, &[
        ("Demo.IFoo<@int>#Get", 1), ("Demo.IFoo<@Pair<int,string[]>>#Get", 1),
        ("Demo.IFoo<@int,long>#Get", 1), ("Demo.IFoo#Get", 1),
    ]);
    let site = "Demo.IFoo<@$mta:0>#Get";
    for (label, method, args, cached) in [
        ("plain", site, vec!["int"], false),
        ("alias", site, vec!["Std.Int32"], false),
        ("nested", site, vec!["Pair<i32, str[]>"], false),
        ("multi", "Demo.IFoo<@$mta:0,$mta:1>#Get", vec!["int", "i64"], false),
        ("unbound", site, vec![], false),
        ("hit", site, vec!["int"], true),
    ] {
        let args: Vec<Arc<str>> = args.into_iter().map(Arc::from).collect();
        let ic = VCallIc::for_template_site();
        let probe = || resolve_frame_vcall(
            &ctx, entry, &obj, black_box(method), 1, cached.then_some(&ic), black_box(&args), None,
        ).unwrap();
        assert_eq!(target_name(&probe()), "Demo.W.Get$1$string");
        let start = std::time::Instant::now();
        for _ in 0..N {
            black_box(probe());
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    }
}
