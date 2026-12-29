//! Inline string `Length` / `CharAt` intrinsics through `OptimizingEngineApi`.
//!
//! Each case compiles a tiny caller with the real translator, runs it natively and
//! on the interpreter, and checks (a) the two agree — value or exception text — and
//! (b) which path the JIT took: the slow path is the site's helper, which dispatches
//! the `Std.String` wrapper and so bumps that function's tier-up counter; the inline
//! path never touches it.

use super::test_support::{
    call_fn, default_config, install, invoke_baseline, resolve_id, slot_probe,
};
use crate::exec::ir_lower::lookup::StrIntrinsic;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::tokens::TypeId;
use crate::object::{string::jit_layout, Str, TypeDesc, Value};
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, BuiltinInsn, CallInsn, Instruction, Terminator, VCallInsn};
use crate::zpkg::IrType;
use std::sync::Arc;

const GET_LENGTH: usize = 0;
const CHAR_AT: usize = 1;
const GET_ITEM: usize = 2;
const GET_BYTE_LENGTH: usize = 3;
const LEN_VCALL: usize = 4;
const AT_CALL: usize = 5;
const AT_VCALL: usize = 6;
const BYTE_LEN_VCALL: usize = 7;
const BYTE_LEN_CALL: usize = 8;
const EQ_STR: usize = 9;
const NE_STR: usize = 10;
const EQ_STR_BR: usize = 11;
const NE_STR_BR: usize = 12;
const INDEX_OF: usize = 13;
const INDEX_OF_VCALL: usize = 14;
const INDEX_OF_CALL: usize = 15;

fn func(name: &str, params: usize, regs: &[IrType], instr: Instruction, ret: u32) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: params,
        ret_type: "i64".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![instr],
            terminator: Terminator::Ret { reg: Some(ret) },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: regs.len().saturating_sub(1) as u32,
        cold: None,
        reg_types: regs.into(),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn func_cmp_branch(name: &str, cmp: Instruction) -> Function {
    use IrType::*;
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: 2,
        ret_type: "i64".to_string(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![cmp],
                terminator: Terminator::BrCond {
                    cond: 2,
                    true_label: "yes".into(),
                    false_label: "no".into(),
                },
            },
            BasicBlock {
                label: "yes".into(),
                instructions: vec![Instruction::ConstI64 { dst: 3, val: 1 }],
                terminator: Terminator::Ret { reg: Some(3) },
            },
            BasicBlock {
                label: "no".into(),
                instructions: vec![Instruction::ConstI64 { dst: 3, val: 0 }],
                terminator: Terminator::Ret { reg: Some(3) },
            },
        ],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 3,
        cold: None,
        reg_types: vec![Str, Str, Bool, I64].into(),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn builtin(dst: u32, name: &str, args: &[u32]) -> Instruction {
    Instruction::Builtin(Box::new(BuiltinInsn { dst, name: name.into(), args: args.into() }))
}
fn call(dst: u32, f: &str, args: &[u32]) -> Instruction {
    Instruction::Call(Box::new(CallInsn {
        dst,
        func: f.into(),
        args: args.into(),
        method_type_args: Box::new([]),
    }))
}
fn vcall(dst: u32, obj: u32, m: &str, args: &[u32]) -> Instruction {
    Instruction::VCall(Box::new(VCallInsn {
        dst,
        obj,
        method: m.into(),
        args: args.into(),
        method_type_args: Box::new([]),
    }))
}

fn std_string_type() -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        id: TypeId::UNRESOLVED,
        name: "Std.String".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index: Default::default(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: Default::default(),
        cold: None,
    })
}

