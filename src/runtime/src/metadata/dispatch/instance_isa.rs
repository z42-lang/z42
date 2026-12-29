//! Concrete generic type verdicts shared by a VM, with a per-thread front cache.
use crate::metadata::query_memo::QueryMemo;
use std::sync::atomic::{AtomicU64, Ordering};

type InstanceKey = (u32, u32, u32);

// A context may move between OS threads. A generation identifies one
// context between reloads, without retaining any module or context pointer.
fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

const FRONT_SLOTS: usize = 64;

thread_local! {
    static INSTANCE_FRONT: [std::cell::Cell<(u64, InstanceKey, bool)>; FRONT_SLOTS] =
        const { [const { std::cell::Cell::new((0, (0, 0, 0), false)) }; FRONT_SLOTS] };
}

// Keep adjacent targets together, but stagger receivers and argument groups
// by different odd strides. Fold the high argument bits for power-of-two strides.
// This only selects a candidate. A hit still requires the full key and generation.
#[inline]
fn slot((def, args, target): InstanceKey) -> usize {
    let index = def.wrapping_mul(17)
        .wrapping_add(args.wrapping_mul(9))
        .wrapping_add(args >> 6)
        .wrapping_add(target);
    index as usize & (FRONT_SLOTS - 1)
}

pub(in crate::metadata) struct InstanceIsa {
    memo: parking_lot::Mutex<QueryMemo<InstanceKey, bool>>,
    generation: AtomicU64,
}

impl InstanceIsa {
    pub(in crate::metadata) fn new() -> Self {
        Self {
            memo: Default::default(),
            generation: AtomicU64::new(next_generation()),
        }
    }

    #[inline]
    pub(in crate::metadata) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(in crate::metadata) fn detach(&self) -> QueryMemo<InstanceKey, bool> {
        QueryMemo::detach(&self.memo, || {
            self.generation.store(next_generation(), Ordering::Release);
        })
    }

    pub(in crate::metadata) fn usage(&self) -> Option<(usize, usize)> {
        QueryMemo::usage(&self.memo)
    }

    #[cfg(test)]
    pub(in crate::metadata) fn len(&self) -> usize {
        self.memo.lock().len()
    }

    #[inline]
    pub(in crate::metadata) fn query(&self, key: InstanceKey, compute: impl FnOnce() -> Option<bool>) -> bool {
        let generation = self.generation();
        let index = slot(key);
        let (owner, prior, answer) = INSTANCE_FRONT.with(|slots| slots[index].get());
        if owner == generation && prior == key {
            return answer;
        }
        let cached = self.memo.lock().get(&key).copied();
        let answer = if let Some(answer) = cached {
            answer
        } else {
            // Computing may re-enter the loader and invalidate this generation.
            // An incomplete walk must also bypass the thread-local front.
            let Some(answer) = compute() else { return false };
            let memo = self.memo.lock();
            if self.generation.load(Ordering::Relaxed) != generation {
                // A reentrant lookup can already own this thread's slot in the new generation.
                return answer;
            }
            QueryMemo::publish(memo, key, answer);
            answer
        };
        INSTANCE_FRONT.with(|slots| slots[index].set((generation, key, answer)));
        answer
    }
}

#[cfg(test)]
#[path = "instance_isa_tests.rs"]
mod instance_isa_tests;
