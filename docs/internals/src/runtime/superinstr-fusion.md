# 超级指令融合（super-instruction fusion）

> 代码位于 `src/runtime/crates/z42-interp/src/`。融合规则见 `fusion.rs`，函数计划见
> `runtime/mod.rs`，预解码和执行见 `exec/scalar.rs`、`exec/mod.rs`。

## 为什么

解释器每执行一条 IR 指令都需要分发一次。若基本块的最后一条指令已经能确定下一块，
就可以在写回结果后直接转移控制，省掉终结子的独立分发。规则同时适用于前向跳转和回边。

## 基本块入口的标量指令

启用类型化融合时，解释器在准备函数时将每个基本块开头的连续标量操作解码到
`PreparedPlan.program`。解码使用已有的寄存器类型信息区分有符号与无符号的除法、取余、右移和比较。
直线代码与分支使用同一套规则，无需判断是否存在循环。比较与条件跳转可以共用一次分发，
比较结果仍写入目标寄存器。跳转经过原有的安全点和 OSR 检查。

当标量前缀覆盖整个块且最后一条是二元运算时，预解码器把已解析的无条件跳转目标
存入该运算的指令槽。先读取操作数，再写入结果，最后交给 `take_branch` 处理跳转。
空块保留独立跳转。没有后继跳转的二元运算使用 `u32::MAX` 表示继续分发。

每个槽最多 16 字节。块入口用 32 位索引，二元运算的源寄存器编号和融合比较的寄存器编号、
分支目标用 16 位索引。所有缩窄转换都检查范围，整数值保持原有精度。
若二元运算的源编号过大，该处转入通用路径。若块入口或融合比较无法编码，整个函数沿用通用路径。

遇到未支持的操作、寄存器读取失败、整数标签不匹配或除数为零时，解释器从该条 IR 开始执行块内剩余部分。
已完成的写入不会重放。调试执行和从块中途恢复直接使用原有路径。预解码表只在解释器内使用，
不改变字节码格式。实现见 `z42-interp/src/exec/scalar.rs` 和 `z42-interp/src/exec/mod.rs`。

## 通用路径的块尾融合

解释器准备函数时，`plan_ir_tails_with` 按块识别 `CmpBr` 和 `AddBr`。
预解码和标量返回分析共用这份计划。若所有块都未命中，准备完成后释放空表，
执行时通过 `get(block_idx)` 将缺失的表项视为未融合。

普通入口和异步恢复共用 `execute_blocks`。从块内恢复时，通用路径只执行恢复点之后尚未完成的部分。
若起点已到终结子，跳过整条融合指令，只执行终结子。调试模式逐条执行原始 IR。

## CmpBr

当基本块以比较结束且条件跳转直接读取比较结果时，解释器计算布尔值并写回目标寄存器，
同时用该值选择后继块，省去重复读取。若两个源寄存器都标为整数且启用了类型化融合，
通用路径会在两个值的标签均为 `I64` 时调用 `eval_cmp_i64`，否则使用 `eval_cmp_val`。
任一操作数标为 `U64` 时按无符号域比较。

## 整型 AddBr

循环体末尾常用 `add %i, %i, %one` 更新计数器，再用 `Br` 跳回条件块。只有两个源寄存器的
`reg_types` 都是整型、分支目标已解析且启用类型化融合时，解释器才生成 `AddBr`。
解释器先读两个源值，确认都是 `Value::I64` 后用 `wrapping_add` 写回目标寄存器，允许源和目标重叠。
普通 `Add` 和融合的 `AddBr` 共用加法处理函数。运行时类型不匹配时，直接在原指令位置执行动态加法，保留异常处理和错误位置。
普通调用和异步恢复共用执行循环，按需读取当前基本块和融合信息。调试和非调试模式各自生成独立的循环。

`AddBr` 与 `CmpBr` 共享回边处理。结果写回后才检查安全点并尝试 OSR。调试器接管时逐条执行。
从块中间恢复时，首块只执行恢复点开始的原始指令，避免恢复到终结子时重复递增。
`Z42_FUSION_DEBUG=1` 单列 `AddBr` 计数。`Z42_NO_TYPED_FUSION=1` 禁用 `AddBr` 并保留非类型化
`CmpBr`，`Z42_NO_FUSION=1` 关闭全部融合。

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

## 解释器中的数组追加

`z42-interp/src/fusion.rs` 在准备函数时按 IR 数据流识别两参数方法。入口读取同一个对象的计数和容量，比较相等后分支。只融合不相等时的完整返回块，即读取数组、按原计数写入参数、将原计数加一并写回、返回 void。匹配不依赖类名或字段名。只有匹配的方法才额外分配四个字段缓存指针的记录。

直接调用先完成目标解析、调用屏障和分层编译判断。命中融合路径时直接读取调用方寄存器，省去被调函数建帧和参数复制，保留调用方根和正常的调用后安全点。调试、方法类型实参、引用参数、异常表、方法标志、关闭融合或关闭类型融合都会禁用这条路径。计数必须是 int，且小于容量。字段缓存必须命中当前对象，读写计数必须指向同一个单元。数组写入复用原有的紧凑基本类型、值类型和边界检查。任一检查失败都从入口执行原 IR，扩容分支、引用写屏障和越界异常仍由原路径负责。

所有可能失败的检查都在首次写入前完成。写入元素之后直接按原字段的原子存储规则更新计数，中间没有调用或安全点，也不会从头重放。回归用例见 `src/tests/basic/guarded_append.z42`，计时场景见 `src/benches/scenarios/40_guarded_append.z42`。
