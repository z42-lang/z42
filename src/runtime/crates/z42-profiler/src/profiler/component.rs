//! Static and dynamic pure C ABI entry for the profiler component.

use core::ffi::c_void;
use core::ptr;
use std::io::Write;
use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, HeapSnapshotHandle,
    IdSpan, InstanceHandle, InterfaceId, InterfaceRef, InterfaceSpan, InterfaceSpec, ProfilerApi,
    ProfilerBackendHandle, ProfilerEdgeKind, ProfilerErrorCallback, ProfilerNodeKind,
    ProfilerRetainerKind, ProfilerRetainerVisitor, ProfilerRootKind, ProfilerRootVisitor,
    ProfilerStr, RetentionGraphHandle, RuntimeApi, VmHandle, CABI_COMPONENT_BUILD_ID,
    COMPONENT_ABI_VERSION, PROFILER_COMPONENT,
};

use super::cpu::Sampler;
use super::heap::retention::{RetainerInfo, RetainerKind, RetentionGraph, RootKind};
use super::heap::snapshot::{serialize_v8_heapsnapshot_to, GraphSnapshotBuilder, NodeType};

fn report_error(cb: ProfilerErrorCallback, ctx: *mut c_void, msg: &str) {
    unsafe { cb(ctx, msg.as_ptr(), msg.len()) };
}

unsafe fn str_from_raw<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    if len == 0 {
        return Some("");
    }
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    core::str::from_utf8(bytes).ok()
}

unsafe extern "C" fn create_backend(hz: u32, trace: u32) -> ProfilerBackendHandle {
    #[cfg(target_arch = "wasm32")]
    if hz != 0 {
        return ptr::null_mut();
    }
    let sampler = if hz == 0 {
        Sampler::disabled()
    } else {
        Sampler::start(hz, trace != 0)
    };
    Box::into_raw(Box::new(sampler)).cast()
}

unsafe extern "C" fn destroy_backend(backend: ProfilerBackendHandle) {
    if !backend.is_null() {
        drop(unsafe { Box::from_raw(backend.cast::<Sampler>()) });
    }
}

unsafe extern "C" fn should_sample(backend: ProfilerBackendHandle) -> u8 {
    if backend.is_null() {
        return 0;
    }
    let sampler = unsafe { &*backend.cast::<Sampler>() };
    u8::from(sampler.take_pending())
}

unsafe extern "C" fn record_sample(
    backend: ProfilerBackendHandle,
    frames_ptr: *const ProfilerStr,
    frames_len: usize,
) {
    if backend.is_null() || frames_len == 0 || frames_ptr.is_null() {
        return;
    }
    let sampler = unsafe { &*backend.cast::<Sampler>() };
    let raw = unsafe { core::slice::from_raw_parts(frames_ptr, frames_len) };
    let mut names = Vec::with_capacity(raw.len());
    for slice in raw {
        if let Some(s) = unsafe { str_from_raw(slice.ptr, slice.len) } {
            names.push(s);
        }
    }
    sampler.record_strs(&names);
}

unsafe extern "C" fn flush_folded(
    backend: ProfilerBackendHandle,
    path_ptr: *const u8,
    path_len: usize,
    err_cb: ProfilerErrorCallback,
    err_ctx: *mut c_void,
) -> ComponentStatus {
    if backend.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let Some(path) = (unsafe { str_from_raw(path_ptr, path_len) }) else {
        report_error(err_cb, err_ctx, "invalid UTF-8 path");
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let sampler = unsafe { &*backend.cast::<Sampler>() };
    match sampler.flush_folded(path) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => {
            report_error(err_cb, err_ctx, &err.to_string());
            ComponentStatus::ERROR
        }
    }
}

unsafe extern "C" fn flush_trace(
    backend: ProfilerBackendHandle,
    path_ptr: *const u8,
    path_len: usize,
    err_cb: ProfilerErrorCallback,
    err_ctx: *mut c_void,
) -> ComponentStatus {
    if backend.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let Some(path) = (unsafe { str_from_raw(path_ptr, path_len) }) else {
        report_error(err_cb, err_ctx, "invalid UTF-8 path");
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let sampler = unsafe { &*backend.cast::<Sampler>() };
    match sampler.flush_trace(path) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => {
            report_error(err_cb, err_ctx, &err.to_string());
            ComponentStatus::ERROR
        }
    }
}

