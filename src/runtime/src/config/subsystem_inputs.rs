//! Convert resolved facade settings into subsystem-owned inputs.

use crate::exec::stack_alloc::StackAllocPolicy;
use super::RuntimeConfig;
use crate::gc::GcConfig;

impl RuntimeConfig {
    /// Capture construction inputs without exposing facade settings to the VM builder.
    pub(crate) fn vm_config(&self) -> crate::config::VmConfig {
        crate::config::VmConfig {
            safepoint_throttle: self.safepoint_throttle,
            stack_alloc: match self.stackalloc.as_deref() {
                Some("off" | "0" | "heap") => StackAllocPolicy::Off,
                Some("stats") => StackAllocPolicy::Stats,
                _ => StackAllocPolicy::On,
            },
            gc: self.gc_config(),
            gc_max_bytes: self.gc_max_bytes,
            gc_trace: self.gc_trace,
            sample_hz: self.sample_hz,
            trace_timeline: self.trace_out.is_some(),
            vm_thread_stack_size: self.vm_thread_stack_size(),
            async_workers: self.async_workers(),
            blocking_max_threads: self.blocking_max_threads(),
        }
    }

    /// Capture the resolved JIT inputs; the backend never interprets facade settings.
    pub fn jit_config(&self) -> crate::exec::JitConfig {
        crate::exec::JitConfig {
            threshold: self.jit_threshold,
            osr_threshold: self.osr_threshold,
            interp_tierup: self.jit_interp_tierup,
            profile: self.jit_profile,
            debug_promote: self.jit_debug_promote,
        }
    }

    /// Capture this runtime's heap policy without exposing the facade to GC.
    pub fn gc_config(&self) -> GcConfig {
        GcConfig {
            mode: self.gc_mode,
            minor_threshold: self.gc_minor_threshold,
            pause_window: self.gc_pause_window,
            soft_threshold: self.gc_soft_threshold,
            nursery_bytes: self.gc_nursery_bytes,
            loh_bytes: self.gc_loh_bytes,
            promotion_age: self.gc_promotion_age,
            adaptive_promotion: self.gc_adaptive_promotion,
            incremental: self.gc_incremental,
            pause_target_ms: self.gc_pause_target_ms,
            slice_ms: self.gc_slice_ms,
            phases: self.gc_phases,
            verify_cards: self.gc_verify_cards,
            near_limit_ratio: self.gc_near_limit_ratio,
            pressure_ratio: self.gc_pressure_ratio,
        }
    }
}

#[cfg(test)]
#[path = "subsystem_inputs_tests.rs"]
mod tests;
