//! Dominator tree construction (Cooper-Harvey-Kennedy) for exception-free CFGs.

use super::*;

pub(super) const UNREACHABLE_DOM: usize = usize::MAX;

/// Cooper-Harvey-Kennedy immediate dominators for exception-free CFGs (`blocks[0]` entry).
pub(super) fn compute_idom(blocks: &[IrBlock]) -> Vec<usize> {
    let nb = blocks.len();
    if nb == 0 {
        return Vec::new();
    }
    let mut succs: Vec<[usize; 2]> = vec![[UNREACHABLE_DOM; 2]; nb];
    let mut succ_lens: Vec<u8> = vec![0; nb];
    for (bi, block) in blocks.iter().enumerate() {
        match block.terminator {
            IrTerm::Br { target } => {
                let t = target as usize;
                if t < nb {
                    succs[bi][0] = t;
                    succ_lens[bi] = 1;
                }
            }
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                let t = true_target as usize;
                let f = false_target as usize;
                let mut len = 0usize;
                if t < nb {
                    succs[bi][len] = t;
                    len += 1;
                }
                if f < nb && f != t {
                    succs[bi][len] = f;
                    len += 1;
                }
                succ_lens[bi] = len as u8;
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
    }

    let mut visited = vec![false; nb];
    let mut postorder = Vec::with_capacity(nb);
    let mut stack: Vec<(usize, u8)> = vec![(0, 0)];
    visited[0] = true;
    while let Some((u, idx)) = stack.last_mut() {
        let u_val = *u;
        if *idx < succ_lens[u_val] {
            let v = succs[u_val][*idx as usize];
            *idx += 1;
            if !visited[v] {
                visited[v] = true;
                stack.push((v, 0));
            }
        } else {
            postorder.push(u_val);
            stack.pop();
        }
    }
    postorder.reverse();

    let mut rpo_num = vec![UNREACHABLE_DOM; nb];
    for (pos, &b) in postorder.iter().enumerate() {
        rpo_num[b] = pos;
    }

    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for u in 0..nb {
        if rpo_num[u] == UNREACHABLE_DOM {
            continue;
        }
        for i in 0..(succ_lens[u] as usize) {
            preds[succs[u][i]].push(u);
        }
    }

    let mut idom = vec![UNREACHABLE_DOM; nb];
    idom[0] = 0;

    let intersect = |mut b1: usize, mut b2: usize, idom: &[usize], rpo: &[usize]| -> usize {
        while b1 != b2 {
            while rpo[b1] > rpo[b2] {
                b1 = idom[b1];
            }
            while rpo[b2] > rpo[b1] {
                b2 = idom[b2];
            }
        }
        b1
    };

    let mut changed = true;
    while changed {
        changed = false;
        for &b in postorder.iter().skip(1) {
            let mut new_idom = UNREACHABLE_DOM;
            for &p in &preds[b] {
                if idom[p] != UNREACHABLE_DOM {
                    new_idom = if new_idom == UNREACHABLE_DOM {
                        p
                    } else {
                        intersect(p, new_idom, &idom, &rpo_num)
                    };
                }
            }
            if new_idom != UNREACHABLE_DOM && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

#[inline]
pub(super) fn strictly_dominates(idom: &[usize], dom: usize, mut node: usize) -> bool {
    if dom == node {
        return false;
    }
    let limit = idom.len();
    let mut steps = 0usize;
    while steps <= limit {
        let parent = idom.get(node).copied().unwrap_or(UNREACHABLE_DOM);
        if parent == UNREACHABLE_DOM || parent == node {
            return false;
        }
        if parent == dom {
            return true;
        }
        node = parent;
        steps += 1;
    }
    false
}
