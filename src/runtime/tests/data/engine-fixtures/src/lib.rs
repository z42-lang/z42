//! Runtime test assembly of the built-in baseline interpreter.
use z42::components::bridge::{test_ensure_builtin_baseline, VmContext};

pub fn ensure_baseline(vm: &VmContext) -> anyhow::Result<()> {
    test_ensure_builtin_baseline(vm)
}
