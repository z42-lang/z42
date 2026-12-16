//! Core-side C ABI adapter bridging `ProfilerApi` to internal `ProfilerBackend` traits.

use core::ffi::c_void;
use std::io;
use std::sync::Arc;

use super::abi::{
    ComponentStatus, HeapSnapshotHandle, ProfilerApi, ProfilerHandle, ProfilerEdgeKind,
    ProfilerNodeKind, ProfilerRetainerKind, ProfilerRootKind, AbiStr, RetentionGraphHandle,
};
use crate::diagnostics::retention::{RetainerInfo, RetainerKind, RootInfo};
use crate::diagnostics::sampling::{HeapSnapshotWriter, ProfilerBackend, SampleBackend};
use crate::gc::walk::{PausedHeap, RootKind};
use crate::object::{ArrRef, ObjRef, Value};
use crate::vm::VmContext;

unsafe extern "C" fn capture_error(ctx: *mut c_void, msg_ptr: *const u8, msg_len: usize) {
    if ctx.is_null() || msg_ptr.is_null() || msg_len == 0 {
        return;
    }
    let out = unsafe { &mut *ctx.cast::<String>() };
    let bytes = unsafe { core::slice::from_raw_parts(msg_ptr, msg_len) };
    *out = String::from_utf8_lossy(bytes).into_owned();
}

unsafe extern "C" fn collect_retainer(
    ctx: *mut c_void,
    kind: u8,
    type_name_ptr: *const u8,
    type_name_len: usize,
    id: usize,
) {
    if ctx.is_null() {
        return;
    }
    let kind = if kind == ProfilerRetainerKind::Array as u8 {
        RetainerKind::Array
    } else {
        RetainerKind::Object
    };
    let type_name = if type_name_ptr.is_null() || type_name_len == 0 {
        String::new()
    } else {
        let bytes = unsafe { core::slice::from_raw_parts(type_name_ptr, type_name_len) };
        String::from_utf8_lossy(bytes).into_owned()
    };
    let out = unsafe { &mut *ctx.cast::<Vec<RetainerInfo>>() };
    out.push(RetainerInfo {
        kind,
        type_name,
        id,
    });
}

unsafe extern "C" fn collect_root(ctx: *mut c_void, root_kind: u8) {
    if ctx.is_null() {
        return;
    }
    let kind = if root_kind == ProfilerRootKind::StaticField as u8 {
        RootKind::StaticField
    } else if root_kind == ProfilerRootKind::StackFrame as u8 {
        RootKind::StackFrame
    } else {
        RootKind::Pinned
    };
    let out = unsafe { &mut *ctx.cast::<Vec<RootInfo>>() };
    out.push(RootInfo { kind });
}

fn encode_root_kind(kind: RootKind) -> u8 {
    match kind {
        RootKind::StaticField => ProfilerRootKind::StaticField as u8,
        RootKind::StackFrame => ProfilerRootKind::StackFrame as u8,
        RootKind::Pinned => ProfilerRootKind::Pinned as u8,
    }
}

/// Stable pointer identity for V8 `.heapsnapshot` nodes (`Object` / `Array`).
fn snapshot_value_ptr(v: &Value) -> Option<usize> {
    match v {
        Value::Object(gc) => Some(ObjRef::as_ptr(gc) as usize),
        Value::Array(gc) => Some(ArrRef::as_ptr(gc) as usize),
        _ => None,
    }
}

/// Heap identity for retention graph edges (mirrors GC live heap-ref variants).
fn retention_value_ptr(v: &Value) -> Option<usize> {
    match v {
        Value::Object(gc) | Value::BoxedStruct(gc) => Some(ObjRef::as_ptr(gc) as usize),
        Value::Array(gc) => Some(ArrRef::as_ptr(gc) as usize),
        Value::Closure(c) => Some(c.addr()),
        Value::Str(s) => Some(s.as_ptr() as usize),
        _ => None,
    }
}

struct OwnedCabiSnapshot {
    api: ProfilerApi,
    handle: HeapSnapshotHandle,
    // Declared last so `Drop` destroys `handle` while component code is still loaded.
    _code: Arc<dyn Send + Sync>,
}

// SAFETY: Captured heap snapshots contain only owned graph data independent of the VM pause.
unsafe impl Send for OwnedCabiSnapshot {}

impl OwnedCabiSnapshot {
    fn write_to(self, path: &str) -> anyhow::Result<i64> {
        anyhow::ensure!(
            !self.handle.is_null(),
            "profiler component returned null heap snapshot handle"
        );
        let mut bytes = 0i64;
        let mut err = String::new();
        let status = unsafe {
            (self.api.snapshot_write)(
                self.handle,
                path.as_ptr(),
                path.len(),
                &mut bytes,
                capture_error,
                (&mut err as *mut String).cast::<c_void>(),
            )
        };
        anyhow::ensure!(
            status == ComponentStatus::OK,
            "{}",
            if err.is_empty() {
                format!("profiler snapshot_write failed: status {}", status.0)
            } else {
                err
            }
        );
        Ok(bytes)
    }
}

