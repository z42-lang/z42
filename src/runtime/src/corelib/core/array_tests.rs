use super::*;
use crate::object::ArrRef;
use crate::object::Value;
use crate::vm::VmContext;

fn ctx() -> std::pin::Pin<Box<VmContext>> {
    VmContext::new()
}

fn may_contain_refs(ctx: &VmContext, array: &Value) -> anyhow::Result<Value> {
    crate::exec::builtin_dispatch::exec_builtin_value(ctx, "__array_may_contain_refs", std::slice::from_ref(array))
}

#[test]
fn reference_probe_reads_storage_mode_not_contents() {
    let ctx = ctx();
    for (tag, expected) in [("int", false), ("long", false), ("byte", false),
        ("bool", false), ("char", false), ("double", false),
        ("string", true), ("object", true), ("T", true)] {
        for length in [0, 3] {
            let array = ArrayObject::alloc_typed_filled(ctx.heap(), crate::object::ElemType::intern(tag),
                length, default_value_for(tag));
            assert!(matches!(may_contain_refs(&ctx, &array).unwrap(), Value::Bool(v) if v == expected), "{tag}[{length}]");
        }
    }
    let frozen = Value::Array(ArrayObject::leaked(vec![Value::I64(7)]));
    assert!(matches!(may_contain_refs(&ctx, &frozen).unwrap(), Value::Bool(true)));
}

#[test]
fn reference_probe_rejects_null() {
    let ctx = ctx();
    let error = may_contain_refs(&ctx, &Value::Null).unwrap_err();
    assert!(error.to_string().contains("ArgumentNullException"), "{error}");
}

#[test]
fn reference_probe_rejects_wrong_kind() {
    let ctx = ctx();
    let error = may_contain_refs(&ctx, &Value::I64(3)).unwrap_err();
    assert!(error.to_string().contains("an array"), "{error}");
}

// The builtin surface is driven through the table like the stdlib does, so these tests
// also cover the typed registration (null / wrong-kind / arity errors come from the ABI).
fn clone(ctx: &VmContext, this: &Value) -> anyhow::Result<Value> {
    crate::exec::builtin_dispatch::exec_builtin_value(ctx, "__array_clone", std::slice::from_ref(this))
}

#[test]
fn clone_primitives_independent() {
    let ctx = ctx();
    let original = Value::Array(crate::object::ArrayObject::leaked(vec![Value::I64(1), Value::I64(2), Value::I64(3)]));
    let cloned = clone(&ctx, &original).expect("clone ok");

    let (orig_rc, copy_rc) = match (&original, &cloned) {
        (Value::Array(o), Value::Array(c)) => (o, c),
        _ => panic!("expected arrays"),
    };
    assert!(!ArrRef::ptr_eq(orig_rc, copy_rc), "clone returns a distinct array reference");
    assert_eq!(copy_rc.borrow().len(), 3);

    copy_rc.borrow().set_boxed(0, Value::I64(99));
    assert!(matches!(orig_rc.borrow().get_boxed(0), Value::I64(1)));
    assert!(matches!(copy_rc.borrow().get_boxed(0), Value::I64(99)));
}

#[test]
fn clone_shares_reference_elements() {
    let ctx = ctx();
    let inner = Value::Array(crate::object::ArrayObject::leaked(vec![Value::I64(7)]));
    let original = Value::Array(crate::object::ArrayObject::leaked(vec![inner.clone()]));
    let cloned = clone(&ctx, &original).expect("clone ok");

    let (orig_rc, copy_rc) = match (&original, &cloned) {
        (Value::Array(o), Value::Array(c)) => (o, c),
        _ => panic!("expected arrays"),
    };
    let orig_inner = orig_rc.borrow().get_boxed(0).clone();
    let copy_inner = copy_rc.borrow().get_boxed(0).clone();
    match (orig_inner, copy_inner) {
        (Value::Array(a), Value::Array(b)) => assert!(ArrRef::ptr_eq(&a, &b),
            "shallow clone shares reference-type elements"),
        _ => panic!("expected nested arrays"),
    }
}

#[test]
fn clone_empty_array() {
    let ctx = ctx();
    let empty = Value::Array(crate::object::ArrayObject::leaked(Vec::new()));
    let cloned = clone(&ctx, &empty).expect("clone ok");

    let (orig_rc, copy_rc) = match (&empty, &cloned) {
        (Value::Array(o), Value::Array(c)) => (o, c),
        _ => panic!("expected arrays"),
    };
    assert_eq!(copy_rc.borrow().len(), 0);
    assert!(!ArrRef::ptr_eq(orig_rc, copy_rc));
}

