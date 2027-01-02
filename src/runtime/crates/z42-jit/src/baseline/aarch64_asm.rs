//! Minimal single-pass AArch64 (AAPCS64) machine-code assembler for the Tier-0 baseline JIT.
//!
//! Targets Linux, macOS (Apple Silicon), and Android AArch64. Encodes only the compact
//! subset needed by [`super::aarch64_emit`]: BTI entry pads, frame setup, register/memory
//! moves with automatic large-offset fallback, integer ALU/comparisons, branches with
//! forward label patching, and indirect absolute calls.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub(super) enum Reg {
    X0 = 0,
    X1 = 1,
    X2 = 2,
    X3 = 3,
    X4 = 4,
    X5 = 5,
    X6 = 6,
    X7 = 7,
    X9 = 9,
    X10 = 10,
    X11 = 11,
    X12 = 12,
    X16 = 16,
    X19 = 19,
    X20 = 20,
    X21 = 21,
    Fp = 29,
    Lr = 30,
    Sp = 31,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub(super) enum Cond {
    Eq = 0x0, // ==
    Ne = 0x1, // !=
    Mi = 0x4, // negative (FP <, false on NaN)
    Ls = 0x9, // unsigned <= (and FP <=, false on NaN)
    Ge = 0xA, // signed >= (and FP >=, false on NaN)
    Lt = 0xB, // signed <
    Gt = 0xC, // signed > (and FP >, false on NaN)
    Le = 0xD, // signed <=
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Label(usize);

#[derive(Clone, Copy)]
enum BranchKind {
    Uncond,
    Cond(Cond),
}

pub(super) struct Asm {
    buf: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, Label, BranchKind)>,
}

