//! Select native bodies only. Reflection, foreign callbacks and late generic
//! instantiations retain the original bytecode and can enter the fallback tier.
use crate::metadata::Function;
use crate::zpkg::Instruction;
use anyhow::{ensure, Context, Result};
use rustc_hash::FxHashMap;

struct Selection<'a> {
    functions: &'a [Function],
    index: FxHashMap<&'a str, Vec<usize>>,
    pending: Vec<usize>,
    live: Vec<bool>,
    dispatch_seen: bool,
}

impl Selection<'_> {
    fn mark(&mut self, id: usize) {
        if !std::mem::replace(&mut self.live[id], true) {
            self.pending.push(id);
        }
    }

    fn scan(&mut self, caller: &Function) {
        for block in &caller.body().blocks {
            for insn in &block.instructions {
                let target: &str = match insn {
                    Instruction::Call(call) => &call.func,
                    Instruction::LoadFn(load) => &load.func,
                    Instruction::MkClos(closure) => &closure.fn_name,
                    // Any caller can receive an object from a plugin or host.
                    Instruction::VCall(_) if !self.dispatch_seen => {
                        self.dispatch_seen = true;
                        for (id, f) in self.functions.iter().enumerate() {
                            if !f.is_static {
                                self.mark(id);
                            }
                        }
                        continue;
                    }
                    _ => continue,
                };
                if let Some(ids) = self.index.get(target) {
                    for &id in ids {
                        if !std::mem::replace(&mut self.live[id], true) {
                            self.pending.push(id);
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn select(
    functions: &[Function],
    entry: Option<&str>,
    roots: &[String],
    consumers: &[String],
) -> Result<Vec<bool>> {
    let mut graph = Selection {
        functions,
        index: FxHashMap::default(),
        pending: Vec::new(),
        live: vec![false; functions.len()],
        dispatch_seen: false,
    };
    for (id, f) in functions.iter().enumerate() {
        graph.index.entry(&f.name).or_default().push(id);
    }
    for name in entry.filter(|s| !s.is_empty()).into_iter().chain(roots.iter().map(String::as_str)) {
        let ids = graph.index.get(name).ok_or_else(|| anyhow::anyhow!("unknown AOT root '{name}'"))?;
        ensure!(ids.len() == 1, "ambiguous AOT root '{name}'");
        graph.mark(ids[0]);
    }
    // Callers supplied as consumers may themselves be open libraries. Scan
    // every body, including ones whose execution will stay interpreted.
    let vfs = crate::pal::fs::default_vfs();
    for path in consumers {
        let caller = crate::loader::decode_program_file(&*vfs, path)
            .with_context(|| format!("decoding AOT consumer '{path}'"))?;
        for function in &caller.module.functions {
            graph.scan(function);
        }
    }
    ensure!(!graph.pending.is_empty(), "AOT trimming requires an entry, --aot-root or referencing --aot-consumer");
    for (id, f) in functions.iter().enumerate() {
        if f.name.ends_with(".$cctor") || f.name.ends_with(".$init") {
            graph.mark(id);
        }
    }
    while let Some(id) = graph.pending.pop() {
        graph.scan(&functions[id]);
    }
    Ok(graph.live)
}