#[test]
fn clone_rejects_non_array() {
    let ctx = ctx();
    let err = clone(&ctx, &Value::I64(42)).unwrap_err();
    assert!(err.to_string().contains("an array"), "unexpected error: {err}");
}

#[test]
fn clone_rejects_null() {
    let ctx = ctx();
    let err = clone(&ctx, &Value::Null).unwrap_err();
    assert!(err.to_string().contains("null reference"), "unexpected error: {err}");
}

// ── __array_copy (perf-bulk-array-copy) ──────────────────────────────────────

fn ints(v: &[i64]) -> Value {
    Value::Array(crate::object::ArrayObject::leaked(
        v.iter().map(|n| Value::I64(*n)).collect(),
    ))
}

fn read(v: &Value) -> Vec<i64> {
    match v {
        Value::Array(rc) => {
            let a = rc.borrow();
            (0..a.len())
                .map(|i| match a.get_boxed(i) {
                    Value::I64(n) => n,
                    other => panic!("expected I64, got {other:?}"),
                })
                .collect()
        }
        other => panic!("expected array, got {other:?}"),
    }
}

fn copy(ctx: &VmContext, src: &Value, si: i64, dst: &Value, di: i64, n: i64) -> anyhow::Result<()> {
    crate::exec::builtin_dispatch::exec_builtin(
        ctx, "__array_copy",
        &[src.clone(), Value::I64(si), dst.clone(), Value::I64(di), Value::I64(n)],
    ).map(|_| ())
}

fn set(ctx: &VmContext, arr: &Value, value: &Value, i: i64) -> anyhow::Result<()> {
    crate::exec::builtin_dispatch::exec_builtin(ctx, "__array_set", &[arr.clone(), value.clone(), Value::I64(i)]).map(|_| ())
}

#[test]
fn copy_between_arrays_moves_range() {
    let ctx = ctx();
    let src = ints(&[1, 2, 3, 4, 5]);
    let dst = ints(&[0, 0, 0, 0, 0]);
    copy(&ctx, &src, 1, &dst, 2, 3).expect("copy ok");
    assert_eq!(read(&dst), vec![0, 0, 2, 3, 4]);
    assert_eq!(read(&src), vec![1, 2, 3, 4, 5], "source untouched");
}

#[test]
fn copy_zero_length_is_a_noop() {
    let ctx = ctx();
    let src = ints(&[1, 2, 3]);
    let dst = ints(&[9, 9, 9]);
    // len 0 must not even bounds-check the (otherwise out-of-range) indices.
    copy(&ctx, &src, 3, &dst, 3, 0).expect("zero-length copy ok");
    assert_eq!(read(&dst), vec![9, 9, 9]);
}

#[test]
fn copy_within_same_array_overlapping_forward() {
    let ctx = ctx();
    // dst above src → must copy backward, else the tail clobbers unread elements.
    let a = ints(&[1, 2, 3, 4, 5]);
    copy(&ctx, &a, 0, &a, 2, 3).expect("self copy ok");
    assert_eq!(read(&a), vec![1, 2, 1, 2, 3]);
}

#[test]
fn copy_within_same_array_overlapping_backward() {
    let ctx = ctx();
    let a = ints(&[1, 2, 3, 4, 5]);
    copy(&ctx, &a, 2, &a, 0, 3).expect("self copy ok");
    assert_eq!(read(&a), vec![3, 4, 5, 4, 5]);
}

#[test]
fn copy_within_same_array_same_index_is_a_noop() {
    let ctx = ctx();
    let a = ints(&[1, 2, 3]);
    copy(&ctx, &a, 1, &a, 1, 2).expect("self copy ok");
    assert_eq!(read(&a), vec![1, 2, 3]);
}

#[test]
fn copy_out_of_bounds_errors() {
    let ctx = ctx();
    let src = ints(&[1, 2, 3]);
    let dst = ints(&[0, 0]);
    assert!(copy(&ctx, &src, 0, &dst, 0, 3).is_err(), "destination too short");
    assert!(copy(&ctx, &src, 2, &dst, 0, 2).is_err(), "source range past end");
    let same = ints(&[1, 2, 3]);
    assert!(copy(&ctx, &same, 1, &same, 0, 3).is_err(), "same-array range past end");
}

