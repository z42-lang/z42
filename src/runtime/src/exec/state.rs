//! Execution-owned shared VM state; concrete backends are selected by the facade.
use super::engine::EngineRegistry;

pub(crate) struct ExecState {
    pub stack_alloc: super::call::stack_alloc::StackAllocPolicy,
    pub builtins: &'static [super::call::builtin_abi::BuiltinDesc],
    /// Reports a native module call to whoever observes this VM; bound by the composition root.
    pub native_call_entered: super::call::builtin_dispatch::NativeCallObserver,
    #[cfg(feature = "debugger-hooks")]
    pub debugger: std::sync::OnceLock<Box<dyn super::engine::DebuggerBackend>>,
    pub engines: EngineRegistry,
    #[cfg(feature = "interp")]
    pub task_runtime: std::sync::Arc<super::task_sched::TaskRuntime>,
    pub io_reactor: std::sync::Arc<super::io_reactor::IoReactor>,
}

impl ExecState {
    pub(crate) fn new(
        engines: EngineRegistry,
        builtins: &'static [super::call::builtin_abi::BuiltinDesc],
        stack_alloc: super::call::stack_alloc::StackAllocPolicy,
        native_call_entered: super::call::builtin_dispatch::NativeCallObserver,
    ) -> Self {
        Self {
            engines,
            builtins,
            stack_alloc,
            native_call_entered,
            #[cfg(feature = "debugger-hooks")]
            debugger: std::sync::OnceLock::new(),
            #[cfg(feature = "interp")]
            task_runtime: std::sync::Arc::new(super::task_sched::TaskRuntime::new()),
            io_reactor: std::sync::Arc::new(super::io_reactor::IoReactor::new()),
        }
    }
}
