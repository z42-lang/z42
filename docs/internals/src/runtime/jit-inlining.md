# JIT 内联与操作快路径

> **代码** `src/runtime/crates/z42-jit/src/translate/` · `src/runtime/crates/z42-rs/src/engine/native/helpers/` · `src/runtime/src/exec/ir_lower/`
>
> **相关** [惰性逐函数 JIT](jit.md) · [方法派发、JIT 桥接与内建调用](dispatch-and-jit-bridge.md) · [解释器和 JIT 的共享语义](interp-jit-semantics.md)

生成码在守卫成立时直接执行常见操作。守卫失败时交给运行时 helper，保持同一套派发、初始化和 GC 语义。

## `[Native]` 包装函数短路（`exec/call/forward.rs` / `DispatchService::call_forward`）

`[Native("__x")] extern` 方法的包装函数（`%d = builtin __x(%0, …); ret %d`）在两个引擎里都按函数折叠：
调用解析到它时直接从调用者寄存器跑 builtin，不建包装函数的帧。识别规则、为什么在 VM 链接期而不在编译器里做、
栈回溯怎样保持不变（无帧 + 失败时现算行 / 轻帧），见 [native ABI §6.4](native-abi.md)；识别与执行的代码
在 `exec/call/forward.rs`，两个引擎共用。

JIT 这一侧：

- **已编译的包装函数**：`JitRuntime::resolve_slot_slow` 把函数自己的折叠结果（`Function::forward`，
  `exec::call::forward::forward_of`）抄进 `FnEntry::forward`；`jit_call` 的 `call_compiled`（模块初始化 /
  cctor 屏障之后）与 `jit_vcall` 的 `invoke_entry` 见到它、且实参个数等于形参个数（不靠默认值补位）时，
  经 `runtime::forward::call_forward` → `exec::call::forward::run_folded` 派发。
- **冷的包装函数**（还没编译、走解释器的那条路：`call_interp` / `invoke_interp`）同样折叠。
- 结果写 `dst`（void 写 `Null`，与包装函数 `ret` 的效果一致）；失败经 `abi::error::raise`（与解释器同一个出口）
  变成异常或致命错误，`raised_into_exception` 把它挂到 pending 槽。
- 调用点偏移在短路**之前**就盖到调用者帧上（`set_top_frame_pc`），trace 里调用者那一行指向这次调用。

## JIT 虚调用命中已编译方法

没有方法类型实参的 `jit_vcall` 和解释器共用 `z42_rs::engine::layout::try_inline_vcall_ic`。
JIT 只对普通堆对象尝试该路径。站点缓存按接收者类型返回函数编号，JIT 先用
`peek_fn_by_id` 读取已发布的编译入口，未发布时再经 `resolve_fn_by_id_tiered` 递增分层计数并在达到阈值后编译。
若已编译入口带有 `scalar_leaf` 且参数匹配，直接求值写回目标寄存器；否则在非 `core_vcall` 且参数数量吻合时，
调用者先记录指令位置，再用 `call_with_args` 传入接收者和参数。
这条路径仍然登记栈帧和 GC 根，沿用直接调用的返回、异常和挂起处理。

缓存未命中、入口未发布、参数数量不符或接收者不适用时，Core 负责解析和分层。
泛型方法调用仍走 `jit_vcall_mta`。原生包装与单字段读取沿用 Core 的专用路径；
单块整数虚方法由 `z42-abi` 共享识别并直接在解释器与 JIT 内求值。
函数链接状态中的 `ForwardShape` 复用同一份缓存记录字段读取或整数运算，函数定义变化时失效。

## 整数虚方法的短路执行

单块整数叶方法的形状识别与求值位于共享 `z42_rs::engine::scalar::ScalarIntLeaf`：
若目标方法只有一个基本块、无方法型参和异常表、无禁止内联或间接返回/可变参数，且仅返回单个整数常量（0 参 `Const`）或仅加载一个整数常量并对其与唯一的整数实参执行加、减、乘、按位与、或、异或中的一种后直接返回（1 参），则缓存该运算形状。

