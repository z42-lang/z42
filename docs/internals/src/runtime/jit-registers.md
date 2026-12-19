# JIT 寄存器访问与标量驻留

> **代码** `src/runtime/crates/z42-jit/src/translate/`
>
> **相关** [惰性逐函数 JIT](jit.md) · [JIT 分层与 OSR](jit-tiering.md) · [解释器和 JIT 的共享语义](interp-jit-semantics.md)

原生码经 `reg_access` 访问 VM 寄存器文件。已知表示的标量可以在基本块内缓存，满足白名单时还可以跨循环迭代驻留。helper、控制流边界和 OSR 入口共同约束寄存器文件同步点。

## 寄存器访问汇点：`reg_access`

> `translate/reg_access.rs` + `translate/`（全部 emitter 经汇点）。

### 为什么

若 JIT 的寄存器文件访问（`regs_base + idx * VALUE_STRIDE` 地址算术 + `VALUE_STRIDE`/
`PAYLOAD_OFFSET`/`TAG_*` 常量）开放编码于 ~15 个 emitter（`emit_i64_binop`/`_cmp`/`_convert`/`_neg`/
`_bit_not`/`emit_primitive_copy`/`emit_const_*` + 内联 ArrayGet/Set·FieldGet/Set·BrCond 各臂），
Value 布局知识就散落十几处（漂移风险），且**任何"把热标量缓存进机器寄存器"的优化都无处 hook**。故收敛到单一汇点。

### 机制

`reg_access` 把三件事收敛到一处：

1. **布局常量**：`VALUE_STRIDE`（=`size_of::<Value>()`=16）、`PAYLOAD_OFFSET`（8）、`TAG_OFFSET`（0）、
   `TAG_I64/F64/BOOL/CHAR/STR/NULL`（`Value` 判别字节，`types_tests` 钉死）。
2. **地址算术**：`reg_addr(builder, regs_base, reg) -> ClifValue`（唯一的 `regs_base + reg*16`）。
3. **读写原语**：`load_payload_i64` / `load_payload(ty)` / `load_tag`（读）；`store_tagged(tag,payload)` /
   `store_const_tag(tag_u8,payload)` / `store_tag_const(tag_u8)` / `store_payload`（写）。所有
   emitter（含字段臂、packed 数组臂、BrCond bool 读）一律经此，**无一处再直接算 `regs_base+off`
   或直发 `load/store`**（唯二例外：prologue 建立 `regs_base` 本身、以及数组/字段的 **数据指针**
   `hdr+32+off`/`data_ptr+idx*width`——那些不是寄存器槽访问）。

净效果：Value 布局单一真相。

### 为什么这是 unbox/驻留的地基

块内标量缓存与 loop-carried 机器寄存器驻留要让热标量**不再每 op 内存往返**。有了汇点，缓存逻辑只需改
`reg_access` 一处：`load_*` 变"若该 reg 已驻留 SSA 值则直接返回、否则 load"，`store_*` 变"更新缓存 +
标脏"，仅在设计枚举的边界（块终结子 / Category-B helper·call / safepoint / OSR 入口）spill 回内存——
而非在 15 个 emitter 里各自维护。汇点本身零行为变化（`value_*` 布局钉、e2e jit 与 interp 逐字节一致）。

## 整数原生快路径覆盖全宽度 I8..U64

> 位置：`translate/`（三个触发谓词 + `Convert` 的 src 判定）。

z42 的窄整数
`I8/I16/I32/U8/U16/U32/U64` **运行时全部物理存为 `Value::I64`**（payload i64 @off8），所以整数
算术/比较/位运算/移位/取负/取反的原生快路径（`int + int`、`uint & mask`、`ulong >> 5`）不能只在
`reg_types[reg] == IrType::I64` 精确匹配时触发，否则会无谓地路由到 Rust helper（native→Rust
call + tag 分派）。

