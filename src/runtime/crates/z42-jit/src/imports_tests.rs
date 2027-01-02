use super::*;
use cranelift_jit::{JITBuilder, JITModule};

#[test]
fn helper_specs_match_canonical_helper_names_in_exact_order() {
    let builder = JITBuilder::new(cranelift_module::default_libcall_names())
        .expect("host JITBuilder");
    let module = JITModule::new(builder);
    let specs = build_helper_specs(&module);
    assert_eq!(specs.len(), HELPER_COUNT);
    for (idx, (spec_name, _)) in specs.iter().enumerate() {
        assert_eq!(
            *spec_name, HELPER_NAMES[idx],
            "helper index {idx} mismatch between build_helper_specs and HELPER_NAMES"
        );
    }
}
