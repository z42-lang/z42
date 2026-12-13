//! 语言标量语义的唯一真相源（single source of truth）。
//!
//! 同一算术 / 比较 / 数值转换语义，运行时有三条执行路径各自表述：
//!
//! 1. **interp 执行循环** —— `interp/ops/mod.rs`（寄存器级包装）+ `interp/ops/exec_value.rs`（指令处理）
//! 2. **JIT runtime helper** —— `jit/helpers/{arith,object}.rs` 的 `extern "C"` 函数
//! 3. **JIT 内联 Cranelift** —— `jit/translate/*` 的 `emit_*`，当 `reg_types` 证明操作数同型时
//!    绕过 helper 直发 Cranelift 原语
//!
//! 路径 1 与 2 **可在运行期共享 Rust 代码**：两者都调用本模块的值级函数（`int_binop` /
//! `numeric_lt` / `eval_cmp` / `convert_value`），不再各写一遍（此前 `jit/helpers/mod.rs`
//! 的 `int_binop_helper` / `numeric_lt_helper` 是 `interp/ops/mod.rs` 的逐字副本，已删除）。
//!
//! 路径 3 **无法运行期调用 Rust**（它发机器码），只能以 `// SEMANTICS: scalar::<fn>`
//! 锚注释引用本模块对应函数，并由 双模式 golden 的**差分验证**
//! 跑同一批边界输入断言 byte-identical，把「注释担保」升级为「测试担保」。
//!
//! ## 载重语义决策（改这里 = 改语言语义，三路必须同步）
//!
//! | 决策 | 规则 | 内联镜像（路径 3） |
//! |------|------|---------------------|
//! | 整数 add/sub/mul 溢出 | wrapping（同 Rust release / C# unchecked / Java int） | `emit_i64_binop`：`iadd`/`isub`/`imul` |
//! | 整数 div/rem 除零 | 抛 `Std.DivideByZeroException`（可 catch），非 panic / 非 Infinity | `emit_int_divrem`：冷路由 `b ∈ {0,-1}` 到 helper |
//! | 整数 `MIN / -1`、`MIN % -1` | wrapping：商为 `MIN`、余数为 `0`（[`int_div`] / [`int_rem`]），不 panic、不 trap | `emit_int_divrem`：`b = -1` 同样冷路由到 helper |
//! | float→int | 饱和 + NaN→0（Rust `as`）；`U64` 目标按 **unsigned u64** 饱和 | `emit_f64_to_int`：`fcvt_to_sint_sat` / `fcvt_to_uint_sat` |
//! | int→float | 全 f64 精度（F32 目标也走 f64，无 f32 舍入）；`U64` 源按 u64 解释 | `emit_int_to_f64`：`fcvt_from_sint` / `fcvt_from_uint` |
//! | 数值比较 | signed ordered；`Ne` 用 unordered `NotEqual`（`NaN != NaN → true`） | `emit_i64_cmp` / `emit_f64_cmp` |
//! | **U64 域比较/除模/右移**（fix-u64-semantics） | 任一侧静态 `U64`（[`pair_u64`]）⇒ `<`/`<=`/`>`/`>=`、`/`、`%` 按 u64 位域，`>>` 为逻辑移位；`==`/`!=` 恒按位（与域无关）。窄无符号 U8/U16/U32 零扩展恒正，signed==unsigned，无需分派 | `emit_i64_cmp`（Unsigned `IntCC`）/ `emit_int_divrem`（`udiv`/`urem`，冷路由仅 `b = 0`）/ `emit_i64_binop` `Shr`（`ushr`） |
//! | 混合数值比较 | **六种比较一律加宽**（整数升 f64、Char 升 i64）—— `<`/`<=`/`>`/`>=` 走 `numeric_lt`，`==`/`!=` 走 `numeric_eq` | 无（混合操作数永不内联） |
//! | 整数移位量 | mask 到低 6 位（`& SHIFT_MASK`） | `emit_i64_binop`：`Shl`/`Shr` 前 `band 63` |
//!
//! fix-u64-semantics：U8/U16/U32 零扩展存储恒正，signed 与 unsigned 的比较/除模/移位在
//! i64 载荷上逐位等价，故只有 U64 需要无符号分派；分派钥匙是**静态**类型
//! （`func.reg_types`，见 [`pair_u64`] / [`reg_is_u64`]），`Value` 动态无 U64 变体——
//! 动态（Unknown）站点一律 signed 回落，文档化的取舍。混合 U64×I64 按 u64 域
//! （负的 signed 侧按位模式变成巨大无符号数，同 C 的 usual arithmetic conversions）。
//!
//! 混合 I64/F64 运算（`int_binop` 自动加宽）永不走内联（内联仅在 `reg_types` 证明全 I64 或
//! 全 F64 时触发），故加宽规则只在本模块 + JIT helper 两路，无内联镜像。
//!
//! ⚠️ **正因为没有内联镜像，差分测试对混合操作数是盲区**——它比的是内联码与本模块的
//! byte-identity，而混合操作数根本不产生内联码。混合路径的正确性只能由 golden
//! （`src/tests/operators/mixed_numeric_equality.z42`）+ 本模块单测保证。
//! fix-mixed-numeric-equality 就是栽在这里：`jit_eq` / `jit_ne` 曾绕过本模块直接用
//! `Value: PartialEq`，三路口径不一致而无人发现。**新增比较 helper 时先确认它调的是本模块。**

