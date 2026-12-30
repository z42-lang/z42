//! P1-2 PR 7: package string pools go into the VM's `StrTable`, so a `ConstStr` in entry-module
//! or lazily loaded code is one id space, interned once per VM and rooted by the table.

use super::*;
use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, Instruction, Terminator};
use crate::loader::package::DecodedProgram;
use crate::object::tokens::FnId;
use crate::zpkg::ir::ExecMode;
use crate::object::Str;
use crate::object::Value;
use crate::vm::VmContext;

/// `string F() { return <pool[idx]>; }`
fn const_str_fn(name: &str, idx: u32) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "string".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::ConstStr { dst: 0, idx }],
            terminator: Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 1,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn module(name: &str, pool: &[&str], functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: name.to_string(),
        string_pool: pool.iter().map(|s| s.to_string()).collect(),
        classes: vec![],
        func_index,
    }, functions, Default::default())
}

fn package(name: &str, pool: &[&str], functions: Vec<Function>) -> DecodedProgram {
    DecodedProgram {
        module: module(name, pool, functions),
        entry_hint: None,
        dependencies: vec![],
        import_namespaces: vec![],
        impl_pairs: vec![],
        package_name: Some(name.to_lowercase()),
        package_version: None,
        content_id: None,
    }
}

fn register(ctx: &VmContext, decoded: DecodedProgram) {
    ctx.core().loader().lazy_loader.write().as_mut().expect("loader installed")
        .register_loaded_program(decoded)
        .expect("register package");
}

fn const_operand(f: &Function) -> u32 {
    match f.blocks[0].instructions[0] {
        Instruction::ConstStr { idx, .. } => f.resolve_str_id(idx),
        _ => unreachable!(),
    }
}

/// Run `f` in the interpreter against the VM's entry module; its returned string.
fn run(ctx: &VmContext, f: &Function) -> Str {
    let entry = Arc::clone(ctx.module().expect("entry module"));
    match crate::exec::engine::run_returning(ctx, &entry, f, &[]).expect("runs") {
        Some(Value::Str(s)) => s,
        other => panic!("expected a string, got {other:?}"),
    }
}

fn same(a: Str, b: Str) -> bool {
    a.var_ref().ptr_eq(&b.var_ref())
}

/// Entry module with pool `["e0", "e1"]` and `Entry.F$0` returning `"e1"`, loader installed.
fn entry_ctx() -> std::pin::Pin<Box<VmContext>> {
    let ctx = VmContext::with_module(module("Entry", &["e0", "e1"], vec![const_str_fn("Entry.F$0", 1)]));
    ctx.loader().install_lazy_loader(None, 2);
    ctx
}

#[test]
fn direct_load_publishes_the_packed_pool_without_building_local_indices() {
    use crate::loader::package::decode::Registration;

    let raw = include_bytes!("../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-multi-module/source.zpkg");
    let editable = crate::loader::decode_program_bytes(raw).unwrap();
    let direct = Registration::from_bytes(raw).unwrap();
    let pool = Arc::downgrade(direct.packed.as_ref().unwrap());
    assert!(direct.program.module.string_pool.is_empty());
    assert!(direct.program.module.func_index.is_empty());
    assert!(!editable.module.string_pool.is_empty());
    assert_eq!(editable.module.func_index.len(), editable.module.functions.len());
    assert_eq!(direct.program.content_id, editable.content_id);
    assert_eq!(direct.program.impl_pairs, editable.impl_pairs);

    let ctx = entry_ctx();
    ctx.core().loader().lazy_loader.write().as_mut().unwrap().register_loaded_program(direct).unwrap();
    for f in &editable.module.functions {
        let registered = ctx.loader().try_lookup_function(&f.name).unwrap();
        assert!(registered.is_body_lazy());
        assert_eq!(registered.str_base(), 2);
    }
    ctx.loader().uninstall_lazy_loader();
    let table = &ctx.core().runtime().strings;
    let packed = pool.upgrade().unwrap();
    assert_eq!(table.len(), 2 + editable.module.string_pool.len());
    for (i, text) in packed.iter().enumerate() {
        let slot = table.text(2 + i as u32).unwrap();
        assert!(std::ptr::eq(slot, text));
        assert_eq!(slot, editable.module.string_pool[i]);
    }
}