谓词是 `IrType::is_integer()`（I8..U64）：`is_int_typed` / `is_int_cmp` / `is_int_typed_unary`；`Convert` 的 `src` 判定同样如此。合法性来自
**同一条不变式**：所有整数都是 `Value::I64` 物理表示，native 的 `iadd`/`band`/`ishl`/`icmp`/`ineg`/
`bnot` 在 i64 payload 上算完存 `Value::I64`，与 helper 回落路径（`jit_add` 的 I64 fast-path、
`int_bitop_helper`、`numeric_lt_helper`）**逐位一致**。窄化不在这里——z42 无隐式窄化，中间值恒 i64、
只在显式 `Convert` 处收窄（`emit_i64_convert` 读整个 i64 payload 做 mask/sextend，对任何窄整数源都
与 `hr_convert` helper 相同）。

### 符号性：沿用有符号，与 VM 现状对齐（关键陷阱）

一个反直觉但**必须遵守**的点：native 路径对 `U64` 的比较与右移**刻意用有符号指令**
（`icmp SignedLessThan`、`sshr`），**不用** `icmp UnsignedLessThan`/`ushr`。原因是当前整个 z42 VM
——interp（`ops::numeric_lt` 的 `x < y`、`exec_value::shr` 的 `x >> (y & 63)` 算术移位）**与** JIT
helper 回落（`numeric_lt_helper`、`int_bitop_helper`）——对所有整数类型**一律按有符号 i64** 处理。
若 native 改用无符号指令，就会与 helper **和** interp **双双背离**，破坏 `vm-jit-consistency` 的逐字节
门禁。让 `U64` 成为真正的无符号类型是一次独立的 VM 级语义变更（需同时改 interp + helper + JIT），
不在此范围。

净效果：窄整数密集代码走 native，无需任何 spill 机制、值仍住内存。验证：`scratch_bench` 全宽度混合 workload（含 U64 高位比较/移位、Convert/Neg/
BitNot）interp==jit 逐字节一致，JIT ~1.5× 快于 interp。

## 块内整数标量缓存：`RegCache`

> 位置：`translate/reg_access.rs`（`RegCache`）+ `translate/`（五整数 emitter + flush 汇点）。

若每个整数 op 都是「`load payload@off8 → 算 → store tag+payload`」，就每 op 一次内存
往返——interp 也这样，JIT 只省了 dispatch。Cranelift 帮不上：VM 用 `opt_level=none`（无别名分析），
且实测 `opt_level=speed` 也**零收益**（`regs_base` 裸指针 + 不透明 helper 调用让它无法跨 op forward，
见 `compile/mod.rs`）。但**我们**有 Cranelift 没有的语义：不同 reg index 永不别名、哪些 op 是纯的。

`RegCache`（`BTreeMap<reg, {payload_ssa, dirty}>`）在**单个基本块的直线整数 op 段内**把每个整数 reg
的 unboxed i64 payload 留在 Cranelift SSA 值里：`load_i64` 命中即返回驻留值、否则从内存 load 并记
clean；`store_i64` 只更新缓存 + 标脏、**不写内存**（延到 flush）。整数常量（`ConstI32`/`ConstI64`）、
整数间 `Copy` 与各整数算术/位运算/转换/比较 emitter 均走该汇点（`Div`/`Rem` 在读取操作数后、拆块守卫前主动 flush）。
当块尾最后一条指令为静态类型化整数或 `F64` 比较且紧接消费同一 `Bool` 寄存器的 `BrCond` 时，`pending_br_cond`
直接将比较产出的 `i8` SSA 值喂给 `brif`，省去重读 `frame.regs[cond]`；若 `compute_bool_mem_needed` 证明该 `Bool`
寄存器在全函数内无任何非直通读取，连 `frame.regs[dst]` 的 tag+payload 写回也一并省去。

**只缓存整数标量**（I8..U64 全物理 `Value::I64`、tag `TAG_I64`）——Bool/Char/F64/堆值不缓存、直落
内存，避开 tag 多态与 GC 可见性。故缓存条目 tag 恒 `TAG_I64`，spill 就是
`store_const_tag(TAG_I64, payload)`。

### 一致性不变式 + flush 汇点（正确性全靠它）

> **在任何「缓存参与整数 op 之外的东西可能读/写 `frame.regs`」的点，内存必须 coherent。**