use crate::object::value_kind_name;
use crate::object::Value;
use crate::metadata::CmpOp;
use crate::zpkg::IrType;
use anyhow::{bail, Result};

/// 整数移位量 mask（低 6 位）—— interp `shl`/`shr` 与 JIT 内联 `Shl`/`Shr` 共用此常量。
pub const SHIFT_MASK: i64 = 63;

// ── U64 静态域判定（fix-u64-semantics）───────────────────────────────────────
//
// 无符号分派的钥匙：`Value` 无 U64 变体（窄整数统一 `Value::I64`），唯一真相是
// 函数级静态类型表 `func.reg_types`。interp 分派点 / JIT predicates / CmpBr 融合器
// 三处都通过这两个谓词取域，判据只此一份。

/// `reg_types[r]` 静态为 `U64`（越界/Unknown → false）。
#[inline]
pub fn reg_is_u64(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::U64)
}

/// 任一侧操作数静态 `U64` ⇒ 整个比较/除模进入 u64 位域（混合 U64×I64 时负的
/// signed 侧按位模式参与，同 C 的 usual arithmetic conversions——`ulong > -1` 为
/// false，因为 -1 的位模式是 2^64-1）。`Eq`/`Ne` 无需此判定（按位相等与域无关）。
#[inline]
pub fn pair_u64(types: &[IrType], a: u32, b: u32) -> bool {
    reg_is_u64(types, a) || reg_is_u64(types, b)
}

/// `Std.DivideByZeroException` 全限定名 —— 整数除零三路共用。
pub const DIV_BY_ZERO_EXC: &str = "Std.DivideByZeroException";

// ── 算术 / 位运算 ─────────────────────────────────────────────────────────────

/// 整数 / 浮点二元算术，含 I64/F64 自动加宽。具体规则（`wrapping_add` / `x / y` 等）
/// 由调用方以闭包传入，故本函数同时服务 add/sub/mul/div/rem——差异只在闭包。
pub fn int_binop(
    va: &Value, vb: &Value,
    int_op: impl Fn(i64, i64) -> i64,
    float_op: impl Fn(f64, f64) -> f64,
) -> Result<Value> {
    Ok(match (va, vb) {
        (Value::I64(x), Value::I64(y)) => Value::I64(int_op(*x, *y)),
        (Value::F64(x), Value::F64(y)) => Value::F64(float_op(*x, *y)),
        (Value::F64(x), Value::I64(y)) => Value::F64(float_op(*x, *y as f64)),
        (Value::I64(x), Value::F64(y)) => Value::F64(float_op(*x as f64, *y)),
        (a, b) => bail!("type mismatch in arithmetic: {:?} vs {:?}", a, b),
    })
}

#[inline]
pub(crate) fn reg_ref(regs: &[Value], r: u32) -> Result<&Value> {
    regs.get(r as usize).ok_or_else(|| anyhow::anyhow!("undefined register %{r}"))
}

