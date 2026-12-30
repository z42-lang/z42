//! Core-library descriptors and their logical provider ownership.
use crate::exec::builtin_abi as abi;

const TYPED: &[&[abi::BuiltinDesc]] = &[
    crate::corelib::core::convert::typed::DESCS,
    crate::corelib::core::math::typed::DESCS,
    crate::corelib::core::object::typed::DESCS,
    crate::corelib::os::platform::typed::DESCS,
    crate::corelib::os::system::typed::DESCS,
    crate::corelib::core::runtime_config::typed::DESCS,
    crate::corelib::core::appprops::typed::DESCS,
    crate::corelib::core::symavail::typed::DESCS,
    crate::corelib::core::bench::typed::DESCS,
    crate::corelib::core::crypto::typed::DESCS,
    crate::corelib::core::gc::typed::DESCS,
    crate::corelib::core::char::typed::DESCS,
    crate::corelib::core::string::typed::DESCS,
    crate::corelib::reflection::DESCS,
    crate::corelib::core::assemblyloadcontext::typed::DESCS,
    crate::corelib::core::threading::typed::DESCS,
    #[cfg(feature = "interp")]
    crate::corelib::core::task::typed::DESCS,
    crate::corelib::io::fs::typed::DESCS,
    crate::corelib::os::process::typed::DESCS,
    crate::corelib::os::signals::typed::DESCS,
    crate::corelib::io::typed::DESCS,
    crate::corelib::core::monitor::typed::DESCS,
    crate::corelib::core::atomic::typed::DESCS,
    #[cfg(feature = "net")]
    crate::corelib::net::tcp::typed::DESCS,
    #[cfg(feature = "net")]
    crate::corelib::net::udp::typed::DESCS,
    #[cfg(not(feature = "net"))]
    crate::corelib::net::unsupported::net::DESCS,
    crate::corelib::core::array::typed::DESCS,
    crate::corelib::core::interop::typed::DESCS,
    crate::corelib::core::bitops::typed::DESCS,
    crate::corelib::core::simd128::typed::DESCS,
    crate::exec::SEMANTIC_BUILTIN_DESCS,
    crate::exec::UNION_FRAME_DESCS,
    crate::exec::UNION_FRAME_STORE,
];

const JOINED: [abi::BuiltinDesc; abi::descs_len(TYPED)] = abi::concat_descs(TYPED);

pub(crate) const DESCS: &[abi::BuiltinDesc] = &JOINED;


pub(crate) const PROVIDERS: &[(&str, &[abi::BuiltinDesc])] = &[
    ("z42.core", DESCS),
    ("z42_diagnostics", crate::corelib::core::diagnostics::typed::DESCS),
    ("z42_harness", crate::corelib::io::harness::DESCS),
    #[cfg(any(test, feature = "jit-test-support"))]
    ("z42.test", crate::exec::TEST_BUILTIN_DESCS),
];