- **解释器侧**：`PreparedPlan` 在准备阶段通过 `ScalarReturn` 统一识别并承载静态与虚调用纯标量叶（`VCallLeaf`），不额外增加 `PreparedPlan` 的内联体积。扁平字节码循环在站点 `VCallIc` 命中普通堆对象后（0 参单字段读取未命中时，或 1 参整数实参），若目标计划带有匹配的虚调用叶，直接以 64 位回绕运算求值并写回目标寄存器，随后在本地 safepoint 预算上扣减，不再经 Core 派发服务往返或建立被调帧。
- **JIT 侧**：`FnEntry` 在编译目标函数时记录 `scalar_leaf`；同时 `LazyCompiler` 为每个符合条件的 0 参/1 参整数虚调用站点分配 4 槽 64 位无锁内联 PIC（每槽打包 `(type_id: u32, op: u4, imm: i28)`，`Sub(k)` 在 `-k` 落入 `i28` 时归一化为 `Add(-k)`，空槽哨兵为 `u32::MAX`）。热循环直接内联探测这 4 个槽位并就地求值写回目标寄存器，完全省去 `jit_vcall` 跨 C-ABI 帮手调用；仅在 PIC 未命中、槽满或立即数超出 `i28` 时落入冷块 `jit_vcall_leaf` 求值并按需填槽。
- **冷目标与回落**：首次派发、缓存未命中、目标尚未分层或被 Core 截留时，仍由 Core `exec/call/forward.rs` 按相同规则处理并回填站点缓存。读取完成后才写回结果，因此实参和目标寄存器可以相同；短路不跨接收者缓存计算结果。

生成扁平 IR 时，Core 仍保留运行时标志 `IR_METHOD_FLAG_VCALL_FORWARD` 标记需要走共享派发服务的其它快路径（如单字段读取与原生包装）；该标志不写入包，执行时仍检查实际目标。

缓存未命中、接收者不是普通堆对象、实参不是整数、寄存器类型缺失、方法带类型参数或异常表、
间接返回、可变参数、禁止内联或优化、挂载调试器时，保留普通调用路径。
可能抛错的除法和取余也保留普通调用，以维持异常与栈回溯语义。

## 单字段读取方法短路

解释器与 JIT 在直接调用完成初始化检查、或虚调用选定实际目标后，可折叠单块实例方法。方法只从接收者
寄存器读取一个字段并返回该值。运行时按函数定义缓存形状，使用原字段访问及其 inline cache 读取当前值。
JIT 虚调用在选择目标函数后检查形状，符合条件时直接写入调用者的目标寄存器，省去被调函数的帧及层级查找。
普通调用路径处理带实参、方法型参、异常表、间接 struct 返回值或禁止内联的方法，以及空值和非堆对象接收者。

静态调用、虚调用与解释器派发把已绑定的方法型参借给当前编译帧。OSR 接续借用原解释器激活的列表。编译缓存不保存该借用，非泛型调用使用空切片。编译后的 `MethodTypeArg` 和 `MethodDefault` 复用解释器的类型解析和默认值操作，缺失的实参继续得到合成 `T` 或 `Null`。静态和虚调用用同一绑定环境替换转发的类级和方法级标记，派发缓存仅记录调用目标。方法级 `ArrayNew` 从同一激活读取实参，并复用解释器的布局、默认值及元素类型解析。对象构造也在每次执行时替换方法和类的类型标记，包括嵌套泛型实参。`is` 和 `as` 共用解释器的目标绑定逻辑，动态目标使用本次调用的类型键。编译站点只缓存标记分类，不能沿用上次调用绑定的具体类型。

虚调用站点还可记录首个匹配的标量读取。只有常规派发缓存已记录目标、接收者拥有完整布局、字段访问缓存有原生
标量位置时，才在同一原子字中发布接收者 TypeId 与字段位置。解释器命中后走普通标量字段读取。JIT 在返回寄存器有
对应标量类型时复用 `FieldGet` 的机器码守卫与加载。接收者或字段类型失配时，调用点沿虚派发路径执行。

带已绑定目标的直接调用也可用标量守卫。编译调用方时保留目标函数的读取缓存，即使 getter 尚未编译。
普通调用通过包与类型初始化后，在函数上记录当前初始化代际。首次成功读取发布接收者 TypeId 与标量位置。
机器码同时检查当前代际、歧义标记、接收者及字段槽。任何失配交给原调用路径。原生读取保留调用后的 GC safepoint。

## 字符串原语内联

> `translate/str_intrinsics.rs`（识别 + 发射）、`jit/compile/lookup.rs`（`StrIntrinsic` / `ForwardLookup`）、
> `object::string::jit_layout`（生成码读取字符串块的布局接口）。