#[test]
fn direct_file_and_byte_loads_resolve_the_same_deferred_literal_once() {
    use crate::pal::fs::MemoryFs;

    let raw = include_bytes!("../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg");
    let expected = crate::loader::decode_program_bytes(raw).unwrap();
    let fs = Arc::new(MemoryFs::new());
    fs.mount("/demo.zpkg", raw.to_vec());
    let strings = Arc::new(StrTable::new(None));
    let mut loader = LazyLoader::new(vec![], 5, vec![], vec![]);
    loader.set_str_table(Arc::clone(&strings));
    loader.set_vfs(fs);
    loader.load_module_from_path("/demo.zpkg").unwrap();
    loader.load_module_from_bytes(raw).unwrap();
    assert_eq!(strings.len(), 5 + expected.module.string_pool.len());
    let mut found = false;
    for f in &expected.module.functions {
        let registered = loader.registered_function(&f.name).unwrap();
        assert!(registered.is_body_lazy());
        for block in &registered.body().blocks {
            for instruction in &block.instructions {
                if let Instruction::ConstStr { idx, .. } = instruction {
                    let id = registered.resolve_str_id(*idx);
                    assert_eq!(id, 5 + idx);
                    assert_eq!(strings.text(id), Some("hi"));
                    found = true;
                }
            }
        }
    }
    assert!(found);
}

#[test]
fn direct_and_editable_loads_report_the_same_invalid_package() {
    let raw = include_bytes!("../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg");
    let mut loader = LazyLoader::new(vec![], 2, vec![], vec![]);
    for bad in [&raw[..3], &raw[..raw.len() / 2], b"NOPE"] {
        let expected = crate::loader::decode_program_bytes(bad).err().unwrap();
        let actual = loader.load_module_from_bytes(bad).unwrap_err();
        assert_eq!(format!("{actual:#}"), format!("{expected:#}"));
        assert_eq!(loader.strings.len(), 2);
        assert!(loader.loaded_zpkgs.is_empty());
    }
}

#[test]
fn package_pools_are_appended_and_operands_shifted_into_the_vm_id_space() {
    let ctx = entry_ctx();
    register(&ctx, package("P1", &["a", "b"], vec![const_str_fn("P1.F$0", 1)]));
    register(&ctx, package("P2", &["c"], vec![const_str_fn("P2.F$0", 0)]));
    let strings = &ctx.core().runtime().strings;
    assert_eq!(strings.len(), 5, "entry 2 + P1 2 + P2 1");
    let p1 = ctx.loader().try_lookup_function("P1.F$0").expect("registered");
    let p2 = ctx.loader().try_lookup_function("P2.F$0").expect("registered");
    assert_eq!(const_operand(&p1), 3);
    assert_eq!(const_operand(&p2), 4);
    assert_eq!(strings.text(3), Some("b"));
    assert_eq!(strings.text(4), Some("c"));
}

#[test]
fn lazy_and_entry_literals_are_interned_once_and_then_hit() {
    let ctx = entry_ctx();
    register(&ctx, package("P1", &["a", "b"], vec![const_str_fn("P1.F$0", 1)]));
    let lazy = ctx.loader().try_lookup_function("P1.F$0").expect("registered");
    let entry_fn = &ctx.module().expect("entry").functions[0];

    let l1 = run(&ctx, &lazy);
    let l2 = run(&ctx, &lazy);
    assert_eq!(l1.as_str(), "b");
    assert!(same(l1, l2), "second execution reuses the interned string");
    let e1 = run(&ctx, entry_fn);
    let e2 = run(&ctx, entry_fn);
    assert_eq!(e1.as_str(), "e1");
    assert!(same(e1, e2));
    assert_eq!(ctx.core().runtime().strings.interned_count(), 2, "one per executed id");
    assert!(same(ctx.core().runtime().strings.get(3).expect("interned"), l1));
}

