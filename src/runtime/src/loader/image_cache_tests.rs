use super::{content_id, Entry, ImageCache};
use crate::loader::decode_program_bytes;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering::Relaxed}, mpsc};
use std::time::{Duration, Instant};

const PACKED: &[u8] =
    include_bytes!("../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg");
const TIMEOUT: Duration = Duration::from_secs(10);

fn concurrent_loads(fail_first: bool) {
    let cache = ImageCache::default();
    let key = content_id(PACKED);
    let decodes = AtomicUsize::new(0);

    std::thread::scope(|scope| {
        let (entered, entered_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let cache = &cache;
        let key = key.as_str();
        let decodes = &decodes;
        let first = scope.spawn(move || cache.program_for(key, || {
            decodes.fetch_add(1, Relaxed);
            entered.send(()).unwrap();
            release_rx.recv_timeout(TIMEOUT).unwrap();
            if fail_first {
                anyhow::bail!("the first decoder failed");
            }
            decode_program_bytes(PACKED)
        }));
        entered_rx.recv_timeout(TIMEOUT).unwrap();
        assert!(cache.is_empty(), "unfinished decodes are not cached programs");
        let completed = {
            let entries = cache.programs.lock();
            let Some(Entry::Loading(completed)) = entries.get(key) else {
                panic!("the first decoder must have a reservation");
            };
            Arc::clone(completed)
        };
        let second = scope.spawn(move || cache.program_for(key, || {
            decodes.fetch_add(1, Relaxed);
            decode_program_bytes(PACKED)
        }));
        let deadline = Instant::now() + TIMEOUT;
        // Observe the waiter on this reservation before releasing the first
        // decoder. Notifying it here does not finish or remove the reservation.
        while !completed.notify_one() {
            assert!(Instant::now() < deadline, "the same-content load did not wait");
            std::thread::yield_now();
        }
        let independent = crate::loader::test_support::empty_zbc();
        cache.program_for(&content_id(&independent), || decode_program_bytes(&independent)).unwrap();
        assert_eq!(cache.len(), 1, "another package can complete during a decode");
        release.send(()).unwrap();

        let first = first.join().unwrap();
        let second = second.join().unwrap().unwrap();
        let hit = cache.program_for(key, || panic!("completed image must be reused")).unwrap();
        let definition = &second.module.functions[0].shared_definition();
        assert!(Arc::ptr_eq(definition, &hit.module.functions[0].shared_definition()));
        if fail_first {
            assert_eq!(first.err().unwrap().to_string(), "the first decoder failed");
        } else {
            let first = first.unwrap();
            assert!(Arc::ptr_eq(definition, &first.module.functions[0].shared_definition()));
        }
        assert_eq!(decodes.load(Relaxed), if fail_first { 2 } else { 1 });
        assert_eq!(cache.len(), 2);
    });
}

#[test]
fn concurrent_misses_share_the_first_decode() {
    concurrent_loads(false);
}

#[test]
fn a_waiter_retries_after_a_failed_decode() {
    concurrent_loads(true);
}

#[test]
fn a_panicking_decoder_releases_its_reservation() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let cache = ImageCache::default();
    let key = content_id(PACKED);
    let result = catch_unwind(AssertUnwindSafe(|| {
        cache.program_for(&key, || panic!("decoder panicked"))
    }));
    assert!(result.is_err());
    assert!(cache.is_empty());
    cache.program_for(&key, || decode_program_bytes(PACKED)).unwrap();
    assert_eq!(cache.len(), 1);
}

#[test]
fn cached_types_keep_initializer_state_per_vm() {
    const SHARED: &str = "Demo.Minimal.Greeter";
    const INITIALIZED: &str = "Demo.Minimal.Initialized";
    let cache = ImageCache::default();
    let key = content_id(PACKED);
    let first = cache.program_for(&key, || {
        let mut decoded = decode_program_bytes(PACKED)?;
        let mut initialized = (*decoded.module.type_registry[SHARED]).clone();
        initialized.name = INITIALIZED.into();
        initialized.cold_mut().cctor_func = Some("Demo.Minimal.Initialized.__static_init__".into());
        decoded.module.type_registry.insert(INITIALIZED.into(), Arc::new(initialized));
        Ok(decoded)
    }).unwrap();
    let generation = crate::metadata::statics::CctorRegistry::default().generation();
    first.module.type_registry[INITIALIZED].mark_init_done(generation);

    let second = cache.program_for(&key, || panic!("completed image must be reused")).unwrap();
    let second_type = &second.module.type_registry[INITIALIZED];
    assert!(!second_type.init_done_in(generation));
    assert!(first.module.type_registry[INITIALIZED].init_done_in(generation));
    assert!(Arc::ptr_eq(&first.module.type_registry[SHARED], &second.module.type_registry[SHARED]));
}

