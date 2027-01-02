//! Minimal single-pass x86_64 machine-code assembler for the Tier-0 baseline JIT.
//!
//! Targets System V AMD64 ABI (Linux, macOS, Android x86_64). Encodes only the
//! compact subset needed by [`super::x86_64_emit`]: register moves, memory
//! loads/stores, integer arithmetic/comparisons, branches with forward label
//! patching, and indirect absolute calls.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub(super) enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Reg {
    #[inline(always)]
    const fn low3(self) -> u8 {
        (self as u8) & 7
    }

    #[inline(always)]
    const fn hi(self) -> u8 {
        (self as u8) >> 3
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub(super) enum Cond {
    B = 0x2,  // unsigned <
    Ae = 0x3, // unsigned >=
    E = 0x4,  // ==
    Ne = 0x5, // !=
    Be = 0x6, // unsigned <=
    A = 0x7,  // unsigned >
    P = 0xA,  // parity (unordered / NaN)
    Np = 0xB, // not parity (ordered)
    L = 0xC,  // signed <
    Ge = 0xD, // signed >=
    Le = 0xE, // signed <=
    G = 0xF,  // signed >
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Label(usize);

pub(super) struct Asm {
    buf: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, Label)>,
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

    pub(super) fn finish(mut self) -> Result<Vec<u8>, String> {
        for (disp_off, label) in self.fixups {
            let Some(target) = self.labels[label.0] else {
                return Err(format!("tier0 x86_64: unbound label {}", label.0));
            };
            let next_ip = disp_off + 4;
            let rel = (target as isize) - (next_ip as isize);
            let rel32 = i32::try_from(rel)
                .map_err(|_| format!("tier0 x86_64: branch displacement out of range ({rel})"))?;
            self.buf[disp_off..disp_off + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        Ok(self.buf)
    }

    #[inline(always)]
    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8) {
        let byte = 0x40 | ((w as u8) << 3) | ((r & 1) << 2) | ((x & 1) << 1) | (b & 1);
        if byte != 0x40 {
            self.buf.push(byte);
        }
    }

    #[inline(always)]
    fn modrm_reg(&mut self, reg: u8, rm: u8) {
        self.buf.push(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }

    /// Emit ModRM (+ optional SIB + disp8/disp32) for `[base + disp]`.
    #[inline(always)]
    fn modrm_mem(&mut self, reg: u8, base: Reg, disp: i32) {
        let reg3 = reg & 7;
        let base3 = base.low3();
        let needs_sib = base3 == 4; // RSP or R12
        if disp == 0 && base3 != 5 {
            // mod = 00 (not allowed for RBP/R13 which use disp8=0)
            self.buf.push((reg3 << 3) | base3);
            if needs_sib {
                self.buf.push(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.buf.push(0x40 | (reg3 << 3) | base3);
            if needs_sib {
                self.buf.push(0x24);
            }
            self.buf.push(disp as i8 as u8);
        } else {
            self.buf.push(0x80 | (reg3 << 3) | base3);
            if needs_sib {
                self.buf.push(0x24);
            }
            self.buf.extend_from_slice(&disp.to_le_bytes());
        }
    }

    pub(super) fn push(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi());
        self.buf.push(0x50 | r.low3());
    }

    pub(super) fn pop(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi());
        self.buf.push(0x58 | r.low3());
    }

    pub(super) fn ret(&mut self) {
        self.buf.push(0xC3);
    }

    pub(super) fn sub_rsp_imm32(&mut self, imm: i32) {
        self.rex(true, 0, 0, 0);
        if (-128..=127).contains(&imm) {
            self.buf.extend_from_slice(&[0x83, 0xEC, imm as i8 as u8]);
        } else {
            self.buf.extend_from_slice(&[0x81, 0xEC]);
            self.buf.extend_from_slice(&imm.to_le_bytes());
        }
    }

    pub(super) fn add_rsp_imm32(&mut self, imm: i32) {
        self.rex(true, 0, 0, 0);
        if (-128..=127).contains(&imm) {
            self.buf.extend_from_slice(&[0x83, 0xC4, imm as i8 as u8]);
        } else {
            self.buf.extend_from_slice(&[0x81, 0xC4]);
            self.buf.extend_from_slice(&imm.to_le_bytes());
        }
    }

    /// `mov dst, src` (64-bit).
    pub(super) fn mov_rr(&mut self, dst: Reg, src: Reg) {
        if dst == src {
            return;
        }
        self.rex(true, src.hi(), 0, dst.hi());
        self.buf.push(0x89);
        self.modrm_reg(src.low3(), dst.low3());
    }

    /// `xor dst32, dst32` (zeroes full 64-bit register).
    pub(super) fn xor_zero(&mut self, dst: Reg) {
        self.rex(false, dst.hi(), 0, dst.hi());
        self.buf.push(0x31);
        self.modrm_reg(dst.low3(), dst.low3());
    }

    /// `mov dst32, imm32` (zero-extends into 64-bit register).
    pub(super) fn mov_r32_imm(&mut self, dst: Reg, imm: u32) {
        if imm == 0 {
            self.xor_zero(dst);
            return;
        }
        self.rex(false, 0, 0, dst.hi());
        self.buf.push(0xB8 | dst.low3());
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    /// `mov dst64, imm64` (uses compact zero-ext/sign-ext encodings when possible).
    pub(super) fn mov_r64_imm(&mut self, dst: Reg, imm: u64) {
        if imm == 0 {
            self.xor_zero(dst);
        } else if imm <= u32::MAX as u64 {
            self.mov_r32_imm(dst, imm as u32);
        } else if (imm as i64) >= i32::MIN as i64 && (imm as i64) <= i32::MAX as i64 {
            self.rex(true, 0, 0, dst.hi());
            self.buf.push(0xC7);
            self.modrm_reg(0, dst.low3());
            self.buf.extend_from_slice(&(imm as i32).to_le_bytes());
        } else {
            self.rex(true, 0, 0, dst.hi());
            self.buf.push(0xB8 | dst.low3());
            self.buf.extend_from_slice(&imm.to_le_bytes());
        }
    }

    /// `mov dst64, [base + disp]`.
    pub(super) fn mov_r64_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(true, dst.hi(), 0, base.hi());
        self.buf.push(0x8B);
        self.modrm_mem(dst.low3(), base, disp);
    }

    /// `mov dst32, [base + disp]` (zero-extends to 64-bit).
    pub(super) fn mov_r32_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(false, dst.hi(), 0, base.hi());
        self.buf.push(0x8B);
        self.modrm_mem(dst.low3(), base, disp);
    }

    /// `movzx dst32, byte ptr [base + disp]` (zero-extends 1 byte to 64-bit).
    pub(super) fn movzx_r32_mem8(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(false, dst.hi(), 0, base.hi());
        self.buf.extend_from_slice(&[0x0F, 0xB6]);
        self.modrm_mem(dst.low3(), base, disp);
    }

    /// `mov [base + disp], src64`.
    pub(super) fn mov_mem_r64(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(true, src.hi(), 0, base.hi());
        self.buf.push(0x89);
        self.modrm_mem(src.low3(), base, disp);
    }

    /// `mov [base + disp], src32`.
    pub(super) fn mov_mem_r32(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(false, src.hi(), 0, base.hi());
        self.buf.push(0x89);
        self.modrm_mem(src.low3(), base, disp);
    }

    /// `mov qword ptr [base + disp], sign_ext(imm32)`.
    pub(super) fn mov_mem64_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(true, 0, 0, base.hi());
        self.buf.push(0xC7);
        self.modrm_mem(0, base, disp);
        self.buf.extend_from_slice(&imm.to_le_bytes());
    }

    /// `mov byte ptr [base + disp], imm8`.
    pub(super) fn mov_mem8_imm8(&mut self, base: Reg, disp: i32, imm: u8) {
        self.rex(false, 0, 0, base.hi());
        self.buf.push(0xC6);
        self.modrm_mem(0, base, disp);
        self.buf.push(imm);
    }

    /// `movsxd dst64, src32`.
    pub(super) fn movsxd(&mut self, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), 0, src.hi());
        self.buf.push(0x63);
        self.modrm_reg(dst.low3(), src.low3());
    }

    /// `add dst64, src64`.
    pub(super) fn add_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), 0, dst.hi());
        self.buf.push(0x01);
        self.modrm_reg(src.low3(), dst.low3());
    }

    /// `sub dst64, src64`.
    pub(super) fn sub_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), 0, dst.hi());
        self.buf.push(0x29);
        self.modrm_reg(src.low3(), dst.low3());
    }

    /// `imul dst64, src64`.
    pub(super) fn imul_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), 0, src.hi());
        self.buf.extend_from_slice(&[0x0F, 0xAF]);
        self.modrm_reg(dst.low3(), src.low3());
    }

    /// `and dst64, src64`.
    pub(super) fn and_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), 0, dst.hi());
        self.buf.push(0x21);
        self.modrm_reg(src.low3(), dst.low3());
    }

    /// `or dst64, src64`.
    pub(super) fn or_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), 0, dst.hi());
        self.buf.push(0x09);
        self.modrm_reg(src.low3(), dst.low3());
    }

    /// `xor dst64, src64`.
    pub(super) fn xor_r64(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), 0, dst.hi());
        self.buf.push(0x31);
        self.modrm_reg(src.low3(), dst.low3());
    }

    /// `neg dst64`.
    pub(super) fn neg_r64(&mut self, dst: Reg) {
        self.rex(true, 0, 0, dst.hi());
        self.buf.push(0xF7);
        self.modrm_reg(3, dst.low3());
    }

    /// `not dst64`.
    pub(super) fn not_r64(&mut self, dst: Reg) {
        self.rex(true, 0, 0, dst.hi());
        self.buf.push(0xF7);
        self.modrm_reg(2, dst.low3());
    }

    /// `sub dst32, imm8`.
    pub(super) fn sub_r32_imm8(&mut self, dst: Reg, imm: i8) {
        self.rex(false, 0, 0, dst.hi());
        self.buf.push(0x83);
        self.modrm_reg(5, dst.low3());
        self.buf.push(imm as u8);
    }

    /// `xor dst64, imm8`.
    pub(super) fn xor_r64_imm8(&mut self, dst: Reg, imm: i8) {
        self.rex(true, 0, 0, dst.hi());
        self.buf.push(0x83);
        self.modrm_reg(6, dst.low3());
        self.buf.push(imm as u8);
    }

    /// `cmp lhs64, rhs64`.
    pub(super) fn cmp_r64(&mut self, lhs: Reg, rhs: Reg) {
        self.rex(true, rhs.hi(), 0, lhs.hi());
        self.buf.push(0x39);
        self.modrm_reg(rhs.low3(), lhs.low3());
    }

    /// `cmp lhs64, [base + disp]`.
    pub(super) fn cmp_r64_mem(&mut self, lhs: Reg, base: Reg, disp: i32) {
        self.rex(true, lhs.hi(), 0, base.hi());
        self.buf.push(0x3B);
        self.modrm_mem(lhs.low3(), base, disp);
    }

    /// `cmp lhs32, imm8`.
    pub(super) fn cmp_r32_imm8(&mut self, lhs: Reg, imm: i8) {
        self.rex(false, 0, 0, lhs.hi());
        self.buf.push(0x83);
        self.modrm_reg(7, lhs.low3());
        self.buf.push(imm as u8);
    }

    /// `cmp al, imm8`.
    pub(super) fn cmp_al_imm8(&mut self, imm: u8) {
        self.buf.extend_from_slice(&[0x3C, imm]);
    }

    /// `test al, al`.
    pub(super) fn test_al(&mut self) {
        self.buf.extend_from_slice(&[0x84, 0xC0]);
    }

    /// `test r32, r32`.
    pub(super) fn test_r32(&mut self, r: Reg) {
        self.rex(false, r.hi(), 0, r.hi());
        self.buf.push(0x85);
        self.modrm_reg(r.low3(), r.low3());
    }

    /// `setcc al; movzx eax, al`.
    pub(super) fn setcc_eax(&mut self, cc: Cond) {
        self.buf.extend_from_slice(&[0x0F, 0x90 | (cc as u8), 0xC0]);
        self.buf.extend_from_slice(&[0x0F, 0xB6, 0xC0]);
    }

    /// `setcc cl; movzx ecx, cl`.
    pub(super) fn setcc_ecx(&mut self, cc: Cond) {
        self.buf.extend_from_slice(&[0x0F, 0x90 | (cc as u8), 0xC1]);
        self.buf.extend_from_slice(&[0x0F, 0xB6, 0xC9]);
    }

    /// `shl dst64, cl` (hardware masks `cl` by 63).
    pub(super) fn shl_r64_cl(&mut self, dst: Reg) {
        self.rex(true, 0, 0, dst.hi());
        self.buf.push(0xD3);
        self.modrm_reg(4, dst.low3());
    }

    /// `sar dst64, cl` (arithmetic right shift, hardware masks `cl` by 63).
    pub(super) fn sar_r64_cl(&mut self, dst: Reg) {
        self.rex(true, 0, 0, dst.hi());
        self.buf.push(0xD3);
        self.modrm_reg(7, dst.low3());
    }

    /// `movsd xmm(dst), [base + disp]` (`dst` in `0..8`).
    pub(super) fn movsd_xmm_mem(&mut self, xmm: u8, base: Reg, disp: i32) {
        debug_assert!(xmm < 8);
        self.buf.push(0xF2);
        if base.hi() != 0 {
            self.buf.push(0x41);
        }
        self.buf.extend_from_slice(&[0x0F, 0x10]);
        self.modrm_mem(xmm, base, disp);
    }

    /// `movsd [base + disp], xmm(src)` (`src` in `0..8`).
    pub(super) fn movsd_mem_xmm(&mut self, base: Reg, disp: i32, xmm: u8) {
        debug_assert!(xmm < 8);
        self.buf.push(0xF2);
        if base.hi() != 0 {
            self.buf.push(0x41);
        }
        self.buf.extend_from_slice(&[0x0F, 0x11]);
        self.modrm_mem(xmm, base, disp);
    }

    /// `addsd xmm0, xmm1`.
    pub(super) fn addsd_xmm0_xmm1(&mut self) {
        self.buf.extend_from_slice(&[0xF2, 0x0F, 0x58, 0xC1]);
    }

    /// `subsd xmm0, xmm1`.
    pub(super) fn subsd_xmm0_xmm1(&mut self) {
        self.buf.extend_from_slice(&[0xF2, 0x0F, 0x5C, 0xC1]);
    }

    /// `mulsd xmm0, xmm1`.
    pub(super) fn mulsd_xmm0_xmm1(&mut self) {
        self.buf.extend_from_slice(&[0xF2, 0x0F, 0x59, 0xC1]);
    }

    /// `divsd xmm0, xmm1`.
    pub(super) fn divsd_xmm0_xmm1(&mut self) {
        self.buf.extend_from_slice(&[0xF2, 0x0F, 0x5E, 0xC1]);
    }

    /// `ucomisd xmm(lhs), xmm(rhs)` (`lhs, rhs` in `0..8`).
    pub(super) fn ucomisd(&mut self, lhs: u8, rhs: u8) {
        debug_assert!(lhs < 8 && rhs < 8);
        self.buf
            .extend_from_slice(&[0x66, 0x0F, 0x2E, 0xC0 | (lhs << 3) | rhs]);
    }

    /// `cvtsi2sd xmm0, src` (64-bit signed integer to f64).
    pub(super) fn cvtsi2sd_xmm0_r64(&mut self, src: Reg) {
        self.buf
            .extend_from_slice(&[0xF2, 0x48 | src.hi(), 0x0F, 0x2A, 0xC0 | src.low3()]);
    }

    /// `jmp label` (32-bit relative).
    pub(super) fn jmp(&mut self, label: Label) {
        self.buf.push(0xE9);
        let disp_off = self.buf.len();
        self.buf.extend_from_slice(&[0, 0, 0, 0]);
        self.fixups.push((disp_off, label));
    }

    /// `jcc label` (32-bit relative).
    pub(super) fn jcc(&mut self, cc: Cond, label: Label) {
        self.buf.extend_from_slice(&[0x0F, 0x80 | (cc as u8)]);
        let disp_off = self.buf.len();
        self.buf.extend_from_slice(&[0, 0, 0, 0]);
        self.fixups.push((disp_off, label));
    }

    /// `mov rax, addr; call rax`.
    pub(super) fn call_abs(&mut self, addr: usize) {
        self.mov_r64_imm(Reg::Rax, addr as u64);
        self.buf.extend_from_slice(&[0xFF, 0xD0]);
    }
}