unsafe extern "C" fn snapshot_begin() -> HeapSnapshotHandle {
    Box::into_raw(Box::new(GraphSnapshotBuilder::new())).cast()
}

unsafe extern "C" fn snapshot_add_node(
    snapshot: HeapSnapshotHandle,
    heap_id: usize,
    node_kind: u8,
    name_ptr: *const u8,
    name_len: usize,
    self_size: u32,
) {
    if snapshot.is_null() {
        return;
    }
    let Some(name) = (unsafe { str_from_raw(name_ptr, name_len) }) else {
        return;
    };
    let node_type = if node_kind == ProfilerNodeKind::Array as u8 {
        NodeType::Array
    } else {
        NodeType::Object
    };
    let builder = unsafe { &mut *snapshot.cast::<GraphSnapshotBuilder>() };
    builder.add_node(heap_id, node_type, name, self_size);
}

unsafe extern "C" fn snapshot_add_edge(
    snapshot: HeapSnapshotHandle,
    from_heap_id: usize,
    to_heap_id: usize,
    edge_kind: u8,
    prop_ptr: *const u8,
    prop_len: usize,
    elem_index: u32,
) {
    if snapshot.is_null() {
        return;
    }
    let builder = unsafe { &mut *snapshot.cast::<GraphSnapshotBuilder>() };
    if edge_kind == ProfilerEdgeKind::Property as u8 {
        if let Some(prop) = unsafe { str_from_raw(prop_ptr, prop_len) } {
            builder.add_property_edge(from_heap_id, to_heap_id, prop);
        }
    } else if edge_kind == ProfilerEdgeKind::Element as u8 {
        builder.add_element_edge(from_heap_id, to_heap_id, elem_index);
    }
}

unsafe extern "C" fn snapshot_add_pinned_root(
    snapshot: HeapSnapshotHandle,
    target_heap_id: usize,
) {
    if snapshot.is_null() {
        return;
    }
    let builder = unsafe { &mut *snapshot.cast::<GraphSnapshotBuilder>() };
    builder.add_pinned_root(target_heap_id);
}

