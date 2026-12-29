use crate::exec::builtin_dispatch::{exec_builtin, exec_builtin_value};
use crate::object::{NativeData, TypeDesc, Value};
use crate::vm::VmContext;
use std::sync::Arc;

fn s(v: &str) -> Value { Value::Str(v.into()) }
fn i(n: i64) -> Value { Value::I64(n) }

/// Build a fresh VmContext for each test (heap is fully isolated, fast to construct).
fn ctx() -> std::pin::Pin<Box<VmContext>> { VmContext::new() }

/// A VmContext with a minimal `Std.Type` class seeded (fields `Name` @0,
/// `__fullName` @1). `__obj_get_type` → `make_type_object` → `build_type`
/// requires `Std.Type` to be loaded (in production it comes from z42.core);
/// without it `build_type` returns `Value::Null`. Seed it so these unit tests
/// exercise the real `Std.Type`-producing path. (make-typeof-return-type C2 /
/// add-attribute-reflection C3 made this path z42.core-dependent.)
fn ctx_with_std_type() -> std::pin::Pin<Box<VmContext>> {
    use crate::{
        zpkg::index::name::NameIndex, object::FieldSlot, object::tokens::TypeId,
    };
    let c = VmContext::new();
    c.loader().install_lazy_loader(None, 0);
    let mut fi = NameIndex::new();
    fi.insert("Name".to_string(), 0);
    fi.insert("__fullName".to_string(), 1);
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "Std.Type".to_string(),
        id: TypeId::UNRESOLVED,
        base_name: None,
        fields: vec![
            FieldSlot { name: "Name".to_string().into(),     type_tag: "str".to_string().into(), visibility: 0 },
            FieldSlot { name: "__fullName".to_string().into(), type_tag: "str".to_string().into(), visibility: 0 },
        ],
        field_index: fi,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
    });
    let mut types = rustc_hash::FxHashMap::default();
    types.insert("Std.Type".to_string(), td);
    // 这个 fixture 没有自由函数，归属判定用不到函数表 ⇒ 传空切片（参数是必填的，见
    // `LazyLoader::seed_types_for_lookup`：必填正是为了让漏供的路径编译期就红）。
    c.loader().seed_lazy_loader_types(&types, &[]);
    c
}

/// Allocate a minimal Object with the given class name through the heap interface.
fn obj(ctx: &VmContext, class_name: &str) -> Value {
    let type_desc = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: class_name.to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    ctx.heap().alloc_object(type_desc, Vec::new(), NativeData::None)
}

// ── __str_char_at (new in simplify-string-stdlib) ──────────────────

#[test]
fn char_at_returns_nth_scalar() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__str_char_at", &[s("hello"), i(1)]).unwrap(), Value::Char('e'));
    assert_eq!(exec_builtin_value(&c, "__str_char_at", &[s("hello"), i(0)]).unwrap(), Value::Char('h'));
    assert_eq!(exec_builtin_value(&c, "__str_char_at", &[s("hello"), i(4)]).unwrap(), Value::Char('o'));
}

#[test]
fn char_at_out_of_range_errors() {
    let c = ctx();
    assert!(exec_builtin_value(&c, "__str_char_at", &[s("abc"), i(5)]).is_err());
}

#[test]
fn char_at_unicode_scalar_index() {
    // "α" is one scalar but 2 UTF-8 bytes; script-level API treats it as one unit.
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__str_char_at", &[s("αβγ"), i(1)]).unwrap(), Value::Char('β'));
}

// ── __str_from_chars (new in simplify-string-stdlib) ──────────────

#[test]
fn from_chars_builds_string() {
    let c = ctx();
    let arr = c.heap().alloc_array(vec![
        Value::Char('h'), Value::Char('i'),
    ]);
    assert_eq!(exec_builtin_value(&c, "__str_from_chars", &[arr]).unwrap(), s("hi"));
}

#[test]
fn from_chars_empty_array() {
    let c = ctx();
    let arr = c.heap().alloc_array(vec![]);
    assert_eq!(exec_builtin_value(&c, "__str_from_chars", &[arr]).unwrap(), s(""));
}

// ── __char_is_whitespace ─────────────────────────────────────────────────────
// shrink-primitive-native-interop : __char_to_lower/__char_to_upper
// builtins removed (migrated to ASCII script Std.Char.ToLower/.ToUpper). Their
// behavior is now covered by the z42 stdlib test
// z42.core/tests/primitive_protocol_script.z42 (test_char_ascii_casing).