/// The `Std.String` wrappers as z42c emits them, plus callers for `Length`,
/// `ByteLength`, `CharAt`, and string equality.
fn module() -> Module {
    use IrType::*;
    let functions = vec![
        func("Std.String.get_Length", 1, &[Str, I64], builtin(1, "__str_length", &[0]), 1),
        func("Std.String.CharAt", 2, &[Str, I64, Char], builtin(2, "__str_char_at", &[0, 1]), 2),
        func("Std.String.get_Item", 2, &[Str, I64, Char], call(2, "Std.String.CharAt", &[0, 1]), 2),
        func("Std.String.get_ByteLength", 1, &[Str, I64], builtin(1, "__str_byte_length", &[0]), 1),
        func("T.Len", 1, &[Str, I64], vcall(1, 0, "get_Length", &[]), 1),
        func("T.At", 2, &[Str, I64, Char], call(2, "Std.String.get_Item", &[0, 1]), 2),
        func("T.AtV", 2, &[Str, I64, Char], vcall(2, 0, "CharAt", &[1]), 2),
        func("T.ByteLenV", 1, &[Str, I64], vcall(1, 0, "get_ByteLength", &[]), 1),
        func("T.ByteLenC", 1, &[Str, I64], call(1, "Std.String.get_ByteLength", &[0]), 1),
        func("T.Eq", 2, &[Str, Str, Bool], Instruction::Eq { dst: 2, a: 0, b: 1 }, 2),
        func("T.Ne", 2, &[Str, Str, Bool], Instruction::Ne { dst: 2, a: 0, b: 1 }, 2),
        func_cmp_branch("T.EqBr", Instruction::Eq { dst: 2, a: 0, b: 1 }),
        func_cmp_branch("T.NeBr", Instruction::Ne { dst: 2, a: 0, b: 1 }),
        func("Std.String.IndexOf", 2, &[Str, Str, I64], builtin(2, "__str_index_of", &[0, 1]), 2),
        func("T.IndexOfV", 2, &[Str, Str, I64], vcall(2, 0, "IndexOf", &[1]), 2),
        func("T.IndexOfC", 2, &[Str, Str, I64], call(2, "Std.String.IndexOf", &[0, 1]), 2),
    ];
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    let mut type_registry = rustc_hash::FxHashMap::default();
    type_registry.insert("Std.String".to_string(), std_string_type());
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "T".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        type_registry,
    )
}

fn test_catalog() -> &'static crate::metadata::builtin_catalog::BuiltinCatalog {
    static CATALOG: std::sync::OnceLock<&'static crate::metadata::builtin_catalog::BuiltinCatalog> =
        std::sync::OnceLock::new();
    CATALOG.get_or_init(|| crate::vm::VmContext::new().core().runtime().builtins)
}

/// Value or exception, as text — the parity currency between the two engines.
fn show(v: Value) -> String {
    match v {
        Value::Str(s) => thrown(s.as_str()),
        other => format!("{other:?}"),
    }
}
fn thrown(msg: &str) -> String {
    format!("throw {}", msg.lines().next().unwrap_or(""))
}

/// Run caller `idx` on the JIT (`init_pending`: a package initializer is pending,
/// which closes the inline gate). Returns the outcome and whether the slow path ran.
fn run_jit(m: &Module, idx: usize, args: &[Value], init_pending: bool) -> (String, bool) {
    let vm = VmContext::new();
    // Register `Std.String` (no static constructor) so production `CompileLookup`
    // recognizes `Std.String.*` as barrier-free and inlines the string intrinsics.
    vm.loader().install_lazy_loader(None, 0);
    vm.core()
        .loader()
        .lazy_loader
        .write()
        .as_mut()
        .unwrap()
        .insert_type("Std.String".into(), std_string_type());
    crate::metadata::resolve::resolve_function_tokens(&m.functions[idx], m, &vm.resolve_services());
    install(&vm, m, default_config()).expect("install");
    if init_pending {
        use crate::metadata::statics::CctorRegistry;
        let reg = std::sync::Arc::as_ptr(&vm.core().runtime().cctors) as *const u8;
        let pending = unsafe {
            &*(reg.add(CctorRegistry::MODULE_PENDING_OFFSET) as *const std::sync::atomic::AtomicUsize)
        };
        pending.store(1, std::sync::atomic::Ordering::Relaxed);
    }
    assert!(resolve_id(&vm, idx), "compile caller");
    let vcall_before = crate::exec::services::dispatch_vcall_slow_hits();
    let out = match call_fn(&vm, m, &m.functions[idx], args) {
        Ok(ExecOutcome::Returned(v)) => show(v.unwrap_or(Value::Null)),
        Ok(ExecOutcome::Thrown(v)) => show(v),
        Ok(ExecOutcome::Suspended) => "suspended".into(),
        Err(e) => thrown(&e.to_string()),
    };
    let slow = [GET_LENGTH, CHAR_AT, GET_ITEM, GET_BYTE_LENGTH, INDEX_OF]
        .iter()
        .any(|&w| slot_probe(&vm, w).0 > 0)
        || crate::exec::services::dispatch_vcall_slow_hits() > vcall_before;
    (out, slow)
}