/// Extract a bool from a register.
#[inline]
pub(crate) fn bool_val(regs: &[Value], reg: u32) -> Result<bool> {
    match reg_ref(regs, reg)? {
        Value::Bool(b) => Ok(*b),
        other => bail!("expected bool in register %{reg}, got {:?}", other),
    }
}

// Read the right operand only if it determines the result. A dynamic
// helper must match the interpreter even if the unused register holds Null.
#[inline]
pub(crate) fn logical_and(regs: &[Value], a: u32, b: u32) -> Result<Value> {
    Ok(Value::Bool(bool_val(regs, a)? && bool_val(regs, b)?))
}

#[inline]
pub(crate) fn logical_or(regs: &[Value], a: u32, b: u32) -> Result<Value> {
    Ok(Value::Bool(bool_val(regs, a)? || bool_val(regs, b)?))
}

#[inline]
pub(crate) fn logical_not(regs: &[Value], src: u32) -> Result<Value> {
    Ok(Value::Bool(!bool_val(regs, src)?))
}

/// Integer negation wraps at i64::MIN, matching the JIT's inline ineg.
#[inline]
pub(crate) fn neg(value: &Value) -> Result<Value> {
    match value {
        Value::I64(n) => Ok(Value::I64(n.wrapping_neg())),
        Value::F64(f) => Ok(Value::F64(-f)),
        other => bail!("Neg: expected numeric, got {:?}", other),
    }
}

#[inline]
pub(crate) fn bit_not(value: &Value) -> Result<Value> {
    match value {
        Value::I64(n) => Ok(Value::I64(!n)),
        other => bail!("BitNot: expected integral, got {:?}", other),
    }
}

/// 整数位运算 / 移位（拒绝浮点操作数）。移位调用方需在闭包内 `& SHIFT_MASK`。
pub fn int_bitop(
    va: &Value, vb: &Value, op: impl Fn(i64, i64) -> i64,
) -> Result<Value> {
    Ok(match (va, vb) {
        (Value::I64(x), Value::I64(y)) => Value::I64(op(*x, *y)),
        (a, b) => bail!("bitwise op requires integral operands, got {:?} and {:?}", a, b),
    })
}

/// u64 位域二元算术（fix-u64-semantics，[`pair_u64`] 命中时用）。与 [`int_binop`]
/// 镜像：`int_op` 收 i64 载荷、闭包内部按 u64 解释（[`uint_div`] / [`uint_rem`]）；
/// 混合 I64/F64 的加宽走 **u64→f64**（不是 i64→f64——`ulong + 1.5` 里 2^64-1 应
/// 加宽成 1.844e19 而非 -1.0）。服务 div/rem。
pub fn uint_binop(
    va: &Value, vb: &Value,
    int_op: impl Fn(i64, i64) -> i64,
    float_op: impl Fn(f64, f64) -> f64,
) -> Result<Value> {
    Ok(match (va, vb) {
        (Value::I64(x), Value::I64(y)) => Value::I64(int_op(*x, *y)),
        (Value::F64(x), Value::F64(y)) => Value::F64(float_op(*x, *y)),
        (Value::F64(x), Value::I64(y)) => Value::F64(float_op(*x, (*y as u64) as f64)),
        (Value::I64(x), Value::F64(y)) => Value::F64(float_op((*x as u64) as f64, *y)),
        (a, b) => bail!("type mismatch in arithmetic: {:?} vs {:?}", a, b),
    })
}

/// u64 位域逻辑右移（`>>` 于 [`reg_is_u64`] 左操作数 / `>>>` 共用）。
/// 移位量与 [`int_bitop`] 同规 mask 低 6 位。
#[inline]
pub fn uint_shr(x: i64, y: i64) -> i64 {
    ((x as u64) >> ((y & SHIFT_MASK) as u64)) as i64
}

// ── 比较 ──────────────────────────────────────────────────────────────────────