上一节的短路之后，`s.Length` / `s[i]` / `s.CharAt(i)` 每次仍是一次 helper 调用：把实参克隆进
`SmallVec`、按 id 派发 builtin、把结果装回 `Value`。字符串处理循环（逐字符扫描、`StringBuilder`
每次 `Append` 读 `value.Length`）里这就是全部成本。而对一个块头带「全 ASCII」位（[gc-tuning.md](gc-tuning.md)）
的字符串，答案只是两三次 load——翻译器直接把它们发出来。

**哪些调用点**（按被调方**转发到的 builtin** 识别，不按名字）：

| 成员 | z42c 发出的形状 | builtin |
|---|---|---|
| `s.Length` | `vcall %s.get_Length()` | `__str_length` |
| `s[i]`（含 `foreach (char c in s)`） | `call @Std.String.get_Item(%s, %i)`（形状 2 转发） | `__str_char_at` |
| `s.CharAt(i)` | `call @Std.String.CharAt(%s, %i)` | `__str_char_at` |

- **静态 `Call`**：调用点的 token 在翻译时已绑定（经过解释器的调用点都已绑定；没绑定的照常发 helper），
  被调方是 `__str_length` / `__str_char_at` 的转发包装（形状 1 或 2），且其属主类型已加载、没有静态构造器。
- **`VCall`**：接收者静态类型是 `string`，且 `Std.String.<method>`——`resolve_vcall` 对字符串接收者探的
  第一个候选——是上述转发包装。查找只读已登记的函数（`probe_loaded_function`），翻译期不加载包、不跑初始化器。
- 索引实参的静态类型须是整数（读它的 i64 载荷）。

**快路径条件**（任何一条不满足 → 跳到该调用点原封不动的 helper 序列）：

```text
tag(recv) == Str                          // null / 别的值 → helper（同一条异常）
[仅静态 Call] 包初始化门关闭               // ctx.cctors 的 module_pending | module_failed == 0
hdr = payload(recv) & HANDLE_ADDR_MASK
hdr.type_tag & ASCII_BIT                  // 非 ASCII 或「未知」→ helper
len = hdr.size
Length → dst = I64(len)
CharAt → (u64)i < len ? dst = Char(hdr.data[i]) : helper   // 负下标按无符号比较也落 helper
```

- **回落即等价改前**：慢路径就是原来的 `jit_call` / `jit_vcall` 序列，所以 null 接收者、非 ASCII、越界、
  负下标的结果与异常文本都和改前、和解释器逐字相同。
- **屏障**：`jit_vcall` 不跑屏障，`VCall` 形无需门。`jit_call` 先跑包初始化屏障、再跑被调方类型的
  cctor 屏障。后者对无静态构造器的属主恒为空操作（翻译期 `callee_owner_init_free` 判定）；前者当且仅当
  没有待跑或失败的包初始化器时为空操作——快路径直接读这两个计数（上下文参数的 `JitHead::cctors` 指向本 VM 的
  `CctorRegistry`，上下文构造时写定，不为空）。注意不能用 `any_cctor_pending`
  作门：程序里只要有一个没被触达的静态构造器它就恒真，快路径会形同虚设。
- **GC**：快路径不分配、不经 safepoint，接收者句柄一直在帧寄存器里（根），非移动堆 ⇒ 块在这几次 load
  之间不会被回收或移走。快路径也不盖调用点偏移、不做 `Call` 之后的 safepoint：没有进入任何 z42 帧，也不会抛。
- 目标寄存器总是写内存（`TAG_I64` / `TAG_CHAR` + 载荷）。`Call` / `VCall` 不参与块内整数缓存与跨迭代驻留，
  翻译前缓存已 flush，所以与 `RegCache` 无交互；代价是循环下标仍走内存，是下一步可挖的地方。
- 只在 64 位目标发射（`jit_layout` 按 8 B tagged 句柄写死）。解释器没有对应快路径：它只跑冷代码。
- **配套：`char` 比较原生化**（`translate/compare.rs::emit_char_cmp`）。取出来的字符紧接着就是
  `c == '7'` / `c >= '0'`，两侧静态类型都是 `char` 时按码点无符号比较（即 `semantics::numeric_{eq,lt}`
  对两个 `Value::Char` 的语义），运行期两侧 tag 都是 `Char` 才走快路径，否则仍调 `jit_eq` … `jit_ge`。

