//! Opt-in dynamic pairs. Only opcode names leave the thread, never operands.
use super::BcOp;
use std::{
    cell::RefCell,
    collections::HashMap,
    mem::{discriminant, Discriminant},
};

type Key = Discriminant<BcOp>;
#[derive(Default)]
struct Stats {
    names: HashMap<Key, String>,
    pairs: HashMap<(Key, Key), u64>,
}
thread_local! { static STATS: RefCell<Stats> = RefCell::default(); }

pub(super) fn record(previous: &mut Option<Key>, op: &BcOp) {
    STATS.with_borrow_mut(|stats| {
        let current = discriminant(op);
        stats.names.entry(current).or_insert_with(|| {
            format!("{op:?}")
                .split([' ', '('])
                .next()
                .unwrap_or_default()
                .to_owned()
        });
        if let Some(last) = previous.replace(current) {
            *stats.pairs.entry((last, current)).or_default() += 1;
        }
    });
}

impl Drop for Stats {
    fn drop(&mut self) {
        use std::io::Write;
        let mut rows: Vec<_> = self.pairs.iter().collect();
        rows.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(**count));
        let mut out = std::io::stderr().lock();
        for ((a, b), count) in rows.into_iter().take(20) {
            let _ = writeln!(
                out,
                "opcode-pair {} {} {count}",
                self.names[a], self.names[b]
            );
        }
    }
}