fn run_interp(m: &Module, idx: usize, args: &[Value]) -> String {
    let vm = VmContext::new();
    match invoke_baseline(&vm, m, &m.functions[idx], args) {
        Ok(ExecOutcome::Returned(v)) => show(v.unwrap_or(Value::Null)),
        Ok(ExecOutcome::Thrown(v)) => show(v),
        Ok(ExecOutcome::Suspended) => "suspended".into(),
        Err(e) => thrown(&e.to_string()),
    }
}

/// Assert JIT == interp for `args`, and that the JIT took the inline path iff `inline`.
fn check(idx: usize, args: &[Value], inline: bool, expect: &str) {
    let m = module();
    let interp = run_interp(&m, idx, args);
    let (jit, slow) = run_jit(&m, idx, args, false);
    assert_eq!(jit, interp, "{}({args:?}): jit vs interp", m.functions[idx].name);
    assert!(jit.contains(expect), "{}({args:?}) = {jit}, expected {expect}", m.functions[idx].name);
    assert_eq!(!slow, inline, "{}({args:?}): inline path taken?", m.functions[idx].name);
}

fn s(text: &str) -> Value {
    Value::Str(Str::new_leaked(text))
}

#[test]
fn string_identity_and_content_comparisons_match_the_interpreter() {
    let m = module();
    let shared = s("shared");
    for args in [
        [shared.clone(), shared],
        [s(""), s("")],
        [s("独立分配"), s("独立分配")],
        [s("left"), s("right")],
        [s("same"), s("diff")],
        [s("short"), s("longer")],
    ] {
        for idx in [EQ_STR, NE_STR, EQ_STR_BR, NE_STR_BR] {
            let (actual, _) = run_jit(&m, idx, &args, false);
            assert_eq!(actual, run_interp(&m, idx, &args));
        }
    }
}

#[test]
fn length_inline_on_ascii_including_empty() {
    check(LEN_VCALL, &[s("hello")], true, "I64(5)");
    check(LEN_VCALL, &[s("")], true, "I64(0)");
}

#[test]
fn length_of_non_ascii_takes_the_helper() {
    check(LEN_VCALL, &[s("héllo你")], false, "I64(6)");
}

#[test]
fn length_of_null_throws_identically() {
    let m = module();
    let interp = run_interp(&m, LEN_VCALL, &[Value::Null]);
    assert_eq!(run_jit(&m, LEN_VCALL, &[Value::Null], false).0, interp);
}

#[test]
fn byte_length_inline_on_ascii_and_utf8_both_call_shapes() {
    for f in [BYTE_LEN_VCALL, BYTE_LEN_CALL] {
        check(f, &[s("")], true, "I64(0)");
        check(f, &[s("hello")], true, "I64(5)");
        check(f, &[s("é")], true, "I64(2)");
        check(f, &[s("😀")], true, "I64(4)");
        check(f, &[s("héllo你")], true, "I64(9)");
    }
}

#[test]
fn byte_length_of_null_throws_identically() {
    let m = module();
    for f in [BYTE_LEN_VCALL, BYTE_LEN_CALL] {
        let interp = run_interp(&m, f, &[Value::Null]);
        assert_eq!(run_jit(&m, f, &[Value::Null], false).0, interp);
    }
}