/// 数值 `<` 比较，含 I64/F64 自动加宽 + Char/I64 加宽。
///
/// fix-char-comparison：`Value::Char` 臂使 `c < '0'` / `c >= '9'` 等在用户
/// 代码里无需显式 `(int)c` 即可工作；Char-Char 比码点，混合 Char/I64 把 Char 加宽到 I64。
pub fn numeric_lt(va: &Value, vb: &Value) -> Result<bool> {
    Ok(match (va, vb) {
        (Value::I64(x), Value::I64(y)) => x < y,
        (Value::F64(x), Value::F64(y)) => x < y,
        (Value::F64(x), Value::I64(y)) => *x < (*y as f64),
        (Value::I64(x), Value::F64(y)) => (*x as f64) < *y,
        (Value::Char(x), Value::Char(y)) => x < y,
        (Value::Char(x), Value::I64(y))  => (*x as u32 as i64) < *y,
        (Value::I64(x),  Value::Char(y)) => *x < (*y as u32 as i64),
        (a, b) => bail!("type mismatch in comparison: {:?} vs {:?}", a, b),
    })
}

/// u64 位域 `<` 比较（fix-u64-semantics，[`pair_u64`] 命中时用）。I64 载荷按 u64
/// 解释；混合 I64/F64 的加宽走 u64→f64（与 [`uint_binop`] 同规）。
pub(crate) fn uint_lt(va: &Value, vb: &Value) -> Result<bool> {
    Ok(match (va, vb) {
        (Value::I64(x), Value::I64(y)) => (*x as u64) < (*y as u64),
        (Value::F64(x), Value::F64(y)) => x < y,
        (Value::F64(x), Value::I64(y)) => *x < ((*y as u64) as f64),
        (Value::I64(x), Value::F64(y)) => ((*x as u64) as f64) < *y,
        (a, b) => bail!("type mismatch in comparison: {:?} vs {:?}", a, b),
    })
}

/// 数值 `==` 比较，加宽臂与 [`numeric_lt`] **一一对应**；其余类型退回 `Value` 的
/// `PartialEq`（引用类型 / 字符串 / 装箱透明拆箱 / null 等全在那里）。
///
/// fix-mixed-numeric-equality：此前 `Eq`/`Ne` 直接走 `PartialEq`，而后者按
/// 变体配对、**没有混合数值臂**，落到 `_ => false` ⇒ `int i = 5; i == 5.0` 恒为 `false`、
/// `i != 5.0` 恒为 `true`，与实际数值无关；同样的操作数 `<` `<=` `>` `>=` 却因为走
/// `numeric_lt` 而全部正确。`char` 对整数同理（`c == 65` 恒假，`c < 66` 正确）。
///
/// 为什么改这里而不是 `PartialEq`：`PartialEq` 还服务于 `List.Contains`、模式匹配、
/// 字典查键等按值查找路径，把加宽塞进去会扩大到那些语义上未必想要的地方。放在比较原语里
/// 精确限定为 `==` / `!=` 运算符本身。
///
/// 加宽方向与 `numeric_lt` 一致（整数升 f64、Char 升 i64），因此不存在「`a < b` 与
/// `a == b` 按不同规则判定」的不一致。
pub fn numeric_eq(va: &Value, vb: &Value) -> bool {
    match (va, vb) {
        (Value::F64(x), Value::I64(y)) => *x == (*y as f64),
        (Value::I64(x), Value::F64(y)) => (*x as f64) == *y,
        (Value::Char(x), Value::I64(y)) => (*x as u32 as i64) == *y,
        (Value::I64(x), Value::Char(y)) => *x == (*y as u32 as i64),
        _ => va == vb,
    }
}

/// 六种比较的统一求值。`Lt`/`Le`/`Gt`/`Ge` 走 [`numeric_lt`]，`Eq`/`Ne` 走 [`numeric_eq`]
/// ——两者的加宽规则一致；非数值类型由 `numeric_eq` 内部退回 `Value` 的 `PartialEq`。
///
/// interp 标准 cmp 处理器、interp 融合的 `CmpBr` 超指令、JIT helper 的 `jit_lt` 等三处
/// 共用此原语，比较逻辑只此一份。
///
/// `Ne` 写成 `!numeric_eq(..)` 而非另写一套 `!=`：NaN 的 unordered 语义（`NaN != NaN`
/// 为 `true`）由 `!(NaN == NaN)` 自然得到，见模块头表格。
pub fn eval_cmp(op: CmpOp, va: &Value, vb: &Value) -> Result<bool> {
    Ok(match op {
        CmpOp::Lt => numeric_lt(va, vb)?,
        CmpOp::Le => !numeric_lt(vb, va)?,
        CmpOp::Gt => numeric_lt(vb, va)?,
        CmpOp::Ge => !numeric_lt(va, vb)?,
        CmpOp::Eq => numeric_eq(va, vb),
        CmpOp::Ne => !numeric_eq(va, vb),
    })
}

