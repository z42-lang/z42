use super::*;

#[test]
fn jcc_phase_returns_zero_without_loops() {
    let bytes = vec![0x90u8; 64];
    let starts = [0u32, 32];
    let edges = [(0u32, 32)];
    assert_eq!(choose_x86_jcc_phase(&bytes, &starts, &edges, 1), 0);
}

#[test]
fn jcc_phase_ignores_cold_block_return_jumps() {
    // Sunk cold block at offset 40 entered from offset 0 (`0 -> 40 -> 20`) is NOT a loop,
    // even though `40 -> 20` has `to < from`.
    let mut bytes = vec![0x90u8; 64];
    bytes[59..64].copy_from_slice(&[0xe9, 0x00, 0x00, 0x00, 0x00]);
    let starts = [0u32, 20, 40];
    let edges = [(0u32, 20), (0, 40), (40, 20)];
    assert_eq!(choose_x86_jcc_phase(&bytes, &starts, &edges, 1), 0);
}

#[test]
fn jcc_phase_ignores_collapsed_block_fake_self_edges() {
    // Cranelift's `bb_edges` can contain `(x, x)` when an empty block collapses onto `x`.
    // Without a real negative-displacement branch instruction, no shift should occur.
    let mut bytes = vec![0x90u8; 48];
    bytes[26..29].copy_from_slice(&[0x48, 0x3b, 0xc1]);
    bytes[29..35].copy_from_slice(&[0x0f, 0x8c, 0x00, 0x00, 0x00, 0x00]); // rel32 == 0 (forward)
    let starts = [0u32, 35];
    let edges = [(0u32, 0), (0, 35)];
    assert_eq!(choose_x86_jcc_phase(&bytes, &starts, &edges, 1), 0);
}

#[test]
fn jcc_phase_shifts_loop_branch_crossing_32b_boundary() {
    // Place `cmp rcx, rax` (3B) + `jl 0` (6B, rel32 = -35) at [26..35), crossing offset 32.
    let mut bytes = vec![0x90u8; 48];
    bytes[26..29].copy_from_slice(&[0x48, 0x3b, 0xc1]);
    bytes[29..31].copy_from_slice(&[0x0f, 0x8c]);
    bytes[31..35].copy_from_slice(&(-35i32).to_le_bytes());
    let starts = [0u32, 35];
    let edges = [(0u32, 0), (0, 35)];
    let shift = choose_x86_jcc_phase(&bytes, &starts, &edges, 1);
    assert_eq!(shift % 8, 0);
    assert_ne!(shift, 0);
    assert_eq!((26 + shift) >> 5, (35 + shift) >> 5);
}

#[test]
fn jcc_phase_catches_macro_fused_test_je_and_respects_req_align() {
    // Place `test r10d, 0x3f` (7B) + `je rel32` (6B) in latch-pred [26..39) and `jmp 0`
    // (rel32 = -44) in back-edge block [39..44). With req_align=16, shift=16 puts both in [32..64).
    let mut bytes = vec![0x90u8; 48];
    bytes[26..33].copy_from_slice(&[0x41, 0xf7, 0xc2, 0x3f, 0x00, 0x00, 0x00]);
    bytes[33..39].copy_from_slice(&[0x0f, 0x84, 0x05, 0x00, 0x00, 0x00]);
    bytes[39] = 0xe9;
    bytes[40..44].copy_from_slice(&(-44i32).to_le_bytes());
    let starts = [0u32, 26, 39, 44];
    let edges = [(0u32, 26), (26, 39), (39, 0)];
    let shift = choose_x86_jcc_phase(&bytes, &starts, &edges, 16);
    assert_eq!(shift, 16);
    assert_eq!((26 + shift) >> 5, (39 + shift) >> 5);
    assert_eq!((39 + shift) >> 5, (44 + shift) >> 5);
}

#[test]
fn jcc_phase_catches_branch_ending_exactly_on_32b_boundary() {
    // `cmp rcx, rax` (3B) + `jl 0` (6B, rel32 = -32) at [23..32) ends on byte 31 (next byte 32).
    let mut bytes = vec![0x90u8; 40];
    bytes[23..26].copy_from_slice(&[0x48, 0x3b, 0xc1]);
    bytes[26..28].copy_from_slice(&[0x0f, 0x8c]);
    bytes[28..32].copy_from_slice(&(-32i32).to_le_bytes());
    let starts = [0u32, 32];
    let edges = [(0u32, 0), (0, 32)];
    let shift = choose_x86_jcc_phase(&bytes, &starts, &edges, 8);
    assert_eq!(shift % 8, 0);
    assert_ne!(shift, 0);
    assert_eq!((23 + shift) >> 5, (32 + shift) >> 5);
}

#[test]
fn jcc_phase_recovers_fused_trampoline_backedge_missing_from_bb_edges() {
    // Simulate Cranelift fusing a trampoline `jmp 0` into the latch block [24..48) with
    // regalloc moves between `test+je` [26..39) and `jmp 0` [43..48): `bb_edges` omits the
    // `(24, 0)` back-edge, so `choose_x86_jcc_phase` decodes `e9 rel32` directly.
    let mut bytes = vec![0x90u8; 56];
    bytes[26..33].copy_from_slice(&[0x41, 0xf7, 0xc2, 0x3f, 0x00, 0x00, 0x00]);
    bytes[33..39].copy_from_slice(&[0x0f, 0x84, 0x00, 0x00, 0x00, 0x00]);
    bytes[43] = 0xe9;
    bytes[44..48].copy_from_slice(&(-48i32).to_le_bytes());
    let starts = [0u32, 24, 48];
    let edges = [(0u32, 24)];
    let shift = choose_x86_jcc_phase(&bytes, &starts, &edges, 8);
    assert_eq!(shift % 8, 0);
    assert_ne!(shift, 0);
    assert_eq!((26 + shift) >> 5, (39 + shift) >> 5);
    assert_eq!((43 + shift) >> 5, (48 + shift) >> 5);
}
