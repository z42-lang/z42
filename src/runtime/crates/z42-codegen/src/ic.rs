//! Heap-pinned inline cache / polymorphic inline cache descriptors shared by
//! Cranelift IR emitters and native runtime helpers.

use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

use z42_rs::engine::append::MONO_EMPTY;
use z42_rs::engine::scalar::{FIELD_EXPR_PIC_EMPTY, FIELD_EXPR_PIC_SLOTS, VCALL_LEAF_PIC_SLOTS};

/// Owned inline 4-slot `VCall` scalar-leaf PIC allocation pinned for the lifetime of compiled code.
pub type VCallLeafPicBox = Box<[AtomicU64; VCALL_LEAF_PIC_SLOTS]>;

pub const CALL_IC_APPEND: u8 = 1;
pub const CALL_IC_INDEX_GET: u8 = 2;
pub const CALL_IC_GUARDED_FIELD: u8 = 3;
pub const CALL_IC_GUARDED_KEY: u8 = 4;

/// Per-call-site inline monomorphic call IC (`GuardedAppend`, `GuardedIndexGet`,
/// `GuardedFieldGet`, or `GuardedKeyGet`) pinned for the lifetime of compiled code.
#[repr(C)]
pub struct JitAppendIc {
    pub mono: AtomicU64,
    pub ready_ptr: AtomicPtr<c_void>,
    pub epoch_ptr: AtomicPtr<c_void>,
    pub tag_guard: AtomicU64,
    pub extra: AtomicU64,
    pub kind: u8,
}

impl JitAppendIc {
    pub const READY_PTR_OFFSET: i32 = 8;
    pub const EPOCH_PTR_OFFSET: i32 = 16;
    pub const TAG_GUARD_OFFSET: i32 = 24;
    pub const EXTRA_OFFSET: i32 = 32;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, mono) == 0);
        assert!(core::mem::offset_of!(Self, ready_ptr) == Self::READY_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, epoch_ptr) == Self::EPOCH_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, tag_guard) == Self::TAG_GUARD_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, extra) == Self::EXTRA_OFFSET as usize);
    };

    pub fn new(kind: u8) -> Self {
        Self {
            mono: AtomicU64::new(MONO_EMPTY),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            tag_guard: AtomicU64::new(0),
            extra: AtomicU64::new(0),
            kind,
        }
    }
}

pub const TYPE_CHECK_IC_SLOTS: usize = 16;

/// Immutable heap-pinned entry for erased generic instances (`OBJ_META_BIT != 0`, even interned
/// `TypeArgs` pointer). Published via a `Release` pointer store into [`JitTypeCheckIc::generic_slots`].
#[repr(C)]
pub struct JitGenericTypeCheckEntry {
    pub meta_ptr: u64,
    pub tid: u32,
    pub matched: u8,
}

impl JitGenericTypeCheckEntry {
    pub const META_PTR_OFFSET: i32 = 0;
    pub const TID_OFFSET: i32 = 8;
    pub const MATCHED_OFFSET: i32 = 12;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, meta_ptr) == Self::META_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, tid) == Self::TID_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, matched) == Self::MATCHED_OFFSET as usize);
    };
}

/// Per-site 16-slot type-check IC for `IsInstance` / `AsCast`, pinned for the
/// lifetime of compiled code.
#[repr(C, align(64))]
pub struct JitTypeCheckIc {
    pub plain_slots: [AtomicU64; TYPE_CHECK_IC_SLOTS],
    pub generic_slots: [AtomicPtr<JitGenericTypeCheckEntry>; TYPE_CHECK_IC_SLOTS],
}

impl Default for JitTypeCheckIc {
    fn default() -> Self {
        Self::new()
    }
}