**效果**（release，5–7 次交错取中位，load 4–10）：微基准（1000 万次）`s.Length` 143 → 40 ms、`s.CharAt(i)`
330 → 95 ms、`s[i]` 327 → 94 ms；`str_builder`（100 万次 Append ×3 + 逐字符扫描）1012 → 547 ms，其中扫描段
493 → 63 ms，拼接段 537 → 480 ms（`Append` 读 `value.Length`）；采样里字符串成员的派发从 34% 降到 4%。
z42c 自举整工作区构建（`--jobs 1`）13.38 → 13.01 s，产物逐字节相同。剩下的成本在 `Append` 本身——脚本方法调用的
帧、`string[]` 的写屏障与扩容拷贝——以及 GC，不在字符串原语里。
单测 `translate/str_intrinsics_tests.rs` 逐例比对 interp / jit 并断言走了哪条路径；
golden `src/tests/strings/str_intrinsics_jit` 覆盖真实编译器与标准库下的同一组成员。

## 动态类型站点的算术 / 比较 guard 内联

> `translate/arith.rs::emit_arith_guarded_binop`、`translate/compare.rs::emit_cmp_guarded`（发射）、
> `crates/z42-rs/src/engine/native/helpers/arith.rs::jit_eq_str` / `jit_add_str`（窄 helper）、单测 `exec/engine_parity_tests/arith_guard_tests.rs`。

静态类型谓词（`is_int_typed` 等）覆盖不到的站点——`reg_types` 为 `Unknown` / 混合的寄存器上的
`Add`/`Sub`/`Mul`/`Eq`/`Ne`/`Lt`/`Le`/`Gt`/`Ge`——此前整族落到胖 helper（`jit_add` 等：frame/ctx/dst/a/b
五个参数 + tag 匹配分派）。这类站点在动态语言风格的负载里占大头（编译器自身的名字比较、判空、拼接）。
guard 内联按**运行期寄存器 tag** 逐站点分派常见形态，未命中走原 helper 不变：

- **双 `I64`**（全部九个操作码）：load 两个 i64 载荷、原生 `iadd`/`isub`/`imul`/`icmp`（wrapping /
  signed，与 helper 快路径同一条语义）、直写结果槽。
- **双 `Str`**（仅 `Eq`/`Ne`/`Add`）：`Eq`/`Ne` 调窄 helper `jit_eq_str(pa, pb)`——内容比较（`Str: PartialEq`）
  且省掉五参 marshal 与 tag 分派；`Add` 调 `jit_add_str(ctx, pa, pb, pdst)`——同一个 `alloc_str_concat2`
  融合分配。窄 helper 收**寄存器槽地址**（guard 的 tag load 已算好）而不是 frame+索引，非 Str 组合按防御臂
  处理（`eq_str` 回 `numeric_eq`）。
- **恰一侧 `Null`**（仅 `Eq`/`Ne`）：`Null` 不参与 `numeric_eq` 的任何数值加宽臂，跨 variant 相等恒为
  `false`（`Value: PartialEq` 的 `_` 臂），`p == null` / `p != null` 就地折叠成常量。
- 混合数值（`I64`/`F64`/`Char` 交叉）、装箱整数、`BoxedStruct` 深比较等一律落回胖 helper——语义
  （透明拆箱、NaN unordered 等）全部保持在 `semantics` / `Value: PartialEq` 单点。

**不变式**：每个 guard 命中路径与胖 helper 的对应臂**字节等价**；guard 未命中 = 原调用序列原样。
块分裂模式与 cache 一致性论证与 `emit_char_cmp` 相同：站点入口时块内整数缓存已被驱动层 flush
（比较 / 算术属 non-participating 指令），快慢两路都直读直写内存、不建缓存条目。
单测 `arith_guard_tests.rs` 用空 `reg_types` 的手工 IR 把每个 guard 形态与回落形态（双 Null、混合数值、
Str+int 拼接、Str 与 int 排序比较）逐例双引擎对照。

## 字段访问：原生 4 槽多态字段 IC

