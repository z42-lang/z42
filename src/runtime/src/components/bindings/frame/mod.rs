//! Interpreter register frames and ref writeback bookkeeping.
//! Reference location access is owned by the shared execution operations.

use crate::exec::{args::CallArgs, ThreadExecState};
use crate::object::Value;
use anyhow::Result;

#[cfg(all(test, z42_test_facade))]
#[path = "frame_tests.rs"]
mod frame_tests;

pub(crate) type Frame<'a> = z42_interp::frame::Frame<'a, ThreadExecState>;

impl z42_interp::frame::Pool for ThreadExecState {
    type Value = Value;
    type Reference = crate::object::RefKind;
    type Error = anyhow::Error;
    type Bindings<'m, 'r> = crate::exec::type_param_env::TypeParamEnv<'m, 'r>;

    fn bindings<'m, 'r>(args: &'m [String], receiver: Option<&'r Value>) -> Self::Bindings<'m, 'r> {
        Self::Bindings::new(args, receiver)
    }
    fn values(&self, count: usize, args: &[Value]) -> Vec<Value> {
        let regs = self.prepare_registers(count, CallArgs::Values(args))
            .expect("contiguous arguments have no register indices");
        #[cfg(test)]
        super::call_probe::frame(args.len(), count);
        regs
    }
    fn gather(&self, count: usize, receiver: Option<Value>, regs: &[Value], indices: &[u32]) -> Result<Vec<Value>> {
        let args = match receiver {
            Some(receiver) => CallArgs::Receiver { receiver, regs, indices },
            None => CallArgs::Registers { regs, indices },
        };
        let values = self.prepare_registers(count, args)?;
        #[cfg(test)]
        super::call_probe::frame(indices.len() + usize::from(receiver.is_some()), count);
        Ok(values)
    }
    fn next_frame_id(&self) -> u32 { self.next_frame_id() }
    fn null() -> Value { Value::Null }
    fn undefined(reg: u32) -> anyhow::Error { anyhow::anyhow!("undefined register %{reg}") }
}