impl Drop for OwnedCabiSnapshot {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.snapshot_destroy)(self.handle) };
        }
    }
}

struct OwnedCabiRetentionGraph {
    api: ProfilerApi,
    handle: RetentionGraphHandle,
}

impl Drop for OwnedCabiRetentionGraph {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.retention_destroy)(self.handle) };
        }
    }
}

fn build_retention_graph(api: &ProfilerApi, heap: PausedHeap<'_>) -> OwnedCabiRetentionGraph {
    let handle = unsafe { (api.retention_create)() };
    if handle.is_null() {
        return OwnedCabiRetentionGraph {
            api: *api,
            handle,
        };
    }

    heap.objects(&mut |value| {
        let Value::Object(handle_ref) = value else {
            return;
        };
        let self_ptr = ObjRef::as_ptr(handle_ref) as usize;
        let obj = handle_ref.borrow();
        let type_name = obj.type_desc.name.as_str();
        obj.visit_refs(&mut |slot| {
            if let Some(child) = retention_value_ptr(slot) {
                unsafe {
                    (api.retention_add_edge)(
                        handle,
                        child,
                        self_ptr,
                        ProfilerRetainerKind::Object as u8,
                        type_name.as_ptr(),
                        type_name.len(),
                    );
                }
            }
        });
    });

    heap.arrays(&mut |value| {
        let Value::Array(handle_ref) = value else {
            return;
        };
        let self_ptr = ArrRef::as_ptr(handle_ref) as usize;
        let arr = handle_ref.borrow();
        let type_name = format!("{}[]", &*arr.element_type());
        arr.visit_refs(&mut |elem| {
            if let Some(child) = retention_value_ptr(elem) {
                unsafe {
                    (api.retention_add_edge)(
                        handle,
                        child,
                        self_ptr,
                        ProfilerRetainerKind::Array as u8,
                        type_name.as_ptr(),
                        type_name.len(),
                    );
                }
            }
        });
    });

    heap.roots(&mut |value, kind| {
        if let Some(object) = retention_value_ptr(value) {
            unsafe {
                (api.retention_add_root)(handle, object, encode_root_kind(kind));
            }
        }
    });

    OwnedCabiRetentionGraph {
        api: *api,
        handle,
    }
}

struct CabiProfilerBackend {
    api: ProfilerApi,
    handle: ProfilerHandle,
    // Declared after `handle` so Drop destroys `handle` while the component instance
    // and library code lease remain alive.
    _components: Option<super::api::VmComponents>,
    code: Arc<dyn Send + Sync>,
}

// SAFETY: `ProfilerApi` backend handles are thread-safe per component contract.
unsafe impl Send for CabiProfilerBackend {}
unsafe impl Sync for CabiProfilerBackend {}

impl Drop for CabiProfilerBackend {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy_backend)(self.handle) };
        }
    }
}

impl SampleBackend for CabiProfilerBackend {
    fn maybe_sample(&self, ctx: &VmContext) {
        if unsafe { (self.api.should_sample)(self.handle) } == 0 {
            return;
        }
        let mut names = ctx.exec().sample_frame_names();
        if names.is_empty() {
            return;
        }
        let task = ctx.exec().current_task_id();
        if task != 0 {
            names.insert(0, format!("[task {task}]").into());
        }
        let slices: Vec<AbiStr> = names
            .iter()
            .map(|name| AbiStr {
                ptr: name.as_ptr(),
                len: name.len(),
            })
            .collect();
        unsafe { (self.api.record_sample)(self.handle, slices.as_ptr(), slices.len()) };
    }

    fn flush_folded(&self, path: &str) -> io::Result<()> {
        let mut err = String::new();
        let status = unsafe {
            (self.api.flush_folded)(
                self.handle,
                path.as_ptr(),
                path.len(),
                capture_error,
                (&mut err as *mut String).cast::<c_void>(),
            )
        };
        if status == ComponentStatus::OK {
            Ok(())
        } else {
            Err(io::Error::other(if err.is_empty() {
                format!("profiler flush_folded failed: status {}", status.0)
            } else {
                err
            }))
        }
    }

    fn flush_trace(&self, path: &str) -> io::Result<()> {
        let mut err = String::new();
        let status = unsafe {
            (self.api.flush_trace)(
                self.handle,
                path.as_ptr(),
                path.len(),
                capture_error,
                (&mut err as *mut String).cast::<c_void>(),
            )
        };
        if status == ComponentStatus::OK {
            Ok(())
        } else {
            Err(io::Error::other(if err.is_empty() {
                format!("profiler flush_trace failed: status {}", status.0)
            } else {
                err
            }))
        }
    }
}