#[test]
fn char_is_whitespace_ascii() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__char_is_whitespace", &[Value::Char(' ')]).unwrap(), Value::Bool(true));
    assert_eq!(exec_builtin_value(&c, "__char_is_whitespace", &[Value::Char('\t')]).unwrap(), Value::Bool(true));
    assert_eq!(exec_builtin_value(&c, "__char_is_whitespace", &[Value::Char('\n')]).unwrap(), Value::Bool(true));
    assert_eq!(exec_builtin_value(&c, "__char_is_whitespace", &[Value::Char('a')]).unwrap(), Value::Bool(false));
}

// ── dispatch table coverage ───────────────────────────────────────────────────

#[test]
fn unknown_builtin_errors() {
    let c = ctx();
    assert!(exec_builtin_value(&c, "__nonexistent", &[]).is_err());
}

#[test]
fn println_via_dispatch_table() {
    let c = ctx();
    assert!(exec_builtin(&c, "__println", &[s("test")]).is_ok());
}

// ── __obj_get_type ────────────────────────────────────────────────────────────

#[test]
fn obj_get_type_returns_type_object() {
    let c = ctx_with_std_type();
    let result = exec_builtin_value(&c, "__obj_get_type", &[obj(&c, "Foo")]).unwrap();
    match result {
        Value::Object(rc) => assert_eq!(rc.type_desc().name, "Std.Type"),
        other => panic!("expected Object, got {:?}", other),
    }
}

#[test]
fn obj_get_type_simple_name_no_namespace() {
    let c = ctx_with_std_type();
    let result = exec_builtin_value(&c, "__obj_get_type", &[obj(&c, "Foo")]).unwrap();
    let Value::Object(rc) = result else { panic!("expected Object") };
    let borrow = rc.borrow();
    assert_eq!(borrow.field_value(0), Value::Str("Foo".into()));
    assert_eq!(borrow.field_value(1), Value::Str("Foo".into()));
}

#[test]
fn obj_get_type_namespaced_class_splits_name() {
    let c = ctx_with_std_type();
    let result = exec_builtin_value(&c, "__obj_get_type", &[obj(&c, "geometry.Circle")]).unwrap();
    let Value::Object(rc) = result else { panic!("expected Object") };
    let borrow = rc.borrow();
    assert_eq!(borrow.field_value(0), Value::Str("Circle".into()));
    assert_eq!(borrow.field_value(1), Value::Str("geometry.Circle".into()));
}

#[test]
fn obj_get_type_null_errors() {
    let c = ctx();
    assert!(exec_builtin_value(&c, "__obj_get_type", &[Value::Null]).is_err());
}

#[test]
fn obj_get_type_primitive_returns_type() {
    // add-primitive-value-boxing: 基元现在也有类型标识——`__obj_get_type` 对裸基元
    // （未装箱 I64 等）返回其基元 Type（Std.Int32…），不再 error。装箱基元走 Boxed 臂
    // 用精确 b.class；此处覆盖裸基元兜底臂。
    let c = ctx();
    assert!(exec_builtin_value(&c, "__obj_get_type", &[i(42)]).is_ok());
}

// ── __obj_ref_eq ──────────────────────────────────────────────────────────────

#[test]
fn obj_ref_eq_same_rc_is_true() {
    let c = ctx();
    let a = obj(&c, "Foo");
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[a.clone(), a]).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn obj_ref_eq_different_allocs_is_false() {
    let c = ctx();
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[obj(&c, "Foo"), obj(&c, "Foo")]).unwrap(),
        Value::Bool(false)
    );
}

#[test]
fn obj_ref_eq_both_null_is_true() {
    let c = ctx();
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[Value::Null, Value::Null]).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn obj_ref_eq_compares_array_and_string_identity() {
    let c = ctx();
    let arr = |v: i64| Value::Array(crate::object::ArrayObject::leaked(vec![Value::I64(v)]));
    let a = arr(1);
    assert_eq!(exec_builtin_value(&c, "__obj_ref_eq", &[a.clone(), a]).unwrap(), Value::Bool(true));
    assert_eq!(exec_builtin_value(&c, "__obj_ref_eq", &[arr(1), arr(1)]).unwrap(), Value::Bool(false));
    let t = s("subject");
    assert_eq!(exec_builtin_value(&c, "__obj_ref_eq", &[t.clone(), t]).unwrap(), Value::Bool(true));
    assert_eq!(exec_builtin_value(&c, "__obj_ref_eq", &[s("subject"), s("subject")]).unwrap(), Value::Bool(false));
}