#[test]
fn copy_rejects_non_arrays_and_negative_indices() {
    let ctx = ctx();
    let src = ints(&[1, 2]);
    let dst = ints(&[0, 0]);
    assert!(copy(&ctx, &Value::Null, 0, &dst, 0, 1).is_err());
    assert!(copy(&ctx, &src, -1, &dst, 0, 1).is_err());
    assert!(copy(&ctx, &src, 0, &dst, 0, -1).is_err());
}

// ── fix-missing-array-write-barriers  ────────────────────────────

/// Storing a reference into an array is a heap write, and an **old** array receiving a
/// **young** element must be remembered or the next minor will not re-root it.
///
/// The interpreter's `ArraySet` and the JIT's array-store helper have always fired the
/// barrier; these `Std.Array` builtins never did. `perf-bulk-array-copy` is the sharpest
/// case: it replaced a script-side `for` loop of `ArraySet` — every iteration of which fired
/// the barrier — with one primitive that fired none, while its own doc comment claims "a copy
/// is indistinguishable from the loop it replaces".
mod write_barriers {
    use super::*;
    use crate::gc::GcMode;

    /// Allocate an array through the heap, and age it past the promotion threshold so a young
    /// element written into it is a cross-gen edge.
    fn old_array(ctx: &VmContext, len: usize) -> Value {
        let v = ctx.heap().alloc_array(vec![Value::Null; len]);
        let Value::Array(gc) = &v else { panic!() };
        // Ageing it is what surviving minors do.
        gc.var_ref().raise_gen_age_to(crate::gc::PROMOTION_THRESHOLD);
        v
    }

    /// Whether the old array was remembered (the barrier's record of an old→young edge).
    fn remembered(ctx: &VmContext, arr: &Value) -> bool {
        ctx.heap().is_remembered_for_test(arr)
    }

    #[test]
    fn array_set_value_remembers_the_array() {
        let ctx = ctx();
        ctx.heap().set_mode(GcMode::GenerationalMarkSweep);
        let dst = old_array(&ctx, 4);
        let young = ctx.heap().alloc_array(vec![Value::I64(7)]);
        assert!(!remembered(&ctx, &dst), "test setup: not remembered yet");

        set(&ctx, &dst, &young, 0).expect("set ok");

        assert!(remembered(&ctx, &dst), "Array.SetValue must fire the write barrier");
    }

    #[test]
    fn array_copy_remembers_the_array() {
        let ctx = ctx();
        ctx.heap().set_mode(GcMode::GenerationalMarkSweep);
        let dst = old_array(&ctx, 4);
        let src = ctx.heap().alloc_array(vec![Value::Null; 4]);
        {
            let Value::Array(s) = &src else { panic!() };
            let young = ctx.heap().alloc_array(vec![Value::I64(1)]);
            s.borrow().set_boxed(0, young);
        }
        assert!(!remembered(&ctx, &dst), "test setup: not remembered yet");

        copy(&ctx, &src, 0, &dst, 0, 4).expect("copy ok");

        assert!(remembered(&ctx, &dst), "Array.Copy must fire the write barrier");
    }

    /// A copy that moves no references must not dirty anything — the barrier is precise, not
    /// a blanket "this array was written to".
    #[test]
    fn a_primitive_only_copy_dirties_nothing() {
        let ctx = ctx();
        ctx.heap().set_mode(GcMode::GenerationalMarkSweep);
        let dst = old_array(&ctx, 4);
        let src = ctx.heap().alloc_array(vec![Value::I64(1); 4]);

        copy(&ctx, &src, 0, &dst, 0, 4).expect("copy ok");

        assert!(!remembered(&ctx, &dst), "a primitive copy has no cross-gen edge to record");
    }
}

// ── fix-silent-array-elem-zero  ─────────────────────────────────
//
// 无类型数组写入的类型不符**不再静默存 0**。实测的修前行为：`int[0]` 原值 9，
// `a.SetValue(objNull, 0)` 在 **release** 下静默把它变成 **0**、不抛、报成功；
// `Array.CopyRange(string[], 0, int[], 0, 1)` 同样静默清零。debug 会 panic ⇒
// 这是 release-only 的静默数据损坏，而 `0` 与合法写入**完全无法区分**。
//
// 分界线是「这是谁的错」：IR 的 `ArraySet` 那条路上编译器该先转换（原 debug-only 策略
// 依然正确、一个字没动）；而 `SetValue(Object value, int index)` 的形参声明就是 `Object`、
// `CopyRange` 两侧元素类型可不同 —— **没有编译器站点能转换它们**，值是用户给的。

fn int_arr(ctx: &VmContext, v: i64) -> Value {
    ctx.heap().alloc_array_typed("int", vec![Value::I64(v)])
}