#[test]
fn byte_length_unresolved_call_lowers_via_name_fallback() {
    use z42_rs::engine::ir::IrStrIntrinsic;
    let m = module();
    let vm = VmContext::new();
    vm.loader().install_lazy_loader(None, 0);
    vm.core()
        .loader()
        .lazy_loader
        .write()
        .as_mut()
        .unwrap()
        .insert_type("Std.String".into(), std_string_type());
    // Intentionally do NOT call `resolve_function_tokens` on `BYTE_LEN_CALL` so
    // `method_id == UNRESOLVED` (matching cross-package interp lowering).
    let lookup = crate::exec::ir_lower::lookup::CompileLookup { vm: &vm, module: &m };
    let lowered = crate::exec::ir_lower::lower_function(&m.functions[BYTE_LEN_CALL], 1, &lookup)
        .expect("lower");
    assert_eq!(lowered.call_sites.len(), 1);
    assert_eq!(lowered.call_sites[0].str_intrinsic, IrStrIntrinsic::ByteLength);
}

#[test]
fn char_at_inline_on_ascii_both_call_shapes() {
    for f in [AT_CALL, AT_VCALL] {
        check(f, &[s("hello"), Value::I64(0)], true, "Char('h')");
        check(f, &[s("hello"), Value::I64(4)], true, "Char('o')");
    }
}

#[test]
fn char_at_non_ascii_takes_the_helper() {
    for f in [AT_CALL, AT_VCALL] {
        check(f, &[s("héllo"), Value::I64(1)], false, "Char('é')");
        check(f, &[s("héllo"), Value::I64(4)], false, "Char('o')");
    }
}

#[test]
fn char_at_out_of_range_throws_the_same_message() {
    for f in [AT_CALL, AT_VCALL] {
        check(f, &[s("hello"), Value::I64(5)], false, "index 5 is out of range for a string of length 5");
        check(f, &[s(""), Value::I64(0)], false, "for a string of length 0");
        check(f, &[s("héllo"), Value::I64(9)], false, "for a string of length 5");
        check(f, &[s("hello"), Value::I64(-1)], false, "index -1 is out of range");
    }
}

#[test]
fn static_call_with_a_pending_package_init_keeps_the_barrier_path() {
    let m = module();
    let (out, slow) = run_jit(&m, AT_CALL, &[s("hello"), Value::I64(1)], true);
    assert!(out.contains("Char('e')") && slow, "a pending package init closes the gate: {out}");
    let (out, slow) = run_jit(&m, BYTE_LEN_CALL, &[s("héllo")], true);
    assert!(out.contains("I64(6)") && slow, "a pending package init closes the gate: {out}");
    let (out, slow) = run_jit(&m, LEN_VCALL, &[s("hello")], true);
    assert!(out.contains("I64(5)") && !slow, "{out}");
    let (out, slow) = run_jit(&m, BYTE_LEN_VCALL, &[s("héllo")], true);
    assert!(out.contains("I64(6)") && !slow, "{out}");
}

#[test]
fn index_of_inline_on_ascii_both_call_shapes() {
    for f in [INDEX_OF_VCALL, INDEX_OF_CALL] {
        check(f, &[s("hello world"), s("world")], true, "I64(6)");
        check(f, &[s("hello world"), s("xyz")], true, "I64(-1)");
        check(f, &[s("hello"), s("")], true, "I64(0)");
        check(f, &[s(""), s("")], true, "I64(0)");
        check(f, &[s(""), s("a")], true, "I64(-1)");
        check(f, &[s("aaaaaaab"), s("aab")], true, "I64(5)");
    }
}

#[test]
fn index_of_non_ascii_takes_the_helper() {
    for f in [INDEX_OF_VCALL, INDEX_OF_CALL] {
        check(f, &[s("héllo world"), s("world")], false, "I64(6)");
        check(f, &[s("hello 你好"), s("你好")], false, "I64(6)");
        check(f, &[s("héllo"), s("xyz")], false, "I64(-1)");
    }
}

