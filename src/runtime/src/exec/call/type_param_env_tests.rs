use super::*;

fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn mta_args(v: &[&str]) -> Vec<Arc<str>> {
    v.iter().map(|s| Arc::from(*s)).collect()
}

#[test]
fn method_markers_read_the_method_arguments() {
    let ctx = VmContext::new();
    let mta = mta_args(&["Demo.Entry", "int"]);
    let env = TypeParamEnv::new(&mta, None);
    assert_eq!(env.substituted(&ctx, "Std.Collections.Dictionary<$mta:1,$mta:0>"),
               "Std.Collections.Dictionary<int,Demo.Entry>");
    // Out of range / no receiver: the marker stays (reads as an open argument).
    assert_eq!(env.substituted(&ctx, "Demo.Box<$mta:5>"), "Demo.Box<$mta:5>");
    assert_eq!(env.substituted(&ctx, "Demo.Box<$cta:0@Demo.G>"), "Demo.Box<$cta:0@Demo.G>");
}

#[test]
fn test_target_names_builtins_by_class() {
    let ctx = VmContext::new();
    let mta = mta_args(&["int", "object", "string", "Demo.Entry", "Std.Collections.List<int>"]);
    let env = TypeParamEnv::new(&mta, None);
    assert_eq!(env.test_target(&ctx, "$mta:0"), "Std.Int32");
    assert_eq!(env.test_target(&ctx, "$mta:1"), "Std.Object");
    assert_eq!(env.test_target(&ctx, "$mta:2"), "Std.String");
    assert_eq!(env.test_target(&ctx, "$mta:3"), "Demo.Entry");
    // Only a whole-target keyword is renamed; arguments keep the spelling instances record.
    assert_eq!(env.test_target(&ctx, "$mta:4"), "Std.Collections.List<int>");
    assert_eq!(env.test_target(&ctx, "Demo.Box<$mta:0>"), "Demo.Box<int>");
}

#[test]
fn site_args_without_markers_are_returned_as_is() {
    let ctx = VmContext::new();
    let env = TypeParamEnv::new(&[], None);
    let site = TypeArgs::intern(&args(&["int"]));
    assert!(!site.has_markers());
    assert!(env.instantiate(&ctx, site) == site);
}

#[test]
fn site_args_with_markers_are_substituted_and_interned() {
    let ctx = VmContext::new();
    let mta = mta_args(&["Demo.Entry"]);
    let env = TypeParamEnv::new(&mta, None);
    let site = TypeArgs::intern(&args(&["$mta:0", "Std.Collections.List<$mta:0>"]));
    assert!(site.has_markers());
    let got = env.instantiate(&ctx, site);
    assert!(!got.has_markers());
    assert!(got == TypeArgs::intern(&args(&["Demo.Entry", "Std.Collections.List<Demo.Entry>"])));
}

/// A heap object of class `name` carrying interned `targs`, as `ObjNew` fills one in.
fn object(ctx: &VmContext, name: &str, targs: &[&str]) -> Value {
    let td = std::sync::Arc::new(crate::object::TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: crate::zpkg::index::name::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::index::name::NameIndex::new(),
        cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    });
    let mut object = crate::object::OwnedObject::of_type(td);
    object.set_type_args(TypeArgs::intern(&args(targs)));
    ctx.heap().alloc_script_object(object)
}

#[test]
fn class_argument_of_the_declaring_class_is_the_interned_one() {
    let ctx = VmContext::new();
    let o = object(&ctx, "Demo.Bag", &["int"]);
    let bound = class_type_arg(&ctx, &o, 0, Some("Demo.Bag")).expect("bound");
    assert_eq!(bound, "int");
    assert!(matches!(bound, Cow::Borrowed(_)), "the interned spelling itself, not a copy");
    assert!(matches!(class_type_arg(&ctx, &o, 0, None), Some(Cow::Borrowed(_))));
    assert!(class_type_arg(&ctx, &o, 1, Some("Demo.Bag")).is_none(), "past the arguments");
    // Another owner's parameter: resolved through the base chain, which this class has none of.
    assert!(class_type_arg(&ctx, &o, 0, Some("Demo.Other")).is_none());
}