fn elem0(v: &Value) -> Value {
    let Value::Array(gc) = v else { panic!("expected an array") };
    gc.borrow().get_boxed(0)
}

/// 🔴 正例：类型不符必须报错，**且不得改动元素**。
#[test]
fn set_value_rejects_kind_mismatch_instead_of_zeroing() {
    let ctx = ctx();
    for bad in [Value::Null, Value::Str("not a number".into()), Value::F64(1.5)] {
        let a = int_arr(&ctx, 9);
        let r = set(&ctx, &a, &bad, 0);
        assert!(r.is_err(), "int[] 收 {bad:?} 必须报错（静默存 0 是回归）");
        assert!(
            matches!(elem0(&a), Value::I64(9)),
            "报错之后元素必须保持旧值 9，实际 {:?}（被清零即回归）", elem0(&a)
        );
    }
}

/// 回归门：`int[] <- I64` 是**正常路径**（z42 整数在 IR 里一律 i64、`int[]` 存 i32）。
#[test]
fn set_value_keeps_the_normal_integer_path() {
    let ctx = ctx();
    let a = int_arr(&ctx, 9);
    set(&ctx, &a, &Value::I64(42), 0).expect("正常整数必须写得进");
    assert!(matches!(elem0(&a), Value::I64(42)));
}

/// 裁决记录（**严格**，不做拓宽）：`double[] <- 整数` 报错。
///
/// ⚠️ 这是**刻意**的，不是漏了拓宽：C# 会拓宽、z42 编译器自己也允许 `int → double`，
/// 但本刀选了「只许同种」——判据无歧义，且严格版随时能放宽、反过来不行。
/// 修前这一格是**静默把 7.5 变成 0**，那是三种结果里最坏的。
#[test]
fn set_value_is_strict_no_widening() {
    let ctx = ctx();
    let d = ctx.heap().alloc_array_typed("double", vec![Value::F64(7.5)]);
    let r = set(&ctx, &d, &Value::I64(42), 0);
    assert!(r.is_err(), "严格口径：double[] 不收整数");
    assert!(matches!(elem0(&d), Value::F64(f) if f == 7.5), "原值不得被动");
    // 同种照旧
    set(&ctx, &d, &Value::F64(1.25), 0).expect("double[] 收 F64");
    assert!(matches!(elem0(&d), Value::F64(f) if f == 1.25));
}

/// 回归门：**引用 backing 写 `Null` 完全合法** —— 不钉这条，「把整条路堵死」也会让正例变绿。
#[test]
fn set_value_reference_backing_still_accepts_null() {
    let ctx = ctx();
    let s = ctx.heap().alloc_array_typed("string", vec![Value::Str("x".into())]);
    set(&ctx, &s, &Value::Null, 0).expect("引用元素写 null 合法");
    assert!(matches!(elem0(&s), Value::Null));
}

/// 🔴 正例：`CopyRange` 跨不兼容元素类型必须报错。
#[test]
fn copy_across_incompatible_element_types_raises() {
    let ctx = ctx();
    let si = ctx.heap().alloc_array_typed("string", vec![Value::Str("x".into())]);
    let di = int_arr(&ctx, 9);
    let r = copy(&ctx, &si, 0, &di, 0, 1);
    assert!(r.is_err(), "string[] → int[] 必须报错");
    assert!(matches!(elem0(&di), Value::I64(9)), "目的地不得被清零");
}

/// 回归门：同元素类型的拷贝走**零成本快路**（`perf-bulk-array-copy` 的理由不受影响）。
#[test]
fn copy_same_element_type_is_unaffected() {
    let ctx = ctx();
    let a = int_arr(&ctx, 5);
    let b = int_arr(&ctx, 0);
    copy(&ctx, &a, 0, &b, 0, 1).expect("同型拷贝照旧");
    assert!(matches!(elem0(&b), Value::I64(5)));
}