impl ProfilerBackend for CabiProfilerBackend {
    fn capture_heap_snapshot(&self, heap: PausedHeap<'_>) -> HeapSnapshotWriter {
        let handle = unsafe { (self.api.snapshot_create)() };
        if !handle.is_null() {
            // Pass 1: collect alive objects/arrays and emit nodes.
            let mut alive: Vec<Value> = Vec::new();
            heap.live_values(&mut |v| {
                if snapshot_value_ptr(v).is_some() {
                    alive.push(v.clone());
                }
            });
            for v in &alive {
                let Some(ptr) = snapshot_value_ptr(v) else {
                    continue;
                };
                let size = heap.object_size_bytes(v) as u32;
                match v {
                    Value::Object(gc) => {
                        let name = gc.borrow().type_desc.name.clone();
                        unsafe {
                            (self.api.snapshot_add_node)(
                                handle,
                                ptr,
                                ProfilerNodeKind::Object as u8,
                                name.as_ptr(),
                                name.len(),
                                size,
                            );
                        }
                    }
                    Value::Array(gc) => {
                        let name = format!("Array[{}]", gc.borrow().len());
                        unsafe {
                            (self.api.snapshot_add_node)(
                                handle,
                                ptr,
                                ProfilerNodeKind::Array as u8,
                                name.as_ptr(),
                                name.len(),
                                size,
                            );
                        }
                    }
                    _ => {}
                }
            }

            // Pass 2: emit property / element edges.
            for v in &alive {
                let Some(from_ptr) = snapshot_value_ptr(v) else {
                    continue;
                };
                match v {
                    Value::Object(gc) => {
                        let obj = gc.borrow();
                        let nfields = obj.type_desc.fields.len();
                        let names: Vec<String> = (0..nfields)
                            .map(|i| {
                                obj.type_desc
                                    .fields
                                    .get(i)
                                    .map(|f| f.name.to_string())
                                    .unwrap_or_else(|| format!("slot{i}"))
                            })
                            .collect();
                        let slots: Vec<Value> = (0..nfields).map(|i| obj.field_value(i)).collect();
                        for (i, child) in slots.iter().enumerate() {
                            if let Some(to_ptr) = snapshot_value_ptr(child) {
                                let name = &names[i];
                                unsafe {
                                    (self.api.snapshot_add_edge)(
                                        handle,
                                        from_ptr,
                                        to_ptr,
                                        ProfilerEdgeKind::Property as u8,
                                        name.as_ptr(),
                                        name.len(),
                                        0,
                                    );
                                }
                            }
                        }
                    }
                    Value::Array(gc) => {
                        let arr = gc.borrow();
                        let (elems, per) = arr.elem_ref_slots(0, arr.len());
                        let stride = per.max(1);
                        for (i, child) in elems.iter().enumerate() {
                            if let Some(to_ptr) = snapshot_value_ptr(child) {
                                unsafe {
                                    (self.api.snapshot_add_edge)(
                                        handle,
                                        from_ptr,
                                        to_ptr,
                                        ProfilerEdgeKind::Element as u8,
                                        core::ptr::null(),
                                        0,
                                        (i / stride) as u32,
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }

            // Pass 3: host-pinned shortcut roots.
            heap.pinned_roots(&mut |v| {
                if let Some(to_ptr) = snapshot_value_ptr(v) {
                    unsafe { (self.api.snapshot_add_pinned_root)(handle, to_ptr) };
                }
            });
        }

        let owned = OwnedCabiSnapshot {
            api: self.api,
            handle,
            _code: Arc::clone(&self.code),
        };
        Box::new(move |path| owned.write_to(path))
    }

    fn direct_referrers(&self, heap: PausedHeap<'_>, target: usize) -> Vec<RetainerInfo> {
        let graph = build_retention_graph(&self.api, heap);
        if graph.handle.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        unsafe {
            (self.api.retention_direct_referrers)(
                graph.handle,
                target,
                collect_retainer,
                (&mut out as *mut Vec<RetainerInfo>).cast::<c_void>(),
            );
        }
        out
    }

    fn retaining_roots(&self, heap: PausedHeap<'_>, target: usize) -> Vec<RootInfo> {
        let graph = build_retention_graph(&self.api, heap);
        if graph.handle.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        unsafe {
            (self.api.retention_retaining_roots)(
                graph.handle,
                target,
                collect_root,
                (&mut out as *mut Vec<RootInfo>).cast::<c_void>(),
            );
        }
        out
    }
}

pub(super) fn install(
    ctx: &VmContext,
    api: ProfilerApi,
    components: super::api::VmComponents,
    code: Arc<dyn Send + Sync>,
    hz: u32,
    trace: bool,
) -> anyhow::Result<()> {
    let handle = unsafe { (api.create_backend)(hz, u32::from(trace)) };
    anyhow::ensure!(
        !handle.is_null(),
        "profiler component declined backend creation (hz={hz}, trace={trace})"
    );
    let backend = Box::new(CabiProfilerBackend {
        api,
        handle,
        _components: Some(components),
        code,
    });
    crate::diagnostics::install_profiler_backend(ctx, backend)
}

#[cfg(test)]
pub(super) fn create_for_test(
    api: ProfilerApi,
    hz: u32,
    trace: bool,
) -> anyhow::Result<Box<dyn ProfilerBackend>> {
    let handle = unsafe { (api.create_backend)(hz, u32::from(trace)) };
    anyhow::ensure!(!handle.is_null(), "profiler returned null backend handle");
    Ok(Box::new(CabiProfilerBackend {
        api,
        handle,
        _components: None,
        code: Arc::new(()),
    }))
}
