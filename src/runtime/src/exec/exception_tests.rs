use super::*;

// ──  retire-z-codes: make_stdlib_exception ────────────────────────

#[cfg(test)]
mod make_stdlib_exception_tests {
    use super::*;
    use crate::metadata::Module;
    use crate::object::tokens::TypeId;
    use crate::object::FieldSlot;
    use crate::vm::VmContext;
    
    use std::sync::Arc;

    fn empty_module() -> Module {
        Module::new(crate::zpkg::image::ModuleData {
            name: "test".into(),
            string_pool: vec![],
            classes: vec![],
            func_index: rustc_hash::FxHashMap::default(),
        }, vec![], rustc_hash::FxHashMap::default())
    }

    pub(super) fn exception_type_desc(name: &str, base: Option<&str>) -> Arc<TypeDesc> {
        let fields = vec![
            FieldSlot { name: "Message".into(),        type_tag: "str".into(), visibility: 0 },
            FieldSlot { name: "StackTrace".into(),     type_tag: "str".into(), visibility: 0 },
            FieldSlot { name: "InnerException".into(), type_tag: "Std.Exception".into(), visibility: 0 },
        ];
        let mut field_index = crate::zpkg::NameIndex::new();
        for (i, f) in fields.iter().enumerate() {
            field_index.insert(f.name.to_string(), i);
        }
        let own_fields_box: Box<[FieldSlot]> = fields.clone().into();
        Arc::new(TypeDesc {
            class_flags: 0,
            visibility: 0,
            name:                   name.into(),
            id:                     TypeId::UNRESOLVED,
            base_name:              base.map(str::to_owned),
            fields,
            field_index,
            vtable:                 vec![],
            owner_assembly: Default::default(), vtable_index:           crate::zpkg::NameIndex::new(),
            cold: Some(Box::new(crate::object::TypeDescCold {
                own_fields: own_fields_box,
                ..Default::default()
            })),
        })
    }

    #[test]
    fn make_invalid_marshal_exception_sets_message_and_leaves_trace_null() {
        let mut module = empty_module();
        module.type_registry.insert(
            "Std.Exception".into(), exception_type_desc("Std.Exception", None));
        module.type_registry.insert(
            "Std.InvalidMarshalException".into(),
            exception_type_desc("Std.InvalidMarshalException", Some("Std.Exception")));
        let ctx = VmContext::new();

        let val = make_stdlib_exception(
            &ctx, &module, "Std.InvalidMarshalException", "boom".into(),
        ).expect("constructs");

        // Helper paths (read_message / read_stack_trace) drive the assertion
        // so the test exercises the same surface a real throw site would.
        assert_eq!(read_message(&val, &ctx, &module).as_deref(), Some("boom"));
        assert!(read_stack_trace(&val, &ctx, &module).is_none(),
            "StackTrace must stay null until populate_stack_trace runs at throw site");

        // populate_stack_trace fills the field given the current (empty) call
        // stack. Even with zero frames the resulting trace string is empty —
        // important: the field becomes a non-null Str so re-throws don't
        // overwrite it.
        populate_stack_trace(&val, &ctx, &module);
        let trace = read_stack_trace(&val, &ctx, &module);
        assert!(trace.is_some() || matches!(&val, Value::Object(rc)
            if matches!(rc.borrow().field_value(1), Value::Str(_))),
            "StackTrace populated as Value::Str (even if empty for an empty call stack)");
    }

    #[test]
    fn make_stdlib_exception_errors_when_type_not_registered() {
        let module = empty_module();
        let ctx = VmContext::new();
        let err = make_stdlib_exception(
            &ctx, &module, "Std.InvalidMarshalException", "any".into(),
        ).expect_err("stdlib not loaded → fallback");
        assert!(err.to_string().contains("Std.InvalidMarshalException"),
            "err = {err}");
        assert!(err.to_string().contains("not loaded") || err.to_string().contains("no `Message`"),
            "err = {err}");
    }
}