/// 🔴 **防漂移**：`prim_backing_accepts` 必须与 `set_boxed` 每个臂里的 `if let Value::X` 一致。
///
/// 判据复制是本仓反复出问题的形状（结构审计 R2）。本测试逐格核对
/// 「`accepts` 说能存」⇒「`set_boxed` 真的忠实存了」。探针值刻意**都不是零值**，
/// 所以「读回不是零」就等价于「忠实存了」，无歧义。
///
/// ⚠️ 反方向（`accepts` 说不能 ⇒ `set_boxed` 会存 0）**这里不断言**：`set_boxed` 在不符时
/// 走 `debug_assert!(false)`，debug 下会 panic。那个方向由上面几条行为测试间接覆盖
/// （若 `accepts` 误判为 false，正例会变红）。
#[test]
fn prim_backing_accepts_agrees_with_set_boxed() {
    let ctx = ctx();
    // A primitive stored into `string[]` (REF) is boxed (`ref_word` kind 7) from the ambient heap.
    let _g = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let probes = [
        Value::I64(7), Value::F64(2.5), Value::Bool(true),
        Value::Char('q'), Value::Str("s".into()), Value::Null,
    ];
    // ⚠️ 播种值必须**按元素类型**给：`alloc_array_typed` 走 `pack_backing`，它与 `set_boxed`
    // 共用同一套「类型不符」信号 ⇒ 拿 `I64(0)` 去播 `double[]` 会在**构造期**就 debug-panic。
    // （第一版就这么写的，被这条测试自己抓了出来 —— 说明这套信号是有效的。）
    for (ty, zero) in [
        ("int",    Value::I64(0)),
        ("long",   Value::I64(0)),
        ("byte",   Value::I64(0)),
        ("double", Value::F64(0.0)),
        ("bool",   Value::Bool(false)),
        ("char",   Value::Char('\0')),
        ("string", Value::Null),
    ] {
        for p in &probes {
            let arr = ctx.heap().alloc_array_typed(ty, vec![zero.clone()]);
            let Value::Array(gc) = &arr else { panic!() };
            if !gc.borrow().prim_backing_accepts(p) {
                continue;   // 见上：反方向在 debug 下会 panic，不在这里断言
            }
            gc.borrow().set_boxed(0, p.clone());
            let back = gc.borrow().get_boxed(0);
            let faithful = match (p, &back) {
                (Value::I64(a), Value::I64(b)) => a == b,
                (Value::F64(a), Value::F64(b)) => a == b,
                (Value::Bool(a), Value::Bool(b)) => a == b,
                (Value::Char(a), Value::Char(b)) => a == b,
                (Value::Str(a), Value::Str(b)) => a == b,
                (Value::Null, Value::Null) => true,
                _ => false,
            };
            assert!(
                faithful,
                "{ty}[] 的 prim_backing_accepts 说能存 {p:?}，但 set_boxed 存成了 {back:?} \
                 —— 两份判据漂移了"
            );
        }
    }
}

// ── perf-array-alloc-direct  ────────────────────────────────────
//
// 数组直接在 GC 块里构造（不再先建 `vec![default; n]`）。`typed_filled` 对「默认值恰是
// 该 backing 的分配器零」走零写入快路，其余逐槽原地写；`typed_iter` 从迭代器直写块。
// 钉住：每种 backing 的每个槽读回来都是请求的填充值（含快路判别的边界：`-0.0` 不是零、
// Boxed 的 `Null` 不是零、Boxed 的 `I64(0)` 是零）。

#[test]
fn typed_filled_every_slot_reads_back_the_fill() {
    use crate::object::ArrayObject;
    let ctx = ctx();
    let cases: Vec<(&str, Value)> = vec![
        ("int", Value::I64(0)), ("long", Value::I64(0)), ("byte", Value::I64(0)),
        ("char", Value::Char('\0')), ("bool", Value::Bool(false)),
        ("double", Value::F64(0.0)), ("double", Value::F64(-0.0)), ("double", Value::F64(2.5)),
        ("int", Value::I64(7)), ("bool", Value::Bool(true)), ("char", Value::Char('z')),
        ("string", Value::Null), ("T", Value::I64(0)), ("T", Value::F64(0.0)), ("T", Value::Bool(false)),
    ];
    for (ty, fill) in cases {
        for n in [0usize, 1, 5, 1000] {
            let heap = ctx.heap();
            let et = crate::object::ElemType::intern(ty);
            let arr = ArrayObject::alloc_typed_filled(heap, et, n, fill.clone());
            let Value::Array(gc) = arr else { panic!("expected an array") };
            let a = gc.borrow();
            assert_eq!(a.len(), n);
            for i in 0..n {
                let got = a.get_boxed(i);
                let same = match (&fill, &got) {
                    (Value::I64(x), Value::I64(y)) => x == y,
                    (Value::F64(x), Value::F64(y)) => x.to_bits() == y.to_bits(),
                    (Value::Bool(x), Value::Bool(y)) => x == y,
                    (Value::Char(x), Value::Char(y)) => x == y,
                    (Value::Null, Value::Null) => true,
                    _ => false,
                };
                assert!(same, "{ty}[{n}] slot {i}: filled with {fill:?}, read back {got:?}");
            }
        }
    }
}

