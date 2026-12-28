use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use z42_abi::module as abi;

static SECOND_CALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn first() -> *const abi::Z42NativeModule {
    std::ptr::null()
}
extern "C" fn second() -> *const abi::Z42NativeModule {
    // Keep this entry distinct from first even when identical functions are folded.
    SECOND_CALLED.store(true, Ordering::Relaxed);
    std::ptr::null()
}

#[test]
fn static_module_registration_is_lazy_idempotent_and_rejects_conflicts() {
    let providers = Providers::default();
    assert!(providers.resolve("independent.example").is_none());
    providers.register("independent.example", first).unwrap();
    providers.register("independent.example", first).unwrap();
    assert!(providers.register("independent.example", second).is_err());
    assert!(!SECOND_CALLED.load(Ordering::Relaxed));
    assert!(std::ptr::fn_addr_eq(
        providers.resolve("independent.example").unwrap().unwrap(),
        first as NativeModuleEntry,
    ));
    assert!(providers.resolve("z42_other").is_none());
    providers.register("z42_unknown_library", first).unwrap();
    for name in ["", "../example", "example\\entry", "nul\0name"] {
        assert!(providers.register(name, first).is_err());
    }
}

#[test]
fn linked_source_policy_is_checked_without_invoking_module_entry() {
    use super::super::{NativeLoading, NativeOrigin};
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    extern "C" fn counted() -> *const abi::Z42NativeModule {
        CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::ptr::null()
    }
    let providers = Providers::default();
    providers.register_source("static", counted, NativeOrigin::StaticLink).unwrap();
    providers.register_source("shared", counted, NativeOrigin::SharedLink).unwrap();
    assert!(providers.register_source("static", counted, NativeOrigin::SharedLink).is_err());
    let mut policy = NativeLoading { allow_static: false, allow_shared: false, ..Default::default() };
    for name in ["static", "shared"] {
        assert!(providers.resolve_with_policy(name, &policy).unwrap().is_err());
    }
    assert_eq!(CALLS.load(std::sync::atomic::Ordering::Relaxed), 0);
    policy.allow_shared = true;
    assert!(providers.resolve_with_policy("shared", &policy).unwrap().is_ok());
    assert!(providers.resolve_with_policy("static", &policy).unwrap().is_err());
    assert_eq!(CALLS.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn module_entry_symbol_uses_z42_short_module_convention() {
    assert_eq!(module_entry_symbol("z42_compression"), "z42_compression_module");
    assert_eq!(module_entry_symbol("z42_repl"), "z42_repl_module");
    assert_eq!(module_entry_symbol("z42_fixture"), "z42_fixture_module");
    assert_eq!(module_entry_symbol("custom_ext"), "z42_custom_ext_module");
}