#[test]
fn index_of_null_throws_identically() {
    let m = module();
    for f in [INDEX_OF_VCALL, INDEX_OF_CALL] {
        let interp = run_interp(&m, f, &[Value::Null, s("a")]);
        assert_eq!(run_jit(&m, f, &[Value::Null, s("a")], false).0, interp);
        let interp2 = run_interp(&m, f, &[s("hello"), Value::Null]);
        assert_eq!(run_jit(&m, f, &[s("hello"), Value::Null], false).0, interp2);
    }
}

#[test]
fn recognition_is_by_forwarded_builtin() {
    let id = |n| test_catalog().id_of(n).expect("builtin").0;
    assert_eq!(StrIntrinsic::of_builtin(id("__str_length"), test_catalog()), Some(StrIntrinsic::Length));
    assert_eq!(StrIntrinsic::of_builtin(id("__str_char_at"), test_catalog()), Some(StrIntrinsic::CharAt));
    assert_eq!(StrIntrinsic::of_builtin(id("__str_byte_length"), test_catalog()), Some(StrIntrinsic::ByteLength));
    assert_eq!(StrIntrinsic::of_builtin(id("__str_index_of"), test_catalog()), Some(StrIntrinsic::IndexOf));
}

/// The native view of a handle (`object::string::jit_layout`) reads what the Rust accessors do.
#[test]
fn jit_layout_matches_the_str_accessors() {
    for text in ["", "abc", "héllo", "x".repeat(300).as_str()] {
        let st = Str::new_leaked(text);
        let bits: u64 = unsafe { std::mem::transmute::<Str, u64>(st) };
        let hdr = (bits & jit_layout::HANDLE_ADDR_MASK) as *const u8;
        unsafe {
            let len =
                std::ptr::read_unaligned(hdr.add(jit_layout::LEN_OFFSET as usize) as *const u32);
            assert_eq!(len as usize, st.len(), "{text:?} len");
            let flags = *hdr.add(jit_layout::FLAGS_OFFSET as usize);
            assert_eq!(
                flags & jit_layout::ASCII_BIT != 0,
                st.is_known_ascii(),
                "{text:?} ascii bit"
            );
            let data =
                std::slice::from_raw_parts(hdr.add(jit_layout::DATA_OFFSET as usize), st.len());
            assert_eq!(data, text.as_bytes(), "{text:?} bytes");
        }
    }
}

/// `char` comparisons (`s[i] == '7'`, `c >= '0'`) are native for two `Char`
/// operands: code-point order, same as the interpreter, for all six operators.
#[test]
fn char_comparisons_match_the_interpreter() {
    use IrType::*;
    let ops: [(&str, fn(u32, u32, u32) -> Instruction); 6] = [
        ("eq", |dst, a, b| Instruction::Eq { dst, a, b }),
        ("ne", |dst, a, b| Instruction::Ne { dst, a, b }),
        ("lt", |dst, a, b| Instruction::Lt { dst, a, b }),
        ("le", |dst, a, b| Instruction::Le { dst, a, b }),
        ("gt", |dst, a, b| Instruction::Gt { dst, a, b }),
        ("ge", |dst, a, b| Instruction::Ge { dst, a, b }),
    ];
    let functions: Vec<Function> = ops
        .iter()
        .map(|(n, mk)| func(&format!("T.{n}"), 2, &[Char, Char, Bool], mk(2, 0, 1), 2))
        .collect();
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    let m = Module::new(
        crate::zpkg::image::ModuleData {
            name: "T".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    );
    let chars = ['0', '7', '9', 'a', 'z', 'é', '你', '\u{10FFFF}'];
    for idx in 0..ops.len() {
        for &x in &chars {
            for &y in &chars {
                let args = [Value::Char(x), Value::Char(y)];
                let (jit, _) = run_jit(&m, idx, &args, false);
                assert_eq!(jit, run_interp(&m, idx, &args), "{}({x:?}, {y:?})", ops[idx].0);
            }
        }
    }
}
