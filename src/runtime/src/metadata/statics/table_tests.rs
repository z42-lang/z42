//! Static field cells (P1-4): ids, every value kind, re-initialisation, GC roots, and concurrent
//! writers racing collections.

use super::*;
use crate::gc::GcMode;
use crate::object::NativeData;
use crate::vm::VmContext;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A layout-less class with one `object` field (its synthesized layout gives it a cell).
fn td(name: &str) -> Arc<crate::object::TypeDesc> {
    let fields = vec![crate::object::FieldSlot { name: "f".into(), type_tag: "object".into(), visibility: 0 }];
    let field_index = fields.iter().enumerate().map(|(i, f)| (f.name.to_string(), i)).collect();
    Arc::new(crate::object::TypeDesc {
        class_flags: 0, visibility: 0, name: name.to_string(), base_name: None, fields, field_index,
        vtable: Vec::new(), owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(), cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

#[test]
fn ids_are_dense_stable_and_lazily_allocated() {
    let t = StaticTable::default();
    assert_eq!(t.id_of("A"), None);
    let a = t.resolve("A");
    let b = t.resolve("B");
    assert_eq!((a.0, b.0), (0, 1));
    assert_eq!(t.resolve("A"), a);
    assert_eq!(t.id_of("B"), Some(b));
    assert_eq!(t.len(), 2);
    assert_eq!(t.get(StaticFieldId(99)), Value::Null, "an id without a cell reads null");
    // The cell's address never changes, however much the table grows.
    let p = t.cell(a).unwrap() as *const StaticCell;
    for i in 0..5000 { t.resolve(&format!("F{i}")); }
    assert!(std::ptr::eq(p, t.cell(a).unwrap()));
}

#[test]
fn every_value_kind_round_trips_and_a_kind_change_is_boxed() {
    let ctx = VmContext::new();
    let _heap = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let obj = ctx.heap().alloc_object(td("O"), vec![Value::Null], NativeData::None);
    let arr = ctx.heap().alloc_array(vec![Value::I64(1)]);
    let values = [
        Value::I64(-5), Value::F64(2.5), Value::Bool(true), Value::Char('é'),
        Value::Str("text".into()), obj, arr, Value::Null,
    ];
    for (i, v) in values.iter().enumerate() {
        let name = format!("K.{i}");
        ctx.statics().set_named(&name, *v).unwrap();
        assert_eq!(ctx.statics().get_named(&name), *v, "{v:?}");
    }
    // One field taking every kind in turn (`static object o`): each read is the last write.
    for v in values.iter().chain(values.iter().rev()) {
        ctx.statics().set_named("K.any", *v).unwrap();
        assert_eq!(ctx.statics().get_named("K.any"), *v, "{v:?}");
    }
}

#[test]
fn clear_resets_every_value_and_keeps_the_ids() {
    let ctx = VmContext::new();
    ctx.statics().set_named("C.a", Value::I64(1)).unwrap();
    ctx.statics().set_named("C.b", Value::Str("x".into())).unwrap();
    let id = ctx.statics().resolve("C.a");
    ctx.statics().clear_for_rerun();
    assert_eq!(ctx.statics().get_named("C.a"), Value::Null);
    assert_eq!(ctx.statics().get_named("C.b"), Value::Null);
    assert_eq!(ctx.statics().resolve("C.a"), id);
    // A reset cell is claimable again by any kind.
    ctx.statics().set_named("C.a", Value::F64(0.5)).unwrap();
    assert_eq!(ctx.statics().get_named("C.a"), Value::F64(0.5));
}

fn live(v: &Value) -> bool {
    match v {
        Value::Object(r) => r.var_ref().is_live(),
        _ => unreachable!(),
    }
}

#[test]
fn statics_are_roots_and_an_overwritten_value_is_collected() {
    let ctx = VmContext::new();
    ctx.heap().set_mode(GcMode::StwMarkSweep);
    let td = td("R");
    let first = ctx.heap().alloc_object(Arc::clone(&td), vec![Value::Null], NativeData::None);
    ctx.statics().set_named("R.keep", first).unwrap();
    ctx.heap().force_collect();
    assert!(live(&first), "reachable only from a static field");
    let second = ctx.heap().alloc_object(td, vec![Value::Null], NativeData::None);
    ctx.statics().set_named("R.keep", second).unwrap();
    ctx.heap().force_collect();
    assert!(live(&second));
    assert!(!live(&first), "the overwritten value is garbage");
}

/// Several mutator threads (each its own context on one VM) keep storing freshly allocated
/// objects and integers into shared statics and reading them back, while collections run at their
/// safepoints. Every read must be a whole value some writer stored (an integer of the expected
/// shape, a live object of the expected type) — a torn cell or a missed root fails it.
#[test]
fn concurrent_writers_never_tear_and_stay_rooted_across_collections() {
    const THREADS: usize = 4;
    const ROUNDS: usize = 3000;
    let ctx = VmContext::new();
    let core = ctx.core_arc();
    let td = td("Shared");
    // Name → id once, like the resolver; the cells are shared by all threads.
    let (ints, refs) = (ctx.statics().resolve("S.int"), ctx.statics().resolve("S.ref"));
    drop(ctx); // the main thread must not count as a running mutator while the workers collect
    let stop = Arc::new(AtomicBool::new(false));
    let workers: Vec<_> = (0..THREADS).map(|t| {
        let (core, td, stop) = (Arc::clone(&core), Arc::clone(&td), Arc::clone(&stop));
        std::thread::spawn(move || {
            let w = VmContext::new_with_core(core);
            for i in 0..ROUNDS {
                // A value whose halves agree: a torn read cannot.
                let n = ((t * ROUNDS + i) as i64) * 0x1_0000_0001;
                w.statics().set(ints, Value::I64(n)).unwrap();
                let obj = w.heap().alloc_object(Arc::clone(&td), vec![Value::I64(n)], NativeData::None);
                w.statics().set(refs, obj).unwrap(); // rooted before the next safepoint
                if i % 97 == t {
                    w.core().threads().request_auto_collect_for_test();
                }
                w.threads().force_safepoint();
                crate::threads::safepoint::check_safepoint(&w);
                match w.statics().get(ints) {
                    Value::I64(v) => assert_eq!(v as u64 >> 32, v as u64 & 0xFFFF_FFFF, "torn int {v:#x}"),
                    other => panic!("int static read {other:?}"),
                }
                match w.statics().get(refs) {
                    // `borrow` panics on a stale handle: the object must still be alive.
                    Value::Object(r) => assert_eq!(r.borrow().type_desc.name, "Shared"),
                    other => panic!("ref static read {other:?}"),
                }
            }
            stop.store(true, Ordering::Release);
        })
    }).collect();
    for h in workers { h.join().expect("worker"); }
    assert!(stop.load(Ordering::Acquire));
    assert!(core.heap().stats().gc_cycles > 0, "collections ran during the race");
}

/// The offsets and encodings JIT-compiled `StaticGet` / `StaticSet` use (`jit::translate::static_field`)
/// against the Rust accessors: the tag / payload words of the `tparam_cell` protocol and the barrier
/// verdict word.
#[cfg(feature = "jit")]
#[test]
fn jit_layout_matches_the_accessors() {
    use crate::object::{ref_word, tparam_cell};
    let ctx = VmContext::new();
    let _heap = crate::gc::ambient::HeapGuard::enter(ctx.heap());
    let t = StaticTable::default();
    let raw64 = |c: &StaticCell, off: i32| unsafe { *((c as *const StaticCell as *const u8).add(off as usize) as *const u64) };
    let raw32 = |c: &StaticCell, off: i32| unsafe { *((c as *const StaticCell as *const u8).add(off as usize) as *const u32) };
    for (k, v, bits) in [(1, Value::I64(-3), (-3i64) as u64), (2, Value::F64(1.5), 1.5f64.to_bits()),
                         (3, Value::Bool(true), 1), (4, Value::Char('é'), 'é' as u64)] {
        let c = t.cell(t.resolve(&format!("P.{k}"))).unwrap();
        c.store(&v).unwrap();
        assert_eq!(raw64(c, StaticCell::JIT_TAG_OFFSET), tparam_cell::prim_word(k), "{v:?}: PRIM(k)");
        assert_eq!(raw64(c, StaticCell::JIT_PAYLOAD_OFFSET), bits, "{v:?}: payload");
        assert_eq!(tparam_cell::PRIM_KIND_TO_VALUE_TAG[k as usize] as usize, k as usize - 1, "{v:?}: register tag");
        c.store(&Value::Null).unwrap();
        assert_eq!(raw64(c, StaticCell::JIT_TAG_OFFSET), tparam_cell::null_word(k));
        assert_ne!(tparam_cell::null_word(k) & tparam_cell::NULL_FLAG, 0);
    }
    let s = Value::Str("s".into());
    let c = t.cell(t.resolve("R")).unwrap();
    c.store(&s).unwrap();
    assert_eq!(Some(raw64(c, StaticCell::JIT_TAG_OFFSET)), ref_word::encode(&s), "a reference is the tag word");
    // The barrier verdict.
    assert!(!c.barrier_ready(1), "never recorded");
    c.mark_barrier_ready(0x1234_5678);
    assert_eq!(raw32(c, StaticCell::JIT_READY_OFFSET), 0x1234_5678);
    assert!(c.barrier_ready(0x1234_5678));
    let reg = &ctx.core().runtime().cctors;
    assert_eq!(unsafe { (*reg.barrier_epoch_ptr()).load(Ordering::Relaxed) }, reg.barrier_epoch());
}

// ── Lazy default-initialisation (`init_default`): first writer wins ──────────────────────────

#[test]
fn init_default_installs_only_into_a_never_written_field() {
    let t = StaticTable::default();
    let id = t.resolve("D.n");
    // Never written: the zero goes in and is what the field holds from now on.
    assert_eq!(t.init_default(id, &Value::I64(0)).unwrap(), Value::I64(0));
    assert_eq!(t.get(id), Value::I64(0));
    t.set(id, &Value::I64(5)).unwrap();
    // Written since: the zero must not overwrite the real value (a plain store would).
    assert_eq!(t.init_default(id, &Value::I64(0)).unwrap(), Value::I64(5));
    assert_eq!(t.get(id), Value::I64(5));

    // A reference zero (what a boxed struct static gets): the first one installed is kept.
    let r = t.resolve("D.r");
    let (first, second) = (Value::Str("first".into()), Value::Str("second".into()));
    assert_eq!(t.init_default(r, &first).unwrap(), first);
    assert_eq!(t.init_default(r, &second).unwrap(), first, "a later zero loses to the installed one");
    assert_eq!(t.get(r), first);

    // An id handed out without a cell grows the table, like `set`.
    assert_eq!(t.init_default(StaticFieldId(40), &Value::Bool(false)).unwrap(), Value::Bool(false));
    assert_eq!(t.get(StaticFieldId(40)), Value::Bool(false));
}

#[test]
fn init_default_after_clear_installs_again() {
    let ctx = VmContext::new();
    let id = ctx.statics().resolve("D.c");
    assert_eq!(ctx.statics().init_default("D.c", Some(id), &Value::F64(0.0)).unwrap(), Value::F64(0.0));
    ctx.statics().set(id, Value::F64(1.5)).unwrap();
    ctx.statics().clear_for_rerun();
    // Re-initialisation puts the cell back to never-written: the zero is installable again.
    assert_eq!(ctx.statics().init_default("D.c", None, &Value::F64(0.0)).unwrap(), Value::F64(0.0));
    assert_eq!(ctx.statics().get(id), Value::F64(0.0));
}

/// Racing first reads of a never-written value-type static each bring their own zero (for a struct
/// static: a freshly allocated box). They must all come back with the **same** value — the one that
/// was installed — or leaf writes made through a loser's box would be lost.
#[test]
fn racing_first_reads_agree_on_one_installed_zero() {
    const THREADS: usize = 8;
    for round in 0..50 {
        let t = Arc::new(StaticTable::default());
        let id = t.resolve("D.race");
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let seen: Vec<Value> = (0..THREADS).map(|i| {
            let (t, barrier) = (Arc::clone(&t), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let mine = Value::Str(format!("zero-{round}-{i}").into());
                barrier.wait();
                t.init_default(id, &mine).unwrap()
            })
        }).collect::<Vec<_>>().into_iter().map(|h| h.join().expect("racer")).collect();
        let installed = t.get(id);
        assert!(seen.iter().all(|v| *v == installed), "round {round}: {seen:?} vs {installed:?}");
    }
}

fn union_td() -> Arc<TypeDesc> {
    use crate::object::{STRUCT_REF_GCREF, StructTypeLayout, TypeDescCold};
    use crate::zpkg::ir::{UnionLayoutDesc, UnionLayoutEntry, UnionLayoutNode};

    let mut ty = td("$union.StaticTest");
    let layout = StructTypeLayout {
        size: 24,
        ref_offsets: Box::new([8]),
        ref_kinds: Box::new([STRUCT_REF_GCREF]),
        union_layout: Some(Arc::new(UnionLayoutDesc {
            nodes: Box::new([UnionLayoutNode {
                size: 24,
                align: 8,
                tag_bytes: 1,
                reference_count: 1,
                cases: vec![
                    Box::new([]) as Box<[UnionLayoutEntry]>,
                    Box::new([UnionLayoutEntry { offset: 8, slot: 0, child: None }]),
                    Box::new([]),
                ].into_boxed_slice(),
            }]),
        })),
        ..Default::default()
    };
    Arc::get_mut(&mut ty).unwrap().cold = Some(Box::new(TypeDescCold {
        struct_layout: Some(Arc::new(layout)),
        ..Default::default()
    }));
    ty
}

#[test]
fn concurrent_static_union_registration_and_access_use_one_complete_value() {
    let table = StaticTable::default();
    let ty = union_td();
    let first = [0; 24];
    let second = [2; 24];
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let slot = table.register_union("Test.Value", ty.clone()).unwrap();
            for _ in 0..2048 {
                slot.write(&second).unwrap();
                slot.write(&first).unwrap();
            }
            slot
        });
        let slot = table.register_union("Test.Value", ty.clone()).unwrap();
        let mut bytes = [0; 24];
        let mut refs = [Value::Null];
        for _ in 0..4096 {
            slot.read(&mut bytes, &mut refs).unwrap();
            assert!(bytes == first || bytes == second);
            assert_eq!(refs, [Value::Null]);
        }
        assert!(Arc::ptr_eq(&slot, &writer.join().unwrap()));
        assert_eq!(table.len(), 1);
    });
}