`translate/` 用一个判据 `instr_uses_int_cache` 统一守住：**非参与缓存的指令前一律先 `flush`**
（spill 脏条目 + 清空）。这一条覆盖了所有汇点——

- **块终结子前**：terminator 是独立 `Terminator` 枚举、在指令循环后单点 flush（跨块值走内存，块内缓存不引
  block param）；
- **每个非参与缓存的 Category-B helper / Call / VCall / ObjNew / Builtin / field / array / bool 前**：
  它们直接读写 `frame.regs` 或按 index 调 helper。拆 Cranelift 块的守卫指令（如通用整数 `Div`/`Rem`）也在分支前显式 flush → **缓存 SSA 值永不跨 Cranelift 块边界**（否则 dominance/staleness 都会出问题）；
- **safepoint**（`emit_safepoint_check`）出现在 Br/BrCond/Call 后，已被上面覆盖；
- **每个 z42 块开头**新建空 `RegCache`（前驱在其 terminator 已 flush → 内存权威）。

`instr_uses_int_cache` 必与各 op 快路径谓词**逐一对齐**：某 op 只在其谓词成立时才走 `emit_i64_*`
（进缓存），否则回落 helper（非参与）。两者失配 = 非参与 op 未 flush 读到脏内存 = bug。**OSR 无关**
（OSR 只在块入口进入，缓存从块头 load 起步）。空缓存 flush（`std::mem::take` 空 `BTreeMap`）**发零条
机器指令**，故控制流密集代码零回归。spill 顺序按 reg index（`BTreeMap`）→ 确定性 codegen。

## loop-carried 整数标量跨迭代驻留：Cranelift `Variable`

> 位置：`translate/`（`compute_promotable_regs` + `load_int`/`store_int` + prologue 种子）。

块内缓存跨不过循环回边——`for(…) s += …` 里 `s` 每迭代仍 load/store `frame.regs`。跨迭代驻留让这类
**loop-carried 整数标量常驻机器寄存器**，打破 `s+=…` 天花板（实测 **1.35–1.75× 快于
仅块内缓存**）。

### 用 Cranelift `Variable` 把 SSA 构造外包

关键手法：把符合条件的整数 reg 建成 Cranelift `Variable`（`declare_var` + `use_var`/`def_var`）。
Cranelift 的 SSA 构造在 `seal_all_blocks` 时**自动**在循环头插 phi、给每条前驱边（含回边、含 OSR 入口
那条空-args `jump cl_blocks[k]`）**追加 block-param arg**。于是**无需手工检测循环、无需手工 threading
block-param**——这两个最难的点被 Cranelift 全包。promoted reg 的读→`use_var`、写→`def_var`
（`load_int`/`store_int` 按 `promoted[reg]` 分流：promoted 走 Variable，否则走块内缓存/内存）。

### 谁能驻留：per-reg 白名单（正确性核心）

`compute_promotable_regs`：一个整数或 `F64` reg 可驻留，当且仅当**它的每一处访问都在「routed 白名单位置」**——
标量常量（`ConstI32`/`ConstI64`/`ConstF64`）、同种类标量 `Copy`、原生整数或 `F64` 算术（含类型化整数 `Div`/`Rem`）/位/移位/取负取反、静态比较的读操作数、整数→整数
`Convert`、packed 基元 `ArrayGet`/`ArraySet` 的整数下标与标量值/目标寄存器、类型化整数 `ArrayLen` 目标寄存器、类型化整数/`F64` `FieldGet` 目标寄存器与 `FieldSet` 值寄存器，以及 `Ret` 操作数。
其余只读写 `frame.regs` 的操作（接收者寄存器、引用字段/数组、调用实参/返回值、结构体、静态字段、`Throw` 等）碰过的 reg 一律 disqualify。
含内联快路径与慢路径回落的操作（`Div`/`Rem`、packed `ArrayGet`/`ArraySet`、`ArrayLen`、`FieldGet`/`FieldSet`）在快路径直写 `def_var` 或直读 `use_var`（其中 `emit_array_length` 在命中 `hoisted_arrays` 时直接复用入口外提长度），仅在冷回落块内按需 spill 已驻留输入并在 helper 返回后 `reload_promoted_dst` 汇合 SSA 定义。异步挂起点在捕获续延前通过 `spill_promoted_regs` 将驻留值写回 `frame.regs`。