#[test]
fn packed_literals_outlive_the_loader_without_pinning_member_bodies() {
    use crate::loader::LazyLoader;
    use crate::metadata::ids::StrTable;

    let program = decode_program_bytes(PACKED).unwrap();
    let first = &program.module.functions[0];
    let name = first.name.clone();
    let bodies = first.lazy_bodies().unwrap();
    let member = Arc::downgrade(bodies);
    let pool = Arc::downgrade(bodies.strings());
    let expected = program.module.string_pool.clone();
    assert!(!expected.is_empty());
    let strings = Arc::new(StrTable::new(None));
    let mut loader = LazyLoader::new(Vec::new(), 3, Vec::new(), Vec::new());
    loader.set_str_table(Arc::clone(&strings));
    loader.register_decoded_program(program).unwrap();
    assert!(loader.registered_function(&name).unwrap().is_body_lazy());
    drop(loader);

    assert!(member.upgrade().is_none());
    let packed = pool.upgrade().unwrap();
    for (i, (text, original)) in expected.iter().zip(packed.iter()).enumerate() {
        let registered = strings.text(3 + i as u32).unwrap();
        assert_eq!(registered, text);
        assert!(std::ptr::eq(registered, original));
    }
    drop(packed);
    drop(strings);
    assert!(pool.upgrade().is_none());
}

#[test]
fn edited_literals_keep_their_storage_and_leave_lazy_operands_unchanged() {
    use crate::loader::LazyLoader;
    use crate::metadata::ids::StrTable;

    let mut program = decode_program_bytes(PACKED).unwrap();
    let bodies = Arc::clone(program.module.functions[0].lazy_bodies().unwrap());
    let original = program.module.string_pool.clone();
    let i = original.len() - 1;
    program.module.string_pool[i] = "修改过的字面量".into();
    let edited = program.module.string_pool[i].as_ptr();
    let strings = Arc::new(StrTable::new(None));
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    loader.set_str_table(Arc::clone(&strings));
    loader.register_decoded_program(program).unwrap();
    drop(loader);

    let text = strings.text(i as u32).unwrap();
    assert_eq!(text, "修改过的字面量");
    assert_eq!(text.as_ptr(), edited);
    assert!(bodies.strings().iter().eq(original.iter().map(String::as_str)));
}

#[test]
fn relocating_strings_reuses_definitions_without_string_operands() {
    use crate::loader::LazyLoader;
    use crate::metadata::ids::str_table::StrTable;
    use crate::zpkg::ir::{Function, Instruction};

    fn string_indices(definition: &Function) -> Vec<u32> {
        definition.blocks.iter()
            .flat_map(|block| &block.instructions)
            .filter_map(|instruction| match instruction {
                Instruction::ConstStr { idx, .. } => Some(*idx),
                _ => None,
            })
            .collect()
    }

    const OFFSET: u32 = 8;
    let program = decode_program_bytes(PACKED).unwrap();
    let image = program.module.image();
    for function in &program.module.functions {
        function.owner_init.set(None).unwrap();
    }
    let strings = Arc::new(StrTable::new(None));
    let mut loader = LazyLoader::new(Vec::new(), OFFSET as usize, Vec::new(), Vec::new());
    loader.set_str_table(Arc::clone(&strings));
    loader.register_decoded_program(program).unwrap();

    for (i, text) in image.string_pool.iter().enumerate() {
        assert!(std::ptr::eq(strings.text(OFFSET + i as u32).unwrap(), text.as_str()));
    }
    let mut without_strings = 0;
    let mut with_strings = 0;
    for old in image.definitions() {
        let function = loader.registered_function(&old.name).unwrap();
        let new = function.shared_definition();
        let indices = string_indices(old);
        assert!(function.owner_init.get().is_none(), "relocation clears previous linkage");
        assert!(Arc::ptr_eq(old, &new), "str_base avoids cloning ir::Function even with ConstStr");
        assert_eq!(function.str_base(), OFFSET);
        if indices.is_empty() {
            without_strings += 1;
        } else {
            for old_index in indices {
                let resolved = function.resolve_str_id(old_index);
                assert_eq!(resolved, old_index + OFFSET);
                assert_eq!(strings.text(resolved), Some(image.string_pool[old_index as usize].as_str()));
            }
            with_strings += 1;
        }
    }
    assert!(without_strings > 0 && with_strings > 0, "the fixture covers both function forms");
}