#[test]
fn static_union_roots_and_satb_follow_the_active_branch() {
    use crate::gc::satb;
    use crate::object::value::ref_word;

    let ctx = VmContext::new();
    ctx.heap().set_mode(GcMode::StwMarkSweep);
    let slot = ctx.statics().register_union("Test.Reference", union_td()).unwrap();
    let numeric = ctx.statics().register_union("Test.Numeric", union_td()).unwrap();
    let referenced = ctx.heap().alloc_object(td("Referenced"), vec![Value::Null], NativeData::None);
    let inactive = ctx.heap().alloc_object(td("Inactive"), vec![Value::Null], NativeData::None);

    let mut image = [0; 24];
    image[0] = 1;
    image[8..16].copy_from_slice(&ref_word::encode(&referenced).unwrap().to_le_bytes());
    slot.write(&image).unwrap();
    image[0] = 2;
    image[8..16].copy_from_slice(&ref_word::encode(&inactive).unwrap().to_le_bytes());
    numeric.write(&image).unwrap();

    ctx.heap().force_collect();
    assert!(live(&referenced));
    assert!(!live(&inactive), "numeric bits must not become a static root");

    let heap = ctx.heap().heap_epoch();
    satb::begin_marking(heap, 17);
    ctx.statics().clear_for_rerun();
    let overwritten = satb::take_thread_buffer(heap);
    satb::end_marking(heap);
    assert_eq!(overwritten, [referenced]);
    assert_eq!(ctx.statics().resolve("Test.Reference"), slot.id);
    assert!(ctx.statics().union_slot("Test.Reference").is_none());

    let mut bytes = [0xff; 24];
    let mut refs = [Value::Bool(true)];
    slot.read(&mut bytes, &mut refs).unwrap();
    assert_eq!(bytes, [0; 24]);
    assert_eq!(refs, [Value::Null]);
    ctx.heap().force_collect();
    assert!(!live(&referenced));
}