### 内存同步与 safepoint 不 spill

无挂起与慢路径回落时，promoted reg 与 `frame.regs` 的同步只在两处：
1. **prologue 种子**：`def_var(var, load frame.regs[reg])` 在 entry 块种一次。param 得实参值；局部得
   垃圾（Null payload），被其首个真正 def 支配覆盖（dead seed 无害）。**OSR 变体**同样在 OSR 入口块种——
   此时 `frame.regs` 正是 interp 拷入的 live 状态（`from_interp_regs`），Cranelift 用它作循环头 phi 的
   OSR-incoming 值。
2. **`Ret` 直写**：`use_var(var)` 连同常量 tag（`TAG_I64` / `TAG_F64`）直接写进 `frame.ret`，不经 `frame.regs[r]`。

**safepoint 不 spill**：回边每迭代有 safepoint（可能转 slow helper 触发 GC），但 GC 是**非移动**的、root
扫描**跳过整数槽**，无 JIT→interp deopt 读整数寄存器 → resident 整数跨 safepoint 无需 spill。**这正是跨迭代驻留
相对块内缓存每迭代省下 load/store 的收益来源**（若 safepoint 必 spill，每迭代 spill 就零收益）。

- **验证**：全循环形态（nested / break-continue / param-carried+early-return / helper-in-loop /
  unsigned-narrow）**normal + `Z42_OSR_THRESHOLD=1`（强制每循环走 OSR）双模式** interp==jit 逐字节；
  e2e（含 OSR-forced e2e）与自举字节一致。纯 runtime codegen,
  无格式 bump。

## 原生 F64 浮点算术

> 位置：`translate/`（`is_f64_typed`/`_cmp`/`_typed_unary` + `emit_f64_binop`/`_cmp`/`_neg` +
> Add/Sub/Mul/Div/Neg/Eq..Ge 各臂）。

若 `double` 的 Add/Sub/Mul/Div/比较/取负都路由到 extern
`jit_add`/`jit_lt`/…，纯 `double` 累加环 JIT 仅 1.59× interp。故 F64 有原生快路径，与整数
快路径同构（谓词全 F64 → 原生 Cranelift 指令、否则回落 helper）。

- **算术** `emit_f64_binop`：`fadd`/`fsub`/`fmul`/`fdiv`，读 off8 的 f64 payload、算完存 `TAG_F64`。
- **比较** `emit_f64_cmp`：`fcmp` + `FloatCC`。**NaN 语义（关键）**——Eq/Lt/Le/Gt/Ge 用 **ordered**
  （NaN→false）、Ne 用 **unordered-or-not-equal**（NaN!=NaN→true），与 interp 的 Rust `f64`
  `==`/`<`/… 逐位一致。
- **取负** `emit_f64_neg`：`fneg`（翻符号位；`-NaN` 仍 NaN）。

**Div 原生安全**：IEEE 浮点 /0 → ±inf/NaN（不 trap、不抛异常）→ 可 native `fdiv`，**不像 i64 `sdiv`**
必须留 helper 处理 catchable 异常。**Rem 留 helper**（浮点取余 = `fmod` libcall、非单指令）。

**范围**：只 `F64`（double）——`F32` widened 存 `Value::F64`、写回需 round 到 f32 精度，native `fadd`
不做 → F32 留 helper（`is_f64_typed` 精确匹配 F64 排除 F32）；混合 int/float 留 helper（促 int→f64）。
（F64 loop-carried residency 见下「F64 residency」节。）

## 浮点 ↔ 整数原生转换

> 位置：`translate/`（`Convert` 臂 + `emit_int_to_f64` / `emit_f64_to_int`）。