impl Asm {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    pub(super) fn new_label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    pub(super) fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.buf.len());
    }

    #[inline(always)]
    fn emit32(&mut self, word: u32) {
        self.buf.extend_from_slice(&word.to_le_bytes());
    }

    pub(super) fn finish(mut self) -> Result<Vec<u8>, String> {
        for (off, label, kind) in self.fixups {
            let Some(target) = self.labels[label.0] else {
                return Err(format!("tier0 aarch64: unbound label {}", label.0));
            };
            let diff_bytes = (target as isize) - (off as isize);
            if (diff_bytes & 3) != 0 {
                return Err(format!("tier0 aarch64: misaligned branch target ({diff_bytes})"));
            }
            let diff_insns = diff_bytes >> 2;
            let word = match kind {
                BranchKind::Uncond => {
                    if !(-(1 << 25)..(1 << 25)).contains(&diff_insns) {
                        return Err(format!(
                            "tier0 aarch64: b displacement out of range ({diff_insns})"
                        ));
                    }
                    0x1400_0000 | ((diff_insns as u32) & 0x03FF_FFFF)
                }
                BranchKind::Cond(cc) => {
                    if !(-(1 << 18)..(1 << 18)).contains(&diff_insns) {
                        return Err(format!(
                            "tier0 aarch64: b.cond displacement out of range ({diff_insns})"
                        ));
                    }
                    0x5400_0000 | (((diff_insns as u32) & 0x7_FFFF) << 5) | (cc as u32)
                }
            };
            self.buf[off..off + 4].copy_from_slice(&word.to_le_bytes());
        }
        Ok(self.buf)
    }

    // ── Prologue / Epilogue / Control ─────────────────────────────────────────

    /// `bti c` landing pad (required on BTI-enforced Linux/Android ARM64, NOP elsewhere).
    pub(super) fn bti_c(&mut self) {
        self.emit32(0xD503_245F);
    }

    /// `ret` (`ret x30`).
    pub(super) fn ret(&mut self) {
        self.emit32(0xD65F_03C0);
    }

    /// `sub sp, sp, #imm12` (`0..=4095`).
    pub(super) fn sub_sp_imm12(&mut self, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit32(0xD100_03FF | ((u32::from(imm12) & 0xFFF) << 10));
    }

    /// `add sp, sp, #imm12` (`0..=4095`).
    pub(super) fn add_sp_imm12(&mut self, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit32(0x9100_03FF | ((u32::from(imm12) & 0xFFF) << 10));
    }

    /// `add xd, sp, #imm12` (`0..=4095`).
    pub(super) fn add_reg_sp_imm12(&mut self, dst: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit32(0x9100_03E0 | ((u32::from(imm12) & 0xFFF) << 10) | (dst as u32));
    }

    /// `stp xt1, xt2, [sp, #off]` (`off` multiple of 8, `-512..=504`).
    pub(super) fn stp_sp(&mut self, rt1: Reg, rt2: Reg, off: i32) {
        debug_assert!((off & 7) == 0 && (-512..=504).contains(&off));
        let imm7 = ((off >> 3) as u32) & 0x7F;
        self.emit32(0xA900_03E0 | (imm7 << 15) | ((rt2 as u32) << 10) | (rt1 as u32));
    }

    /// `ldp xt1, xt2, [sp, #off]` (`off` multiple of 8, `-512..=504`).
    pub(super) fn ldp_sp(&mut self, rt1: Reg, rt2: Reg, off: i32) {
        debug_assert!((off & 7) == 0 && (-512..=504).contains(&off));
        let imm7 = ((off >> 3) as u32) & 0x7F;
        self.emit32(0xA940_03E0 | (imm7 << 15) | ((rt2 as u32) << 10) | (rt1 as u32));
    }

    // ── Register & Immediate Moves ────────────────────────────────────────────

    /// `mov xd, xn` (`orr xd, xzr, xn`, neither operand may be SP).
    pub(super) fn mov_rr(&mut self, dst: Reg, src: Reg) {
        debug_assert!(dst != Reg::Sp && src != Reg::Sp);
        if dst != src {
            self.emit32(0xAA00_03E0 | ((src as u32) << 16) | (dst as u32));
        }
    }

    /// Materialize any 64-bit immediate into `dst` using `movz`/`movn` + `movk`.
    pub(super) fn mov_imm64(&mut self, dst: Reg, imm: u64) {
        debug_assert!(dst != Reg::Sp);
        let d = dst as u32;
        if imm <= 0xFFFF {
            self.emit32(0xD280_0000 | ((imm as u32) << 5) | d);
            return;
        }
        let inv = !imm;
        if inv <= 0xFFFF {
            self.emit32(0x9280_0000 | ((inv as u32) << 5) | d);
            return;
        }
        let mut first = true;
        for hw in 0..4u32 {
            let chunk = ((imm >> (hw * 16)) & 0xFFFF) as u32;
            if chunk != 0 {
                if first {
                    self.emit32(0xD280_0000 | (hw << 21) | (chunk << 5) | d);
                    first = false;
                } else {
                    self.emit32(0xF280_0000 | (hw << 21) | (chunk << 5) | d);
                }
            }
        }
        if first {
            self.emit32(0xD280_0000 | d);
        }
    }

    /// Zero-extend 32-bit immediate into `dst`.
    #[inline]
    pub(super) fn mov_imm32(&mut self, dst: Reg, imm: u32) {
        self.mov_imm64(dst, u64::from(imm));
    }

    // ── Memory Loads / Stores (with automatic large-offset fallback via X11) ──

    #[inline]
    fn materialize_addr(&mut self, base: Reg, disp: i32) -> Reg {
        if base == Reg::Sp {
            self.add_reg_sp_imm12(Reg::X11, 0);
            self.mov_imm64(Reg::X12, (disp as i64) as u64);
            self.add_r64(Reg::X11, Reg::X11, Reg::X12);
        } else {
            self.mov_imm64(Reg::X11, (disp as i64) as u64);
            self.add_r64(Reg::X11, base, Reg::X11);
        }
        Reg::X11
    }

    /// `ldr xt, [base, #disp]` (64-bit). Clobbers `X11` (and `X12` if `base == Sp`) on huge `disp`.
    pub(super) fn ldr_x(&mut self, dst: Reg, base: Reg, disp: i32) {
        if disp >= 0 && (disp & 7) == 0 && (disp as u32) <= 32760 {
            let imm12 = (disp as u32) >> 3;
            self.emit32(0xF940_0000 | (imm12 << 10) | ((base as u32) << 5) | (dst as u32));
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0xF940_0000 | ((addr as u32) << 5) | (dst as u32));
        }
    }

    /// `str xt, [base, #disp]` (64-bit).
    pub(super) fn str_x(&mut self, src: Reg, base: Reg, disp: i32) {
        if disp >= 0 && (disp & 7) == 0 && (disp as u32) <= 32760 {
            let imm12 = (disp as u32) >> 3;
            self.emit32(0xF900_0000 | (imm12 << 10) | ((base as u32) << 5) | (src as u32));
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0xF900_0000 | ((addr as u32) << 5) | (src as u32));
        }
    }

    /// `ldr wt, [base, #disp]` (32-bit zero-extending into 64-bit `dst`).
    pub(super) fn ldr_w(&mut self, dst: Reg, base: Reg, disp: i32) {
        if disp >= 0 && (disp & 3) == 0 && (disp as u32) <= 16380 {
            let imm12 = (disp as u32) >> 2;
            self.emit32(0xB940_0000 | (imm12 << 10) | ((base as u32) << 5) | (dst as u32));
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0xB940_0000 | ((addr as u32) << 5) | (dst as u32));
        }
    }

    /// `str wt, [base, #disp]` (32-bit).
    pub(super) fn str_w(&mut self, src: Reg, base: Reg, disp: i32) {
        if disp >= 0 && (disp & 3) == 0 && (disp as u32) <= 16380 {
            let imm12 = (disp as u32) >> 2;
            self.emit32(0xB900_0000 | (imm12 << 10) | ((base as u32) << 5) | (src as u32));
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0xB900_0000 | ((addr as u32) << 5) | (src as u32));
        }
    }

    /// `ldrb wt, [base, #disp]` (8-bit zero-extending into `dst`).
    pub(super) fn ldrb(&mut self, dst: Reg, base: Reg, disp: i32) {
        if (0..=4095).contains(&disp) {
            self.emit32(
                0x3940_0000 | ((disp as u32) << 10) | ((base as u32) << 5) | (dst as u32),
            );
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0x3940_0000 | ((addr as u32) << 5) | (dst as u32));
        }
    }

    /// `strb wt, [base, #disp]` (8-bit).
    pub(super) fn strb(&mut self, src: Reg, base: Reg, disp: i32) {
        if (0..=4095).contains(&disp) {
            self.emit32(
                0x3900_0000 | ((disp as u32) << 10) | ((base as u32) << 5) | (src as u32),
            );
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0x3900_0000 | ((addr as u32) << 5) | (src as u32));
        }
    }

    // ── Integer ALU & Comparisons ─────────────────────────────────────────────

    pub(super) fn add_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0x8B00_0000 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn sub_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0xCB00_0000 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn sub_w_imm12(&mut self, dst: Reg, a: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit32(
            0x5100_0000 | ((u32::from(imm12) & 0xFFF) << 10) | ((a as u32) << 5) | (dst as u32),
        );
    }

    pub(super) fn mul_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0x9B00_7C00 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn and_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0x8A00_0000 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn orr_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0xAA00_0000 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn eor_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0xCA00_0000 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn neg_r64(&mut self, dst: Reg, src: Reg) {
        self.emit32(0xCB00_03E0 | ((src as u32) << 16) | (dst as u32));
    }

    pub(super) fn mvn_r64(&mut self, dst: Reg, src: Reg) {
        self.emit32(0xAA20_03E0 | ((src as u32) << 16) | (dst as u32));
    }

    /// `sxtw xd, wn` (sign-extend 32-bit `src` to 64-bit `dst`).
    pub(super) fn sxtw(&mut self, dst: Reg, src: Reg) {
        self.emit32(0x9340_7C00 | ((src as u32) << 5) | (dst as u32));
    }

    /// `uxtb wd, wn` (zero-extend low 8 bits of `src` into 64-bit `dst`).
    pub(super) fn uxtb(&mut self, dst: Reg, src: Reg) {
        self.emit32(0x5300_1C00 | ((src as u32) << 5) | (dst as u32));
    }

    /// `cmp xn, xm` (`subs xzr, a, b`).
    pub(super) fn cmp_r64(&mut self, a: Reg, b: Reg) {
        self.emit32(0xEB00_001F | ((b as u32) << 16) | ((a as u32) << 5));
    }

    /// `cmp wn, #imm12` (`subs wzr, a, #imm12`).
    pub(super) fn cmp_w_imm12(&mut self, a: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit32(0x7100_001F | ((u32::from(imm12) & 0xFFF) << 10) | ((a as u32) << 5));
    }

    /// `cset xd, cc` (`csinc xd, xzr, xzr, invert(cc)`).
    pub(super) fn cset(&mut self, dst: Reg, cc: Cond) {
        let inv = ((cc as u32) ^ 1) & 0xF;
        self.emit32(0x9A9F_07E0 | (inv << 12) | (dst as u32));
    }

    pub(super) fn lslv_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0x9AC0_2000 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    pub(super) fn asrv_r64(&mut self, dst: Reg, a: Reg, b: Reg) {
        self.emit32(0x9AC0_2800 | ((b as u32) << 16) | ((a as u32) << 5) | (dst as u32));
    }

    /// `ldr dt, [base, #disp]` (64-bit FP load).
    pub(super) fn ldr_d(&mut self, dt: u8, base: Reg, disp: i32) {
        debug_assert!(dt < 32);
        if disp >= 0 && (disp & 7) == 0 && (disp as u32) <= 32760 {
            let imm12 = (disp as u32) >> 3;
            self.emit32(0xFD40_0000 | (imm12 << 10) | ((base as u32) << 5) | u32::from(dt));
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0xFD40_0000 | ((addr as u32) << 5) | u32::from(dt));
        }
    }

    /// `str dt, [base, #disp]` (64-bit FP store).
    pub(super) fn str_d(&mut self, dt: u8, base: Reg, disp: i32) {
        debug_assert!(dt < 32);
        if disp >= 0 && (disp & 7) == 0 && (disp as u32) <= 32760 {
            let imm12 = (disp as u32) >> 3;
            self.emit32(0xFD00_0000 | (imm12 << 10) | ((base as u32) << 5) | u32::from(dt));
        } else {
            let addr = self.materialize_addr(base, disp);
            self.emit32(0xFD00_0000 | ((addr as u32) << 5) | u32::from(dt));
        }
    }

    pub(super) fn fadd_d(&mut self, dd: u8, dn: u8, dm: u8) {
        self.emit32(0x1E60_2800 | (u32::from(dm) << 16) | (u32::from(dn) << 5) | u32::from(dd));
    }

    pub(super) fn fsub_d(&mut self, dd: u8, dn: u8, dm: u8) {
        self.emit32(0x1E60_3800 | (u32::from(dm) << 16) | (u32::from(dn) << 5) | u32::from(dd));
    }

    pub(super) fn fmul_d(&mut self, dd: u8, dn: u8, dm: u8) {
        self.emit32(0x1E60_0800 | (u32::from(dm) << 16) | (u32::from(dn) << 5) | u32::from(dd));
    }

    pub(super) fn fdiv_d(&mut self, dd: u8, dn: u8, dm: u8) {
        self.emit32(0x1E60_1800 | (u32::from(dm) << 16) | (u32::from(dn) << 5) | u32::from(dd));
    }

    pub(super) fn fneg_d(&mut self, dd: u8, dn: u8) {
        self.emit32(0x1E61_4000 | (u32::from(dn) << 5) | u32::from(dd));
    }

    pub(super) fn fcmp_d(&mut self, dn: u8, dm: u8) {
        self.emit32(0x1E60_2000 | (u32::from(dm) << 16) | (u32::from(dn) << 5));
    }

    /// `scvtf dd, rn` (64-bit signed integer to f64).
    pub(super) fn scvtf_d_x(&mut self, dd: u8, rn: Reg) {
        debug_assert!(dd < 32);
        self.emit32(0x9E62_0000 | ((rn as u32) << 5) | u32::from(dd));
    }

    // ── Branches & Calls ──────────────────────────────────────────────────────

    pub(super) fn b(&mut self, label: Label) {
        let off = self.buf.len();
        self.emit32(0x1400_0000);
        self.fixups.push((off, label, BranchKind::Uncond));
    }

    pub(super) fn b_cond(&mut self, cc: Cond, label: Label) {
        let off = self.buf.len();
        self.emit32(0x5400_0000 | (cc as u32));
        self.fixups.push((off, label, BranchKind::Cond(cc)));
    }

    /// `mov_imm64(x16, addr); blr x16`.
    pub(super) fn call_abs(&mut self, addr: usize) {
        self.mov_imm64(Reg::X16, addr as u64);
        self.emit32(0xD63F_0000 | ((Reg::X16 as u32) << 5));
    }
}