impl JitTypeCheckIc {
    pub const PLAIN_SLOTS_OFFSET: i32 = 0;
    pub const GENERIC_SLOTS_OFFSET: i32 = (TYPE_CHECK_IC_SLOTS * 8) as i32;
    pub const GENERIC_HASH_MUL: u64 = 0x9E37_79B9_7F4A_7C15;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, plain_slots) == Self::PLAIN_SLOTS_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, generic_slots) == Self::GENERIC_SLOTS_OFFSET as usize);
    };

    pub fn new() -> Self {
        Self {
            plain_slots: core::array::from_fn(|_| AtomicU64::new(0)),
            generic_slots: core::array::from_fn(|_| AtomicPtr::new(core::ptr::null_mut())),
        }
    }

    #[inline]
    pub fn generic_slot_index(tid: u32, meta_ptr: u64) -> usize {
        let mixed = meta_ptr.wrapping_mul(Self::GENERIC_HASH_MUL) >> 60;
        ((tid as u64 ^ mixed) as usize) & (TYPE_CHECK_IC_SLOTS - 1)
    }

    #[inline]
    pub fn insert_plain(&self, tid: u32, matched: bool) {
        let idx = (tid as usize) & (TYPE_CHECK_IC_SLOTS - 1);
        let word = (((tid as u64) + 1) << 1) | u64::from(matched);
        self.plain_slots[idx].store(word, Ordering::Relaxed);
    }

    #[inline]
    pub fn insert_generic(&self, tid: u32, meta_ptr: u64, matched: bool) {
        let start = Self::generic_slot_index(tid, meta_ptr);
        let mut pending: *mut JitGenericTypeCheckEntry = core::ptr::null_mut();
        for step in 0..TYPE_CHECK_IC_SLOTS {
            let idx = (start + step) & (TYPE_CHECK_IC_SLOTS - 1);
            let mut cur = self.generic_slots[idx].load(Ordering::Acquire);
            if cur.is_null() {
                if pending.is_null() {
                    pending = Box::into_raw(Box::new(JitGenericTypeCheckEntry {
                        meta_ptr,
                        tid,
                        matched: u8::from(matched),
                    }));
                }
                match self.generic_slots[idx].compare_exchange(
                    core::ptr::null_mut(),
                    pending,
                    Ordering::Release,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return,
                    Err(actual) => cur = actual,
                }
            }
            // SAFETY: every non-null pointer in `generic_slots` points to an immutable
            // `JitGenericTypeCheckEntry` owned by `self` until `Drop`.
            let entry = unsafe { &*cur };
            if entry.meta_ptr == meta_ptr && entry.tid == tid {
                break;
            }
        }
        if !pending.is_null() {
            // SAFETY: `pending` was never published into any slot.
            unsafe { drop(Box::from_raw(pending)) };
        }
    }
}

impl Drop for JitTypeCheckIc {
    fn drop(&mut self) {
        for slot in &mut self.generic_slots {
            let p = *slot.get_mut();
            if !p.is_null() {
                // SAFETY: each non-null slot owns one `Box::into_raw(Box<JitGenericTypeCheckEntry>)`
                // and executable mappings are unmapped before `IcArena` drops.
                unsafe { drop(Box::from_raw(p)) };
            }
        }
    }
}

/// Per-call-site inline direct native-to-native call IC pinned for the lifetime of compiled code.
#[repr(C)]
pub struct JitDirectCallIc {
    pub code_ptr: AtomicPtr<u8>,
    pub func: AtomicPtr<c_void>,
    pub ready_ptr: AtomicPtr<c_void>,
    pub epoch_ptr: AtomicPtr<c_void>,
    pub frame_len: AtomicU32,
    pub expected_tid: AtomicU32,
}

impl Default for JitDirectCallIc {
    fn default() -> Self {
        Self::new()
    }
}

