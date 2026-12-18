# 超级指令融合（super-instruction fusion）

> 代码：`crates/z42-interp/src/lib.rs`（识别规则和缓存形态）、`interp/ops/mod.rs`（`eval_cmp` 共享原语）、
> `interp/run/mod.rs`（exec 循环消费）、`interp/frame/mod.rs`（帧预分配）、`z42-zpkg/src/ir/function.rs`
> （静态 `Function::reg_file_len` / `Instruction::written_reg`）、`metadata/function.rs`（`Function.fused_tails` 缓存）、
> `loader/package/indices.rs`（`build_block_indices_with_fusion` 准备融合计划）。

## 为什么

解释器每条 IR 指令付一次 dispatch（`exec_instr` 大 match → helper）。循环条件是最热的形态：
每轮 `cmp %t, %i, %n`（算 bool 存 `%t`）+ `BrCond %t`（读回 `%t` 再分支）——**两次 dispatch +
一次 bool 存·读往返**。JIT 早已把 `BrCond` 特化（读 bool payload + cranelift `brif`），**解释器没有**。

**超级指令**：把一个 block 的**尾部模式**识别成一条融合步，一次执行掉，省下 dispatch。

## 基本块入口的标量指令

启用类型化融合时，解释器在准备函数时将每个基本块开头的连续标量操作解码到
`PreparedPlan.program`。解码使用已有的寄存器类型信息区分有符号与无符号的除法、取余、右移和比较。
直线代码与分支使用同一套规则，无需判断是否存在循环。比较与条件跳转可以共用一次分发，
比较结果仍写入目标寄存器。跳转经过原有的安全点和 OSR 检查。

遇到未支持的操作、寄存器读取失败、整数标签不匹配或除数为零时，解释器从该条 IR 开始执行块内剩余部分。
已完成的写入不会重放。调试执行和从块中途恢复直接使用原有路径。预解码表只在解释器内使用，
不改变字节码格式。实现见 `z42-interp/src/exec/scalar.rs` 和 `z42-interp/src/exec/mod.rs`。

## 框架（可扩展——"处理流程框架，便于后续补充"）

```
crates/z42-interp/src/lib.rs
├── enum SuperInsn        // 融合形态，一个 pattern 一个 variant
│     ├── CmpBr { op,a,b,dst,t_blk,f_blk,typed,unsigned }   // cmp + BrCond
│     └── AddBr { dst,a,b,target }                          // 整型 add + Br
├── plan_tails             // 按块生成计划，未解析目标的块保留空位
├── dispatch_range         // 根据起点和调试模式选择原始指令区间与融合尾
└── SuperInsn::recognize(block, targets, reg_types, typing_enabled) -> Option<SuperInsn>

loader/package/indices.rs
└── compute_fused_tails(blocks, branch_targets, reg_types, fusion_inputs) -> Vec<Option<SuperInsn>>   // load 期一次性识别
```

比较操作符 `CmpOp` 由 `z42-zpkg::ir` 定义，供解释器计划和运行时标量操作共用。配置读取、诊断输出和缓存归运行时。

- **识别一次，热路径零成本**：`compute_fused_tails` 在 load 期（`loader/package/indices.rs`，紧挨 `branch_targets`
  之后）算好，存进 `Function.fused_tails`（运行期缓存，**无 zbc/格式影响**）。exec
  循环只读 `fused_tails[block_idx]`（O(1)），不做 per-iteration 识别。
- **加新规则** = ① 加一个 `SuperInsn` variant；② `recognize` 加一条 arm；③ 后端加一个 handler。
  框架、缓存、load 接线都不动。候选：`load+arith`、`arith+store`、`cmp+cmp&&` 等。

## 后端 + 共享

普通入口和异步恢复共用 Core 的 `execute_block`。`z42-interp::dispatch_range` 只读取基本块和加载期计划。
从块首进入且未启用调试探针时，融合尾可以接管最后一条指令。调试模式逐条执行。
从块内恢复时按原始下标执行剩余指令，起点已到块尾时只执行终结子，避免重复写寄存器。
跳到下一个块后重新按块首规则选择。探针、异常定位和寄存器读写仍由 Core 处理。

- **解释器**：exec 循环里，若 `fused_tails[block_idx]` 命中 `CmpBr`，执行 block
  的**前 n-1 条**指令，然后跑融合步——经**共享原语 `ops::eval_cmp`**（同一个函数也被独立的
  `Lt`/`Le`/…/`Eq`/`Ne` handler 调用，比较逻辑只有一处）算 bool、分支，**保留回边 safepoint + OSR
  交接**（与 `BrCond` 终结子逐一对齐）。跳过一次指令 dispatch + bool 重读。
