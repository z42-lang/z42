//! Opt-in per-thread counts. No operands or type identities are retained.
use super::{BcOp, Program, VCallLeafPic, VCALL_ARG_INELIGIBLE};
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
    pics: PicStats,
    storage: ProgramStorage,
}
thread_local! { static STATS: RefCell<Stats> = RefCell::default(); }

#[derive(Default)]
pub(super) struct PicStats {
    prepared: u64,
    eligible: u64,
    probes: u64,
    hits: u64,
    bypassed: u64,
}

impl PicStats {
    pub(super) fn prepare(&mut self, sites: &[VCallLeafPic]) {
        self.prepared += sites.len() as u64;
        self.eligible += sites.iter().filter(|p| p.arg != VCALL_ARG_INELIGIBLE).count() as u64;
    }

    pub(super) fn probe(&mut self, pic: &VCallLeafPic, hit: bool) {
        if pic.arg == VCALL_ARG_INELIGIBLE {
            self.bypassed += 1;
        } else {
            self.probes += 1;
            self.hits += u64::from(hit);
        }
    }

    pub(super) fn report(&self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        if self.prepared == 0 && self.probes == 0 && self.bypassed == 0 {
            return Ok(());
        }
        writeln!(
            out,
            "vcall-leaf-pic prepared={} eligible={} bytes={} probes={} hits={} bypassed={}",
            self.prepared, self.eligible, self.prepared * size_of::<VCallLeafPic>() as u64,
            self.probes, self.hits, self.bypassed
        )
    }
}

#[derive(Default)]
pub(super) struct ProgramStorage {
    programs: u64,
    starts: u64,
    code: u64,
    locs: u64,
    call_plans: u64,
    call_fasts: u64,
    vcall_leaf_pics: u64,
    obj_new_fasts: u64,
}

impl ProgramStorage {
    pub(super) fn prepare(&mut self, program: &Program) {
        use std::mem::size_of_val;
        self.programs += 1;
        self.starts += size_of_val(&*program.starts) as u64;
        self.code += size_of_val(&*program.code) as u64;
        self.locs += size_of_val(&*program.locs) as u64;
        self.call_plans += size_of_val(&*program.call_plans) as u64;
        self.call_fasts += size_of_val(&*program.call_fasts) as u64;
        self.vcall_leaf_pics += size_of_val(&*program.vcall_leaf_pics) as u64;
        self.obj_new_fasts += size_of_val(&*program.obj_new_fasts) as u64;
    }

    pub(super) fn report(&self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        if self.programs == 0 {
            return Ok(());
        }
        let headers = self.programs * size_of::<Program>() as u64;
        let total = headers + self.starts + self.code + self.locs + self.call_plans
            + self.call_fasts + self.vcall_leaf_pics + self.obj_new_fasts;
        writeln!(
            out,
            "program-storage programs={} bytes={total} headers={headers} starts={} code={} locs={} \
             call_plans={} call_fasts={} vcall_leaf_pics={} obj_new_fasts={}",
            self.programs, self.starts, self.code, self.locs, self.call_plans,
            self.call_fasts, self.vcall_leaf_pics, self.obj_new_fasts
        )
    }
}

pub(super) fn prepared(program: &Program) {
    STATS.with_borrow_mut(|s| {
        s.storage.prepare(program);
        s.pics.prepare(&program.vcall_leaf_pics);
    });
}

pub(super) fn probe(pic: &VCallLeafPic, hit: bool) {
    STATS.with_borrow_mut(|s| s.pics.probe(pic, hit));
}

pub(super) fn bypass() {
    STATS.with_borrow_mut(|s| s.pics.bypassed += 1);
}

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
        let _ = self.storage.report(&mut out);
        let _ = self.pics.report(&mut out);
        for ((a, b), count) in rows.into_iter().take(20) {
            let _ = writeln!(
                out,
                "opcode-pair {} {} {count}",
                self.names[a], self.names[b]
            );
        }
    }
}