impl JitDirectCallIc {
    pub const FUNC_OFFSET: i32 = 8;
    pub const READY_PTR_OFFSET: i32 = 16;
    pub const EPOCH_PTR_OFFSET: i32 = 24;
    pub const FRAME_LEN_OFFSET: i32 = 32;
    pub const EXPECTED_TID_OFFSET: i32 = 36;
    pub const STRIDE: i32 = 40;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::size_of::<Self>() == Self::STRIDE as usize);
        assert!(core::mem::offset_of!(Self, code_ptr) == 0);
        assert!(core::mem::offset_of!(Self, func) == Self::FUNC_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, ready_ptr) == Self::READY_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, epoch_ptr) == Self::EPOCH_PTR_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, frame_len) == Self::FRAME_LEN_OFFSET as usize);
        assert!(core::mem::offset_of!(Self, expected_tid) == Self::EXPECTED_TID_OFFSET as usize);
    };

    pub fn new() -> Self {
        Self {
            code_ptr: AtomicPtr::new(core::ptr::null_mut()),
            func: AtomicPtr::new(core::ptr::null_mut()),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            frame_len: AtomicU32::new(0),
            expected_tid: AtomicU32::new(u32::MAX),
        }
    }
}

/// Two-slot bimorphic direct native-to-native call IC for non-leaf `VCall` sites.
#[repr(C)]
pub struct JitVCallDirectIc {
    pub slots: [JitDirectCallIc; 2],
}

impl Default for JitVCallDirectIc {
    fn default() -> Self {
        Self::new()
    }
}

impl JitVCallDirectIc {
    pub const SLOT1_OFFSET: i32 = JitDirectCallIc::STRIDE;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::offset_of!(Self, slots) == 0);
        assert!(core::mem::size_of::<Self>() == (JitDirectCallIc::STRIDE as usize) * 2);
    };

    pub fn new() -> Self {
        Self {
            slots: [JitDirectCallIc::new(), JitDirectCallIc::new()],
        }
    }
}

/// One concrete `TypeId` entry in a [`JitVCallFieldExprPic`].
#[repr(C)]
pub struct JitVCallFieldExprSlot {
    pub meta: AtomicU64,
    pub offsets: AtomicU64,
}

impl Default for JitVCallFieldExprSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl JitVCallFieldExprSlot {
    pub const OFFSETS_OFFSET: i32 = 8;
    pub const STRIDE: i32 = 16;

    const _ASSERT_LAYOUT: () = {
        assert!(core::mem::size_of::<Self>() == Self::STRIDE as usize);
        assert!(core::mem::offset_of!(Self, meta) == 0);
        assert!(core::mem::offset_of!(Self, offsets) == Self::OFFSETS_OFFSET as usize);
    };

    pub fn new() -> Self {
        Self {
            meta: AtomicU64::new(FIELD_EXPR_PIC_EMPTY),
            offsets: AtomicU64::new(0),
        }
    }
}

/// Two-slot bimorphic inline field-expression PIC for 0-arg and 1-arg integer `VCall` sites.
#[repr(C)]
pub struct JitVCallFieldExprPic {
    pub slots: [JitVCallFieldExprSlot; FIELD_EXPR_PIC_SLOTS],
}

impl Default for JitVCallFieldExprPic {
    fn default() -> Self {
        Self::new()
    }
}

impl JitVCallFieldExprPic {
    pub fn new() -> Self {
        Self {
            slots: core::array::from_fn(|_| JitVCallFieldExprSlot::new()),
        }
    }
}

/// Unified ownership arena for all heap-pinned JIT IC/PIC tables referenced by
/// compiled machine code. Unused (empty) during offline AOT `.o` compilation.
#[derive(Default)]
pub struct IcArena {
    pub vcall_leaf_pics: Vec<VCallLeafPicBox>,
    pub append_ics: Vec<Box<JitAppendIc>>,
    pub type_check_ics: Vec<Box<JitTypeCheckIc>>,
    pub direct_call_ics: Vec<Box<JitDirectCallIc>>,
    pub vcall_direct_ics: Vec<Box<JitVCallDirectIc>>,
    pub vcall_field_expr_pics: Vec<Box<JitVCallFieldExprPic>>,
    pub array_desc_ics: Vec<Box<AtomicPtr<c_void>>>,
}