`(double)i` / `(int)f` 这类 `Convert` 若每次走 `hr_convert` helper（Rust call + `convert_value`
分派），在热循环里是纯逐迭代开销，故两个方向都有原生快路径：

- **int→f64**（`emit_int_to_f64`）：窄整数全物理存 `Value::I64`（payload 已 sext/zext 到 i64），故
  一条 `fcvt_from_sint`（有符号源）/ `fcvt_from_uint`（无符号源）即复刻 interp 的 `x as f64`。目标
  `F32`/`F64` 都用 f64 全精度（interp 对 `F32` 目标也不做 f32 round）。结果 `TAG_F64`。
- **float→int**（`emit_f64_to_int`）：Rust 的 `as`（interp `convert_from_f64`）是**饱和**转换且
  **NaN→0**；Cranelift `fcvt_to_sint_sat` / `fcvt_to_uint_sat` 逐位复刻同一饱和+NaN→0 语义。窄目标
  先饱和到该宽度再 sext（有符号）/ zext（无符号）回 i64，等价 interp 的 `(f as i8) as i64` 等。
  **`T_U64` 刻意沿用 interp 的 `f as i64`**（有符号饱和到 i64 范围，**非**无符号）。结果 `TAG_I64`。

**残余 helper**：`char↔数值`、`f64→char`（要 Unicode 合法性校验）、`f64→f64` 恒等、以及任何盒装基元
unbox convert 仍走 `hr_convert`。

**residency 交互**（关键）：int→f64 的 int 源、float→int 的 f64 源都**从内存读**，故
它们在跨迭代驻留白名单里被 disqualify（不驻留），保证内存权威；两个方向的**整数侧 dst** 经 `store_int`
（可进块内缓存 / 驻留 Variable），**f64 侧 dst** 经 `store_f64`（可进驻留 Variable，见下节）——转换结果直接
喂驻留累加器不再内存往返。

## F64 residency：loop-carried 浮点标量跨迭代驻留

> 位置：`translate/`（`compute_promotable_regs` 基集 + 各 F64 臂、`load_f64`/`store_f64`、prologue
> 种子、`ConstF64`/`Ret` 分派）。

上节把 loop-carried **整数**标量常驻机器寄存器；同一机制也用于 **F64**：`double sum += …` 里的 `sum`
不再每迭代 load/store `frame.regs`。做法与整数驻留完全同构，只是 Variable 类型是 `F64`：

- **promotion 基集**：`compute_promotable_regs` 除整数外也收 `IrType::F64` 候选。routed 位置 = F64 原生
  op：`ConstF64`、`Copy`（双侧 `F64`）、`Add`/`Sub`/`Mul`/`Div`（全 F64）、`Neg`、比较 `Eq..Ge` 的 a/b（dst 是 Bool 恒不驻留）、
  packed `ArrayGet`/`ArraySet` 与 `FieldGet` 的类型化 `F64` 值/目标寄存器、`Ret`。其余 memory-backed op 碰过的 F64 reg 一律
  disqualify——与整数同一套「全 routed 才驻留」不变式。
- **`load_f64` / `store_f64`**：F64 版的驻留访问汇点。**F64 无块内缓存**（`RegCache` 只存整数
  `Value::I64`）——F64 reg 要么是驻留 Variable、要么直落内存，故无 cache/flush 交互。
- **prologue 种子**：promoted F64 reg 声明 `types::F64` Variable，从 `frame.regs` 读 f64 payload 播种
  （dead 种子被首个真实 def 覆盖）。`Ret` 时按 `reg_types` 选 `TAG_F64`/`TAG_I64` spill 回内存。
- **safepoint 不 spill**：GC 非移动、把 F64 槽当标量（非 root），驻留 F64 跨 safepoint 无需 spill——
  与整数同因（陈旧内存槽也总带标量/Null tag，GC 不误判为堆引用）。
- **OSR**：与整数驻留一致——Cranelift 给 OSR 空-args jump 自动补循环头 phi arg，OSR 变体照常驻留。

## 原生整数除 / 取余

> 位置：`translate/`（`arith.rs` `Div`/`Rem` 臂 + `emit_int.rs::emit_i64_divrem_pow2` + `ctx.rs::emit_int_divrem`）。

