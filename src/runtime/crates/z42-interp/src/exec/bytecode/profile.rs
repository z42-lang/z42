//! Opt-in per-thread counts. No operands or type identities are retained.
use super::{BcOp, VCallLeafPic, VCALL_ARG_INELIGIBLE};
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

pub(super) fn prepared(sites: &[VCallLeafPic]) {
    if !sites.is_empty() {
        STATS.with_borrow_mut(|s| s.pics.prepare(sites));
    }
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
