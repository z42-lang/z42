//! Bytecode handler selection and transfer. The host supplies type matching,
//! exception instrumentation and access to the live frame.
use z42_zpkg::ir::ExceptionEntry;

/// Preserve the table index for type keys even when a boundary is unresolved.
pub fn handler(
    entries: &[ExceptionEntry], block: usize, fatal: bool,
    mut range: impl FnMut(&ExceptionEntry) -> Option<std::ops::Range<usize>>,
    mut matches: impl FnMut(usize, &str) -> bool,
) -> Option<usize> {
    if fatal { return None; }
    entries.iter().enumerate().find_map(|(index, entry)| {
        if !range(entry)?.contains(&block) { return None; }
        match entry.catch_type.as_deref() {
            None | Some("*") => Some(index),
            Some(target) => matches(index, target).then_some(index),
        }
    })
}

pub enum Origin { Explicit, Callee }

#[derive(Debug, PartialEq)]
pub enum Unwind<V> { Catch(usize), Propagate(V) }

impl<V> Unwind<V> {
    pub fn apply<T>(self, block: &mut usize, thrown: impl FnOnce(V) -> T) -> Option<T> {
        match self {
            Self::Catch(target) => { *block = target; None }
            Self::Propagate(value) => Some(thrown(value)),
        }
    }
}

pub trait Host<V> {
    type Error;
    fn record_throw(&self, block: usize, value: &V);
    fn ensure_trace(&self, value: &V);
    fn find(&self, block: usize, value: &V) -> Option<usize>;
    fn catch(&mut self, index: usize, value: V, unwound: u32) -> Result<usize, Self::Error>;
    fn write_back(&self) -> Result<(), Self::Error>;
}

/// A local throw unwinds no frames. An incoming exception has already been
/// counted at its origin. Only an escaping value commits ref/out arguments.
#[cold]
pub fn unwind<V, H: Host<V>>(
    host: &mut H, origin: Origin, block: usize, value: V,
) -> Result<Unwind<V>, H::Error> {
    let depth = match origin {
        Origin::Explicit => { host.record_throw(block, &value); 0 }
        Origin::Callee => { host.ensure_trace(&value); 1 }
    };
    if let Some(index) = host.find(block, &value) {
        host.catch(index, value, depth).map(Unwind::Catch)
    } else {
        host.write_back()?;
        Ok(Unwind::Propagate(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    enum Event { Throw(usize), Trace, Catch(u32), WriteBack }

    struct Trace {
        events: std::cell::RefCell<Vec<Event>>,
        handler: Option<usize>,
    }

    impl Host<u32> for Trace {
        type Error = ();
        fn record_throw(&self, block: usize, _: &u32) {
            self.events.borrow_mut().push(Event::Throw(block));
        }
        fn ensure_trace(&self, _: &u32) { self.events.borrow_mut().push(Event::Trace); }
        fn find(&self, _: usize, _: &u32) -> Option<usize> { self.handler }
        fn catch(&mut self, index: usize, value: u32, unwound: u32) -> Result<usize, ()> {
            assert_eq!((Some(index), value), (self.handler, 42));
            self.events.get_mut().push(Event::Catch(unwound));
            Ok(7)
        }
        fn write_back(&self) -> Result<(), ()> {
            self.events.borrow_mut().push(Event::WriteBack);
            Err(())
        }
    }

    #[test]
    fn local_and_incoming_catches_skip_writeback_while_escape_reports_failure() {
        let mut host = Trace { events: Default::default(), handler: Some(0) };
        let mut pc = 2;
        for (depth, origin) in [Origin::Explicit, Origin::Callee].into_iter().enumerate() {
            host.handler = Some(depth);
            assert_eq!(unwind(&mut host, origin, pc, 42).unwrap().apply(&mut pc, Some), None);
            assert_eq!(pc, 7);
        }
        host.handler = None;
        assert_eq!(unwind(&mut host, Origin::Callee, pc, 42), Err(()));
        assert_eq!(host.events.into_inner(), [
            Event::Throw(2), Event::Catch(0), Event::Trace, Event::Catch(1),
            Event::Trace, Event::WriteBack,
        ]);
    }

    #[test]
    fn first_covering_clause_keeps_its_original_key_and_fatal_errors_bypass_all() {
        let clause = |ty: &str| ExceptionEntry {
            try_start: String::new(), try_end: String::new(), catch_label: String::new(),
            catch_type: Some(ty.to_owned()), catch_reg: 0,
        };
        let entries = [clause("missing"), clause("other"), clause("T"), clause("*")];
        let range = |entry: &ExceptionEntry| (entry.catch_type.as_deref() != Some("missing")).then_some(2..4);
        assert_eq!(handler(&entries, 2, true, |_| panic!(), |_, _| panic!()), None);
        assert_eq!(handler(&entries, 4, false, range, |_, _| panic!()), None);
        assert_eq!(handler(&entries, 2, false, range, |i, ty| i == 2 && ty == "T"), Some(2));
        assert_eq!(handler(&entries, 3, false, range, |_, _| false), Some(3));
    }
}