#[test]
fn class_argument_of_a_constructed_name_comes_from_the_name() {
    let ctx = VmContext::new();
    let o = object(&ctx, "Demo.Box<Demo.Entry>", &[]);
    let bound = class_type_arg(&ctx, &o, 0, Some("Demo.Box")).expect("bound");
    assert_eq!(bound, "Demo.Entry");
    assert!(matches!(bound, Cow::Owned(_)), "parsed out of the name");
    assert_eq!(class_type_arg(&ctx, &o, 0, None).as_deref(), Some("Demo.Entry"));
}

#[test]
fn a_whole_marker_target_is_not_copied() {
    let ctx = VmContext::new();
    let mta = mta_args(&["Demo.Entry"]);
    let env = TypeParamEnv::new(&mta, None);
    assert!(matches!(env.substituted(&ctx, "Demo.Box$1"), Cow::Borrowed(_)), "no marker: the name itself");
    assert!(matches!(env.substituted(&ctx, "Demo.Box<$mta:5>"), Cow::Borrowed(_)), "unbound marker: verbatim");
    assert!(matches!(env.test_target(&ctx, "$mta:0"), Cow::Borrowed(_)), "a whole marker: the argument itself");
    // A keyword spelling is renamed to the class, which is a constant.
    let ints = mta_args(&["int"]);
    assert_eq!(TypeParamEnv::new(&ints, None).test_target(&ctx, "$mta:0"), "Std.Int32");
}

#[test]
fn bind_forwarded_mta_slice_borrows_identity_and_interns_composite_without_handles() {
    let ctx = VmContext::new();
    let caller = mta_args(&["Demo.Key", "Demo.Val", "int"]);

    // Identity `$mta:0..k` borrows `&caller[..k]` directly (pointer-identical!).
    let id_site = TypeArgs::intern_strs(&["$mta:0", "$mta:1"]);
    let bound_id = bind_forwarded_mta_slice(&ctx, id_site.as_arc_slice(), &caller, None);
    assert_eq!(bound_id.len(), 2);
    assert_eq!(bound_id.as_ptr(), caller.as_ptr());

    // Direct receiver `$cta:1..3@Demo.Triple` borrows `&recv_ta.as_arc_slice()[1..3]` directly!
    let recv = object(&ctx, "Demo.Triple", &["bool", "Demo.Mid", "Std.String"]);
    let cta_site = TypeArgs::intern_strs(&["$cta:1@Demo.Triple", "$cta:2@Demo.Triple"]);
    let bound_cta = bind_forwarded_mta_slice(&ctx, cta_site.as_arc_slice(), &caller, Some(&recv));
    let expected_recv_ta = TypeArgs::intern_strs(&["bool", "Demo.Mid", "Std.String"]);
    assert_eq!(
        bound_cta.as_ptr(),
        unsafe { expected_recv_ta.as_arc_slice().as_ptr().add(1) }
    );

    // Composite template substitutes and returns canonical interned TypeArgs::as_arc_slice().
    let gen_site = TypeArgs::intern_strs(&["Std.Collections.List<$mta:0>", "$cta:0@Demo.Triple"]);
    let bound_gen = bind_forwarded_mta_slice(&ctx, gen_site.as_arc_slice(), &caller, Some(&recv));
    let expected_gen = TypeArgs::intern_strs(&["Std.Collections.List<Demo.Key>", "bool"]);
    assert_eq!(bound_gen.as_ptr(), expected_gen.as_arc_slice().as_ptr());
}

