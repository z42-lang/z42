use super::*;
use z42_rs::engine::ir::{AbiStr, AbiU32Span, IrException, IR_METHOD_FLAG_SRET};

#[test]
fn promotes_int_and_f64_across_async_suspend_await_task_and_typed_copy() {
    let rt = [
        IrType::I64,     // r0: promoted loop counter
        IrType::I64,     // r1: promoted copy target
        IrType::F64,     // r2: promoted float accumulator
        IrType::F64,     // r3: promoted float copy target
        IrType::Unknown, // r4: __async_suspend arg
        IrType::Unknown, // r5: __async_suspend dst
        IrType::I64,     // r6: disqualified (builtin arg)
    ];
    let suspend_args = [4u32];
    let await_args = [6u32];
    let aux_sites = [
        IrAuxSite::Builtin {
            name: AbiStr::from_str("__async_suspend"),
            args: AbiU32Span {
                ptr: suspend_args.as_ptr(),
                len: suspend_args.len(),
            },
            builtin_id: u32::MAX,
        },
        IrAuxSite::Builtin {
            name: AbiStr::from_str("__await_task"),
            args: AbiU32Span {
                ptr: await_args.as_ptr(),
                len: await_args.len(),
            },
            builtin_id: u32::MAX,
        },
    ];
    let insns = [
        IrInsn::ConstI64 { dst: 0, val: 1 },
        IrInsn::Copy { dst: 1, src: 0 },
        IrInsn::Add { dst: 0, a: 0, b: 1 },
        IrInsn::ConstF64 { dst: 2, val: 1.5 },
        IrInsn::Copy { dst: 3, src: 2 },
        IrInsn::Builtin { dst: 5, site: 0 },
        IrInsn::Builtin { dst: 5, site: 1 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 0 },
    }];
    let ok = compute_promotable_regs(&rt, 6, 0, &blocks, &insns, &[], true);
    assert!(ok[0], "int counter should be promoted");
    assert!(ok[1], "int Copy target should be promoted");
    assert!(ok[2], "f64 accumulator should be promoted");
    assert!(ok[3], "f64 Copy target should be promoted");
    assert!(!ok[4], "Unknown suspend arg cannot be promoted");
    assert!(!ok[5], "Unknown suspend dst cannot be promoted");
    assert!(ok[6], "typed I64 builtin arg stays promoted via on-demand spill");
    assert!(instr_uses_int_cache(&rt, &insns[0]));
    assert!(instr_uses_int_cache(&rt, &insns[1]));
    assert!(!instr_uses_int_cache(&rt, &insns[4]));
    let _ = aux_sites;
}