unsafe extern "C" fn snapshot_write(
    snapshot: HeapSnapshotHandle,
    path_ptr: *const u8,
    path_len: usize,
    out_bytes: *mut i64,
    err_cb: ProfilerErrorCallback,
    err_ctx: *mut c_void,
) -> ComponentStatus {
    if snapshot.is_null() || out_bytes.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let Some(path) = (unsafe { str_from_raw(path_ptr, path_len) }) else {
        report_error(err_cb, err_ctx, "invalid UTF-8 path");
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let builder = unsafe { &mut *snapshot.cast::<GraphSnapshotBuilder>() };
    let snap = builder.ensure_finalized();
    let result = (|| -> std::io::Result<u64> {
        let file = std::fs::File::create(path)?;
        let mut writer = std::io::BufWriter::new(file);
        let bytes = serialize_v8_heapsnapshot_to(snap, &mut writer)?;
        writer.flush()?;
        Ok(bytes)
    })();
    match result {
        Ok(bytes) => {
            unsafe { *out_bytes = bytes as i64 };
            ComponentStatus::OK
        }
        Err(err) => {
            report_error(err_cb, err_ctx, &err.to_string());
            ComponentStatus::ERROR
        }
    }
}

unsafe extern "C" fn snapshot_destroy(snapshot: HeapSnapshotHandle) {
    if !snapshot.is_null() {
        drop(unsafe { Box::from_raw(snapshot.cast::<GraphSnapshotBuilder>()) });
    }
}

unsafe extern "C" fn retention_begin() -> RetentionGraphHandle {
    Box::into_raw(Box::new(RetentionGraph::new())).cast()
}

unsafe extern "C" fn retention_add_edge(
    graph: RetentionGraphHandle,
    child_id: usize,
    parent_id: usize,
    parent_kind: u8,
    type_name_ptr: *const u8,
    type_name_len: usize,
) {
    if graph.is_null() {
        return;
    }
    let Some(type_name) = (unsafe { str_from_raw(type_name_ptr, type_name_len) }) else {
        return;
    };
    let kind = if parent_kind == ProfilerRetainerKind::Array as u8 {
        RetainerKind::Array
    } else {
        RetainerKind::Object
    };
    let graph = unsafe { &mut *graph.cast::<RetentionGraph>() };
    graph.add_edge(
        child_id,
        RetainerInfo {
            kind,
            type_name: type_name.to_owned(),
            id: parent_id,
        },
    );
}

unsafe extern "C" fn retention_add_root(
    graph: RetentionGraphHandle,
    obj_id: usize,
    root_kind: u8,
) {
    if graph.is_null() {
        return;
    }
    let kind = if root_kind == ProfilerRootKind::StaticField as u8 {
        RootKind::StaticField
    } else if root_kind == ProfilerRootKind::StackFrame as u8 {
        RootKind::StackFrame
    } else {
        RootKind::Pinned
    };
    let graph = unsafe { &mut *graph.cast::<RetentionGraph>() };
    graph.add_root_edge(obj_id, kind);
}

unsafe extern "C" fn retention_direct_referrers(
    graph: RetentionGraphHandle,
    target_id: usize,
    visitor: ProfilerRetainerVisitor,
    visitor_ctx: *mut c_void,
) {
    if graph.is_null() {
        return;
    }
    let graph = unsafe { &*graph.cast::<RetentionGraph>() };
    for info in graph.direct_referrers(target_id) {
        let kind = match info.kind {
            RetainerKind::Object => ProfilerRetainerKind::Object as u8,
            RetainerKind::Array => ProfilerRetainerKind::Array as u8,
        };
        unsafe {
            visitor(
                visitor_ctx,
                kind,
                info.type_name.as_ptr(),
                info.type_name.len(),
                info.id,
            );
        }
    }
}

unsafe extern "C" fn retention_retaining_roots(
    graph: RetentionGraphHandle,
    target_id: usize,
    visitor: ProfilerRootVisitor,
    visitor_ctx: *mut c_void,
) {
    if graph.is_null() {
        return;
    }
    let graph = unsafe { &*graph.cast::<RetentionGraph>() };
    for info in graph.retaining_roots(target_id) {
        let kind = match info.kind {
            RootKind::StaticField => ProfilerRootKind::StaticField as u8,
            RootKind::StackFrame => ProfilerRootKind::StackFrame as u8,
            RootKind::Pinned => ProfilerRootKind::Pinned as u8,
        };
        unsafe { visitor(visitor_ctx, kind) };
    }
}

unsafe extern "C" fn retention_destroy(graph: RetentionGraphHandle) {
    if !graph.is_null() {
        drop(unsafe { Box::from_raw(graph.cast::<RetentionGraph>()) });
    }
}

static API: ProfilerApi = ProfilerApi {
    header: ApiHeader::of::<ProfilerApi>(ProfilerApi::VERSION),
    create_backend,
    destroy_backend,
    should_sample,
    record_sample,
    flush_folded,
    flush_trace,
    snapshot_begin,
    snapshot_add_node,
    snapshot_add_edge,
    snapshot_add_pinned_root,
    snapshot_write,
    snapshot_destroy,
    retention_begin,
    retention_add_edge,
    retention_add_root,
    retention_direct_referrers,
    retention_retaining_roots,
    retention_destroy,
};

unsafe extern "C" fn create(
    runtime: *const RuntimeApi,
    _vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if runtime.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = ptr::null_mut() };
    ComponentStatus::OK
}

unsafe extern "C" fn destroy(_state: InstanceHandle) {}

unsafe extern "C" fn query(
    _state: InstanceHandle,
    id: InterfaceId,
    version: u32,
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = InterfaceRef::NONE };
    if id != ProfilerApi::ID || version != ProfilerApi::VERSION {
        return ComponentStatus::UNAVAILABLE;
    }
    unsafe {
        *out = InterfaceRef {
            api: &API.header,
            context: ptr::null_mut(),
        }
    };
    ComponentStatus::OK
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<ProfilerApi>()];
static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: PROFILER_COMPONENT,
    dependencies: IdSpan {
        data: ptr::null(),
        len: 0,
    },
    interfaces: InterfaceSpan {
        data: INTERFACES.as_ptr(),
        len: 1,
    },
    create_vm: Some(create),
    destroy_vm: Some(destroy),
    query_interface: Some(query),
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_profiler_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}
