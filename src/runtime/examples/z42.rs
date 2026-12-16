//! C embedding archive assembled from the runtime and independent backend rlibs.
pub use z42::host::*;

/// Register this archive's linked backends before calling the host C API.
#[unsafe(no_mangle)]
pub extern "C" fn z42_component_init_linked() -> z42::components::abi::ComponentStatus {
    match register() {
        Ok(()) => z42::components::abi::ComponentStatus::OK,
        Err(_) => z42::components::abi::ComponentStatus::ERROR,
    }
}
fn register() -> anyhow::Result<()> {
    #[cfg(all(feature = "interp", not(target_arch = "wasm32")))]
    unsafe { z42::components::abi::register_static_component(z42::components::abi::Z42_COMPONENT_ID_INTERP, z42_interp::z42_interp_init)?; }
    #[cfg(all(feature = "jit", z42_jit_supported))]
    unsafe { z42::components::abi::register_static_component(z42::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::component::z42_jit_init)?; }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
#[path = "z42/web.rs"]
mod web;