#[test]
fn reinstalling_the_loader_never_reuses_string_ids() {
    let ctx = entry_ctx();
    register(&ctx, package("P1", &["a", "b"], vec![const_str_fn("P1.F$0", 1)]));
    let old = ctx.loader().try_lookup_function("P1.F$0").expect("registered");
    assert_eq!(old.id.get(), Some(FnId(1)));

    ctx.loader().install_lazy_loader(None, 2);
    register(&ctx, package("P2", &["x", "y"], vec![const_str_fn("P2.F$0", 1)]));
    let new = ctx.loader().try_lookup_function("P2.F$0").expect("registered");
    assert_eq!(const_operand(&new), 5, "the new loader numbers after the old one's ids");
    assert_eq!(run(&ctx, &old).as_str(), "b", "an old function still reads its own literal");
    assert_eq!(run(&ctx, &new).as_str(), "y");
}

#[test]
fn interned_literals_survive_a_collection() {
    let ctx = VmContext::with_module(module("Entry", &["kept"], vec![]));
    let entry = Arc::clone(ctx.module().expect("entry"));
    let heap = ctx.heap();
    heap.set_mode(crate::gc::GcMode::StwMarkSweep);
    let kept = crate::exec::ops::const_string::load(&ctx, &entry, 0).expect("in range");
    let dropped = heap.alloc_str("dropped"); // control: held by nothing the GC sees
    heap.force_collect();
    assert!(!dropped.var_ref().is_live(), "control: an unrooted string is swept");
    assert!(kept.var_ref().is_live(), "the string table roots its interned strings");
    assert_eq!(kept.as_str(), "kept");
    assert!(same(crate::exec::ops::const_string::load(&ctx, &entry, 0).expect("in range"), kept));
}

#[test]
fn threads_of_one_vm_share_a_literal_and_two_vms_do_not() {
    let a = VmContext::with_module(module("Entry", &["lit"], vec![]));
    let a2 = VmContext::new_with_core(a.core_arc());
    let b = VmContext::with_module(module("Entry", &["lit"], vec![]));
    let (ma, mb) = (Arc::clone(a.module().expect("entry")), Arc::clone(b.module().expect("entry")));

    let sa = crate::exec::ops::const_string::load(&a, &ma, 0).expect("in range");
    let sa2 = crate::exec::ops::const_string::load(&a2, &ma, 0).expect("in range");
    assert!(same(sa, sa2), "one interned string per VM");
    let sb = crate::exec::ops::const_string::load(&b, &mb, 0).expect("in range");
    assert!(!same(sa, sb), "a VM interns into its own heap");
    assert_eq!(sb.as_str(), "lit");
    assert_eq!(a.core().runtime().strings.interned_count(), 1);
    assert_eq!(b.core().runtime().strings.interned_count(), 1);
    // `b` cannot reach `a`'s module through its table.
    assert!(!b.core().runtime().strings.is_entry(&ma));
}

#[test]
fn a_module_other_than_the_entry_reads_its_own_pool_uncached() {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 1);
    let foreign = module("Foreign", &["own"], vec![]);
    let s1 = crate::exec::ops::const_string::load(&ctx, &foreign, 0).expect("in its pool");
    let s2 = crate::exec::ops::const_string::load(&ctx, &foreign, 0).expect("in its pool");
    assert_eq!(s1.as_str(), "own");
    assert!(!same(s1, s2), "no cache key for a foreign module's own pool");
    assert_eq!(ctx.core().runtime().strings.interned_count(), 0);

    // Past its pool: a lazily loaded package's id, interned in the table.
    register(&ctx, package("P1", &["pkg"], vec![]));
    let p1 = crate::exec::ops::const_string::load(&ctx, &foreign, 1).expect("package id");
    assert_eq!(p1.as_str(), "pkg");
    assert!(same(p1, crate::exec::ops::const_string::load(&ctx, &foreign, 1).expect("package id")));
    assert!(crate::exec::ops::const_string::load(&ctx, &foreign, 2).is_none());
}
