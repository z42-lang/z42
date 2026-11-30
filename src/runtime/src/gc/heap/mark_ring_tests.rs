//! The ring is a FIFO of `RING` values: nothing comes out until it is full, then the oldest.

use super::*;

#[test]
fn values_leave_in_order_after_ring_others_entered() {
    let mut r = MarkRing::new();
    let mut out = Vec::new();
    for i in 0..(RING as i64 + 5) {
        if let Some(Value::I64(x)) = r.push(Value::I64(i)) {
            out.push(x);
        }
    }
    assert_eq!(out, (0..5).collect::<Vec<_>>(), "the ring holds RING values before releasing any");
    while let Some(Value::I64(x)) = r.pop_oldest() {
        out.push(x);
    }
    assert_eq!(out, (0..RING as i64 + 5).collect::<Vec<_>>(), "draining yields the rest, oldest first");
    assert!(r.pop_oldest().is_none());
}

/// `next` hands a mark loop every queued value exactly once, in order, and then ends.
#[test]
fn next_drains_the_queue_through_the_ring_in_order() {
    let mut r = MarkRing::new();
    let mut out = Vec::new();
    let mut queue: Vec<Value> = (0..(RING as i64 * 3 + 2)).map(Value::I64).collect();
    queue.reverse();
    while let Some(Value::I64(x)) = r.next(&mut queue) {
        out.push(x);
    }
    assert_eq!(out, (0..(RING as i64 * 3 + 2)).collect::<Vec<_>>());
    assert!(queue.is_empty());

    let mut empty = MarkRing::new();
    let mut queue = Vec::new();
    assert!(empty.next(&mut queue).is_none());
    assert!(empty.next(&mut vec![Value::I64(5)]).is_some());
    assert!(empty.next(&mut Vec::new()).is_none());
}