#[test]
fn forwarding_plan_and_raw_site_intern_the_same_slice_across_capacity_boundary() {
    let ctx = VmContext::new();
    let caller = mta_args(&["甲", "int"]);
    let raw = mta_args(&["$mta:1", "Demo.Box<$mta:0>", "$mta:8", "bool", "$mta:0", "X", "Y", "$mta:1[]"]);
    let expected = ["int", "Demo.Box<甲>", "$mta:8", "bool", "甲", "X", "Y", "int[]"];
    for n in [1, 4, 5, 8] {
        let plan = TypeArgs::intern_strs(&raw[..n]).as_arc_slice();
        let canonical = TypeArgs::intern_strs(&expected[..n]).as_arc_slice();
        for site in [&raw[..n], plan] {
            assert!(std::ptr::eq(bind_forwarded_mta_slice(&ctx, site, &caller, None), canonical));
        }
    }
    let closed = mta_args(&["甲", "Demo.Box$1", "int", "string", "bool"]);
    assert!(std::ptr::eq(bind_forwarded_mta_slice(&ctx, &closed, &caller, None), closed.as_slice()));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_forwarded_args() {
    use std::hint::black_box;
    const N: usize = 200_000;
    let ctx = VmContext::new();
    let caller = mta_args(&["Demo.Key", "int"]);
    let raw = mta_args(&["$mta:1", "Demo.Box<$mta:0>", "$mta:0", "bool", "$mta:1", "X", "Y", "$mta:0"]);
    let closed = mta_args(&["Demo.Key", "int", "Demo.Box$1", "bool", "X", "Y", "Z", "string"]);
    let run = |label: &str, site: &[Arc<str>]| {
        let probe = || bind_forwarded_mta_slice(&ctx, black_box(site), black_box(&caller), None);
        black_box(probe());
        let start = Instant::now();
        for _ in 0..N {
            black_box(probe());
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    };
    use std::time::Instant;
    run("identity", TypeArgs::intern_strs(&["$mta:0", "$mta:1"]).as_arc_slice());
    run("closed", &closed);
    for n in [1, 4, 5, 8] {
        run(&format!("plan{n}"), TypeArgs::intern_strs(&raw[..n]).as_arc_slice());
        run(&format!("raw{n}"), &raw[..n]);
    }
}

#[test]
fn objnew_interns_mixed_arguments_across_the_stack_boundary() {
    let ctx = VmContext::new();
    let recv = object(&ctx, "Demo.Owner", &["甲", "bool"]);
    let caller = mta_args(&["int"]);
    let env = TypeParamEnv::new(&caller, Some(&recv));
    let site = ["$mta:0", "$cta:1@Demo.Owner", "Pair<$cta:0@Demo.Owner,$mta:0>", "string", "$mta:7"];
    let expected = ["int", "bool", "Pair<甲,int>", "string", "$mta:7"];
    for n in [1, 4, 5] {
        let open = TypeArgs::intern_strs(&site[..n]);
        let got = env.instantiate(&ctx, open);
        assert!(got == TypeArgs::intern_strs(&expected[..n]));
        assert_eq!(got.has_markers(), n == 5);
        assert!(env.instantiate(&ctx, open) == got);
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_objnew_args() {
    use std::hint::black_box;
    const N: usize = 200_000;
    let ctx = VmContext::new();
    let recv = object(&ctx, "Demo.Owner", &["Demo.Key"]);
    let caller = mta_args(&["Demo.Key", "int"]);
    let env = TypeParamEnv::new(&caller, None);
    let owner = TypeParamEnv::new(&caller, Some(&recv));
    let run = |label: &str, scope: &TypeParamEnv<'_, '_>, args: &[&str]| {
        let site = TypeArgs::intern_strs(args);
        let probe = || black_box(scope).instantiate(&ctx, black_box(site));
        black_box(probe());
        let start = std::time::Instant::now();
        for _ in 0..N {
            black_box(probe());
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    };
    run("closed", &env, &["int"]);
    run("receiver", &owner, &["$cta:0@Demo.Owner"]);
    run("method", &env, &["$mta:0"]);
    run("unbound", &env, &["$mta:7"]);
    run("nested", &env, &["Demo.Box<$mta:0>"]);
    let mixed = ["$mta:0", "string", "$mta:1", "bool", "Demo.Box<$mta:0>"];
    run("four", &env, &mixed[..4]);
    run("five", &env, &mixed);
}

#[test]
fn objnew_reuses_only_the_complete_in_order_receiver_arguments() {
    let ctx = VmContext::new();
    let recv = object(&ctx, "Demo.Owner", &["甲", "bool"]);
    let env = TypeParamEnv::new(&[], Some(&recv));
    for (site, expected) in [
        (vec!["$cta:0@Demo.Owner", "$cta:1@Demo.Owner"], vec!["甲", "bool"]),
        (vec!["$cta:1@Demo.Owner", "$cta:0@Demo.Owner"], vec!["bool", "甲"]),
        (vec!["$cta:0@Demo.Owner"], vec!["甲"]),
        (vec!["$cta:1@Demo.Owner"], vec!["bool"]),
    ] {
        assert!(env.instantiate(&ctx, TypeArgs::intern_strs(&site)) == TypeArgs::intern_strs(&expected));
    }
}
