//! End-to-end Core ↔ `z42_profiler` pure C ABI integration tests.

use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use super::abi::{ComponentInterface, AbiInterfaceRef, ProfilerApi, Z42_COMPONENT_ID_PROFILER};
use crate::diagnostics::retention::{direct_referrers, retaining_roots, RetainerKind};
use crate::exec::frames::VmFrame;
use crate::gc::walk::RootKind;
use crate::object::{FieldSlot, NativeData, TypeDesc, TypeDescCold, Value};
use crate::vm::VmContext;

fn temp_path(tag: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir()
        .join(format!("z42_profiler_cabi_{tag}_{pid}_{n}"))
        .to_string_lossy()
        .into_owned()
}

fn dummy_type_desc(name: &str) -> Arc<TypeDesc> {
    let fields = vec![
        FieldSlot {
            name: "head".into(),
            type_tag: "object".into(),
            visibility: 0,
        },
        FieldSlot {
            name: "tail".into(),
            type_tag: "object".into(),
            visibility: 0,
        },
    ];
    let mut field_index = crate::zpkg::NameIndex::new();
    field_index.insert("head".to_string(), 0);
    field_index.insert("tail".to_string(), 1);
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: None,
        cold: Some(Box::new(TypeDescCold {
            own_fields: fields.clone().into(),
            ..Default::default()
        })),
        fields,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

fn test_function(name: &str) -> crate::metadata::Function {
    crate::metadata::Function::new(crate::zpkg::ir::Function {
        name: name.to_owned(),
        param_count: 0,
        ret_type: "void".to_owned(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: crate::zpkg::ExecMode::Interp,
        blocks: Vec::new(),
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[test]
fn cabi_profiler_captures_v8_heapsnapshot_over_real_heap() {
    let ctx = VmContext::new();
    let td_node = dummy_type_desc("Demo.Node");
    let child = ctx.heap().alloc_object(
        Arc::clone(&td_node),
        vec![Value::Null, Value::Null],
        NativeData::None,
    );
    let arr = ctx.heap().alloc_array(vec![child.clone()]);
    let root_obj = ctx.heap().alloc_object(
        Arc::clone(&td_node),
        vec![arr.clone(), child.clone()],
        NativeData::None,
    );
    let _pin = ctx.heap().pin_root(root_obj);

    let path = temp_path("snapshot.heapsnapshot");
    let written = crate::diagnostics::write_heap_snapshot(&ctx, &path).unwrap();
    let json_text = std::fs::read_to_string(&path).unwrap();
    let _ = std::fs::remove_file(&path);

    assert_eq!(written as usize, json_text.len());
    let parsed: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    let node_count = parsed["snapshot"]["node_count"].as_u64().unwrap();
    let edge_count = parsed["snapshot"]["edge_count"].as_u64().unwrap();
    assert!(
        node_count >= 4,
        "synthetic root + 2 objects + 1 array, got {node_count}"
    );
    assert!(
        edge_count >= 4,
        "shortcut + property + element edges, got {edge_count}"
    );
    let strings = parsed["strings"].as_array().unwrap();
    assert!(strings.iter().any(|v| v.as_str() == Some("(GC roots)")));
    assert!(strings.iter().any(|v| v.as_str() == Some("Demo.Node")));
    assert!(strings.iter().any(|v| v.as_str() == Some("Array[1]")));
    assert!(strings.iter().any(|v| v.as_str() == Some("head")));
    assert!(strings.iter().any(|v| v.as_str() == Some("tail")));
}

#[test]
fn cabi_profiler_reports_direct_referrers_and_retaining_roots() {
    let ctx = VmContext::new();
    let td_holder = dummy_type_desc("Demo.Holder");
    let td_leaf = dummy_type_desc("Demo.Leaf");
    let leaf = ctx
        .heap()
        .alloc_object(td_leaf, vec![Value::Null, Value::Null], NativeData::None);
    let arr = ctx.heap().alloc_array(vec![leaf.clone()]);
    let holder = ctx.heap().alloc_object(
        td_holder,
        vec![arr.clone(), leaf.clone()],
        NativeData::None,
    );
    let _pin = ctx.heap().pin_root(holder);

    let refs = direct_referrers(&ctx, &leaf).unwrap();
    assert!(
        refs.iter()
            .any(|r| r.kind == RetainerKind::Object && r.type_name == "Demo.Holder"),
        "expected Demo.Holder object retainer, got {refs:?}"
    );
    assert!(
        refs.iter().any(|r| r.kind == RetainerKind::Array),
        "expected array retainer, got {refs:?}"
    );

    let roots = retaining_roots(&ctx, &leaf).unwrap();
    assert!(
        roots.iter().any(|r| r.kind == RootKind::Pinned),
        "expected Pinned root retaining leaf, got {roots:?}"
    );
}

#[test]
fn cabi_profiler_samples_call_stack_and_flushes_folded_and_trace() {
    let desc = unsafe { &*z42_profiler::component::z42_profiler_init() };
    assert_eq!(desc.id, Z42_COMPONENT_ID_PROFILER);
    let query = desc.query_interface.unwrap();
    let mut iref = AbiInterfaceRef::NONE;
    let status = unsafe { query(std::ptr::null_mut(), ProfilerApi::ID, ProfilerApi::VERSION, &mut iref) };
    assert_eq!(status, super::abi::ComponentStatus::OK);
    let api = unsafe { *iref.api.cast::<ProfilerApi>() };

    let backend = super::profiler_abi::create_for_test(api, 1000, true).unwrap();
    let ctx = VmContext::new();
    let main = test_function("Main");
    let _ = main.frame_meta.set((Arc::from("Main"), Arc::from("t.z42")));
    let work = test_function("Work");
    let _ = work.frame_meta.set((Arc::from("Work"), Arc::from("t.z42")));
    let regs = Vec::new();
    crate::exec::push_frame(&ctx, VmFrame::new(&main, &regs));
    crate::exec::push_frame(&ctx, VmFrame::new(&work, &regs));

    ctx.exec().set_current_task_id(42);
    let folded_path = temp_path("folded.txt");
    let trace_path = temp_path("trace.json");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut body = String::new();
    while std::time::Instant::now() < deadline {
        backend.maybe_sample(&ctx);
        backend.flush_folded(&folded_path).unwrap();
        body = std::fs::read_to_string(&folded_path).unwrap();
        if !body.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    backend.flush_trace(&trace_path).unwrap();
    let trace_body = std::fs::read_to_string(&trace_path).unwrap();
    let _ = std::fs::remove_file(&folded_path);
    let _ = std::fs::remove_file(&trace_path);

    ctx.exec().pop_frame();
    ctx.exec().pop_frame();

    assert!(
        body.contains("[task 42];Main;Work "),
        "expected folded Main;Work row, got {body:?}"
    );
    let trace_json: serde_json::Value = serde_json::from_str(&trace_body).unwrap();
    assert!(!trace_json["traceEvents"].as_array().unwrap().is_empty());
    assert!(trace_body.contains("\"name\":\"Main\""));
    assert!(trace_body.contains("\"name\":\"Work\""));
}