> `translate/field_ic.rs`（4 槽 PIC 守卫、读写、引用写的屏障判定）+ `translate/hoist.rs`（循环内的守卫 hoist）+
> `metadata/dispatch/ic.rs`（`FieldIc` 载荷）+ `object/storage.rs`（`obj_jit_layout`）+
> `object/value/ref_word.rs`（种类表）。慢路径：`crates/z42-rs/src/engine/native/helpers/object_field.rs`（`jit_field_get` / `jit_field_set`，
> 经 [objops](interp-jit-semantics.md#对象操作objops) 与解释器同一份语义）。

### 为什么

字段读写若每次走 helper，就是一次 native→Rust 调用 + 名字 / IC 解析 + 单元分派；字段密集的代码（z42c 的语义分析、
对象图遍历）里这层桥是 JIT 的主开销。站点的 `FieldIc` 本来就缓存了最多 4 个「这个类型的这个字段在哪」，生成码直接探测它们即可。

### IC 载荷

`FieldIc` 每个 entry 是一个 `AtomicU64`：高 32 位接收者的 `TypeId`，低 32 位 `FieldLoc` = `offset:16 | width:8 | kind:8`。
`kind` 是基元的精确 `TAG_*`（宽度随之确定）、`KIND_REF`（8 B 引用字）、`KIND_TPARAM`（型参单元，`offset` 存字段下标——
它有两个坐标）或 `KIND_STRUCT`（内联 struct 根）；空 entry 的 kind 字节是 `KIND_NONE`（0xFF）。一次安装、一次读取，
(TypeId, 载荷) 永远成对。解释器与 helper 共用同一组 entry：命中直接得到单元，不查名字、不走布局；未命中按名字解析、
装 IC（`objops::field::resolve`）。偏移超过 16 位的字段不缓存，照旧按名字。

### 内联序列（每个访问）

编译期按站点寄存器的静态类型定出期望的单元种类（`InlineCell::of_reg`）：`dst`（读）/ `val`（写）是 `I8..U64` /
`F64` / `Bool` / `Char` → 该基元的 `TAG_*`；是 `Ref` / `Str` → `KIND_REF`（同样适用于单字段直读 getter 短路）；其余（`F32`、擦除的 `T`、`Unknown`）只走 helper。

```text
  tag(regs[obj]) == Object ?                          ─ 否 → helper（null、string、栈对象……）
  hdr  = payload & HANDLE_ADDR_MASK                     对象块头
  tid  = load32 [load64 [hdr + 16] + type_id_offset]    对象头的 TypeDesc → TypeDesc::id
  want = tid << 32 | kind
  e0   = load64 [ic + 0]                                热路径优先探测 entry 0
  (e0 & GUARD_MASK) == want ?                         ─ 否 → 冷块顺序探测 entry 1..3 → 仍失配走 helper
  cell = hdr + 16 + (e >> 16 & 0xFFFF)                  字段单元
```

- **读**：基元按宽度普通 load（x86-64 / AArch64 上即 relaxed 原子）后按符号性扩展进寄存器；引用字 `atomic_load`（acquire），
  `KIND_TO_VALUE_TAG[raw & 7]` 打 tag，种类 7（装箱值）回落 helper。
- **基元写**：截断到字段宽度普通 store，无屏障。
- **引用写**：`VALUE_TAG_TO_KIND[tag]` 编码寄存器（`null` 的字是 0；基元、栈句柄、`FuncRef` → helper），然后：
  SATB 标记进行中（`satb::marking_heaps_addr` 的计数非 0）→ helper，被覆盖的旧字要记；否则若堆是分代模式、属主的
  `gen_age ≥ promotion_age` 且未在记忆集里、值是堆引用且年轻（或是数组——年龄在另一种头里）→ helper，由它写入并把
  属主加入记忆集；其余情况内联 release store（AArch64 `stlr`，x86-64 普通 store）。判定全部发生在写之前，所以要屏障的写
  整条走 helper，与解释器同一路径。两个判定字节的地址来自 `Heap::jit_barrier_bytes`（GC 模式、晋升年龄，随堆存活）。

`FieldGet` / `FieldSet` 与循环外提探测 `FieldIc` 的全部 4 个槽位（槽 0 在热块、槽 1..3 在冷块）；单字段直读 getter 与虚调用单字段读取绑定的是单个 `FieldIcEntry`，仅探测 1 槽。站点没有 IC（函数没有解析表）时整条走 helper。只支持 64 位目标（`obj_jit_layout` 按 64 位句柄写）。

### hoist：只给循环内、接收者不变的访问

接收者寄存器在整个函数里没有任何指令写它（异常处理的 catch 寄存器也算写），且访问位于循环内（某条回跳的目标与源之间的块，
`loop_blocks`）时，入口块对每个 (接收者, 字段, 种类) 把上面的 4 槽守卫内联求一次，得到 `(hdr, off)`——4 槽当时还对不上就是
`off = -1`。之后每个访问 `off ≥ 0` 直接进单元访问，否则走自己的守卫。hoist 不调任何 helper，所以 IC 还冷的第一次激活只多
几次 load；不在循环里的访问（getter）不 hoist。指针在整个激活期有效：接收者被帧寄存器持活，对象块不移动。

对于在入口分支之后或外层循环体内才赋值的局部数组寄存器（因此无法在入口块全函数外提），`LoopHoistPlan` 基于支配树识别拥有唯一可达外部 preheader（且满足 OSR 支配与无异常处理器约束）的自然循环，在 preheader 末尾对循环内不变的打包数组（`jit_array_data_opt`）与引用数组（`jit_array_ref_data_opt`）做作用域外提（`ScopedHoists`），供该循环体内的 `ArrayGet` / `ArraySet` / `Length` 直接复用；字段守卫仅在入口块做全函数外提，避免首次执行或 OSR 冷 IC 时在循环内落入持久 `off = -1` 路径。

### 正确性靠的不变式

- 句柄位逐位等于寄存器 payload；对象块头 + 对象头 + 字段的偏移、`TypeDesc::id` 经 `Arc` 的偏移、块头里年龄 / 记忆集位的位置
  都由 `storage_tests::jit_layout_matches_the_accessors` 对照 Rust 访问器钉住；两张种类表由 `ref_word_tests` 钉住。
- 一个 `TypeId` 只对应一种布局（继承 fixup 出的描述符同 id 同布局；`assert_field_ic_loc` 在 debug 构建的每次 IC 命中复核）。
- load / store 与守卫之间没有 safepoint。
- 解释器与 JIT 的值、异常文本逐条一致（`field_ic_tests` 对照解释器；屏障测试证明内联写入的老→新边在下一次 minor 后仍在，
  并以不发屏障的同一条边会丢作反证）。

### 数组元素的引用读（REF / MIXED 数组）

字段引用读的同一套「acquire-load + 查表」也用于 `ArrayGet`：`dst` 是整 `Value` 寄存器（`IrType::Ref` / `Str` / `Unknown`，即擦除的 `T`）
且数组寄存器从不被重赋值时，入口块调一次 `jit_array_ref_data_opt` 给出 `(基址, 长度, 步长)`（`hoisted_ref_arrays`）——
REF 数组步长 8（每元素一个引用字）、MIXED 数组步长 16（型参单元，标签字在前）、其它数组（含按基元实参零值分配的
MIXED 数组）步长 0。不 hoist 的访问（`List<T>` 里每次重新取的 `this.items`）直接走 `jit_array_get`：每次访问再调一次
取数 helper 不比 `jit_array_get` 便宜，数组装的是基元时还要再调一次（实测 `List<int>` 遍历慢 12%）。内联码：步长 0 或越界 → `jit_array_get`（同一异常）；否则
`raw = atomic_load(基址 + i·步长)`，按 `KIND_TO_VALUE_TAG[raw & 7]` 打 tag；种类 7 盒子与 MIXED 的基元标记字
（低 3 位 0、整字非 0：`PRIM(k)` / `NULL(k)`）回落同一 helper。数组元素写一律走 `jit_array_set`（要写屏障），
PRIM 数组的读写内联（`object::packed_array_data`）不变。

## 类型测试与转换：16 槽 `JitTypeCheckIc` 与 `BrCond` 融合

> 代码：`crates/z42-rs/src/engine/native/ic.rs`（`JitTypeCheckIc` / `JitGenericTypeCheckEntry`）、
> `crates/z42-jit/src/translate/object.rs`（`emit_type_check_ic_probe` / `emit_is_instance_ic` / `emit_as_cast_ic`）、
> `crates/z42-rs/src/engine/native/helpers/object.rs`（`jit_is_instance_ic` / `jit_as_cast_ic`）。

对不含动态泛型标记（`$mta:` / `$cta:`）的 64 位 `IsInstance` / `AsCast` 站点，`LazyCompiler` 为每个站点分配一个驻留的 16 槽 `JitTypeCheckIc`：

- **普通对象（`OBJ_META_BIT == 0`）**：按 `tid & 15` 直接映射探测单字 `plain_slots[idx]: AtomicU64`，编码 `((tid + 1) << 1) | matched`（`0` 为空槽）。单次对齐 64 位读写在 x86-64 / ARM64 上均无撕裂、零内存屏障。
- **擦除泛型对象（`OBJ_META_BIT != 0` 且偶数 interned `TypeArgs` 指针）**：从对象尾部的 `ObjMeta` 读出 `meta_ptr`，以 64 位 Fibonacci 乘法混合 `((meta_ptr * 0x9E37_79B9_7F4A_7C15) >> 60) ^ tid` 作为起始槽位，对写一次的 16 槽 `generic_slots: [AtomicPtr<JitGenericTypeCheckEntry>; 16]` 做有界线性探测（通过硬件地址依赖在 ARM64 与 x86-64 上安全读出 `(meta_ptr, tid, matched)`，无额外屏障；同一站点最多 16 种擦除泛型实例化零冲突命中；带原生载荷的奇数 `Box<ObjExtras>` 指针不入缓存，走 helper）。
- **`Null` 快路径**：`IsInstance` 直接返回 `false`，`AsCast` 直接写 `Null`；`AsCast` 命中后以无分支 `select` 写回原对象或 `Null`；紧邻 `BrCond` 且无其它内存读者的 `IsInstance` 直接经 `pending_br_cond` 融合，省去 `frame.regs[dst]` 内存写。

## 无参无构造器 `ObjNew` 单次 TLS TLAB 快路径

> 代码：`z42-abi/src/services/object.rs`（`ObjectService::obj_new_ctorless_fast`）、
> `src/runtime/src/metadata/dispatch/ic.rs`（`ObjNewSite::plain_alloc_meta`）、
> `src/runtime/src/gc/heap/alloc.rs`（`Heap::alloc_plain_object_tlab_fast_in_region`）、
> `src/runtime/src/exec/services/object/alloc.rs`（`obj_new_ctorless_fast`）。

对 0 实参、非泛型、堆分配的 `ObjNew` 站点，JIT 优先调用 3 参数的 `ObjectService::obj_new_ctorless_fast(ctx, site_ptr, &regs[dst])`：
站点已在 `ObjNewSite` 缓存完整 `TypeDesc`、初始化纪元、`ctorless` 标记和预打包的 `(payload, footprint, size_class)`，且无符号歧义 / 严格 OOM / 堆上限 / 采样器时，在**单次** `try_with_armed_tlab` TLS 查找内完成 `VarHoleStash` 优先复用或 dry-stash `VarChunkClaim` 线性分配并直接发布对象；任意条件不满足时返回 `1` 回落完整 12 参 `obj_new_frame`。

## 静态字段：内联的 `StaticGet` / `StaticSet`

> 代码：`src/runtime/crates/z42-jit/src/translate/static_field.rs`；屏障 `metadata/statics/fields.rs` 的 `ensure_static_field_init`；
> 单元 `metadata/statics/table.rs`。

### 为什么

每次静态字段访问都要先过类型初始化屏障（包初始化器 → 属主类型的静态构造器）。屏障的稳态判定若散在几个计数和属主缓存上，
生成码就只能每次调 helper；它是 z42c 剖面里仅次于字段访问的一层桥。

### 放行记录

屏障在字段单元里记下「上次判为空操作时的屏障纪元」（`StaticCell::ready`），纪元在任何能让放行过的屏障重新动作的事件后加一
（机制与事件清单见[静态构造函数的按类型初始化](static-ctor-init.md)）。于是稳态判定只剩两个字的相等比较，interp 与生成码
比的是同一对字，未放行时都进同一个 `ensure_static_field_init`。

### 内联序列（每个访问）

```text
  cell = <烘焙的单元地址>                          SegVec 分段只追加，单元从不移动；纪元地址同样烘焙
  load32 [epoch] == atomic_load32 [cell + ready] ?  ─ 否 → helper（跑屏障，结论稳定时记下纪元）
  读：w = atomic_load [cell]
      低 3 位非 0：引用字 → {KIND_TO_VALUE_TAG[w & 7], w & !7}；盒子（种类 7）/ FuncRef → helper
      0 或 NULL(k) → helper（null 读要确证字段声明，未赋值的值类型字段惰性补零）
      PRIM(k) → {PRIM_KIND_TO_VALUE_TAG[k], load [cell + 8]}
  基元写：寄存器 tag 与静态类型相符，且 [cell] == PRIM(k) → store [cell + 8]；否则 helper
  引用写：VALUE_TAG_TO_KIND 编码（基元、栈句柄、FuncRef → helper）；SATB 标记中 → helper；
      [cell] 是 0 或直接引用字 → CAS(读到的字 → 新字)，CAS 失败 → helper；已认领种类 / 盒子 → helper
```

- 读不看寄存器静态类型，按标签字动态解码；写按值寄存器的静态类型选形态：`I8..U64` / `F64` / `Bool` / `Char` 走基元写
  （`Bool` / `Char` 只取负载的低 1 / 4 字节），`Ref` / `Str` 走引用写，`F32`、擦除的 `T`、`Unknown` 只走 helper。
- 写入不需要分代屏障：静态字段是根，每次回收（minor 与 major）都扫一遍单元。SATB 标记中的引用写整条交给 helper，由它记下
  被覆盖的旧字。
- 引用写用 CAS：型参单元协议里「从未存过基元」状态出发的转移都是 CAS，并发的种类认领不会被覆盖。
- 槽号未解析的站点（没有解析表的函数）与 32 位目标整条走 helper。

### 正确性靠的不变式

- 单元里标签字 / 负载字 / `ready` 的偏移与编码由 `static_table_tests::jit_layout_matches_the_accessors` 对照 Rust 访问器钉住；
  纪元事件由 `cctor_tests::barrier_epoch_moves_on_every_invalidating_event` 钉住。
- 比较与访问之间没有 safepoint。
- `static_field_tests` 逐例对照解释器：每种值形态、种类变化装箱、未赋值值类型字段补零、首次访问恰好跑一次静态构造器
  （含多线程并发首次访问）、静态构造器抛异常后每次访问都抛且不重跑、新登记的静态构造器 / 重跑代际让记录失效、
  标记中的引用写走 helper。

## 位运算、显式字节序与 128 位 SIMD 原语内联

> 代码：`src/runtime/crates/z42-jit/src/translate/num_intrinsics.rs`；解释器对应实现 `src/runtime/src/corelib/core/{bitops,math,simd128}.rs`。

`z42.core` 中的纯数值硬件原语同时在 `IrInsn::Builtin`（同包内联或直接内建）和跨包 `IrInsn::Call`（命中无静态构造器属主的 `[Native]` 包装方法）两条路径上直接发射 Cranelift 原生指令，在 SSA 提升寄存器内完成求值，零 C-ABI 帮手调用：

- **标量位运算与高位乘 / FMA**：`BitOperations`（`__bitops_lzcnt32/64`、`__bitops_tzcnt32/64`、`__bitops_popcnt32/64`、`__bitops_rotl32/64`、`__bitops_rotr32/64`、`__bitops_bswap16s/16u/32s/32u/64`）与 `Math`（`__math_fma`、`__math_umulh`、`__math_smulh`）直降 `clz` / `ctz` / `popcnt` / `rotl` / `rotr` / `bswap` / `fma` / `umulhi` / `smulhi`，严格遵守有符号窄整数符号扩展、无符号窄整数零扩展到 64 位的 `Value::I64` 载荷不变式。
- **非对齐小端块读写（`BinaryPrimitives`）**：`__binprim_read_u{16,32,64}_le`、`__binprim_write_u{16,32,64}_le` 与 `__binprim_read_utf8_u64_le` 在内联校验句柄标签、打包 `ArrayMode::U8` 布局与单次 64 位无符号边界 `(u64)offset + W <= (u64)len` 后，直接在托管 `byte[]` 或字符串 UTF-8 数据首址执行单条非对齐小端加载/存储；`null`、非打包数组或越界统一跳入原慢路径 helper 抛出与解释器一致的异常。
- **128 位可移植 SIMD（`Vector128`）**：`__simd128_*` 原语将两个 64 位车道拼装为 Cranelift `I8X16` / `I32X4` 向量，发射原生 `iadd` / `isub` / `imul` / `icmp` / `ishl` / `ushr` / `vhigh_bits`（`pmovmskb`）/ `swizzle`（索引 `>= 16` 置零，双引擎逐位一致）并拆回 64 位结果槽。