/// u64 位域六种比较（fix-u64-semantics）：`<`/`<=`/`>`/`>=` 走 [`uint_lt`]，
/// `Eq`/`Ne` 仍走 [`numeric_eq`]——按位相等与位域无关，且引用/装箱臂在它里面。
/// interp 标准 cmp 处理器、CmpBr 融合、JIT 内联（Unsigned `IntCC` 镜像）共用此口径。
pub fn eval_cmp_u64(op: CmpOp, va: &Value, vb: &Value) -> Result<bool> {
    Ok(match op {
        CmpOp::Lt => uint_lt(va, vb)?,
        CmpOp::Le => !uint_lt(vb, va)?,
        CmpOp::Gt => uint_lt(vb, va)?,
        CmpOp::Ge => !uint_lt(va, vb)?,
        CmpOp::Eq => numeric_eq(va, vb),
        CmpOp::Ne => !numeric_eq(va, vb),
    })
}

// ── 整数除法（三路共用决策；异常对象构造留调用点，因其需 VmContext/Module）──────────

/// Only an integer pair can trap. Mixed operands widen before division.
#[inline]
pub fn is_int_div_by_zero(lhs: &Value, rhs: &Value) -> bool {
    matches!((lhs, rhs), (Value::I64(_), Value::I64(0)))
}

#[derive(Clone, Copy)]
pub(crate) enum DivRem { Div, Rem }

impl DivRem {
    #[inline]
    pub(crate) fn eval(self, lhs: &Value, rhs: &Value, unsigned: bool) -> Result<Value, super::object::OpError> {
        use super::object::OpError;
        if is_int_div_by_zero(lhs, rhs) {
            let op = match self { Self::Div => "/", Self::Rem => "%" };
            return Err(OpError::throw(DIV_BY_ZERO_EXC, div_by_zero_msg(op)));
        }
        match (self, unsigned) {
            (Self::Div, false) => int_binop(lhs, rhs, int_div, |x, y| x / y),
            (Self::Rem, false) => int_binop(lhs, rhs, int_rem, |x, y| x % y),
            (Self::Div, true) => uint_binop(lhs, rhs, uint_div, |x, y| x / y),
            (Self::Rem, true) => uint_binop(lhs, rhs, uint_rem, |x, y| x % y),
        }.map_err(Into::into)
    }
}

/// 整数除零异常消息（三路共用文案）。`op` 为 `"/"` 或 `"%"`。
pub fn div_by_zero_msg(op: &str) -> String {
    format!("integer {op} by zero")
}

/// 整数除法。调用方已排除除数为 0（见 [`is_int_div_by_zero`]）。
/// `i64::MIN / -1` 按 wrapping 得 `i64::MIN`，与 add/sub/mul 的溢出规则一致。
#[inline]
pub fn int_div(x: i64, y: i64) -> i64 {
    x.wrapping_div(y)
}

/// 整数取余。调用方已排除除数为 0。`i64::MIN % -1` 按 wrapping 得 `0`。
#[inline]
pub fn int_rem(x: i64, y: i64) -> i64 {
    x.wrapping_rem(y)
}

/// u64 位域除法（fix-u64-semantics，[`pair_u64`] 命中时用）。调用方已排除除数为 0
/// （u64 域同样抛 [`DIV_BY_ZERO_EXC`]）；u64 无 `MIN / -1` 问题，`wrapping` 仅为
/// 对齐 [`int_div`] 的不 panic 担保。`0xFFFFFFFFFFFFFFFF / 10 = 1844674407370955161`。
#[inline]
pub fn uint_div(x: i64, y: i64) -> i64 {
    ((x as u64).wrapping_div(y as u64)) as i64
}