- **JIT**：使用 `jit/translate/term.rs` 的 `BrCond` 原生特化。融合识别属于解释器，识别结果保存在每 VM 链接函数的侧表中；静态 metadata 不依赖引擎。

## v1 规则：CmpBr

`cmp %dst, %a, %b`（block 最后一条）+ `BrCond(%dst)` 终结子 → `CmpBr`。融合执行：算比较 → 直接跳
`t_blk`/`f_blk`。`%dst` 仍写回（安全——任何其它读者不受影响；免去活跃性分析）。

> **未来精化**：`%dst` 若单读（只被这条 BrCond 读，循环条件恒如此）可**跳过 bool 写回**再省一点——
> 需一次性 per-function reads 扫描（框架已留 `store_dst` 扩展位）。

## 整型 AddBr

循环体末尾常用 `add %i, %i, %one` 更新计数器，再用 `Br` 跳回条件块。只有两个源寄存器的
`reg_types` 都是整型、分支目标已解析且启用类型化融合时，加载器才生成 `AddBr`。
解释器先读两个源值，确认都是 `Value::I64` 后用 `wrapping_add` 写回目标寄存器，允许源和目标重叠。
普通 `Add` 和融合的 `AddBr` 共用加法处理函数。运行时类型不匹配时，直接在原指令位置执行动态加法，保留异常处理和错误位置。
普通调用和异步恢复共用执行循环，按需读取当前基本块和融合信息。调试和非调试模式各自生成独立的循环。

`AddBr` 与 `CmpBr` 共享回边处理。结果写回后才检查安全点并尝试 OSR。调试器接管时逐条执行。
从块中间恢复时，首块只执行恢复点开始的原始指令，避免恢复到终结子时重复递增。
`Z42_FUSION_DEBUG=1` 单列 `AddBr` 计数。`Z42_NO_TYPED_FUSION=1` 禁用 `AddBr` 并保留非类型化
`CmpBr`，`Z42_NO_FUSION=1` 关闭全部融合。

## CmpBr 类型化维度

融合识别接入编译器 emit 的 `reg_types`（`compute_fused_tails` 收 `&func.reg_types`）：`CmpBr` 的
两操作数若 `reg_types` 确认为**整型**（`is_integer()`：I8..U64——运行期都存成 `Value::I64`）则置
`typed: true`，interp 用 `ops::eval_cmp_i64` 做 **unchecked i64 比较**，跳过 `Value` 判别分支
（`Value::as_i64_unchecked`：index 仍 bounds-checked，只 type 提取 unchecked，靠与 JIT
`is_i64_typed` 同源的 reg_types 不变量）。循环条件 `i<n` 是这条的热路径。

- **为什么用 `is_integer` 而非 `is_i64`**：编译器把 loop counter emit 成 **I32**，用 I64-only 门
  会让 typed 永不触发（实测：先 `0 typed`，改后每循环 `1 typed`）。narrow int 运行期均 `Value::I64`，
  任一操作数标为 `U64` 时按无符号域比较。关闭 typed 优化只改变取值方式，保留比较域。
- **诚实边界**：interp 的 `Value` 是 tagged 枚举，拿不到 JIT「丢 tag、裸 i64」的大头；typed 只省掉
  可预测的判别分支，故是 single-digit% 量级。移动端（iOS/Android/WASM 纯 interp）是主要受益方。
- **实测**（`04_c2_p1_arith_loop`，interp，同二进制 best-of-7，macOS aarch64）：typed **337.7→327.5ms
  ≈ 3%**（最热的紧算术循环，最有利场景）；整个融合框架（untyped + typed）vs 无融合 = 368.0→
  327.5ms ≈ 11%。一般代码循环更少更冷，收益低于此。
- **调试 / A-B**：`Z42_FUSION_DEBUG=1` 打印 `N typed i64` 计数；`Z42_NO_TYPED_FUSION=1` 强制走
  untyped 路径（load 期读一次，与 `Z42_NO_FUSION` 平行），用于同二进制测 typed 净收益。

> **算术链融合（deferred）**：把 `t=a+b; d=t*c`（`t` 单用）这类中间值链融成一步——需把 per-block
> tail 结构扩成 per-instruction 融合表 + 重构 dispatch 热循环 + 单用 reads 分析，ROI（single-digit%）
> 不抵热路径重构风险，暂不做。将来要做时在此展开设计。

## 效果 + 验证

- A/B（同二进制，`Z42_NO_FUSION` 开关，`--mode interp`，best of 7）：**04_arith 504→477ms（~5.4%）**、
  05_poly 2978→2931ms（~1.6%）。紧凑数值循环收益最明显；arith 本身算术受限，故 ~5% 已是这类的合理量级。