#[test]
fn obj_ref_eq_one_null_is_false() {
    let c = ctx();
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[obj(&c, "Foo"), Value::Null]).unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[Value::Null, obj(&c, "Foo")]).unwrap(),
        Value::Bool(false)
    );
}

// ── __obj_hash_code ───────────────────────────────────────────────────────────

#[test]
fn obj_hash_code_returns_i32() {
    let c = ctx();
    let result = exec_builtin_value(&c, "__obj_hash_code", &[obj(&c, "Foo")]).unwrap();
    assert!(matches!(result, Value::I64(_)));
}

#[test]
fn obj_hash_code_same_object_is_consistent() {
    let c = ctx();
    let a = obj(&c, "Foo");
    let h1 = exec_builtin_value(&c, "__obj_hash_code", &[a.clone()]).unwrap();
    let h2 = exec_builtin_value(&c, "__obj_hash_code", &[a]).unwrap();
    assert_eq!(h1, h2);
}

#[test]
fn obj_hash_code_null_is_zero() {
    let c = ctx();
    assert_eq!(
        exec_builtin_value(&c, "__obj_hash_code", &[Value::Null]).unwrap(),
        Value::I64(0)
    );
}

#[test]
fn obj_hash_code_non_object_errors() {
    let c = ctx();
    assert!(exec_builtin_value(&c, "__obj_hash_code", &[i(1)]).is_err());
}

// ── __delegate_eq (fix-delegate-reference-equality, D-5) ───────────

use crate::object::ArrRef;

/// P1-2 PR 8: callables hold their target's `FnId`.
fn fn_ref(id: u32) -> Value { Value::FuncRef(crate::object::tokens::FnId(id)) }

fn closure_of(env: ArrRef, id: u32) -> Value {
    Value::Closure(crate::object::header::VarGcRef::leak_for_test(
        crate::object::ClosureData { env, fn_id: crate::object::tokens::FnId(id) },
        crate::object::header::BlockType::Closure,
    ))
}

/// A context whose entry module defines empty functions named `names` (ids `0..n`), so
/// callables can name them (`__delegate_fn_name`, `__make_closure`).
fn ctx_with_fns(names: &[&str]) -> std::pin::Pin<Box<VmContext>> {
    use crate::metadata::{Function, Module};
    use crate::zpkg::ir::{BasicBlock, Terminator};
    let functions: Vec<Function> = names.iter().map(|n| Function::new(crate::zpkg::ir::Function {
        name: n.to_string(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: crate::zpkg::ir::ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })).collect();
    let func_index = names.iter().enumerate().map(|(i, n)| (n.to_string(), i)).collect();
    VmContext::with_module(Module::new(crate::zpkg::image::ModuleData {
        name: "Demo".to_string(),
        string_pool: vec![],
        classes: vec![],
        func_index,
    }, functions, rustc_hash::FxHashMap::default()))
}

#[test]
fn delegate_eq_same_funcref_equal() {
    let c = ctx();
    let a = fn_ref(4);
    let b = fn_ref(4);
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[a, b]).unwrap(), Value::Bool(true));
}

#[test]
fn delegate_eq_diff_funcref_not_equal() {
    let c = ctx();
    let a = fn_ref(1);
    let b = fn_ref(2);
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[a, b]).unwrap(), Value::Bool(false));
}

#[test]
fn delegate_eq_same_closure_equal_via_ptr_eq() {
    let c = ctx();
    let env = crate::object::ArrayObject::leaked(vec![Value::I64(1)]);
    let a = closure_of(env.clone(), 3);
    let b = closure_of(env.clone(), 3);
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[a, b]).unwrap(), Value::Bool(true));
}

#[test]
fn delegate_eq_diff_closure_env_not_equal() {
    let c = ctx();
    let a = closure_of(crate::object::ArrayObject::leaked(vec![Value::I64(1)]), 3);
    let b = closure_of(crate::object::ArrayObject::leaked(vec![Value::I64(1)]), 3);
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[a, b]).unwrap(), Value::Bool(false));
}

#[test]
fn delegate_eq_funcref_vs_closure_not_equal() {
    let c = ctx();
    let a = fn_ref(5);
    let b = closure_of(crate::object::ArrayObject::leaked(vec![]), 5);
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[a, b]).unwrap(), Value::Bool(false));
}

#[test]
fn delegate_eq_both_null_equal() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[Value::Null, Value::Null]).unwrap(), Value::Bool(true));
}