#[test]
fn typed_iter_packs_each_element_in_place() {
    use crate::object::ArrayObject;
    let ctx = ctx();
    let heap = ctx.heap();
    let src = [3i64, -1, 70000, 0];
    let arr = ArrayObject::alloc_typed_iter(heap, crate::object::ElemType::intern("int"), src.len(), src.iter().map(|&n| Value::I64(n)));
    let Value::Array(gc) = arr else { panic!("expected an array") };
    assert_eq!(gc.borrow().prim_backing_kind(), Some("int[]"));
    for (i, &n) in src.iter().enumerate() {
        assert!(matches!(gc.borrow().get_boxed(i), Value::I64(v) if v == n));
    }
    let strs = ArrayObject::alloc_typed_iter(heap, crate::object::ElemType::intern("string"), 2,
        [Value::Str("a".into()), Value::Null].into_iter());
    let Value::Array(gc) = strs else { panic!("expected an array") };
    assert!(matches!(gc.borrow().get_boxed(0), Value::Str(s) if s.as_str() == "a"));
    assert!(matches!(gc.borrow().get_boxed(1), Value::Null));
}

#[test]
fn search_prims_preserves_ranges_and_declines_unknown_storage() {
    use super::typed::search_prims;
    let ctx = ctx();
    let array = ArrayObject::alloc_typed_filled(
        ctx.heap(), crate::object::ElemType::intern("int"), 4, Value::I64(0),
    );
    let Value::Array(handle) = array else { panic!("expected an array") };
    handle.borrow().set_boxed(1, Value::I64(4));
    handle.borrow().set_boxed(3, Value::I64(4));
    assert_eq!(search_prims(&array, &Value::I64(4), 0, 4, false), 1);
    assert_eq!(search_prims(&array, &Value::I64(4), 3, 0, true), 3);
    assert_eq!(search_prims(&array, &Value::I64(4), 2, 3, false), -1);
    assert_eq!(search_prims(&array, &Value::I64(4), 0, 5, false), -2);
    assert_eq!(search_prims(&array, &Value::I64(4), 4, 0, true), -2);
    assert_eq!(search_prims(&array, &Value::Null, 0, 4, false), -2);
    assert_eq!(search_prims(&ints(&[4]), &Value::I64(4), 0, 1, false), -2);
}

#[test]
fn search_prims_respects_stored_integer_width_and_direction() {
    use super::typed::search_prims;
    let ctx = ctx();
    for (tag, stored, alias) in [
        ("byte", 255, -1), ("int", -1, u32::MAX as i64), ("int", i32::MIN as i64, 1 << 31),
        ("long", i64::MIN, 0), ("long", i64::MAX, -1),
    ] {
        let array = ArrayObject::alloc_typed_filled(
            ctx.heap(), crate::object::ElemType::intern(tag), 5, Value::I64(1),
        );
        let Value::Array(handle) = array else { unreachable!() };
        let needle = Value::I64(stored);
        for index in [1, 3] { handle.borrow().set_boxed(index, needle); }
        assert_eq!(search_prims(&array, &needle, 0, 5, false), 1);
        assert_eq!(search_prims(&array, &needle, 4, 0, true), 3);
        assert_eq!(search_prims(&array, &needle, 2, 3, false), -1);
        assert_eq!(search_prims(&array, &needle, 2, 1, true), 1);
        assert_eq!(search_prims(&array, &Value::I64(alias), 0, 5, false), -1);
    }
}

#[test]
fn search_prims_accepts_null_in_string_arrays() {
    use super::typed::search_prims;
    let ctx = ctx();
    let array = ArrayObject::alloc_typed_filled(
        ctx.heap(), crate::object::ElemType::intern("string"), 3, Value::Null,
    );
    let Value::Array(handle) = array else { panic!("expected an array") };
    handle.borrow().set_boxed(1, Value::Str("é".into()));
    assert_eq!(search_prims(&array, &Value::Str("é".into()), 0, 3, false), 1);
    assert_eq!(search_prims(&array, &Value::Null, 2, 0, true), 2);
    assert_eq!(search_prims(&array, &Value::Null, 1, 2, false), -1);
}