x86_64 的 `idiv` 遇到零除数或 `i64::MIN / -1` 时会触发硬件异常。JIT 分两层降级类型化整数 `Div`/`Rem`：

- **已知 2 的幂常量除数**（`emit_i64_divrem_pow2`）：借助支配树单赋值整数常量表（`DominatingIntConsts`，覆盖外提到 preheader 的常量）与块内常量追踪，当除数静态可证为正 2 的幂 $2^k$（无符号 `U64` 域覆盖任意非零 $2^k$）时，直接发射无分支移位/符号偏置/掩码序列，不拆块也不经 `idiv`。
- **通用动态除数守卫**（`emit_int_divrem`）：对有符号整数检查 `(b as u64).wrapping_add(1) <= 1`（即 `b ∈ {0, -1}`），无符号整数检查 `b == 0`。整数除零在冷路径调用 `jit_div`/`jit_rem` 抛出可捕获的 `Std.DivideByZeroException`；`i64::MIN / -1` 按回绕规则得到 `i64::MIN`、余数为零。常路执行原生 `sdiv`/`srem`/`udiv`/`urem`。

**与跨迭代驻留及块内缓存的协同**：类型化整数 `Div`/`Rem` 参与 `instr_uses_int_cache` 与 `compute_promotable_regs`。`emit_int_divrem` 先经 `load_int` 读取操作数，再在分支前显式 `cache.flush`；仅在冷块内将已驻留的 `a`/`b` 写回 `frame.regs` 供 helper 按索引读取，并在冷路径不抛异常返回后把结果重新载入目标 `Variable`，与常路的 `def_var` 在汇合块自然衔接。

**浮点 Rem**：`double % double` 非 int-typed（`is_int_typed` 三操作数全整数才真）→ 落 helper 的
`scalar::int_binop` f64 路径（浮点取余是 `fmod` libcall，无单条 Cranelift 指令）。

## 无分支标量条件选择（if-conversion）

> 位置：`translate/term.rs`（`try_if_convert_brcond` / `plan_if_convert` / `compute_pred_counts`）。

在二分查找、最值归约和条件更新循环中，循环体内的短菱形或三角分支（如 `if (a[mid] < x) lo = mid + 1; else hi = mid;`）
往往呈高度不可预测的 50/50 分布，条件跳转会持续触发分支预测失败。JIT 在翻译 `BrCond` 时识别满足以下全部条件的
前向单前驱菱形（`Diamond`）与单臂三角（`ThenTriangle` / `ElseTriangle`）：

1. **函数上下文安全**：函数无异常处理器表且非 `AsyncResume` 变体（普通入口与 OSR 入口均可启用；OSR 入口块通过 `compute_pred_counts` 计入额外前驱，绝不会被跳过）。
2. **CFG 严格前向且独占**：每个被折叠的分支臂满足 `arm_idx > block_idx`、`pred_counts[arm_idx] == 1`，终结子为前向 `Br { target }`（`target > arm_idx`），并汇入共同前向后继 `merge`。
3. **指令集纯无副作用且全驻留**：每个分支臂含 `1..=3` 条纯标量指令（`ConstI32`/`ConstI64`/`ConstF64`、同种类标量 `Copy`/`Neg`、整数 `BitNot`/`BitAnd`/`BitOr`/`BitXor`、同种类标量 `Add`/`Sub`/`Mul`），且全部读写操作数均属于 `promoted` 驻留标量集合；可能抛异常或含副作用的指令（如 `Div`/`Rem`、访存、调用）一律不参与推测执行。

命中后，翻译器在当前块内分别求值两臂的局部标量环境，过滤掉仅在分支臂内部消费的临时寄存器（避免 `opt_level = "none"`
下生成死 `select` 与多余循环 phi），仅对在臂外可读且两臂取值不同的寄存器发射 Cranelift `select`（x86_64 降级为
`cmov`、aarch64 降级为 `csel`）并 `def_var`，随后直接跳转至 `merge` 并标记已折叠臂跳过生成。