/// u64 位域取余（同 [`uint_div`]）。`0xFFFFFFFFFFFFFFFF % 10 = 5`。
#[inline]
pub fn uint_rem(x: i64, y: i64) -> i64 {
    ((x as u64).wrapping_rem(y as u64)) as i64
}

// ── 数值转换（cast）───────────────────────────────────────────────────────────

/// 目标类型标签常量 —— 单一真相源在 `crate::object`（`TAG_*`，镜像 z42
/// 编译器 `z42.package` 的 TypeTags）。此处以 `T_*` 别名重导出，供下面 `convert_value`
/// 的 match 臂简洁引用，避免第二份 0xNN 表漂移。（C# bootstrap 编译器已于
/// 移除，权威在 z42 侧。）
pub use crate::object::{
    TAG_ARRAY as T_ARRAY, TAG_BOOL as T_BOOL, TAG_CHAR as T_CHAR, TAG_F32 as T_F32,
    TAG_F64 as T_F64, TAG_I16 as T_I16, TAG_I32 as T_I32, TAG_I64 as T_I64, TAG_I8 as T_I8,
    TAG_OBJECT as T_OBJECT, TAG_STR as T_STR, TAG_U16 as T_U16, TAG_U32 as T_U32, TAG_U64 as T_U64,
    TAG_U8 as T_U8,
};

/// 纯数值转换 —— 无 frame 读写副作用，故 interp `convert` 处理器与 JIT `jit_convert`
/// helper 都复用它。
///
/// 引用类型 identity cast 原样透传。编译器为每个 cast（含 `(string)obj` / `(byte[])obj` /
/// `(SomeClass)obj`）都发单个 `Convert` IR，故运行期需识别「窄化静态类型、值已匹配」为 no-op
/// 而非数值转换。`Null` 可 cast 到任意引用目标。(add-std-process.)
/// fix-u64-semantics：源**静态**为 `U64` 的 cast（interp convert 处理器按
/// `func.reg_types[src]` 选用；JIT 静态路径由 `emit_int_to_f64` 的 `fcvt_from_uint`
/// 镜像）。与 [`convert_value`] 唯一实质差异在 int→float 臂：u64→f64
/// （`2^64-1 → 1.844e19` 而非 `-1.0`）。窄化/透传臂按低位截断，i64/u64 源逐位
/// 等价，复用 [`convert_value`]；动态（Unknown）源沿用 [`convert_value`] 的
/// signed 回落——与 JIT 动态站点同口径。
pub fn convert_value_u64src(v: Value, to_tag: u8) -> Result<Value> {
    if let Value::I64(x) = v {
        if matches!(to_tag, T_F32 | T_F64) {
            return Ok(Value::F64((x as u64) as f64));
        }
    }
    convert_value(v, to_tag)
}

pub fn convert_value(v: Value, to_tag: u8) -> Result<Value> {
    // Numeric sources first: they are almost every `Convert` (int ↔ long ↔
    // double …), and none of the unbox / identity checks below applies to them.
    match v {
        Value::I64(x)  => return convert_from_i64(x, to_tag),
        Value::F64(f)  => return convert_from_f64(f, to_tag),
        Value::Char(c) => return convert_from_char(c, to_tag),
        _ => {}
    }
    // add-primitive-value-boxing → unify Phase 2 R3：`(T)o` 于装箱基元 → 先拆箱再转标量。
    // 基元盒现是 `BoxedStruct`（标量存 struct_bytes）；非标量盒 boxed_scalar 返 None → 不拦截。
    if let Value::BoxedStruct(gc) = &v {
        if let Some(scalar) = gc.borrow().boxed_scalar() {
            return convert_value(scalar, to_tag);
        }
    }
    // 引用类型 identity cast —— 值的动态种类已匹配窄化后的静态目标。
    match (&v, to_tag) {
        (Value::Str(_),    T_STR)    => return Ok(v),
        (Value::Array(_),  T_ARRAY)  => return Ok(v),
        (Value::Object(_), T_OBJECT) => return Ok(v),
        // 装箱 bool 拆箱：`(bool)o`（o 持 Bool）。bool 无数值转换臂（bool↔数值在 TypeCheck 拒），
        // 故此 identity 匹配是唯一有效 bool 拆箱路径。(add-boxing-conversions)
        (Value::Bool(_),   T_BOOL)   => return Ok(v),
        // Null → 任意引用目标。
        (Value::Null,      T_STR | T_OBJECT | T_ARRAY) => return Ok(v),
        _ => {}
    }
    match v {
        // bool / str / object 等 —— 不是合法的数值转换源（数值源已在开头返回）。
        // make-hard-cast-fail-properly：此处原本 `bail!("InvalidCastException: …{:?}…")`，
        // 那是**内部错误**——不走异常机制、`catch (Exception)` 抓不到，消息还是 Rust Debug 格式
        // （`Str("hello")` / `type tag 0x04`）。真异常路径见 `hard_cast_failure`；本函数保留
        // `bail!` 只为没接通新路径的残余调用方兜底（接通后应无人走到这里）。
        other => bail!("internal: unconverted cast {:?} → tag 0x{:02X} (should have been caught by hard_cast_failure)", other, to_tag),
    }
}