#[test]
fn string_search_preserves_storage_ranges_nulls_and_declined_elements() {
    use super::typed::search_prims;
    let ctx = ctx();
    for kind in [crate::object::ElemKind::Ref, crate::object::ElemKind::Mixed] {
        let array = ArrayObject::alloc_filled(ctx.heap(), crate::object::ElemType::intern("string"), kind, 5, Value::Null);
        let _root = ctx.heap().pin_root(array);
        let Value::Array(handle) = array else { panic!("expected array") };
        for index in [1, 3] { handle.borrow().set_boxed(index, Value::Str(ctx.heap().alloc_str("é中"))); }
        let needle = Value::Str(ctx.heap().alloc_str("é中"));
        let _needle_root = ctx.heap().pin_root(needle);
        assert_eq!(search_prims(&array, &needle, 0, 5, false), 1);
        assert_eq!(search_prims(&array, &needle, 4, 0, true), 3);
        assert_eq!(search_prims(&array, &needle, 2, 3, false), -1);
        assert_eq!(search_prims(&array, &needle, 2, 4, false), 3);
        assert_eq!(search_prims(&array, &Value::Null, 0, 5, false), 0);
        assert_eq!(search_prims(&array, &Value::Null, 4, 0, true), 4);
        assert_eq!(search_prims(&array, &needle, 0, 0, false), -1);
        assert_eq!(search_prims(&array, &needle, 0, 6, false), -2);
        let other = ArrayObject::alloc_typed_filled(ctx.heap(), crate::object::ElemType::intern("int"), 1, Value::I64(0));
        handle.borrow().set_boxed(2, other);
        let missing = Value::Str(ctx.heap().alloc_str("missing"));
        assert_eq!(search_prims(&array, &missing, 0, 5, false), -2);
        assert_eq!(search_prims(&array, &needle, 0, 5, false), 1);
        assert_eq!(search_prims(&array, &needle, 4, 0, true), 3);
        assert_eq!(search_prims(&array, &needle, 2, 0, true), -2);
    }
}

#[test]
fn string_search_checks_each_slice_in_both_directions() {
    use super::typed::search_prims;
    let ctx = ctx();
    let values = [Value::Null, Value::Str("ab".into()), Value::Str("é".into()),
                  Value::Str("中".into()), Value::Null, Value::Str("é".into())];
    for kind in [crate::object::ElemKind::Ref, crate::object::ElemKind::Mixed] {
        let array = ArrayObject::alloc_filled(ctx.heap(), crate::object::ElemType::intern("string"), kind, values.len(), Value::Null);
        let Value::Array(handle) = array else { panic!("expected array") };
        for (i, value) in values.iter().enumerate() {
            handle.borrow().set_boxed(i, *value);
        }
        for needle in [Value::Null, Value::Str("é".into()), Value::Str("ba".into())] {
            for lo in 0..values.len() {
                for hi in lo..values.len() {
                    let found = |i: &usize| values[*i] == needle;
                    let expected = |i: Option<usize>| i.map_or(-1, |i| i as i64);
                    assert_eq!(search_prims(&array, &needle, lo as i64, hi as i64 + 1, false),
                               expected((lo..=hi).find(found)));
                    assert_eq!(search_prims(&array, &needle, hi as i64, lo as i64, true),
                               expected((lo..=hi).rfind(found)));
                }
            }
        }
    }
}

fn grow_copy(ctx: &VmContext, src: &Value, count: i64, new_len: i64) -> anyhow::Result<Value> {
    crate::exec::builtin_dispatch::exec_builtin_value(
        ctx, "__array_grow_copy",
        &[*src, Value::I64(count), Value::I64(new_len)],
    )
}