#[test]
fn promotes_typed_int_div_and_rem_operands_and_destinations() {
    let rt = [
        IrType::I32,     // r0: dividend
        IrType::I32,     // r1: divisor
        IrType::I32,     // r2: quotient
        IrType::I32,     // r3: remainder
        IrType::Unknown, // r4: untyped div operand
        IrType::Unknown, // r5: untyped div dst
    ];
    let insns = [
        IrInsn::Div { dst: 2, a: 0, b: 1 },
        IrInsn::Rem { dst: 3, a: 0, b: 1 },
        IrInsn::Div { dst: 5, a: 4, b: 4 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ok = compute_promotable_regs(&rt, 5, 2, &blocks, &insns, &[], true);
    assert!(ok[0] && ok[1] && ok[2] && ok[3]);
    assert!(!ok[4] && !ok[5]);
    assert!(instr_uses_int_cache(&rt, &insns[0]));
    assert!(instr_uses_int_cache(&rt, &insns[1]));
    assert!(!instr_uses_int_cache(&rt, &insns[2]));
}

#[test]
fn promotes_typed_array_len_and_scalar_field_get_destinations() {
    let rt = [
        IrType::Ref, // r0: array / object receiver
        IrType::I32, // r1: ArrayLen int dst -> promoted
        IrType::I64, // r2: FieldGet int dst -> promoted
        IrType::F64, // r3: FieldGet f64 dst -> promoted
        IrType::Ref, // r4: FieldGet ref dst -> not promoted
        IrType::I64, // r5: integer receiver misused in FieldGet -> disqualified
        IrType::I32, // r6: a mismatched field can return an I64 payload
        IrType::I32, // r7: the arithmetic result is still narrow
    ];
    let insns = [
        IrInsn::ArrayLen { dst: 1, arr: 0 },
        IrInsn::FieldGet {
            dst: 2,
            obj: 0,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::FieldGet {
            dst: 3,
            obj: 0,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::FieldGet {
            dst: 4,
            obj: 5,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::FieldGet {
            dst: 6,
            obj: 0,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::Add { dst: 7, a: 6, b: 1 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ok = compute_promotable_regs(&rt, 7, 1, &blocks, &insns, &[], true);
    assert!(!ok[0], "Ref receiver cannot be promoted");
    assert!(ok[1], "typed integer ArrayLen dst should be promoted");
    assert!(ok[2], "typed integer FieldGet dst should be promoted");
    assert!(ok[3], "typed F64 FieldGet dst should be promoted");
    assert!(!ok[4], "reference FieldGet dst must stay in frame.regs");
    assert!(!ok[5], "FieldGet receiver must be disqualified");
    assert!(!ok[6], "FieldGet must preserve the helper's full payload");
    assert!(ok[7], "I32 arithmetic still wraps at the definition");
}

#[test]
fn non_infectious_promotion_keeps_scalars_promoted_across_calls_sets_tostr_and_converts() {
    let rt = [
        IrType::I32,     // r0: local loop counter passed to Call, FieldSet, StaticSet, ToStr, Convert(i->f)
        IrType::F64,     // r1: local float converted from r0 and converted back to int
        IrType::I64,     // r2: Call/VCall scalar return dst
        IrType::I32,     // r3: address-taken slot -> disqualified
        IrType::Ref,     // r4: object receiver
        IrType::Str,     // r5: ToStr dst
        IrType::I32,     // r6: catch_reg -> disqualified
    ];
    let insns = [
        IrInsn::Call { dst: 2, site: 0 },
        IrInsn::VCall { dst: 2, obj: 4, site: 0 },
        IrInsn::FieldSet {
            obj: 4,
            val: 0,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::StaticSet {
            val: 0,
            site: 0,
            cell_ptr: core::ptr::null(),
            epoch_ptr: core::ptr::null(),
        },
        IrInsn::ToStr { dst: 5, src: 0 },
        IrInsn::Convert { dst: 1, src: 0, to_tag: 0x0B },
        IrInsn::Convert { dst: 0, src: 1, to_tag: 0x04 },
        IrInsn::LoadLocalAddr { dst: 4, slot: 3 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 0 },
    }];
    let exceptions = [IrException {
        try_start_block: 0,
        try_end_block: 1,
        catch_block: 0,
        catch_reg: 6,
        catch_type: AbiStr::from_str(""),
        catch_key_ptr: core::ptr::null(),
    }];
    let ok = compute_promotable_regs(&rt, 6, 0, &blocks, &insns, &exceptions, true);
    assert!(ok[0], "local scalar read by Call/FieldSet/StaticSet/ToStr/Convert stays promoted");
    assert!(ok[1], "f64 produced and consumed by Convert stays promoted");
    assert!(!ok[2], "Call/VCall dst stays memory-backed to preserve dynamic return tags");
    assert!(!ok[3], "address-taken slot must be disqualified");
    assert!(!ok[6], "catch register must be disqualified");
}

#[test]
fn untyped_cmp_disqualifies_param_but_keeps_local_promoted() {
    // Mirrors `Std.Int32.Equals(int other)`: `this` (r0) is Unknown, `other` (r1) is an I32
    // parameter that may arrive as `Value::BoxedStruct` via boxed-primitive VCall, while `r3`
    // is a local I32 guaranteed to carry `TAG_I64`.
    let rt = [
        IrType::Unknown, // r0: this (param)
        IrType::I32,     // r1: other (param) -> disqualified by untyped Eq
        IrType::Bool,    // r2: cmp result
        IrType::I32,     // r3: local I32 -> stays promoted across untyped Eq
        IrType::F64,     // r4: local F64 written by ConstI32 -> disqualified
    ];
    let insns = [
        IrInsn::Eq { dst: 2, a: 0, b: 1 },
        IrInsn::ConstI32 { dst: 3, val: 7 },
        IrInsn::Eq { dst: 2, a: 0, b: 3 },
        IrInsn::ConstI32 { dst: 4, val: 1 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ok = compute_promotable_regs(&rt, 4, 2, &blocks, &insns, &[], true);
    assert!(!ok[1], "parameter read by untyped Eq must keep its runtime Value tag");
    assert!(ok[3], "local scalar read by untyped Eq stays promoted");
    assert!(!ok[4], "ConstI32 writing to an F64 slot must disqualify dst");
}

#[test]
fn promotes_scalar_field_set_values_and_disqualifies_receiver() {
    let rt = [
        IrType::Ref, // r0: object receiver
        IrType::I32, // r1: FieldSet i32 val -> promoted
        IrType::F64, // r2: FieldSet f64 val -> promoted
        IrType::Ref, // r3: FieldSet ref val -> not promoted
        IrType::I64, // r4: integer reg misused as FieldSet receiver -> disqualified
    ];
    let insns = [
        IrInsn::FieldSet {
            obj: 0,
            val: 1,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::FieldSet {
            obj: 0,
            val: 2,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
        IrInsn::FieldSet {
            obj: 4,
            val: 3,
            ic_ptr: core::ptr::null(),
            name_idx: 0,
        },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let ok = compute_promotable_regs(&rt, 4, 1, &blocks, &insns, &[], true);
    assert!(!ok[0], "receiver stays in frame.regs");
    assert!(ok[1], "FieldSet integer val should be promoted");
    assert!(ok[2], "FieldSet F64 val should be promoted");
    assert!(!ok[3], "FieldSet ref val stays in frame.regs");
    assert!(!ok[4], "FieldSet receiver must be disqualified");
}

#[test]
fn bool_mem_needed_elides_dead_cmp_tails_and_preserves_live_bools() {
    let rt = [
        IrType::I64,  // r0: a
        IrType::I64,  // r1: b
        IrType::Bool, // r2: dead cmp temp reused in blocks 0 & 1
        IrType::Bool, // r3: live cmp result returned in block 2
        IrType::Bool, // r4: non-cmp ConstBool feeding BrCond in block 2
    ];
    let insns = [
        // block 0: Lt %2, %0, %1; BrCond %2 -> 1, 2
        IrInsn::Lt { dst: 2, a: 0, b: 1 },
        // block 1: Gt %2, %0, %1; BrCond %2 -> 2, 3
        IrInsn::Gt { dst: 2, a: 0, b: 1 },
        // block 2: Eq %3, %0, %1; BrCond %3 -> 3, 3
        IrInsn::Eq { dst: 3, a: 0, b: 1 },
        // block 3: ConstBool %4, 1; BrCond %4 -> 4, 4
        IrInsn::ConstBool { dst: 4, val: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 3,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 4,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 3 },
        },
    ];
    let need = compute_bool_mem_needed(&rt, 4, &blocks, &insns, &[], &[], &[], &[], false);
    assert!(!need[2], "dead bool temp only read by tail BrConds needs no memory store");
    assert!(need[3], "live bool returned in block 4 must be stored to frame.regs");
    assert!(need[4], "ConstBool BrCond without forwardable Cmp tail must read frame.regs");
}

#[test]
fn dominating_int_consts_enforce_single_def_dominance_and_param_exclusion() {
    let rt = [
        IrType::I64,  // r0: param 0
        IrType::I64,  // r1: sret slot
        IrType::I64,  // r2: dominating preheader const 2
        IrType::I64,  // r3: non-dominating branch const 4
        IrType::I64,  // r4: multi-def local
        IrType::I64,  // r5: catch reg
        IrType::Bool, // r6: branch cond
    ];
    let insns = [
        // block 0 (entry/preheader):
        IrInsn::ConstI32 { dst: 0, val: 8 },  // overwrites param r0 -> must not count
        IrInsn::ConstI32 { dst: 1, val: 16 }, // overwrites sret r1 -> must not count
        IrInsn::ConstI32 { dst: 2, val: 2 },  // single-def dominating local
        IrInsn::ConstI32 { dst: 4, val: 4 },  // first def of r4
        IrInsn::ConstI32 { dst: 5, val: 32 }, // also catch_reg -> must not count
        IrInsn::Lt { dst: 6, a: 0, b: 2 },
        // block 1 (true arm only — does NOT dominate block 2):
        IrInsn::ConstI32 { dst: 3, val: 4 },
        // block 2 (merge / loop body):
        IrInsn::ConstI32 { dst: 4, val: 8 }, // second def of r4
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 6,
            terminator: IrTerm::BrCond {
                cond: 6,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 1,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 1,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let exceptions = [IrException {
        try_start_block: 0,
        try_end_block: 1,
        catch_block: 2,
        catch_reg: 5,
        catch_type: AbiStr::EMPTY,
        catch_key_ptr: core::ptr::null(),
    }];
    let dom = DominatingIntConsts::compute(
        &rt,
        6,
        1,
        IR_METHOD_FLAG_SRET,
        &blocks,
        &insns,
        &exceptions,
    );
    assert_eq!(dom.lookup(0, 2, 0), None, "param reg must be excluded");
    assert_eq!(dom.lookup(1, 2, 0), None, "sret slot must be excluded");
    assert_eq!(dom.lookup(2, 0, 2), None, "must not see const at or before its own def");
    assert_eq!(dom.lookup(2, 0, 5), Some(2), "intra-block after def");
    assert_eq!(dom.lookup(2, 2, 0), Some(2), "dominating preheader const visible in merge");
    assert_eq!(dom.lookup(3, 1, 1), Some(4), "visible after def in block 1");
    assert_eq!(dom.lookup(3, 2, 0), None, "block 1 does not dominate block 2");
    assert_eq!(dom.lookup(4, 2, 0), None, "multi-def reg must be excluded");
    assert_eq!(dom.lookup(5, 2, 0), None, "catch_reg must be excluded");
}

#[test]
fn dominating_int_consts_exclude_load_local_addr_slots() {
    let rt = [
        IrType::I64, // r0: single-def const, then LoadLocalAddr taken later
        IrType::I64, // r1: LoadLocalAddr taken before ConstI32
        IrType::I64, // r2: unaddressed single-def const
        IrType::Ref, // r3: address temp
    ];
    let insns = [
        IrInsn::ConstI32 { dst: 0, val: 7 },
        IrInsn::LoadLocalAddr { dst: 3, slot: 1 },
        IrInsn::ConstI32 { dst: 1, val: 9 },
        IrInsn::ConstI32 { dst: 2, val: 11 },
        IrInsn::LoadLocalAddr { dst: 3, slot: 0 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 5,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let dom = DominatingIntConsts::compute(&rt, 3, 0, 0, &blocks, &insns, &[]);
    assert_eq!(dom.lookup(0, 1, 0), None, "slot addressed after ConstI32 must be excluded");
    assert_eq!(dom.lookup(1, 1, 0), None, "slot addressed before ConstI32 must be excluded");
    assert_eq!(dom.lookup(2, 1, 0), Some(11), "unaddressed single-def const remains valid");
}

#[test]
fn struct_copy_marks_dst_as_read() {
    let insns = [
        IrInsn::StructCopy { dst: 0, src: 1, size: 8 },
        IrInsn::StructCopyDynamic { dst: 2, src: 3 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVoid,
    }];
    let reads = compute_reg_reads(4, 0, &blocks, &insns, &[], &[], &[]);
    assert!(reads[0], "StructCopy must mark dst as read");
    assert!(reads[1], "StructCopy must mark src as read");
    assert!(reads[2], "StructCopyDynamic must mark dst as read");
    assert!(reads[3], "StructCopyDynamic must mark src as read");
    assert!(!reads[4], "unused register must remain unread");
}

#[test]
fn written_param_slot_is_marked_read_for_ref_writeback() {
    let insns = [
        IrInsn::ConstI64 { dst: 1, val: 42 },
        IrInsn::ConstI64 { dst: 2, val: 99 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVoid,
    }];
    let reads = compute_reg_reads(2, 2, &blocks, &insns, &[], &[], &[]);
    let (_, uses) = compute_reg_counts(2, 2, &blocks, &insns, &[], &[], &[], &[]);
    assert!(!reads[0], "unwritten, unread param stays unread");
    assert!(reads[1], "mutated param slot must be treated as live-out for ref writeback");
    assert_eq!(uses[1], 1);
    assert!(!reads[2], "unreferenced local remains dead");
}



#[test]
fn vcall_bool_forwarding_requires_gate_monomorphic_ic_and_integer_arg() {
    use z42_rs::engine::ir::{AbiOpaqueSpan, IrStrIntrinsic};
    let rt = [IrType::Unknown, IrType::I64, IrType::Bool, IrType::Ref];
    let int_arg = [1u32];
    let ref_arg = [3u32];
    let ic_cell = 0u64;
    let site = |args: &[u32], ic: bool| IrVCallSite {
        method: AbiStr::from_str("Equals"),
        args: AbiU32Span { ptr: args.as_ptr(), len: args.len() },
        mta: AbiOpaqueSpan::EMPTY,
        ic_ptr: if ic { (&ic_cell as *const u64).cast() } else { core::ptr::null() },
        field_reader_entry_ptr: core::ptr::null(),
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        _pad: [0; 2],
    };
    let sites = [site(&int_arg, true), site(&int_arg, false), site(&ref_arg, true)];
    let vcall = |s: u32| IrInsn::VCall { dst: 2, obj: 0, site: s };

    assert_eq!(is_forwardable_cmp(&rt, &vcall(0), &sites, &[], true), Some(2));
    assert_eq!(is_forwardable_cmp(&rt, &vcall(0), &sites, &[], false), None);
    assert_eq!(is_forwardable_cmp(&rt, &vcall(1), &sites, &[], true), None, "no IC");
    assert_eq!(is_forwardable_cmp(&rt, &vcall(2), &sites, &[], true), None, "Ref arg");

    let insns = [vcall(0)];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond { cond: 2, true_target: 1, false_target: 1 },
        },
        IrBlock { insns_start: 1, insns_len: 0, terminator: IrTerm::RetVoid },
    ];
    let need_on = compute_bool_mem_needed(&rt, 3, &blocks, &insns, &[], &[], &sites, &[], true);
    let need_off = compute_bool_mem_needed(&rt, 3, &blocks, &insns, &[], &[], &sites, &[], false);
    assert!(!need_on[2], "gated VCall bool only read by tail BrCond needs no store");
    assert!(need_off[2], "ungated VCall bool must still be materialized");
}

#[test]
fn local_null_and_gc_masks_distinguish_dead_def_prim_temp_and_gc_live_slots() {
    use z42_rs::engine::ir::{AbiOpaqueSpan, IrCallSite, IrDirectFieldReader, IrStrIntrinsic};
    // r0: param (Ref)
    // r1: dead-def Ref (Call result never read) -> omit both
    // r2: definitely-assigned Char across both arms of diamond -> omit both
    // r3: conditionally-assigned I32 (only one arm) -> in null_mask, NOT in gc_local_mask
    // r4: single-block Ref temp used only by ArrayLen (no GC between def & use) -> omit both
    // r5: single-block Ref temp live across a Call -> in BOTH null_mask and gc_local_mask
    // r6: address-taken I32 -> in BOTH null_mask and gc_local_mask
    // r7: catch_reg Ref -> in BOTH null_mask and gc_local_mask
    // r8: I32 defined mid-try and read in catch -> in null_mask, NOT in gc_local_mask
    // r9: Bool cond for diamond branch (fusable or read)
    // r10: I32 sink for reads
    let rt = [
        IrType::Ref,  // r0 param
        IrType::Ref,  // r1 dead-def
        IrType::Char, // r2 def-assigned prim
        IrType::I32,  // r3 cond-assigned prim
        IrType::Ref,  // r4 single-block non-GC-live Ref temp
        IrType::Ref,  // r5 single-block GC-live Ref temp
        IrType::I32,  // r6 addr-taken
        IrType::Ref,  // r7 catch_reg
        IrType::I32,  // r8 try-body def read in catch
        IrType::Bool, // r9 cond
        IrType::I32,  // r10 sink
    ];
    let call_args = [0u32];
    let call_sites = [IrCallSite {
        func: AbiStr::from_str("f"),
        args: AbiU32Span { ptr: call_args.as_ptr(), len: 1 },
        mta: AbiOpaqueSpan::EMPTY,
        token_ptr: core::ptr::null(),
        direct_reader: IrDirectFieldReader::NONE,
        method_id: 0,
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        guarded_exclude: 0,
        _pad: [0; 5],
    }];
    // b0 (try): r1=Call, r4=FieldGet(r0), r10=ArrayLen(r4), r5=FieldGet(r0), r1=Call(r0),
    //           r10=ArrayLen(r5), r8=ConstI32(1), r9=ConstBool(true), BrCond r9 -> b1, b2
    // b1: r2=ConstChar('a'), r3=ConstI32(1), Br b3
    // b2: r2=ConstChar('b'), Br b3
    // b3: r10=LoadLocalAddr(r6), r10=Add(r3, r10), r10=Copy(r2), RetVal r10
    // b4 (catch r7): r10=Add(r8, r8), RetVal r7
    let insns = [
        // b0: 0..8
        IrInsn::Call { dst: 1, site: 0 },
        IrInsn::FieldGet { dst: 4, obj: 0, ic_ptr: core::ptr::null(), name_idx: 0 },
        IrInsn::ArrayLen { dst: 10, arr: 4 },
        IrInsn::FieldGet { dst: 5, obj: 0, ic_ptr: core::ptr::null(), name_idx: 0 },
        IrInsn::Call { dst: 1, site: 0 },
        IrInsn::ArrayLen { dst: 10, arr: 5 },
        IrInsn::ConstI32 { dst: 8, val: 1 },
        IrInsn::ConstBool { dst: 9, val: 1 },
        // b1: 8..10
        IrInsn::ConstChar { dst: 2, val: b'a' as u32 },
        IrInsn::ConstI32 { dst: 3, val: 1 },
        // b2: 10..11
        IrInsn::ConstChar { dst: 2, val: b'b' as u32 },
        // b3: 11..14
        IrInsn::LoadLocalAddr { dst: 10, slot: 6 },
        IrInsn::Add { dst: 10, a: 3, b: 10 },
        IrInsn::Copy { dst: 10, src: 2 },
        // b4: 14..15
        IrInsn::Add { dst: 10, a: 8, b: 8 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 8, terminator: IrTerm::BrCond { cond: 9, true_target: 1, false_target: 2 } },
        IrBlock { insns_start: 8, insns_len: 2, terminator: IrTerm::Br { target: 3 } },
        IrBlock { insns_start: 10, insns_len: 1, terminator: IrTerm::Br { target: 3 } },
        IrBlock { insns_start: 11, insns_len: 3, terminator: IrTerm::RetVal { reg: 10 } },
        IrBlock { insns_start: 14, insns_len: 1, terminator: IrTerm::RetVal { reg: 7 } },
    ];
    let exceptions = [IrException {
        try_start_block: 0,
        try_end_block: 1,
        catch_block: 4,
        catch_reg: 7,
        catch_type: AbiStr::EMPTY,
        catch_key_ptr: core::ptr::null(),
    }];
    let promoted = vec![false; rt.len()];
    let bool_mem_needed = vec![true; rt.len()];
    let reg_reads = compute_reg_reads(10, 1, &blocks, &insns, &call_sites, &[], &[]);

    let (null_mask, gc_mask) = compute_local_null_and_gc_masks(
        &rt,
        1,
        rt.len(),
        &promoted,
        &bool_mem_needed,
        &reg_reads,
        &blocks,
        &insns,
        &exceptions,
        &call_sites,
        &[],
        &[],
    );
    assert_eq!(gc_mask & !null_mask, 0, "gc_local_mask must be a subset of null_mask");

    let has = |m: u128, r: usize| (m & (1u128 << r)) != 0;
    assert!(!has(null_mask, 1) && !has(gc_mask, 1), "r1 dead-def omitted from both");
    assert!(!has(null_mask, 2) && !has(gc_mask, 2), "r2 def-assigned Char omitted from both");
    assert!(has(null_mask, 3) && !has(gc_mask, 3), "r3 cond-assigned I32 nulled only, not GC root");
    assert!(has(null_mask, 4) && has(gc_mask, 4), "r4 FieldGet Ref slot stays rooted");
    assert!(has(null_mask, 5) && has(gc_mask, 5), "r5 Ref temp live across Call kept in both");
    assert!(has(null_mask, 6) && has(gc_mask, 6), "r6 addr-taken local kept in both");
    assert!(has(null_mask, 7) && has(gc_mask, 7), "r7 catch_reg kept in both");
    assert!(has(null_mask, 8) && !has(gc_mask, 8), "r8 try-def read in catch nulled only");
    assert!(!has(null_mask, 9) && !has(gc_mask, 9), "r9 def-assigned Bool omitted from both");
}

#[test]
fn str_ref_and_char_cmp_tails_forward_to_brcond() {
    let rt = [
        IrType::Str,
        IrType::Str,
        IrType::Ref,
        IrType::Char,
        IrType::Char,
        IrType::Bool,
        IrType::Bool,
        IrType::Bool,
        IrType::Unknown,
    ];
    let insns = [
        IrInsn::Eq { dst: 5, a: 0, b: 1 },
        IrInsn::Ne { dst: 6, a: 2, b: 2 },
        IrInsn::Lt { dst: 7, a: 3, b: 4 },
        IrInsn::Eq { dst: 8, a: 0, b: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 6,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 7,
                true_target: 3,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 8,
                true_target: 3,
                false_target: 3,
            },
        },
    ];
    let need = compute_bool_mem_needed(&rt, 9, &blocks, &insns, &[], &[], &[], &[], false);
    assert!(!need[5], "Str Eq -> BrCond should forward without memory store");
    assert!(!need[6], "Ref Ne -> BrCond should forward without memory store");
    assert!(!need[7], "Char Lt -> BrCond should forward without memory store");
    assert!(need[8], "Unknown-typed dst must keep memory store");
}