// ── 硬转换失败：可 catch 的真异常（make-hard-cast-fail-properly）────────────────

pub const INVALID_CAST_EXC: &str = "Std.InvalidCastException";
pub const NULL_REF_EXC:     &str = "Std.NullReferenceException";

/// fix-null-delegate-invoke：调用一个为 null 的函数值 / 委托的消息。两个后端共用一份
/// （interp 的 `CallIndirect`、JIT 的 `jit_call_indirect`）——此前两处各 `bail!` /
/// `set_exception(Str)` 一条 Rust Debug 串，**`catch` 接不住、程序当场终止**，而这正是
pub fn null_invoke_msg() -> String {
    "cannot invoke a null function value (an unassigned delegate field)".to_string()
}

/// 目标 tag 的用户可读名。
pub(crate) fn tag_name(to_tag: u8) -> &'static str {
    match to_tag {
        T_BOOL => "bool",  T_CHAR => "char",
        T_I8 => "sbyte",   T_I16 => "short",  T_I32 => "int",   T_I64 => "long",
        T_U8 => "byte",    T_U16 => "ushort", T_U32 => "uint",  T_U64 => "ulong",
        T_F32 => "float",  T_F64 => "double",
        T_STR => "string", T_OBJECT => "object", T_ARRAY => "数组",
        _ => "目标类型",
    }
}

/// 这次 `Convert` 是不是一个**失败的硬转换**？是则返 (异常 FQ, 消息)，否则 None。
///
/// 判据与 `convert_value` 的放行条件严格互补 —— 凡 `convert_value` 会走到防御性 bail 的组合，
/// 这里都必须给出异常；否则内部错误又会泄漏给用户。两者的分流点只有一处（本函数 `None`
/// ⇒ `convert_value` 必定成功），加测试钉住。
///
/// 与 JIT 共用（同 `is_int_div_by_zero` / `div_by_zero_msg` 的分工：判据+消息在 semantics，
/// 异常构造留在各自的宿主，因为那需要 ctx/module）。
#[inline]
pub fn hard_cast_failure(v: &Value, to_tag: u8) -> Option<(&'static str, String)> {
    // 数值源从不在这里失败（见下方最后一个 match），先放行，免得热路径过一遍拆箱 / identity 判定。
    if matches!(v, Value::I64(_) | Value::F64(_) | Value::Char(_)) { return None; }
    hard_cast_failure_slow(v, to_tag)
}

fn hard_cast_failure_slow(v: &Value, to_tag: u8) -> Option<(&'static str, String)> {
    // 装箱基元先拆箱再判（与 convert_value 的首个分支对齐）。
    if let Value::BoxedStruct(gc) = v {
        if let Some(scalar) = gc.borrow().boxed_scalar() {
            return hard_cast_failure(&scalar, to_tag);
        }
    }
    // 引用类型 identity / null → 引用目标：合法，与 convert_value 的放行表逐条对齐。
    match (v, to_tag) {
        (Value::Str(_),    T_STR)    => return None,
        (Value::Array(_),  T_ARRAY)  => return None,
        (Value::Object(_), T_OBJECT) => return None,
        (Value::Bool(_),   T_BOOL)   => return None,
        (Value::Null,      T_STR | T_OBJECT | T_ARRAY) => return None,
        _ => {}
    }
    match v {
        // 数值源 → 走 convert_from_*，那几条自己会对非法目标报（溢出 / 非法 Unicode 标量等）。
        Value::F64(_) | Value::I64(_) | Value::Char(_) => None,
        // **null → 值类型**：C# 抛 NullReferenceException（不是 InvalidCast）——
        // 「没有对象」与「对象类型不对」是两种不同的错，合成一条会让调试变难。
        Value::Null => Some((NULL_REF_EXC,
            format!("cannot unbox null to `{}`", tag_name(to_tag)))),
        // 其余：类型不符。
        other => Some((INVALID_CAST_EXC,
            format!("cannot cast {} to `{}`", value_kind_name(other), tag_name(to_tag)))),
    }
}