#[test]
fn grow_copy_preserves_mode_copies_prefix_and_zeroes_tail() {
    let ctx = ctx();
    // Packed int[] preserves ArrayMode::I32, copies prefix [0..count), and zeroes [count..new_len).
    let src = ArrayObject::alloc_typed_filled(
        ctx.heap(), crate::object::ElemType::intern("int"), 4, Value::I64(0),
    );
    let Value::Array(src_ref) = src else { panic!("expected array") };
    for (i, v) in [11, 22, 33, 44].into_iter().enumerate() {
        src_ref.borrow().set_boxed(i, Value::I64(v));
    }
    let grown = grow_copy(&ctx, &src, 3, 8).expect("grow_copy int[] ok");
    let Value::Array(grown_ref) = grown else { panic!("expected array") };
    assert!(!ArrRef::ptr_eq(&src_ref, &grown_ref));
    assert_eq!(grown_ref.borrow().mode(), src_ref.borrow().mode());
    assert_eq!(grown_ref.borrow().len(), 8);
    assert_eq!(read(&grown), vec![11, 22, 33, 0, 0, 0, 0, 0]);
    // Mutating destination does not affect source.
    grown_ref.borrow().set_boxed(0, Value::I64(999));
    assert_eq!(read(&src), vec![11, 22, 33, 44]);

    // Reference string[] preserves Ref mode, copies references, and fills tail with Null.
    let ssrc = ArrayObject::alloc_filled(
        ctx.heap(), crate::object::ElemType::intern("string"),
        crate::object::ElemKind::Ref, 2, Value::Null,
    );
    let Value::Array(ssrc_ref) = ssrc else { panic!("expected array") };
    ssrc_ref.borrow().set_boxed(0, Value::Str(ctx.heap().alloc_str("alpha")));
    ssrc_ref.borrow().set_boxed(1, Value::Str(ctx.heap().alloc_str("beta")));
    let sgrown = grow_copy(&ctx, &ssrc, 2, 4).expect("grow_copy string[] ok");
    let Value::Array(sgrown_ref) = sgrown else { panic!("expected array") };
    assert_eq!(sgrown_ref.borrow().mode(), crate::object::ArrayMode::Ref);
    assert_eq!(sgrown_ref.borrow().len(), 4);
    assert_eq!(sgrown_ref.borrow().get_boxed(0), Value::Str(ctx.heap().alloc_str("alpha")));
    assert_eq!(sgrown_ref.borrow().get_boxed(1), Value::Str(ctx.heap().alloc_str("beta")));
    assert_eq!(sgrown_ref.borrow().get_boxed(2), Value::Null);
    assert_eq!(sgrown_ref.borrow().get_boxed(3), Value::Null);

    // Zero count allocates a fresh zeroed array of newLength without reading source.
    let zero_grown = grow_copy(&ctx, &src, 0, 6).expect("grow_copy count=0 ok");
    assert_eq!(read(&zero_grown), vec![0, 0, 0, 0, 0, 0]);
}

#[test]
fn grow_copy_rejects_invalid_arguments() {
    let ctx = ctx();
    let src = ArrayObject::alloc_typed_filled(
        ctx.heap(), crate::object::ElemType::intern("int"), 4, Value::I64(0),
    );
    assert!(grow_copy(&ctx, &Value::Null, 0, 4).is_err());
    assert!(grow_copy(&ctx, &src, -1, 4).is_err());
    assert!(grow_copy(&ctx, &src, 0, -1).is_err());
    assert!(grow_copy(&ctx, &src, 5, 8).is_err(), "count > src.len()");
    assert!(grow_copy(&ctx, &src, 4, 3).is_err(), "count > newLength");
}

#[test]
fn grow_copy_and_snapshot_zero_tail_on_recycled_dirty_slots() {
    let ctx = ctx();
    // Fill and drop several same-sized arrays with non-zero bytes, then force GC so their
    // slots become dirty recyclable holes before calling grow_copy / snapshot.
    for _ in 0..32 {
        let dirty = ArrayObject::alloc_typed_filled(
            ctx.heap(), crate::object::ElemType::intern("int"), 19, Value::I64(0x5A5A_5A5A),
        );
        let _ = dirty;
    }
    ctx.heap().collect_full();

    let src = ArrayObject::alloc_typed_filled(
        ctx.heap(), crate::object::ElemType::intern("int"), 11, Value::I64(0),
    );
    let Value::Array(src_ref) = &src else { panic!("expected array") };
    for i in 0..11 {
        src_ref.borrow().set_boxed(i, Value::I64((i as i64 + 1) * 100));
    }

    let grown = grow_copy(&ctx, &src, 7, 19).expect("grow_copy odd count on recycled slot");
    let Value::Array(grown_ref) = &grown else { panic!("expected array") };
    assert_eq!(grown_ref.borrow().len(), 19);
    for i in 0..7 {
        assert_eq!(grown_ref.borrow().get_boxed(i), Value::I64((i as i64 + 1) * 100));
    }
    for i in 7..19 {
        assert_eq!(grown_ref.borrow().get_boxed(i), Value::I64(0), "tail index {i} must be zero");
    }

    let snap = crate::exec::builtin_dispatch::exec_builtin_value(
        &ctx, "__array_snapshot", &[src, Value::I64(3), Value::I64(7)],
    ).expect("snapshot odd range on recycled slot");
    let Value::Array(snap_ref) = &snap else { panic!("expected array") };
    assert_eq!(snap_ref.borrow().len(), 7);
    for i in 0..7 {
        assert_eq!(snap_ref.borrow().get_boxed(i), Value::I64(((i + 3) as i64 + 1) * 100));
    }
}


