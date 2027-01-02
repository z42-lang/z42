//! Execution policy declared by a package or selected by its caller.

/// Execution mode for a module or VM session.
///
/// The five canonical modes are:
/// - `Interp` (`full-interp` / `interp`): bytecode interpreter only.
/// - `Jit` (`full-jit` / `jit`): online JIT compilation.
/// - `Aot` (`full-aot` / `aot`): strict precompiled AOT only — zero JIT or interpreter fallback.
/// - `AotJit` (`aot-jit`): AOT primary with online JIT fallback for uncompiled/dynamic code.
/// - `AotInterp` (`aot-interp`): AOT primary with interpreter fallback (JIT disabled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    /// Bytecode interpreter only (`full-interp` / `interp`).
    Interp,
    /// Just-in-time compilation (`full-jit` / `jit`).
    Jit,
    /// Strict ahead-of-time compilation (`full-aot` / `aot`) — no JIT or interpreter fallback.
    Aot,
    /// Ahead-of-time primary execution with online JIT fallback (`aot-jit`).
    AotJit,
    /// Ahead-of-time primary execution with interpreter fallback (`aot-interp`).
    AotInterp,
}

impl ExecMode {
    /// Whether this mode loads and executes precompiled AOT images.
    #[inline]
    pub const fn uses_aot(self) -> bool {
        matches!(self, Self::Aot | Self::AotJit | Self::AotInterp)
    }

    /// Whether this mode requires and attaches the online JIT engine.
    #[inline]
    pub const fn uses_jit(self) -> bool {
        matches!(self, Self::Jit | Self::AotJit)
    }

    /// Whether this mode forbids falling back from AOT to JIT or interpreter.
    #[inline]
    pub const fn is_strict_aot(self) -> bool {
        matches!(self, Self::Aot)
    }

    /// Whether this mode may execute functions in the baseline interpreter.
    #[inline]
    pub const fn allows_interp_fallback(self) -> bool {
        matches!(self, Self::Interp | Self::Jit | Self::AotJit | Self::AotInterp)
    }
}

impl Default for ExecMode {
    fn default() -> Self {
        ExecMode::Interp
    }
}
