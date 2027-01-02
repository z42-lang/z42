use super::*;

/// Maximum back-edges absorbed locally in a CPU register before syncing with
/// `ThreadExecState::safepoint_skip`. Bounded at 64 (~0.4 us in a tight loop) so
/// cross-thread `force_safepoint` pokes are observed well below the 1 ms repoke interval,
/// while `throttle_n == 1` still polls on every single back-edge.
pub(super) const MAX_SAFEPOINT_BATCH: u32 = 64;

pub(super) const BRANCH_YES_BACKEDGE: u8 = 1 << 0;
pub(super) const BRANCH_NO_BACKEDGE: u8 = 1 << 1;

pub(super) const CMP_OP_MASK: u8 = 0x07;
pub(super) const CMP_UNSIGNED: u8 = 1 << 3;
pub(super) const CMP_YES_BACKEDGE: u8 = 1 << 4;
pub(super) const CMP_NO_BACKEDGE: u8 = 1 << 5;
pub(super) const CMP_IMM_SWAPPED: u8 = 1 << 6;
pub(super) const CMP_WRAP_I32: u8 = 1 << 7;

pub(super) const SELECT_MODE_MASK: u8 = 0x30;
pub(super) const SELECT_MODE_IMM: u8 = 0x00;
pub(super) const SELECT_MODE_REG: u8 = 0x10;
pub(super) const SELECT_MODE_ADD: u8 = 0x20;

pub(super) const ADD_FLAG_A_U64: u8 = 1 << 0;
pub(super) const ADD_FLAG_B_U64: u8 = 1 << 1;
pub(super) const ADD_FLAG_IMM_LHS: u8 = 1 << 2;
pub(super) const ADD_FLAG_WRAP_I32: u8 = 1 << 3;

pub(super) const SUB_FLAG_ANY_U64: u8 = 1 << 0;
pub(super) const SUB_FLAG_WRAP_I32: u8 = 1 << 1;

#[inline(always)]
pub(super) const fn encode_cmp_op(op: CmpOp) -> u8 {
    op as u8
}

#[inline(always)]
pub(super) const fn decode_cmp_op(flags: u8) -> CmpOp {
    match flags & CMP_OP_MASK {
        0 => CmpOp::Lt,
        1 => CmpOp::Le,
        2 => CmpOp::Gt,
        3 => CmpOp::Ge,
        4 => CmpOp::Eq,
        _ => CmpOp::Ne,
    }
}

#[inline(always)]
pub(super) const fn flip_cmp_op(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        CmpOp::Eq => CmpOp::Eq,
        CmpOp::Ne => CmpOp::Ne,
    }
}

#[inline(always)]
pub(super) const fn invert_cmp_op(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
    }
}