#[test]
fn delegate_eq_null_vs_funcref_not_equal() {
    let c = ctx();
    assert_eq!(
        exec_builtin_value(&c, "__delegate_eq", &[Value::Null, fn_ref(5)]).unwrap(),
        Value::Bool(false)
    );
}

#[test]
fn delegate_eq_non_delegate_values_returns_false() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[i(5), s("foo")]).unwrap(), Value::Bool(false));
    assert_eq!(exec_builtin_value(&c, "__delegate_eq", &[obj(&c, "Foo"), i(0)]).unwrap(), Value::Bool(false));
}

// ── __obj_make_weak / __obj_upgrade_weak (expose-weak-ref-builtin, D-1a) ─

#[test]
fn make_weak_object_returns_handle_object() {
    let c = ctx();
    let target = obj(&c, "Foo");
    let handle = exec_builtin_value(&c, "__obj_make_weak", &[target]).unwrap();
    assert!(matches!(handle, Value::Object(_)));
}

#[test]
fn make_weak_primitive_returns_null() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__obj_make_weak", &[i(5)]).unwrap(), Value::Null);
    assert_eq!(exec_builtin_value(&c, "__obj_make_weak", &[s("foo")]).unwrap(), Value::Null);
    assert_eq!(exec_builtin_value(&c, "__obj_make_weak", &[Value::Bool(true)]).unwrap(), Value::Null);
}

#[test]
fn upgrade_weak_alive_returns_original() {
    let c = ctx();
    let target = obj(&c, "Foo");
    let handle = exec_builtin_value(&c, "__obj_make_weak", &[target.clone()]).unwrap();
    let upgraded = exec_builtin_value(&c, "__obj_upgrade_weak", &[handle]).unwrap();
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[target, upgraded]).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn upgrade_weak_non_handle_returns_null() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__obj_upgrade_weak", &[Value::Null]).unwrap(), Value::Null);
    assert_eq!(exec_builtin_value(&c, "__obj_upgrade_weak", &[obj(&c, "NotAHandle")]).unwrap(), Value::Null);
    assert_eq!(exec_builtin_value(&c, "__obj_upgrade_weak", &[i(5)]).unwrap(), Value::Null);
}

#[test]
fn make_weak_then_upgrade_array() {
    let c = ctx();
    let arr = Value::Array(crate::object::ArrayObject::leaked(vec![i(1), i(2)]));
    let handle = exec_builtin_value(&c, "__obj_make_weak", &[arr.clone()]).unwrap();
    assert!(matches!(handle, Value::Object(_)));
    let upgraded = exec_builtin_value(&c, "__obj_upgrade_weak", &[handle]).unwrap();
    assert!(matches!(upgraded, Value::Array(_)));
}

// ── __delegate_target / __delegate_fn_name / __make_closure (D-1b) ──

fn closure(env: Vec<Value>, id: u32) -> Value {
    closure_of(crate::object::ArrayObject::leaked(env), id)
}

