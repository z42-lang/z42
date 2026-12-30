use super::*;
use alloc::boxed::Box;

struct MockSlab {
    hdr: AbiRegBuffer,
    active: Option<Box<[AbiValue]>>,
    saved: Vec<(Box<[AbiValue]>, AbiRegBuffer)>,
    pushes: usize,
    pops: usize,
}

impl MockSlab {
    fn new(cap: usize) -> Box<Self> {
        let mut s = Box::new(Self {
            hdr: AbiRegBuffer::EMPTY,
            active: None,
            saved: Vec::new(),
            pushes: 0,
            pops: 0,
        });
        if cap > 0 {
            let mut buf = vec![AbiValue::NULL; cap].into_boxed_slice();
            s.hdr = AbiRegBuffer {
                ptr: buf.as_mut_ptr(),
                len: 0,
                cap,
            };
            s.active = Some(buf);
        }
        s
    }

    fn access(self: &mut Box<Self>) -> RegSlabAccess {
        let raw = (&mut **self) as *mut Self;
        RegSlabAccess {
            slab_ptr: unsafe { core::ptr::addr_of_mut!((*raw).hdr) },
            thread: raw.cast(),
            push_chunk: Self::push_chunk,
            pop_chunk: Self::pop_chunk,
        }
    }

    unsafe extern "C" fn push_chunk(thread: ThreadHandle, min_slots: usize) -> u8 {
        let s = unsafe { &mut *thread.cast::<Self>().cast_mut() };
        s.pushes += 1;
        let cap = min_slots.max(8);
        let mut buf = vec![AbiValue::NULL; cap].into_boxed_slice();
        let new_hdr = AbiRegBuffer {
            ptr: buf.as_mut_ptr(),
            len: 0,
            cap,
        };
        let rc = if let Some(prev) = s.active.replace(buf) {
            s.saved.push((prev, s.hdr));
            1
        } else {
            0
        };
        s.hdr = new_hdr;
        rc
    }

    unsafe extern "C" fn pop_chunk(thread: ThreadHandle) {
        let s = unsafe { &mut *thread.cast::<Self>().cast_mut() };
        s.pops += 1;
        let (prev, hdr) = s.saved.pop().expect("saved chunk");
        s.active = Some(prev);
        s.hdr = hdr;
    }
}

#[test]
fn reg_slab_lease_bumps_grows_overflows_and_rewinds_lifo() {
    let mut slab = MockSlab::new(8);
    let access = slab.access();
    {
        let (mut regs, mut lease) = RegSlabLease::acquire(Some(access), 3);
        assert!(lease.uses_slab());
        assert!(!lease.is_heap_backed());
        assert_eq!(slab.hdr.len, 3);
        unsafe {
            regs.ptr.write(AbiValue::from_i64(10));
            regs.ptr.add(1).write(AbiValue::from_i64(20));
            regs.ptr.add(2).write(AbiValue::from_i64(30));
        }

        // In-place grow within active chunk capacity.
        lease.grow_to(&mut regs, 6);
        assert!(lease.uses_slab());
        assert_eq!(slab.hdr.len, 6);
        assert_eq!(regs.len, 6);
        assert_eq!(unsafe { (*regs.ptr.add(1)).payload }, 20);
        assert_eq!(unsafe { (*regs.ptr.add(5)).tag }, AbiValue::NULL.tag);

        // Nested overflow lease pushes a new chunk and pops it on drop.
        {
            let (_inner_regs, inner_lease) = RegSlabLease::acquire(Some(access), 12);
            assert!(inner_lease.uses_slab());
            assert_eq!(slab.pushes, 1);
            assert_eq!(slab.hdr.len, 12);
        }
        assert_eq!(slab.pops, 1);
        assert_eq!(slab.hdr.len, 6);

        // Grow past chunk capacity spills cleanly to heap while preserving rewind on drop.
        lease.grow_to(&mut regs, 16);
        assert!(!lease.uses_slab());
        assert!(lease.is_heap_backed());
        assert_eq!(regs.len, 16);
        assert_eq!(unsafe { (*regs.ptr).payload }, 10);
    }
    assert_eq!(slab.hdr.len, 0);
}

#[test]
fn acquire_fast_skips_cold_closure_on_bump_hit_and_falls_back_on_overflow() {
    let mut slab = MockSlab::new(8);
    let access = slab.access();
    {
        let (regs, lease) = unsafe {
            RegSlabLease::acquire_fast(access.slab_ptr, 4, || {
                panic!("cold closure must not run on slab bump hit")
            })
        };
        assert!(lease.uses_slab());
        assert_eq!(regs.len, 4);
        assert_eq!(slab.hdr.len, 4);

        let mut slow_called = false;
        let (_over_regs, over_lease) = unsafe {
            RegSlabLease::acquire_fast(access.slab_ptr, 10, || {
                slow_called = true;
                Some(access)
            })
        };
        assert!(slow_called);
        assert!(over_lease.uses_slab());
        assert_eq!(slab.pushes, 1);
    }
    assert_eq!(slab.pops, 1);
    assert_eq!(slab.hdr.len, 0);

    let (null_regs, null_lease) =
        unsafe { RegSlabLease::acquire_fast(core::ptr::null_mut(), 3, || None) };
    assert!(null_lease.is_heap_backed());
    assert_eq!(null_regs.len, 3);
}