/// Branchless, jump-table-free `i64` comparison evaluator for `Select*`/`CondAdd*` ops.
/// Keeps `Program::execute` free of inner 6-way switch tables and eliminates branch mispredictions.
#[inline(always)]
pub(super) fn eval_cmp_i64_branchless(op_flags: u8, a: i64, b: i64, unsigned: bool) -> bool {
    let lt = core::hint::select_unpredictable(unsigned, (a as u64) < (b as u64), a < b);
    let eq = a == b;
    // 3-state x 6-op truth table for Lt(0), Le(1), Gt(2), Ge(3), Eq(4), Ne(5):
    //   state 0 (gt: lt=0, eq=0): Gt|Ge|Ne = 0x2c
    //   state 1 (eq: lt=0, eq=1): Le|Ge|Eq = 0x1a
    //   state 2 (lt: lt=1, eq=0): Lt|Le|Ne = 0x23
    const CMP_TABLE: u32 = 0x0023_1a2c;
    let shift = (u32::from(lt) << 4) | (u32::from(eq) << 3) | u32::from(op_flags & CMP_OP_MASK);
    ((CMP_TABLE >> shift) & 1) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum BinKind {
    Div,
    DivU,
    Rem,
    RemU,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    ShrU,
    CmpLt,
    CmpLtU,
    CmpLe,
    CmpLeU,
    CmpGt,
    CmpGtU,
    CmpGe,
    CmpGeU,
    CmpEq,
    CmpEqU,
    CmpNe,
    CmpNeU,
    Rotl32,
    Rotl64,
    Rotr32,
    Rotr64,
    Umulh,
    Smulh,
    BigMulI32,
}

impl BinKind {
    #[inline(always)]
    pub(super) const fn from_cmp(op: CmpOp, unsigned: bool) -> Self {
        match (op, unsigned) {
            (CmpOp::Lt, false) => Self::CmpLt,
            (CmpOp::Lt, true) => Self::CmpLtU,
            (CmpOp::Le, false) => Self::CmpLe,
            (CmpOp::Le, true) => Self::CmpLeU,
            (CmpOp::Gt, false) => Self::CmpGt,
            (CmpOp::Gt, true) => Self::CmpGtU,
            (CmpOp::Ge, false) => Self::CmpGe,
            (CmpOp::Ge, true) => Self::CmpGeU,
            (CmpOp::Eq, false) => Self::CmpEq,
            (CmpOp::Eq, true) => Self::CmpEqU,
            (CmpOp::Ne, false) => Self::CmpNe,
            (CmpOp::Ne, true) => Self::CmpNeU,
        }
    }

    #[inline(always)]
    pub(super) const fn as_cmp(self) -> Option<(CmpOp, bool)> {
        match self {
            Self::CmpLt => Some((CmpOp::Lt, false)),
            Self::CmpLtU => Some((CmpOp::Lt, true)),
            Self::CmpLe => Some((CmpOp::Le, false)),
            Self::CmpLeU => Some((CmpOp::Le, true)),
            Self::CmpGt => Some((CmpOp::Gt, false)),
            Self::CmpGtU => Some((CmpOp::Gt, true)),
            Self::CmpGe => Some((CmpOp::Ge, false)),
            Self::CmpGeU => Some((CmpOp::Ge, true)),
            Self::CmpEq => Some((CmpOp::Eq, false)),
            Self::CmpEqU => Some((CmpOp::Eq, true)),
            Self::CmpNe => Some((CmpOp::Ne, false)),
            Self::CmpNeU => Some((CmpOp::Ne, true)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum FloatBinKind {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum UnaryKind {
    Neg,
    Not,
    BitNot,
    Lzcnt32,
    Lzcnt64,
    Tzcnt32,
    Tzcnt64,
    Popcnt32,
    Popcnt64,
    Bswap8s,
    Bswap8u,
    Bswap16s,
    Bswap16u,
    Bswap32s,
    Bswap32u,
    Bswap64,
}

/// 16-byte fixed-width predecoded interpreter instruction.
#[derive(Clone, Copy, Debug)]
pub(crate) enum BcOp {
    RetVoid,
    RetVal {
        reg: u16,
    },
    Jump {
        target_pc: u32,
    },
    Backedge {
        target_pc: u32,
    },
    Branch {
        flags: u8,
        cond: u16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp + BrCond` whose boolean `dst` has no other readers in the function.
    CmpJumpI64 {
        op_flags: u8,
        a: u16,
        b: u16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp(reg, imm16) + BrCond` whose boolean `dst` has no other readers.
    CmpImmJumpI64 {
        op_flags: u8,
        src: u16,
        imm: i16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp + BrCond` on non-integer operands (`obj == null`, `f64 < f64`, etc.) with dead `dst`.
    CmpJumpAny {
        op_flags: u8,
        a: u16,
        b: u16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp + BrCond` when `dst` remains live past the terminator (`u16` PCs).
    CmpSetJumpI64 {
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
        yes_pc: u16,
        no_pc: u16,
    },
    /// Fused rotated-loop step: `idx = idx + step; if cmp(idx, bound) { yes_pc } else { no_pc }`
    /// with dead bool `dst` and `u16` PCs.
    AddImmCmpJumpI64 {
        op_flags: u8,
        idx: u16,
        step: i16,
        bound: u16,
        yes_pc: u16,
        no_pc: u16,
    },
    ConstI64 {
        dst: u16,
        val: i64,
    },
    ConstF64 {
        dst: u16,
        bits: u64,
    },
    ConstTag {
        tag: u8,
        dst: u16,
        payload: u64,
    },
    Copy {
        dst: u16,
        src: u16,
    },
    AddI64 {
        wrap_i32: bool,
        dst: u16,
        a: u16,
        b: u16,
    },
    SubI64 {
        wrap_i32: bool,
        dst: u16,
        a: u16,
        b: u16,
    },
    MulI64 {
        wrap_i32: bool,
        dst: u16,
        a: u16,
        b: u16,
    },
    AddImm {
        add_flags: u8,
        dst: u16,
        src: u16,
        imm: i32,
    },
    SubImm {
        sub_flags: u8,
        dst: u16,
        src: u16,
        imm: i32,
    },
    AddImmBackedge {
        add_flags: u8,
        dst: u16,
        src: u16,
        imm: i32,
        target_pc: u32,
    },
    SubImmBackedge {
        sub_flags: u8,
        dst: u16,
        src: u16,
        imm: i32,
        target_pc: u32,
    },
    AddBackedge {
        wrap_i32: bool,
        dst: u16,
        a: u16,
        b: u16,
        target_pc: u32,
    },
    /// Signed division by a positive power of two `2^shift` (`1 <= shift < 63`),
    /// preserving truncation toward zero across all `i64` values including `i64::MIN`.
    DivPow2I64 {
        shift: u8,
        wrap_i32: bool,
        dst: u16,
        src: u16,
    },
    BitAndImm {
        wrap_i32: bool,
        dst: u16,
        src: u16,
        imm: i32,
    },
    BinI64 {
        kind: BinKind,
        wrap_i32: bool,
        dst: u16,
        a: u16,
        b: u16,
    },
    CmpAny {
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
    },
    BinF64 {
        kind: FloatBinKind,
        dst: u16,
        a: u16,
        b: u16,
    },
    /// Unified branchless single-pred triangle op (falls through to `pc + 1`):
    /// - `SELECT_MODE_IMM`: `if cmp(a, cmp_imm) { dst = val_imm }`
    /// - `SELECT_MODE_REG`: `if cmp(a, b) { dst = regs[val_imm as u16] }`
    /// - `SELECT_MODE_ADD`: `if cmp(a, cmp_imm) { dst = dst + regs[b] }`
    SelectOpI64 {
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
        cmp_imm: i32,
        val_imm: i32,
    },
    Unary {
        kind: UnaryKind,
        wrap_i32: bool,
        dst: u16,
        src: u16,
    },
    /// Primitive numeric conversion fast path (`I64` -> integer narrowing/pass-through,
    /// `F64` -> `F32`/`F64`); any other source tag or target falls back to `exec_ir_cold`.
    ConvertPrim {
        to_tag: u8,
        dst: u16,
        src: u16,
    },
    ArrayGetI32 {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    /// Fused `tmp = arr[idx]; dst = acc + tmp` on `i32[]` where `tmp` has a single dead use.
    ArrayGetI32AddI64 {
        wrap_i32: bool,
        dst: u16,
        acc: u16,
        arr: u16,
        idx: u16,
    },
    /// Fused `tmp = arr[idx]; if cmp(tmp, other) { yes_pc } else { no_pc }` on `i32[]`.
    ArrayGetI32CmpJump {
        op_flags: u8,
        arr: u16,
        idx: u16,
        other: u16,
        yes_pc: u16,
        no_pc: u16,
    },
    /// Fused `tmp = arr[idx]; if cmp(tmp, imm) { yes_pc } else { no_pc }` on `i32[]`.
    ArrayGetI32CmpImmJump {
        op_flags: u8,
        arr: u16,
        idx: u16,
        imm: i16,
        yes_pc: u16,
        no_pc: u16,
    },
    ArrayGetI64Add {
        wrap_i32: bool,
        dst: u16,
        acc: u16,
        arr: u16,
        idx: u16,
    },
    FieldGetAdd {
        wrap_i32: bool,
        dst: u16,
        acc: u16,
        obj: u16,
        ic_ptr: *const c_void,
    },
    ArrayGetI64 {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArrayGetF64 {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArrayGetRef {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArrayGetGeneric {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArraySetI32 {
        arr: u16,
        idx: u16,
        val: u16,
    },
    ArraySetGeneric {
        arr: u16,
        idx: u16,
        val: u16,
    },
    ArrayLen {
        dst: u16,
        arr: u16,
    },
    BinPrimRead {
        kind: u8,
        dst: u16,
        arr: u16,
        off: u16,
    },
    BinPrimWrite {
        kind: u8,
        arr: u16,
        off: u16,
        val: u16,
    },
    FieldGet {
        is_len_name: u8,
        dst: u16,
        obj: u16,
        ic_ptr: *const c_void,
    },
    FieldSet {
        obj: u16,
        val: u16,
        ic_ptr: *const c_void,
    },
    StaticGet {
        dst: u16,
        abs_insn: u32,
    },
    StaticSet {
        val: u16,
        abs_insn: u32,
    },
    ConstStr {
        dst: u16,
        idx: u32,
    },
    CallRet {
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    },
    Call {
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    },
    VCall {
        dst: u16,
        obj: u16,
        site: u16,
        block: u16,
        ii: u16,
    },
    ObjNew {
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    },
    ExecIr {
        block: u16,
        ii: u16,
        abs_insn: u32,
    },
    Throw {
        reg: u16,
        block: u16,
        linear_offset: u32,
    },
}

const _: () = assert!(core::mem::size_of::<BcOp>() <= 16);

// SAFETY: `BcOp::FieldGet` / `FieldSet` hold immutable Core `FieldIc` pointers from `IrFunction`.
unsafe impl Send for BcOp {}
unsafe impl Sync for BcOp {}

/// Sentinel in `VCallLeafPic::arg` for 0-argument virtual calls (`Speak()`).
pub(super) const VCALL_ARG_NONE: u16 = u16::MAX;
/// Sentinel in `VCallLeafPic::arg` for sites ineligible for the scalar-leaf PIC.
pub(super) const VCALL_ARG_INELIGIBLE: u16 = u16::MAX - 1;

/// Four primary entries and three overflow entries for a seven-way scalar PIC plus pre-validated arg register.
pub(crate) struct VCallLeafPic {
    overflow: [AtomicU64; 3],
    pub(crate) slots: [AtomicU64; VCALL_LEAF_PIC_SLOTS],
    pub(crate) arg: u16,
}

impl VCallLeafPic {
    // Each immutable word contains the entire guard and result. No associated
    // data needs publishing. Contiguous insertion permits an early empty exit.
    #[cfg(test)]
    #[inline(always)]
    pub(super) fn lookup(&self, tid: u32) -> Option<u64> {
        self.lookup_from(self.slots[0].load(Ordering::Relaxed), tid)
    }

    #[inline(always)]
    pub(super) fn lookup_from(&self, first: u64, tid: u32) -> Option<u64> {
        if first == VCALL_LEAF_PIC_EMPTY {
            return None;
        }
        if first as u32 == tid {
            return Some(first);
        }
        for slot in &self.slots[1..] {
            let word = slot.load(Ordering::Relaxed);
            if word == VCALL_LEAF_PIC_EMPTY {
                return None;
            }
            if word as u32 == tid {
                return Some(word);
            }
        }
        self.lookup_overflow(tid)
    }

    #[inline(never)]
    fn lookup_overflow(&self, tid: u32) -> Option<u64> {
        for slot in &self.overflow {
            let word = slot.load(Ordering::Relaxed);
            if word == VCALL_LEAF_PIC_EMPTY {
                return None;
            }
            if word as u32 == tid {
                return Some(word);
            }
        }
        None
    }

    pub(super) fn insert(&self, word: u64) {
        for slot in self.slots.iter().chain(&self.overflow) {
            let current = slot.load(Ordering::Relaxed);
            if current as u32 == word as u32 {
                return;
            }
            if current == VCALL_LEAF_PIC_EMPTY {
                match slot.compare_exchange(current, word, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => return,
                    Err(actual) if actual as u32 == word as u32 => return,
                    Err(_) => continue,
                }
            }
        }
    }

    pub(super) fn new(arg: u16) -> Self {
        Self {
            overflow: [const { AtomicU64::new(VCALL_LEAF_PIC_EMPTY) }; 3],
            slots: [const { AtomicU64::new(VCALL_LEAF_PIC_EMPTY) }; VCALL_LEAF_PIC_SLOTS],
            arg,
        }
    }
}

pub(crate) const CALL_FAST_INELIGIBLE: u16 = u16::MAX;
pub(crate) const CALL_FAST_NONE: u8 = 0;
pub(crate) const CALL_FAST_APPEND: u8 = 1;
pub(crate) const CALL_FAST_INDEX_GET: u8 = 2;
pub(crate) const CALL_FAST_HASH: u8 = 3;
/// High bit of `CallFastSlot::tail_flags`: a trailing integer `Add` was fused into the
/// call site (`BcOp::Call.dst` carries `add_acc`, `CallFastSlot::tail_dst` carries `add_dst`).
pub(crate) const CALL_FAST_HAS_ADD: u8 = 0x80;
/// Bit 6 of `CallFastSlot::tail_flags`: a preceding dead-temp `ArrayGet(arr, idx)` feeding
/// `arg1` was fused into the call site (`CallFastSlot::arg1` carries `arr`,
/// `CallFastSlot::tail_dst` carries `idx`). Mutually exclusive with trailing `Convert`/`Add`.
pub(crate) const CALL_FAST_HAS_ARRAY_ARG: u8 = 0x40;
pub(crate) const CALL_FAST_WRAP_I32: u8 = 0x20;
pub(crate) const CALL_FAST_CONVERT_MASK: u8 = 0x1F;

/// Per-call-site inline fast-path cache for 2-arg `GuardedAppend` (e.g. `List<T>.Add`),
/// `GuardedIndexGet` (e.g. `List<T>.get_Item`), and `GuardedHashLookup` (`HashSet.Contains` /
/// `Dictionary.ContainsKey` / `Dictionary.get_Item`) calls.
/// `mono` stays `MONO_EMPTY` until pure-interpreter `exec_call_bc` proves non-null
/// barrier pointers + a monomorphic hit, eliminating `PreparedPlan`, `IrFunction`,
/// and `Box<...>` pointer chasing inside `BcOp::Call`.
///
/// Kept at 40 bytes so `Program::execute`'s `call_fasts` stride and hot dispatch
/// layout stay unchanged.
pub(crate) struct CallFastSlot {
    pub(crate) mono: AtomicU64,
    pub(crate) ready_ptr: AtomicPtr<AtomicU32>,
    pub(crate) epoch_ptr: AtomicPtr<AtomicU32>,
    pub(crate) amb_ptr: AtomicPtr<AtomicBool>,
    pub(crate) kind: AtomicU8,
    /// Low 6 bits: non-zero `type_tag` when an immediately following `Convert` was fused.
    /// Bit 6 (`CALL_FAST_HAS_ARRAY_ARG`): a preceding `ArrayGet(arr, idx)` feeding `arg1`
    /// was fused (`arg1 = arr`, `tail_dst = idx`).
    /// Bit 7 (`CALL_FAST_HAS_ADD`): a trailing integer `Add` was also fused (with `add_acc`
    /// stored in `BcOp::Call.dst` and `add_dst` in `tail_dst`; the dead intermediate
    /// `call_dst`/`convert_dst` are recovered from `IrInsn` only on slow paths).
    pub(crate) tail_flags: u8,
    pub(crate) recv: u16,
    pub(crate) arg1: u16,
    /// Final destination register for a fused `Convert`/`Add`, or `idx` for `CALL_FAST_HAS_ARRAY_ARG`.
    pub(crate) tail_dst: u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<CallFastSlot>() == 40);

impl CallFastSlot {
    #[inline(always)]
    pub(crate) const fn has_add(&self) -> bool {
        (self.tail_flags & CALL_FAST_HAS_ADD) != 0
    }

    #[inline(always)]
    pub(crate) const fn has_array_arg(&self) -> bool {
        (self.tail_flags & CALL_FAST_HAS_ARRAY_ARG) != 0
    }

    #[inline(always)]
    pub(crate) const fn convert_to_tag(&self) -> u8 {
        self.tail_flags & CALL_FAST_CONVERT_MASK
    }
}

#[inline(never)]
unsafe fn try_call_fast_array_arg(
    layout: &z42_rs::engine::layout::VmLayout,
    cf: &CallFastSlot,
    mono: u64,
    regs: *mut AbiValue,
    dst: u16,
) -> bool {
    let arr = unsafe { *regs.add(usize::from(cf.arg1)) };
    let idx = unsafe { *regs.add(usize::from(cf.tail_dst)) };
    let Some(arg1) = (unsafe { fast_mem::try_inline_array_get(layout, arr, idx) }) else {
        return false;
    };
    let obj = unsafe { *regs.add(usize::from(cf.recv)) };
    match cf.kind.load(Ordering::Relaxed) {
        CALL_FAST_APPEND => {
            if unsafe { GuardedAppend::try_append_mono(layout, mono, obj, arg1) } {
                unsafe {
                    fast_mem::write_reg_raw(regs, dst, value_tag::NULL, 0);
                }
                return true;
            }
        }
        CALL_FAST_INDEX_GET => {
            if let Some(val) = unsafe { GuardedIndexGet::try_get_mono(layout, mono, obj, arg1) } {
                unsafe {
                    fast_mem::write_reg_raw(regs, dst, val.tag, val.payload);
                }
                return true;
            }
        }
        CALL_FAST_HASH => {
            if let Some(val) = unsafe { GuardedHashLookup::try_lookup_mono(layout, mono, obj, arg1) }
            {
                unsafe {
                    fast_mem::write_reg_raw(regs, dst, val.tag, val.payload);
                }
                return true;
            }
        }
        _ => {}
    }
    false
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
core::arch::global_asm!(".section .text.z42_try_call_fast,\"ax\",@progbits\n.p2align 6\n");

#[inline(never)]
#[cfg_attr(
    all(target_os = "linux", target_arch = "x86_64"),
    link_section = ".text.z42_try_call_fast"
)]
pub(super) unsafe fn try_call_fast(
    layout: &z42_rs::engine::layout::VmLayout,
    cf: &CallFastSlot,
    mono: u64,
    regs: *mut AbiValue,
    dst: u16,
) -> bool {
    let ready = unsafe { (*cf.ready_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
    let epoch = unsafe { (*cf.epoch_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
    if ready == 0
        || ready != epoch
        || unsafe { (*cf.amb_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) }
    {
        return false;
    }
    let flags = cf.tail_flags;
    if flags == CALL_FAST_HAS_ARRAY_ARG {
        return unsafe { try_call_fast_array_arg(layout, cf, mono, regs, dst) };
    }
    let kind = cf.kind.load(Ordering::Relaxed);
    let obj = unsafe { *regs.add(usize::from(cf.recv)) };
    let arg1 = unsafe { *regs.add(usize::from(cf.arg1)) };
    match kind {
        CALL_FAST_APPEND => {
            if flags != 0 {
                return false;
            }
            if unsafe { GuardedAppend::try_append_mono(layout, mono, obj, arg1) } {
                unsafe {
                    fast_mem::write_reg_raw(regs, dst, value_tag::NULL, 0);
                }
                return true;
            }
        }
        CALL_FAST_INDEX_GET | CALL_FAST_HASH => {
            let hit = if kind == CALL_FAST_INDEX_GET {
                unsafe { GuardedIndexGet::try_get_mono(layout, mono, obj, arg1) }
            } else {
                unsafe { GuardedHashLookup::try_lookup_mono(layout, mono, obj, arg1) }
            };
            if let Some(val) = hit {
                if flags == 0 {
                    unsafe {
                        fast_mem::write_reg_raw(regs, dst, val.tag, val.payload);
                    }
                    return true;
                }
                if (flags & CALL_FAST_HAS_ADD) != 0 {
                    if val.tag == value_tag::I64
                        && unsafe { fast_mem::reg_tag(regs, dst) } == value_tag::I64
                    {
                        let raw = val.payload as i64;
                        let rhs = if (flags & CALL_FAST_CONVERT_MASK) == type_tag::I32 {
                            i64::from(raw as i32)
                        } else {
                            raw
                        };
                        let sum = (unsafe { fast_mem::reg_payload(regs, dst) } as i64)
                            .wrapping_add(rhs);
                        let sum = wrap_int((flags & CALL_FAST_WRAP_I32) != 0, sum);
                        unsafe { fast_mem::write_reg_i64(regs, cf.tail_dst, sum) };
                        return true;
                    }
                    return false;
                }
                let Some((tag, payload)) = convert_prim_fast(val, flags) else {
                    return false;
                };
                unsafe {
                    fast_mem::write_reg_raw(regs, cf.tail_dst, tag, payload);
                }
                return true;
            }
        }
        _ => {}
    }
    false
}

#[inline(always)]
pub(super) fn is_fast_convert_prim_tag(to_tag: u8) -> bool {
    matches!(
        to_tag,
        type_tag::I8
            | type_tag::I16
            | type_tag::I32
            | type_tag::I64
            | type_tag::U8
            | type_tag::U16
            | type_tag::U32
            | type_tag::U64
            | type_tag::F32
            | type_tag::F64
            | type_tag::CHAR
    )
}

#[cold]
#[inline(never)]
pub(super) fn convert_prim_rare(val: AbiValue, to_tag: u8) -> Option<(u8, u64)> {
    if val.tag == value_tag::I64 {
        let x = val.payload as i64;
        let out = match to_tag {
            type_tag::I8 => i64::from(x as i8),
            type_tag::I16 => i64::from(x as i16),
            type_tag::U8 => i64::from(x as u8),
            type_tag::U16 => i64::from(x as u16),
            type_tag::U32 => i64::from(x as u32),
            type_tag::U64 => x,
            _ => return None,
        };
        return Some((value_tag::I64, out as u64));
    }
    if val.tag == value_tag::F64 && to_tag == type_tag::F32 {
        return Some((value_tag::F64, val.payload));
    }
    if val.tag == value_tag::CHAR
        && to_tag == type_tag::CHAR
        && char::from_u32(val.payload as u32).is_some()
    {
        return Some((value_tag::CHAR, val.payload));
    }
    None
}

#[inline(always)]
pub(super) fn convert_prim_fast(val: AbiValue, to_tag: u8) -> Option<(u8, u64)> {
    if val.tag == value_tag::I64 {
        if to_tag == type_tag::I32 {
            return Some((value_tag::I64, i64::from(val.payload as i32) as u64));
        }
        if to_tag == type_tag::I64 {
            return Some((value_tag::I64, val.payload));
        }
    } else if val.tag == value_tag::F64 && to_tag == type_tag::F64 {
        return Some((value_tag::F64, val.payload));
    }
    convert_prim_rare(val, to_tag)
}

/// Sentinel stored in [`ObjNewFastSlot::plan`] for a warmed 0-arg ctorless site.
pub(crate) const OBJ_NEW_CTORLESS_SENTINEL: *mut PreparedPlan = 1 as *mut PreparedPlan;

/// Per-`IrAuxSite::ObjNew` inline fast-allocation + constructor-plan slot.
/// Safe to cache raw pointers because `PreparedPlan` is heap-pinned for the engine lifetime
/// and `ObjNewSite` / `CctorRegistry` outlive compiled bytecode plans.
pub(crate) struct ObjNewFastSlot {
    pub(crate) mono_store: AtomicU64,
    pub(crate) plan: AtomicPtr<PreparedPlan>,
    pub(crate) ready_ptr: AtomicPtr<AtomicU32>,
    pub(crate) epoch_ptr: AtomicPtr<AtomicU32>,
    pub(crate) site_ptr: *const c_void,
    pub(crate) args: z42_rs::engine::ir::AbiU32Span,
}

unsafe impl Send for ObjNewFastSlot {}
unsafe impl Sync for ObjNewFastSlot {}

impl ObjNewFastSlot {
    pub(crate) fn empty() -> Self {
        Self {
            mono_store: AtomicU64::new(MONO_EMPTY),
            plan: AtomicPtr::new(core::ptr::null_mut()),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            site_ptr: core::ptr::null(),
            args: z42_rs::engine::ir::AbiU32Span::EMPTY,
        }
    }

    pub(crate) fn new(site_ptr: *const c_void, args: z42_rs::engine::ir::AbiU32Span) -> Self {
        Self {
            mono_store: AtomicU64::new(MONO_EMPTY),
            plan: AtomicPtr::new(core::ptr::null_mut()),
            ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
            epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
            site_ptr,
            args,
        }
    }
}

/// Whole-function predecoded flat bytecode plan.
pub(crate) struct Program {
    /// Strictly monotonic mapping `block_idx -> start_pc` into `code`.
    pub(crate) starts: Box<[u32]>,
    pub(crate) code: Box<[BcOp]>,
    /// Cold `(block_idx, instr_idx)` lookup parallel to `code` (never read on hot paths).
    pub(crate) locs: Box<[(u16, u16)]>,
    /// Per-call-site cached callee plan (`null` until first resolved hit).
    /// Safe because `PreparedPlan` pointers are heap-pinned for the engine lifetime.
    pub(crate) call_plans: Box<[AtomicPtr<PreparedPlan>]>,
    /// Indexed by IR site through the last eligible scalar leaf PIC, or empty.
    pub(crate) vcall_leaf_pics: Box<[VCallLeafPic]>,
    /// Per-call-site inline `GuardedAppend` / `GuardedIndexGet` / `GuardedHashLookup` slot.
    pub(crate) call_fasts: Box<[CallFastSlot]>,
    /// Indexed by auxiliary site through the last cacheable `ObjNew`, or empty.
    pub(crate) obj_new_fasts: Box<[ObjNewFastSlot]>,
    /// Predecoded per-call-site metadata for `self_rec` (empty when `!self_rec_ok`).
    pub(crate) self_rec_sites: Box<[super::self_rec_meta::SelfSiteStatic]>,
    /// Bitmask of `param_count..min_regs` registers that must be cleared to `NULL` when
    /// re-entering an already-initialized `self_rec` depth slot (registers that may ever hold
    /// a GC reference or be read before written).
    pub(crate) self_rec_null_mask: u32,
    /// Minimum register file length guaranteed to cover every operand in `code`.
    pub(crate) min_regs: u16,
    /// True when the function is eligible for the zero-recursion self-call fast loop.
    pub(crate) self_rec_ok: bool,
    /// Set once a `Call` site in this program resolves to `self` (`target_plan == env.plan`).
    pub(crate) has_self_call: AtomicBool,
}
