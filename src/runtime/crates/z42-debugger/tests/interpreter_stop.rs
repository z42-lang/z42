//! Exercise the debugger bridge with an executing interpreter and a concurrent GC pause.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::{mpsc, Mutex};
use std::time::Duration;
use z42::components::bridge::{install_debugger_backend, DebuggerBackend, VmContext};
use z42::exec::stack::FrameSnapshot;
use z42::metadata::{Function, Module};
use z42::object::Value;
use z42::threads::safepoint::request_gc_pause;
use z42_debugger::{bind_source_line, BreakpointSite};
use z42_zpkg::debug::LineEntry;
use z42_zpkg::ir::FunctionCold;
use z42_zpkg::{BasicBlock, ExecMode, Instruction, Terminator};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Breakpoint {
    sites: Vec<BreakpointSite>,
    stopped: mpsc::Sender<Vec<FrameSnapshot>>,
    resume: Mutex<mpsc::Receiver<()>>,
}

impl DebuggerBackend for Breakpoint {
    fn should_stop(&self, function: &Function, block: u32, instruction: u32) -> bool {
        function.name == "Demo.Main"
            && self.sites.contains(&BreakpointSite { block, instruction })
    }

    fn stopped(&self, stack: Vec<FrameSnapshot>) {
        self.stopped.send(stack).unwrap();
        self.resume.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
    }
}

#[test]
fn source_breakpoints_stop_before_instruction_and_terminator_and_allow_gc() {
    let module = demo_module();
    let lines = module.functions[0].line_table();
    let sites = [10, 11]
        .into_iter()
        .flat_map(|line| bind_source_line(lines, "demo.z42", line))
        .collect();
    let owner = VmContext::new();
    let (stopped, stops) = mpsc::channel();
    let (resume, resumes) = mpsc::channel();
    // The backend is statically linked and installed before spawning the worker.
    unsafe {
        install_debugger_backend(
            &owner,
            Box::new(Breakpoint {
                sites,
                stopped,
                resume: Mutex::new(resumes),
            }),
        )
    }
    .unwrap();
    std::thread::scope(|scope| {
        let core = owner.core_arc();
        let worker = scope.spawn(move || {
            let vm = VmContext::new_with_core(core);
            z42_interp::run_returning(&vm, &module, &module.functions[0], &[]).unwrap()
        });

        for line in [10, 11] {
            let stack = stops.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(stack.len(), 1);
            assert_eq!(&*stack[0].func_name, "Demo.Main()");
            assert_eq!(&*stack[0].file, "demo.z42");
            assert_eq!(stack[0].line, line);
            let gc_pause = request_gc_pause(&owner).expect("debugger parked the mutator for GC");
            assert!(owner.heap().collect_full().kind.is_some());
            drop(gc_pause);
            resume.send(()).unwrap();
        }
        assert_eq!(worker.join().unwrap(), Some(Value::I64(42)));
    });
}

fn demo_module() -> Module {
    let function = Function::new(z42_zpkg::ir::Function {
        name: "Demo.Main".into(),
        param_count: 0,
        ret_type: "i64".into(),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::ConstI64 { dst: 0, val: 42 }],
            terminator: Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg: 1,
        cold: Some(Box::new(FunctionCold {
            line_table: [10, 11]
                .into_iter()
                .enumerate()
                .map(|(instr, line)| LineEntry {
                    block: 0,
                    instr: instr as u32,
                    line,
                    file: Some("demo.z42".into()),
                    column: 1,
                })
                .collect(),
            ..Default::default()
        })),
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: None,
    });
    Module::new(
        z42_zpkg::image::ModuleData {
            name: "Demo".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index: Default::default(),
        },
        vec![function],
        Default::default(),
    )
}
