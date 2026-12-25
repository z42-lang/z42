//! x86-64 Intel JCC-erratum 32-byte DSB boundary phase-alignment heuristic.
//!
//! Selects a function start phase `shift ∈ [0, 32)` (a multiple of `req_align`) within a
//! 64-byte-aligned code slab slot so hot loop branches (`jcc`/`jmp` and macro-fused
//! `cmp/test + jcc`) neither cross nor end on a 32-byte boundary.

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn choose_x86_jcc_phase(
    _bytes: &[u8],
    _bb_starts: &[u32],
    _bb_edges: &[(u32, u32)],
    _req_align: usize,
) -> usize {
    0
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn choose_x86_jcc_phase(
    bytes: &[u8],
    bb_starts: &[u32],
    bb_edges: &[(u32, u32)],
    req_align: usize,
) -> usize {
    if req_align >= 32 || bb_starts.is_empty() {
        return 0;
    }
    // Deduplicate identical offsets left when Cranelift fuses adjacent blocks (e.g. two
    // identical `jmp header` blocks), so every entry has a strictly positive byte span.
    let mut starts: Vec<u32> = bb_starts.to_vec();
    starts.sort_unstable();
    starts.dedup();
    let bb_starts = starts.as_slice();
    let n = bb_starts.len();

    // Reconstruct block-index CFG from `bb_edges` PLUS decoded trailing `jmp`/`jcc` targets,
    // and collect `raw_back` STRICTLY from actual emitted negative-displacement branches (`rel < 0`).
    // Using emitted backward branches avoids Cranelift's collapsed-block fake self-edges `(x, x)`
    // in `bb_edges` while recovering fused trampoline back-edges omitted when `bb_starts` drops a block.
    let mut idx_edges: Vec<(usize, usize)> = Vec::with_capacity(bb_edges.len() + n);
    for &(from, to) in bb_edges {
        if let (Ok(fi), Ok(ti)) = (bb_starts.binary_search(&from), bb_starts.binary_search(&to)) {
            if fi != ti {
                idx_edges.push((fi, ti));
            }
        }
    }
    let resolve_rel = |base_end: usize, rel: i32| -> Option<usize> {
        let tgt = base_end.checked_add_signed(rel as isize)?;
        let tgt_u32 = u32::try_from(tgt).ok()?;
        bb_starts.binary_search(&tgt_u32).ok()
    };
    let mut raw_back: Vec<(usize, usize)> = Vec::new();
    for (i, &start) in bb_starts.iter().enumerate() {
        let end = bb_starts
            .get(i + 1)
            .copied()
            .unwrap_or(bytes.len() as u32) as usize;
        let lo = start as usize;
        if end <= lo || end > bytes.len() {
            continue;
        }
        let mut cur = end;
        let mut has_uncond = false;
        if cur >= lo + 5 && bytes[cur - 5] == 0xe9 {
            let rel = i32::from_le_bytes([
                bytes[cur - 4],
                bytes[cur - 3],
                bytes[cur - 2],
                bytes[cur - 1],
            ]);
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            cur -= 5;
            has_uncond = true;
        } else if cur >= lo + 2 && bytes[cur - 2] == 0xeb {
            let rel = bytes[cur - 1] as i8 as i32;
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            cur -= 2;
            has_uncond = true;
        }
        let mut has_jcc = false;
        if cur >= lo + 6 && bytes[cur - 6] == 0x0f && (0x80..=0x8f).contains(&bytes[cur - 5]) {
            let rel = i32::from_le_bytes([
                bytes[cur - 4],
                bytes[cur - 3],
                bytes[cur - 2],
                bytes[cur - 1],
            ]);
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            has_jcc = true;
        } else if cur >= lo + 2 && (0x70..=0x7f).contains(&bytes[cur - 2]) {
            let rel = bytes[cur - 1] as i8 as i32;
            if let Some(ti) = resolve_rel(cur, rel) {
                idx_edges.push((i, ti));
                if rel < 0 && ti <= i {
                    raw_back.push((i, ti));
                }
            }
            has_jcc = true;
        }
        if !has_uncond && has_jcc && i + 1 < n {
            idx_edges.push((i, i + 1));
        }
    }
    raw_back.sort_unstable();
    raw_back.dedup();
    if raw_back.is_empty() {
        return 0;
    }

    idx_edges.sort_unstable();
    idx_edges.dedup();

    let mut pred_counts = vec![0u32; n];
    for &(_, ti) in &idx_edges {
        pred_counts[ti] += 1;
    }
    let mut pred_off = vec![0usize; n + 1];
    for i in 0..n {
        pred_off[i + 1] = pred_off[i] + pred_counts[i] as usize;
    }
    let mut preds = vec![0usize; idx_edges.len()];
    let mut cursor = pred_off[..n].to_vec();
    for &(u, v) in &idx_edges {
        preds[cursor[v]] = u;
        cursor[v] += 1;
    }

    let block_slice = |idx: usize| -> &[u8] {
        let lo = bb_starts[idx] as usize;
        let hi = bb_starts
            .get(idx + 1)
            .copied()
            .unwrap_or(bytes.len() as u32) as usize;
        if hi <= lo || hi > bytes.len() {
            &[]
        } else {
            &bytes[lo..hi]
        }
    };
    let block_has_call = |idx: usize| -> bool {
        block_slice(idx)
            .windows(2)
            .any(|w| w[0] == 0xff && (0xd0..=0xd7).contains(&w[1]))
    };
    let block_has_batched_poll = |idx: usize| -> bool {
        block_slice(idx)
            .windows(6)
            .any(|w| w[0] == 0xf7 && (0xc0..=0xc7).contains(&w[1]) && w[2..6] == [0x3f, 0, 0, 0])
    };

    // Keep only genuine loops where `from` is reachable from `to` strictly inside `[to..=from]`,
    // and check whether a call-free cycle exists (so cold inline slow-paths don't downgrade a hot loop).
    let mut real_loops: Vec<(usize, usize, u32)> = Vec::new();
    let mut seen = vec![0u32; n];
    let mut visit_gen = 0u32;
    let mut stack: Vec<usize> = Vec::new();
    for &(fi, ti) in &raw_back {
        if block_has_call(fi) {
            continue;
        }
        // Pass 1: reachability inside `[ti..=fi]` using call-free blocks only.
        visit_gen += 1;
        stack.clear();
        seen[fi] = visit_gen;
        stack.push(fi);
        let mut call_free = fi == ti && !block_has_call(ti);
        while let Some(cur) = stack.pop() {
            for &p in &preds[pred_off[cur]..pred_off[cur + 1]] {
                if p < ti || p > fi || block_has_call(p) {
                    continue;
                }
                if p == ti {
                    call_free = true;
                }
                if seen[p] != visit_gen {
                    seen[p] = visit_gen;
                    stack.push(p);
                }
            }
        }
        let mut reaches_header = call_free;
        if !reaches_header {
            // Pass 2: general reachability inside `[ti..=fi]`.
            visit_gen += 1;
            stack.clear();
            seen[fi] = visit_gen;
            stack.push(fi);
            while let Some(cur) = stack.pop() {
                for &p in &preds[pred_off[cur]..pred_off[cur + 1]] {
                    if p < ti || p > fi {
                        continue;
                    }
                    if p == ti {
                        reaches_header = true;
                    }
                    if seen[p] != visit_gen {
                        seen[p] = visit_gen;
                        stack.push(p);
                    }
                }
            }
        }
        if reaches_header {
            let batched = block_has_batched_poll(fi)
                || (fi > 0 && bb_starts[fi - 1] >= bb_starts[ti] && block_has_batched_poll(fi - 1));
            let weight = if batched {
                32
            } else if call_free {
                8
            } else {
                2
            };
            real_loops.push((fi, ti, weight));
        }
    }
    if real_loops.is_empty() {
        return 0;
    }

    let push_block_branches = |idx: usize,
                               weight: u32,
                               scan_inner_jcc: bool,
                               spans: &mut Vec<(usize, usize, u32)>| {
        let start = bb_starts[idx];
        let end = bb_starts
            .get(idx + 1)
            .copied()
            .unwrap_or(bytes.len() as u32);
        if end <= start || (end as usize) > bytes.len() {
            return;
        }
        let lo = start as usize;
        let mut cur = end as usize;
        if cur >= lo + 5 && bytes[cur - 5] == 0xe9 {
            spans.push((cur - 5, cur, weight));
            cur -= 5;
        } else if cur >= lo + 2 && bytes[cur - 2] == 0xeb {
            spans.push((cur - 2, cur, weight));
            cur -= 2;
        }
        if cur >= lo + 6 && bytes[cur - 6] == 0x0f && (0x80..=0x8f).contains(&bytes[cur - 5]) {
            let span_start = macro_fused_cmp_test_start(bytes, lo, cur - 6);
            spans.push((span_start, cur, weight));
        } else if cur >= lo + 2 && (0x70..=0x7f).contains(&bytes[cur - 2]) {
            let span_start = macro_fused_cmp_test_start(bytes, lo, cur - 2);
            spans.push((span_start, cur, weight));
        } else if scan_inner_jcc && cur > lo + 6 {
            // When regalloc emits register/stack reload moves between a latch's `test/cmp + jcc`
            // and its fused trailing `jmp`, scan back within the latch block for the `0f 8x` jcc.
            let scan_lo = cur.saturating_sub(32).max(lo);
            for pos in (scan_lo..=cur - 6).rev() {
                if bytes[pos] == 0x0f && (0x80..=0x8f).contains(&bytes[pos + 1]) {
                    let span_start = macro_fused_cmp_test_start(bytes, lo, pos);
                    spans.push((span_start, pos + 6, weight));
                    break;
                }
            }
        }
    };

    // Only score innermost real loops, prioritizing batched-safepoint and call-free tight loops.
    let mut spans: Vec<(usize, usize, u32)> = Vec::new();
    for &(fi, ti, weight) in &real_loops {
        let encloses_inner = real_loops
            .iter()
            .any(|&(f2, t2, _)| t2 >= ti && f2 <= fi && (f2 - t2) < (fi - ti));
        if encloses_inner {
            continue;
        }
        push_block_branches(ti, weight, false, &mut spans);
        if fi != ti {
            push_block_branches(fi, weight, true, &mut spans);
            if fi > 0
                && fi - 1 != ti
                && bb_starts[fi - 1] >= bb_starts[ti]
                && preds[pred_off[fi]..pred_off[fi + 1]].contains(&(fi - 1))
            {
                push_block_branches(fi - 1, weight, false, &mut spans);
            }
        }
    }

    if spans.is_empty() {
        return 0;
    }

    // Preserve at least 8-byte function entry alignment (and `req_align` if larger).
    const PHASE_ORDER: [usize; 4] = [0, 16, 8, 24];
    let align_mask = req_align.max(8) - 1;
    let mut best_shift = 0usize;
    let mut best_penalty = u32::MAX;
    for shift in PHASE_ORDER {
        if (shift & align_mask) != 0 {
            continue;
        }
        let mut penalty = 0u32;
        for &(s, e, w) in &spans {
            if ((s + shift) >> 5) != ((e + shift) >> 5) {
                penalty += w;
            }
        }
        if penalty == 0 {
            return shift;
        }
        if penalty < best_penalty {
            best_penalty = penalty;
            best_shift = shift;
        }
    }
    best_shift
}

#[cfg(target_arch = "x86_64")]
fn macro_fused_cmp_test_start(bytes: &[u8], lo: usize, jcc_start: usize) -> usize {
    let with_opt_rex = |op_pos: usize| -> usize {
        if op_pos > lo && (0x40..=0x4f).contains(&bytes[op_pos - 1]) {
            op_pos - 1
        } else {
            op_pos
        }
    };
    // `test r, imm32` (`f7 /0 id`) or `cmp r, imm32` (`81 /7 id`): 6B (+ optional REX).
    if jcc_start >= lo + 6 {
        let op = bytes[jcc_start - 6];
        let modrm = bytes[jcc_start - 5];
        if (op == 0xf7 && (0xc0..=0xc7).contains(&modrm))
            || (op == 0x81 && (0xf8..=0xff).contains(&modrm))
        {
            return with_opt_rex(jcc_start - 6);
        }
    }
    // `cmp eax/rax, imm32` (`3d id`) or `test eax/rax, imm32` (`a9 id`): 5B (+ optional REX).
    if jcc_start >= lo + 5 && matches!(bytes[jcc_start - 5], 0x3d | 0xa9) {
        return with_opt_rex(jcc_start - 5);
    }
    // `cmp r, imm8` (`83 /7 ib`) or `test r8, imm8` (`f6 /0 ib`): 3B (+ optional REX).
    if jcc_start >= lo + 3 {
        let op = bytes[jcc_start - 3];
        let modrm = bytes[jcc_start - 2];
        if (op == 0x83 && (0xf8..=0xff).contains(&modrm))
            || (op == 0xf6 && (0xc0..=0xc7).contains(&modrm))
        {
            return with_opt_rex(jcc_start - 3);
        }
    }
    // `cmp r, r` (`39`/`3b`), `test r, r` (`85`): 2B (+ optional REX), or `cmp/test al, imm8` (`3c`/`a8`).
    if jcc_start >= lo + 2 {
        let op = bytes[jcc_start - 2];
        let b1 = bytes[jcc_start - 1];
        if matches!(op, 0x39 | 0x3b | 0x85) && b1 >= 0xc0 {
            return with_opt_rex(jcc_start - 2);
        }
        if matches!(op, 0x3c | 0xa8) {
            return jcc_start - 2;
        }
    }
    jcc_start
}

#[cfg(all(test, target_arch = "x86_64"))]
#[path = "x86_align_tests.rs"]
mod x86_align_tests;