- 正确性：`test e2e`（含 jit 模式）输出与融合前**逐字节一致**——融合不改可观察语义。
- 调试：`Z42_FUSION_DEBUG=1` 打印每函数融合的 block 数；`Z42_NO_FUSION=1` 关闭融合走原路（A/B 用）。

## 相关机制：寄存器文件预分配

与融合同属 `loader::build_block_indices` 的 **post-load 一次性预计算**族。解决的问题：解释器每次
调用构造 `Frame` 时应按「函数寄存器总数」一次性分配寄存器文件。zbc reader 把 `func.max_reg`
置 0（该计数不落 wire），由 loader 回填；否则 `Frame::new*` 只按**实参数**起步，后续对更高寄存器
的写入逐个命中 `#[cold] Frame::set_grow`（每次 `resize(idx+1, Null)` = 一次 realloc + memmove +
清零），这是 call-heavy 前端里 frame 开销中最大的可攻击块。

### 机制

```
Function::reg_file_len()  ← 权威计数（单一真相），纯函数、不读 self.max_reg
   = 1 + max(
       param_count - 1,                       // 参数占低位寄存器
       max(exception_table[*].catch_reg),     // catch 寄存器：运行时在 catch-install 写，
                                              //   IR DCE 可能删掉最后引用它的指令 → 必须显式折叠
       max(instr.written_reg() for 所有指令))  // 每条指令的 dst
```

- `build_block_indices` 在 block_index / branch_targets / fused_tails 之后追加
  `func.max_reg = func.reg_file_len()`，**所有构建配置**（含 interp-only / wasm，无 jit feature）
  均生效——计数逻辑在始终编译的 `z42-zpkg/src/ir/function.rs`，不依赖 JIT。
- `Frame::new*` 恒走 `max_reg > 0` 预分配分支，一次 `resize` 到位，热路径不再触发 `set_grow`。
- JIT 复用同一权威：`translate::max_reg`（要最大**索引**）= `reg_file_len() - 1`（`reg_file_len` 恒
  ≥ 1，不会下溢）。`Instruction::written_reg`（"这条指令定义哪个寄存器"）也从 `translate.rs` 上提到
  `z42-zpkg/src/ir/instruction.rs`，interp 与 JIT 共用一份。

### interp/JIT 一致性（一处边界行为对齐）

预分配后，读一个「在范围内但从未写过」的寄存器，解释器返回 `Null`——**与 JIT 一致**
（JIT 预分配、读到 Null）。z42c codegen 保证 define-before-use，合法字节码不会到达此边界。

### 效果 + 验证

- A/B（前端 typecheck 21877 行拼接源，`--mode interp`，best of 6）：未预分配 7.45s →
  预分配 7.22s ≈ **1.03× / ~3.1%**；profile 确认 `set_grow` 从热点榜消失、`extend_with` 腰斩。
- 正确性：dump-bound 输出**逐行 identical** + z42c 自举 gen1==gen2 逐字节（纯运行时优化，不改任何
  emit，无格式 bump）。`reg_file_len` 三个折叠维度（param / catch reg / 写入 dst）由
  `metadata/bytecode_tests.rs` 单元测试覆盖。

配置采样与调试输出由 `loader/package/indices.rs` 在加载期处理；runtime 识别器只接收块、目标、寄存器类型和显式的类型化开关。

## 解释器中的数组追加

`z42-interp/src/fusion.rs` 在准备函数时按 IR 数据流识别两参数方法。入口读取同一个对象的计数和容量，比较相等后分支。只融合不相等时的完整返回块，即读取数组、按原计数写入参数、将原计数加一并写回、返回 void。匹配不依赖类名或字段名。只有匹配的方法才额外分配四个字段缓存指针的记录。

直接调用先完成目标解析、调用屏障和分层编译判断。命中融合路径时直接读取调用方寄存器，省去被调函数建帧和参数复制，保留调用方根和正常的调用后安全点。调试、方法类型实参、引用参数、异常表、方法标志、关闭融合或关闭类型融合都会禁用这条路径。计数必须是 int，且小于容量。字段缓存必须命中当前对象，读写计数必须指向同一个单元。数组写入复用原有的紧凑基本类型、值类型和边界检查。任一检查失败都从入口执行原 IR，扩容分支、引用写屏障和越界异常仍由原路径负责。

所有可能失败的检查都在首次写入前完成。写入元素之后直接按原字段的原子存储规则更新计数，中间没有调用或安全点，也不会从头重放。回归用例见 `src/tests/basic/guarded_append.z42`，计时场景见 `src/benches/scenarios/40_guarded_append.z42`。
