use super::*;
use std::sync::{Arc, Weak};

struct Owner(Weak<Mutex<QueryMemo<usize, Owner>>>, usize);

impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(table) = self.0.upgrade() {
            assert!(table.try_lock().is_some(), "dropped owner under the query lock");
        }
    }
}

#[test]
fn replacement_rotation_and_reload_release_owners_after_unlocking() {
    let table = Arc::new(Mutex::new(QueryMemo::default()));
    let put = |key, id| QueryMemo::publish(table.lock(), key, Owner(Arc::downgrade(&table), id));
    for key in 0..=WINDOW {
        put(key, key);
    }
    put(0, 42);
    put(WINDOW, 43);
    {
        let memo = table.lock();
        assert_eq!(memo.len(), WINDOW + 1);
        assert_eq!(memo.get(&0).unwrap().1, 42);
        assert_eq!(memo.get(&WINDOW).unwrap().1, 43);
    }
    for key in WINDOW + 1..=2 * WINDOW {
        put(key, key);
    }
    assert!(table.lock().get(&0).is_none(), "late write promoted a prior key");
    let retired = QueryMemo::detach(&table, || assert!(table.try_lock().is_none()));
    assert_eq!(table.lock().len(), 0);
    assert_eq!(retired.len(), WINDOW + 1);
    drop(retired);
    assert_eq!(QueryMemo::usage(&table), Some((0, 0)));
}
