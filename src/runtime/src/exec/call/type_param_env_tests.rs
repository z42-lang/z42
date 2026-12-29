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
    assert_eq!(env.substitute(&ctx, "Std.Collections.Dictionary<$mta:1,$mta:0>"),
               "Std.Collections.Dictionary<int,Demo.Entry>");
    // Out of range / no receiver: the marker stays (reads as an open argument).
    assert_eq!(env.substitute(&ctx, "Demo.Box<$mta:5>"), "Demo.Box<$mta:5>");
    assert_eq!(env.substitute(&ctx, "Demo.Box<$cta:0@Demo.G>"), "Demo.Box<$cta:0@Demo.G>");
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
