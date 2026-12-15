//! One compilation decision per function and loop header.
use std::{collections::HashMap, sync::Mutex};

type Key = (usize, usize);

pub struct OsrCache<E>(Mutex<HashMap<Key, Option<E>>>);

impl<E> Default for OsrCache<E> {
    fn default() -> Self { Self(Mutex::new(HashMap::new())) }
}

impl<E: Clone> OsrCache<E> {
    /// A missing body remains retryable. A rejected body or failed compile
    /// keeps a negative entry. Never hold the table lock while acquiring the
    /// compiler, and publish the decision before releasing the compiler.
    pub fn resolve<F, C>(
        &self, key: Key, compiler: &Mutex<C>,
        prepare: impl FnOnce() -> Option<(F, bool)>,
        compile: impl FnOnce(&mut C, F) -> Option<E>,
        hit: impl Fn(),
    ) -> Option<E> {
        let cached = || {
            let value = self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
            if matches!(value, Some(Some(_))) { hit(); }
            value
        };
        if let Some(entry) = cached() { return entry; }
        let (body, eligible) = prepare()?;
        let publish = |entry| {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_insert(entry).clone()
        };
        if !eligible { return publish(None); }
        let mut guard = compiler.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cached() { return entry; }
        publish(compile(&mut guard, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_body_can_arrive_later_and_headers_are_independent() {
        let cache = OsrCache::default();
        let compiler = Mutex::new(0);
        let lookup = |header, body| cache.resolve((7, header), &compiler, || body,
            |count, n| { *count += 1; Some(n) }, || {});
        assert_eq!(lookup(1, None), None);
        assert_eq!(lookup(1, Some((12, true))), Some(12));
        assert_eq!(lookup(2, Some((24, false))), None);
        assert_eq!(lookup(2, Some((24, true))), None);
        assert_eq!(lookup(1, None), Some(12));
        assert_eq!(*compiler.lock().unwrap(), 1);
    }

    #[test]
    fn racing_threads_publish_before_unlocking() {
        let cache = OsrCache::default();
        let compiler = Mutex::new(0);
        let ready = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let result = cache.resolve((4, 1), &compiler,
                        || { ready.wait(); Some(((), true)) },
                        |count, ()| { *count += 1; Some(*count) }, || {});
                    assert_eq!(result, Some(1));
                });
            }
        });
        assert_eq!(*compiler.lock().unwrap(), 1);
    }
}