/// The two engines enter through different register and exception channels.
pub(crate) fn check_closure_limits(
    make_module: impl Fn() -> crate::metadata::Module,
    prepare: impl Fn(&VmContext, &crate::metadata::Module),
    invoke: impl Fn(&VmContext, &crate::metadata::Module, &[u32]) -> (Value, Option<Value>),
) {
    use crate::gc::{GcEvent, GcMode, GcObserver};
    use crate::object::ArrayObject;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Default)]
    struct Events(Mutex<Vec<(u64, u64)>>);
    impl GcObserver for Events {
        fn on_event(&self, event: &GcEvent) {
            if let GcEvent::OutOfMemory { requested_bytes, limit_bytes } = event {
                self.0.lock().unwrap().push((*requested_bytes, *limit_bytes));
            }
        }
    }

    // A 31 KiB payload rounds to a half-chunk slot. Prime a fresh chunk so the
    // environment fits its second half but the closure must acquire another.
    let captures = vec![0u32; 31 * 1024 / std::mem::size_of::<Value>()];
    for mode in [GcMode::StwMarkSweep, GcMode::GenerationalMarkSweep] {
        for boundary in 0..3 {
            let mut module = make_module();
            let oom = "Std.OutOfMemoryException";
            module.type_registry.insert(oom.into(), make_stdlib_exception_tests::exception_type_desc(oom, None));
            let vm = VmContext::new();
            prepare(&vm, &module);
            let heap = vm.heap();
            heap.set_mode(mode);
            let _guard = crate::gc::ambient::HeapGuard::enter(heap);
            heap.set_strict_oom(true);
            heap.set_max_heap_bytes(None);
            let seed = || ArrayObject::alloc_frozen_from(heap, captures.len(), |_| Value::I64(29));
            let baseline = heap.stats().occupied_bytes;
            let mut sample = seed();
            if heap.stats().occupied_bytes == baseline { sample = seed(); }
            let before = heap.stats();
            let growth = before.occupied_bytes - baseline;
            let env_size = heap.object_size_bytes(&sample) as u64;
            assert!(growth > env_size && matches!(sample, Value::Array(_)));
            let limit = before.occupied_bytes + [env_size - 1, env_size, growth + env_size][boundary];
            let events = Arc::new(Events::default());
            heap.add_observer(events.clone());
            heap.set_max_heap_bytes(Some(limit));
            let (dst, thrown) = invoke(&vm, &module, &captures);
            let after = heap.stats();
            let observed = events.0.lock().unwrap().clone();
            if boundary == 0 {
                assert_eq!(dst, Value::I64(29));
                let exc = thrown.expect("environment rejected");
                assert!(matches!(exc, Value::Object(o) if o.type_desc().name == oom));
                assert_eq!(observed.first(), Some(&(env_size, limit)));
                // The rejected environment is refunded. Only the exception and
                // its Message are charged, and strict checking is restored.
                assert_eq!(after.allocations, before.allocations + 2);
                assert!(matches!(seed(), Value::Null));
                assert_eq!(heap.stats().allocations, after.allocations);
            } else {
                assert!(thrown.is_none());
                assert_eq!(dst.callable_id(), Some(crate::object::tokens::FnId(0)));
                let block = heap.object_size_bytes(&dst) as u64;
                assert_eq!(after.allocations, before.allocations + 2);
                assert_eq!(after.used_bytes - before.used_bytes, env_size + block);
                if boundary == 1 {
                    assert!(after.occupied_bytes > limit);
                    assert_eq!(observed, vec![(block, limit)]);
                } else {
                    assert!(after.occupied_bytes <= limit);
                    assert!(observed.is_empty());
                }
            }
            heap.set_max_heap_bytes(None);
            let (retry, error) = invoke(&vm, &module, &[0]);
            assert!(error.is_none() && matches!(retry, Value::Closure(_)));
        }
    }
}
