//! Concrete generic type verdicts shared by a VM, with a per-thread front cache.
use std::sync::atomic::{AtomicU64, Ordering};

type InstanceKey = (u32, u32, u32);

// A context may move between OS threads. A generation identifies one
// context between reloads, without retaining any module or context pointer.
fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

thread_local! {
    static INSTANCE_FRONT: [std::cell::Cell<(u64, InstanceKey, bool)>; 32] =
        const { [const { std::cell::Cell::new((0, (0, 0, 0), false)) }; 32] };
}

// Sequential groups of type arguments may differ only above the low five bits.
// Fold adjacent groups into the index. Only a full key match proves identity.
#[inline]
fn slot((def, args, target): InstanceKey) -> usize {
    let group = args >> 5;
    (def ^ args.wrapping_mul(17) ^ group ^ (group >> 1) ^ target.wrapping_mul(7)) as usize & 31
}

pub(in crate::metadata) struct InstanceIsa {
    memo: parking_lot::Mutex<rustc_hash::FxHashMap<InstanceKey, bool>>,
    generation: AtomicU64,
}

impl InstanceIsa {
    pub(in crate::metadata) fn new() -> Self {
        Self {
            memo: Default::default(),
            generation: AtomicU64::new(next_generation()),
        }
    }

    pub(in crate::metadata) fn clear(&self) {
        let mut memo = self.memo.lock();
        *memo = Default::default();
        self.generation.store(next_generation(), Ordering::Release);
    }

    pub(in crate::metadata) fn usage(&self) -> Option<(usize, usize)> {
        let memo = self.memo.try_lock()?;
        Some((memo.len(), memo.capacity()))
    }

    #[cfg(test)]
    pub(in crate::metadata) fn len(&self) -> usize {
        self.memo.lock().len()
    }

    #[inline]
    pub(in crate::metadata) fn query(&self, key: InstanceKey, compute: impl FnOnce() -> bool) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        let index = slot(key);
        let (owner, prior, answer) = INSTANCE_FRONT.with(|slots| slots[index].get());
        if owner == generation && prior == key {
            return answer;
        }
        let cached = self.memo.lock().get(&key).copied();
        let answer = cached.unwrap_or_else(|| {
            // Computing may re-enter the loader and invalidate this generation.
            let answer = compute();
            let mut memo = self.memo.lock();
            if self.generation.load(Ordering::Relaxed) == generation {
                memo.insert(key, answer);
            }
            answer
        });
        INSTANCE_FRONT.with(|slots| slots[index].set((generation, key, answer)));
        answer
    }
}

#[cfg(test)]
#[path = "instance_isa_tests.rs"]
mod instance_isa_tests;
