use super::*;

#[test]
fn argument_arity_is_checked_before_nominal_lookup() {
    let no_lookup = |_: &str| panic!("arity mismatch should not load a type");
    let one = ["Global".to_owned()];
    assert_eq!(erased_instance_matches("Box", &one, "Box<int,string>", no_lookup), Some(false));
    assert!(!open_store_matches("Box<T,U>", "Box", &one, &no_lookup));
    assert!(!type_name_matches("Box<T,U>", "Box<int>", &no_lookup));
    assert!(!type_name_matches("Box<T>", "Box<int,string>", &no_lookup));
}

#[test]
fn nested_arguments_trim_whitespace_and_keep_nominal_names() {
    let nominal = |name: &str| name == "全局";
    let pattern = "Pair< 全局 , Map<string, T?[]> >";
    assert!(type_name_matches(pattern, "Pair<全局, Map<string, Demo.C[]>>", &nominal));
    assert!(!type_name_matches(pattern, "Pair<Other, Map<string, Demo.C[]>>", &nominal));
    assert!(!type_name_matches(pattern, "Pair<全局, Map<int, Demo.C[]>>", &nominal));
    assert!(has_erased_array_type_argument(pattern, &nominal));
    assert!(!has_erased_array_type_argument("Pair<全局, Map<string, Demo.C[]>>", &nominal));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_type_arguments() {
    use std::hint::black_box;
    fn measure(label: &str, expected: bool, check: impl Fn() -> bool) {
        assert_eq!(check(), expected);
        let start = std::time::Instant::now();
        for _ in 0..500_000 {
            black_box(check());
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 2_000.0);
    }

    let args = ["int".to_owned(), "Map<string,Demo.C[]>".to_owned()];
    let pattern = "Pair<int,Map<string,T[]>>";
    let actual = "Pair<int,Map<string,Demo.C[]>>";
    measure("erased", true, || {
        erased_instance_matches("Pair", black_box(&args), black_box(actual), |_| false) == Some(true)
    });
    measure("store", true, || open_store_matches(black_box(pattern), "Pair", black_box(&args), &|_| false));
    measure("nested", true, || type_name_matches(black_box(pattern), black_box(actual), &|_| false));
    measure("arity", false, || type_name_matches(black_box(pattern), black_box("Pair<int>"), &|_| false));
    measure("open", true, || has_erased_array_type_argument(black_box(pattern), &|_| false));
}

#[test]
fn argument_slices_keep_nested_commas_empty_slots_and_unicode_boundaries() {
    let parts = split_top_level_args(" Å , Map<甲, Pair<β,γ>> , , 末,");
    assert_eq!(parts.as_slice(), ["Å", "Map<甲, Pair<β,γ>>", "", "末", ""]);
    assert_eq!(split_top_level_args("").as_slice(), [""]);
    assert_eq!(split_top_level_args("a>, b<c,d").as_slice(), ["a>", "b<c,d"]);
    assert!(!split_top_level_args("a,b,c,d").spilled());
}