fn convert_from_f64(f: f64, to_tag: u8) -> Result<Value> {
    Ok(match to_tag {
        T_F32 | T_F64 => Value::F64(f),
        T_I8  => Value::I64((f as i8) as i64),
        T_I16 => Value::I64((f as i16) as i64),
        T_I32 => Value::I64((f as i32) as i64),
        T_I64 => Value::I64(f as i64),
        T_U8  => Value::I64((f as u8) as i64),
        T_U16 => Value::I64((f as u16) as i64),
        T_U32 => Value::I64((f as u32) as i64),
        // fix-u64-semantics: u64 饱和（NaN→0、负→0、>u64::MAX→u64::MAX），同 C# `(ulong)f`。
        // 此前 `f as i64`（signed 饱和）：-1.0 → -1 位模式 ⇒ 2^64-1，错的域。
        T_U64 => Value::I64((f as u64) as i64),
        T_CHAR => {
            let u = f as u32;
            char::from_u32(u)
                .map(Value::Char)
                .ok_or_else(|| anyhow::anyhow!(
                    "InvalidCastException: 0x{:X} not a valid Unicode scalar", u))?
        }
        T_BOOL => bail!("InvalidCastException: cannot cast f64 to bool"),
        _ => bail!("InvalidCastException: unknown target tag 0x{:02X} for f64 source", to_tag),
    })
}

fn convert_from_i64(x: i64, to_tag: u8) -> Result<Value> {
    Ok(match to_tag {
        T_I8  => Value::I64((x as i8) as i64),
        T_I16 => Value::I64((x as i16) as i64),
        T_I32 => Value::I64((x as i32) as i64),
        T_I64 => Value::I64(x),
        T_U8  => Value::I64((x as u8) as i64),
        T_U16 => Value::I64((x as u16) as i64),
        T_U32 => Value::I64((x as u32) as i64),
        T_U64 => Value::I64(x),
        T_F32 | T_F64 => Value::F64(x as f64),
        T_CHAR => {
            let u = x as u32;
            char::from_u32(u)
                .map(Value::Char)
                .ok_or_else(|| anyhow::anyhow!(
                    "InvalidCastException: 0x{:X} not a valid Unicode scalar", u))?
        }
        T_BOOL => bail!("InvalidCastException: cannot cast int to bool"),
        _ => bail!("InvalidCastException: unknown target tag 0x{:02X} for i64 source", to_tag),
    })
}

fn convert_from_char(c: char, to_tag: u8) -> Result<Value> {
    let u = c as u32;
    Ok(match to_tag {
        T_I8  => Value::I64((u as i8) as i64),
        T_I16 => Value::I64((u as i16) as i64),
        T_I32 => Value::I64(u as i32 as i64),
        T_I64 => Value::I64(u as i64),
        T_U8  => Value::I64((u as u8) as i64),
        T_U16 => Value::I64((u as u16) as i64),
        T_U32 => Value::I64(u as i64),
        T_U64 => Value::I64(u as i64),
        T_F32 | T_F64 => Value::F64(u as f64),
        T_CHAR => Value::Char(c),
        T_BOOL => bail!("InvalidCastException: cannot cast char to bool"),
        _ => bail!("InvalidCastException: unknown target tag 0x{:02X} for char source", to_tag),
    })
}

#[cfg(all(test, z42_test_facade))]
#[path = "scalar_tests.rs"]
mod semantics_tests;