#[test]
fn delegate_target_extracts_object_from_closure_env() {
    let c = ctx();
    let receiver = obj(&c, "Listener");
    let cl = closure(vec![receiver.clone()], 0);
    let target = exec_builtin_value(&c, "__delegate_target", &[cl]).unwrap();
    // 提取出来的对象与原 receiver 引用相等
    assert_eq!(
        exec_builtin_value(&c, "__obj_ref_eq", &[target, receiver]).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn delegate_target_returns_null_for_empty_env() {
    let c = ctx();
    let cl = closure(vec![], 0);
    assert_eq!(exec_builtin_value(&c, "__delegate_target", &[cl]).unwrap(), Value::Null);
}

#[test]
fn delegate_target_returns_null_for_non_object_env_first() {
    let c = ctx();
    let cl = closure(vec![i(42), s("x")], 0);
    assert_eq!(exec_builtin_value(&c, "__delegate_target", &[cl]).unwrap(), Value::Null);
}

#[test]
fn delegate_target_returns_null_for_funcref() {
    let c = ctx();
    let f = fn_ref(0);
    assert_eq!(exec_builtin_value(&c, "__delegate_target", &[f]).unwrap(), Value::Null);
}

#[test]
fn delegate_fn_name_returns_string() {
    let c = ctx_with_fns(&["Demo.Other", "thunk_Bar"]);
    let cl = closure(vec![obj(&c, "Foo")], 1);
    assert_eq!(exec_builtin_value(&c, "__delegate_fn_name", &[cl]).unwrap(), s("thunk_Bar"));
}

#[test]
fn delegate_fn_name_works_for_funcref() {
    let c = ctx_with_fns(&["free_fn"]);
    assert_eq!(exec_builtin_value(&c, "__delegate_fn_name", &[fn_ref(0)]).unwrap(), s("free_fn"));
}

/// P1-2 PR 8: without the VM's entry module an id names nothing this context knows.
#[test]
fn delegate_fn_name_unknown_id_errors() {
    let c = ctx_with_fns(&["free_fn"]);
    assert!(exec_builtin_value(&c, "__delegate_fn_name", &[fn_ref(9)]).is_err());
    assert!(exec_builtin_value(&ctx(), "__delegate_fn_name", &[fn_ref(0)]).is_err());
}

#[test]
fn delegate_fn_name_returns_null_for_non_delegate() {
    let c = ctx();
    assert_eq!(exec_builtin_value(&c, "__delegate_fn_name", &[i(5)]).unwrap(), Value::Null);
    assert_eq!(exec_builtin_value(&c, "__delegate_fn_name", &[Value::Null]).unwrap(), Value::Null);
}

#[test]
fn make_closure_constructs_value_closure() {
    let c = ctx_with_fns(&["Demo.Other", "thunk_X"]);
    let receiver = obj(&c, "Listener");
    let env_arr = Value::Array(crate::object::ArrayObject::leaked(vec![receiver.clone()]));
    let cl = exec_builtin_value(&c, "__make_closure", &[s("thunk_X"), env_arr]).unwrap();
    match cl {
        Value::Closure(cd) => {
            let data = crate::object::closure_data_of(&cd);
            assert_eq!(data.fn_id, crate::object::tokens::FnId(1), "the name binds to its FnId");
            // env[0] 应是同一 receiver
            let env_ref = data.env.borrow();
            assert_eq!(env_ref.len(), 1);
            match &env_ref.get_boxed(0) {
                Value::Object(_) => {
                    let upgraded = env_ref.get_boxed(0);
                    assert_eq!(
                        exec_builtin_value(&c, "__obj_ref_eq", &[upgraded, receiver]).unwrap(),
                        Value::Bool(true)
                    );
                }
                _ => panic!("env[0] should be Object"),
            }
        }
        _ => panic!("expected Closure, got {:?}", cl),
    }
}

#[test]
fn make_closure_returns_null_for_invalid_args() {
    let c = ctx();
    // fn_name 不是 string
    let env_arr = Value::Array(crate::object::ArrayObject::leaked(vec![]));
    assert_eq!(exec_builtin_value(&c, "__make_closure", &[i(5), env_arr.clone()]).unwrap(), Value::Null);
    // env 不是 array
    assert_eq!(exec_builtin_value(&c, "__make_closure", &[s("x"), i(5)]).unwrap(), Value::Null);
}

// ── refactor-split-corelib-mod: 拼接表的不变式 ─────────────────────────────
//
// 注册后的 builtin 表由 interop 按提供方顺序装配。下标即 BuiltinId，但 zbc
// 里存的是 builtin **名字**、id 只在加载期按名解析（见 native_decl_tests 与 ext 表内
// __repl_readline_indented 先例）——抽掉退役槽位不影响既有 zbc；本测试守的是拼接
// 不错位、无空洞、名字唯一。

#[test]
fn builtin_table_join_preserves_order_and_has_no_holes() {

    // 没有被填充值漏下来的空洞（padding 的名字是空串）。
    assert!(crate::vm::core_functions().iter().all(|d| !d.name.is_empty()),
        "a padding slot leaked into crate::vm::core_functions() — the const join left a hole");
    // 名字唯一——重复会让 name→id 索引静默丢掉一个实现。
    let mut names: Vec<&str> = crate::vm::core_functions().iter().map(|d| d.name).collect();
    let total = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), total, "duplicate builtin name in crate::vm::core_functions()");
    // 拼接保持模块注册顺序：`builtin_assembly.rs` 的 TYPED 首模块（convert）在表头，
    // 最后一个真实模块（batch 12b 收官的 array）在 cfg(test) 的测试 builtin 之前。
    let idx = |n: &str| crate::vm::core_functions().iter().position(|d| d.name == n).unwrap();
    assert_eq!(crate::vm::core_functions()[0].name, "__mmh3_hex_str", "the first module (convert) heads the table");
    assert!(idx("__array_clone") < idx("__test_abi_args"),
        "modules must join in registration order");
}
