# 逃逸分析与栈上分配

> 待办：JIT 消费（JIT 忽略 `StackAlloc` 标志照常堆分配）、通用对象的字段敏感分析与标量替换仍待实现。
> **闭包**不在本机制内。生成 `MkClos` 的闭包仍在堆上分配（见末节）。

z42 的分配（`new Foo(...)` / `new T[n]` / `[a,b,c]`）默认走 GC 堆——region 分配锁 + 标记/清扫追踪
（profile 实测 interp 热路径 ~7% 在对象/数组分配）。其中相当一部分是**不逃逸的临时对象/数组**：只在
创建它的函数帧内被读写、从不流出。**逃逸分析**在编译期证明这一点，把这类分配改到**帧局部 arena** 上分配、
随帧退出即释放、完全绕过 GC。

本机制只覆盖对象与数组。**保留的闭包对象在堆上分配**（见末节「闭包：一律堆分配」）。编译期分析是一个**可扩展规则**的
pass，以 `OptSet` 位独立开关。

## 局部整数数组的标量替换

`IrArrayScalars` 在逃逸分析确认数组不逃逸后，检查至多 16 个元素的 `int[]` 和 `long[]` 字面量。
所有用途都必须在创建后的同一基本块内，且仅读取长度或已证明合法的常量下标。
元素源寄存器必须保持稳定。通过检查后，长度变为常量，取元素直接转换对应寄存器，解释器和 JIT 都无需创建数组。
有写入、动态下标或无法证明安全时保留原路径。

立即调用的 lambda 可在发射阶段直接传递标量捕获。下文的闭包堆分配规则针对仍生成 `MkClos` 的情况。

## 总览

```
z42 源码 ──z42c──> z42 IR ──[IrEscapeAnalysis]──> IR(部分 alloc 带 StackAlloc=true) ──zbc──┐
                                                                                          │
   ① 编译期分析（z42c.optimization，引擎无关）                                             │
      · 流不敏感 may-escape 过近似（CFG-free）                                             │
      · 角色感知「逃逸汇点规则表」（可扩展点）                                              │
      · ctor this-escape 单函数摘要（对象合格前提）                                        ▼
   ③ interp 运行时消费（interp-first；JIT 忽略 flag 照常堆分配）      ┌──────────────────────┐
      ObjNew/ArrayNew(StackAlloc) ──► VmContext 栈 arena ──► Value::StackObject/StackArray  │
      FieldGet/Set·ArrayGet/Set/Len 识别栈句柄                    GC 在 safepoint 扫 arena 作根│
      帧退出 pop_frame LIFO 截断 arena → 释放                     诊断：frame_id 校验悬垂句柄 │
                                                                └──────────────────────────┘
```

## 机制 / 实现

### 编译期：`IrEscapeAnalysis`（`z42c.optimization`）

**流不敏感 may-escape 过近似（CFG-free）**：逃逸是「该 reg 的**任一**使用是否到达逃逸汇点」——与控制流
顺序无关的 may 问题，线性扫全函数即安全过近似，无需 CFG / 支配域（区别于 LICM，也天然规避「异常边不在
CFG」的坑）。

**引擎 `ComputeEscapedRegs(m, f, table, markRefWriteback)`**（四步；`table`=跨过程摘要，解析 call 实参用）：
1. **Pass A**：逐指令 / 终结子，按操作数**角色**把「经逃逸角色读到的 reg」入种子集（透传 builtin `__cancel_shield_*` 自身不把操作数标逃逸）。
2. **Pass A′**：`ref`/`out` **形参写回汇点**（见下节；仅 `markRefWriteback=true` 时，即本函数内的栈分配判定）。
3. **跨挂起位点活跃（`IrSuspendLiveness.MarkLiveAcrossSuspend`）**：若函数含潜在挂起指令（不在 `NoSuspendTable`——含同模块已证明不挂起函数与跨包导入的静态非挂起函数集 `ImportedStaticNoSuspend`——内的 `Call`，以及 `VCall`、`CallIndirect` 与可挂起 `Builtin`），按基本块 CFG + 异常表（`IrExcEntry`）求反向活跃不动点，把任一挂起位点之后仍存活的全部寄存器（含形参槽）标入逃逸集——挂起退栈会截断帧局部 arena，跨挂起存活的对象/数组必须走 GC 堆，且跨挂起存活的形参经 `IrEscapeSummary` 自动传导到调用方阻止实参栈分配；在挂起前已死的对象照常允许 `StackAlloc`。
4. **Pass B**：copy 传递闭包不动点——`dst = copy src`，dst 逃逸 ⇒ src 逃逸（对象经 copy 流出）。

**角色感知逃逸汇点规则表（可扩展核心）**——逐操作数按角色分类。顺序即优先级：① 有摘要的静态调用 →
② **显式 neutral 白名单** → ③ 部分汇点（只标特定角色）→ ④ **兜底：经统一操作数接口（`IrInstr.ReadAt`）把
全部读操作数标逃逸**。neutral 必须显式登记；新增指令忘了登记 = 少一次栈分配机会，而非悬垂栈引用：

| 指令 / 终结子 | 逃逸角色（入种子） | 中性角色（不标） |
|---|---|---|
| `RetTerm` / `ThrowTerm` | 返回值 / 异常 reg | — |
| `FieldSet` / `StaticSet` / `ArraySet` | **value** reg | target / array / index |
| `ArrayNewLit` | 所有 **elems** | — |
| `CallInstr`（静态） / `ObjNew` 的实参 | **按 callee 摘要逐判**（跨过程，见下）；无摘要→全标 | callee 摘要说不逃逸的实参 |
| `VCall` / `CallIndirect` / `Builtin` / `CallNative` | 所有 args + receiver + callee（动态/原生，无摘要→全标） | — |
| `MkClos` | 所有捕获 reg | — |
| `AsCast`（结果别名）/ `ToStr`（调 ToString）/ `LoadLocalAddr`（取址）/ `IsInstance`※ / `Convert`※ | 其 Obj/Src/Slot | — |
| `FieldGet` / `ArrayGet` / `ArrayLen` | — | target / array / index |
| 算术·比较·位·移位·一元·StrConcat / `ArrayNew.Size` / Copy(Pass B) | — | 全部读操作数 |
| **规则表未列的任何指令** | **其所有读操作数（保守兜底）** | — |
| **被函数体重新定义过的参数槽**（Pass A′，非指令） | **该参数寄存器本身** | 从未被重定义的参数槽 |

> ※ `IsInstance.Obj` / `Convert.Src` 严格说中性（is-check / 恒等 convert 不泄露引用），但**有意标为逃逸
> 以收窄运行时触达面**——如此栈对象只经历 FieldGet/FieldSet、栈数组只经历 ArrayGet/Set/Len +
> FieldGet(`.Length`/`.Count` 经 FieldGet 路由)（+ Eq 走 `Value::PartialEq`），运行时无需为 IsInstance /
> `convert_value`（只 match 堆 Array/Object）补栈分支。代价：`p is T` / 引用恒等 cast 的操作数不栈分配
> （少量覆盖损失）。放宽 = 运行时补对应分支后移除该标记。

**铁律（对齐 LICM 的保守姿态）**：规则表**不认识**的指令读了目标 reg → **默认判逃逸**（over-approximate
安全兜底）。加精度 = 往规则表加/改一条分支，引擎（两趟）不动 —— 这是「后面可补规则」的落点。

### `ref`/`out` 形参的出口写回是逃逸汇点

**坑在于：callee 的 IR 里根本看不出哪个形参是 `ref`。** 运行时的 `ref`/`out` 走「入口 copy-in / 出口
copy-out」——`exec_function_body` 在入口把持 `Value::Ref` 的参数寄存器解引用成
底层值（于是 callee 的 80+ 个指令 handler 完全不必感知 `Ref`），`run_ref_writebacks` 在**每条退出路径**上
把该寄存器的**终值**存回 caller 的 lvalue。`Param.IsRef` 只影响 **caller** 侧发 `load_local_addr`；callee
的形参寄存器类型不变、没有任何一条指令把「写回」表达成汇点。

结果：`void Fill(ref string[] a) { a = new string[2]; }` 里那个新数组的**全部使用都在本帧内**，规则表逐条
看过去都是中性的 → 判不逃逸 → 栈分配在 `Fill` 帧 → 写回给 caller 的是一个**已退出帧的句柄**。caller 一读就
炸：

```
Error: stack-alloc array handle used after its creating frame exited (idx=0, frame_id=19)
```

**规则**：Pass A′ 把**凡被函数体重新定义过的参数槽**一律标逃逸。写回的值必是某条 def 的产物，挡住所有
def 就挡住了所有可能被写回的分配；从未被重定义的参数槽不标——它的终值就是入口值，本就来自 caller、活得
比本帧久，标了只会白丢精度。

**为什么不精确识别 `ref`**：IR 层没有这个信息，要么给 `IrFunction` 加一组 per-param 标志并一路串到 zbc，
要么按「被重定义」保守近似。选后者——代价只是「非 ref 形参被重新赋值时也会挡掉一次栈分配」（`n = n + 1`
这类形参推进，挡掉的是给该形参传新分配的调用方），换来的是不依赖任何新元数据、对 zbc 解码回来的 IR 也
同样安全。

**这条汇点只在本函数的栈分配判定里开，摘要不开**（`markRefWriteback` 参数）。摘要问的是「**传进来的那个
值**是否逃逸」——参数槽事后被重新赋值，与入参值的去向无关；在摘要里一并标，会把 `while (n != null) { n =
n.Next; }` 这类「循环里推进形参」的常见写法判成参数逃逸，白白让**所有调用方**的实参丢掉栈分配。

**但被 copy 进参数槽的那个值，摘要里必须标逃逸**（Pass A″）。`void Stash(Box p,
ref Box q) { q = p; }` 发射成 `copy q ← p`：写回 caller 的正是入参 p。摘要若在 `markRefWriteback=false`
时什么都不做 ⇒ 判 p 不逃逸 ⇒ caller 把 `new Box(7)` 栈分配后传进来 ⇒ 经写回落进 caller 的 lvalue、caller
帧退出后悬垂（`FieldGet: expected object, got Null`）。只标 **copy 的源**：非 copy 的定义（新分配 / 调用结果 /
字段读）产出的都不是入参值，与「入参是否逃逸」无关；copy 链由 Pass B 往回传。上面那条「推进形参」写法是
`FieldGet` 定义，不受影响。门：`src/tests/optimization/escape_summary_ref_writeback.z42`（与
`escape_ref_param_writeback/` 对称：那边 callee 分配，这边 caller 分配）。

> **为什么这类 bug 会活到 release 用户手上**：`emit-zbc`（golden 用例的编译路径）的默认优化集**减掉了**
> `StackAlloc`（会改 golden 字节），于是不带 `opt_all` sidecar 的用例在门禁里**不会开逃逸分析**。
> `opt_all` sidecar（`z42c emit-zbc --opt-all` → `Opt.All`）挂在 `src/tests/optimization/` 全体上，这类用例才真正
> 测它们声称要测的东西。见 `src/tests/README.md` sidecar 表。

### 🔴 `ref` 的调用点不可内联

上一节说「callee 的 IR 里根本看不出哪个形参是 `ref`」——**同一条信息缺口也影响内联器，而且更狠**。

`ref` 靠「callee **入口** copy-in / **出口** copy-out」实现。**内联把 callee 帧整个去掉了**
⇒ 没有入口做解引用、没有出口做写回 ⇒ 裸 `Value::Ref` 直接流进 body：

```console
$ z42c build project.z42.toml --release && z42vm dist/x.zpkg --mode interp
Error: type mismatch in arithmetic: Ref { idx: 0, frame_id: 1 } vs I64(1)
```

复现源就是仓库自己的 `src/tests/refs/ref_local`（10 行，`void Increment(ref int x) { x = x + 1; }`）。
**debug 通过、`--release` 必崩**；`--release --no-opt inline` 通过、`-O0 --opt inline` 复现
⇒ 单变量锁定 Inline。**interp 与 jit 都崩**。

**判据取调用点侧**：实参由**任一取址指令**产生就拒绝内联该调用点 ——

| 取址指令 | `ref` 指向 |
|---|---|
| `LoadLocalAddrInstr` | 局部变量 |
| `LoadElemAddrInstr` | **数组元素** |
| `LoadFieldAddrInstr` | **对象字段** |

⚠️ **三种必须全覆盖**：只判第一种时实测只有 **4/7** 个 refs fixture 转绿，后两种形态照旧崩。

⚠️ **既有的「被写形参材料化」救不了它**：`_writtenParamsAll` 给被写形参 emit
`copy (p+offset), arg[p]`，而那个 arg 装的就是 `Value::Ref` —— 材料化出来的是**一份地址的
副本**，不是被指向的值。它解决的是「别把写踩到调用方实参寄存器上」，与解引用无关。

**取舍**：这是**保守方向** —— 带 `ref` 形参的小函数从此不被内联（少一次优化机会），换来的是
不必给 IR 加 per-param `ref` 标志、**不动 zbc 格式**。另一条路是让内联器**合成** deref +
writeback（正确性更完整、工作量大得多、且大概要动格式）；若将来 `ref` 小函数的内联真成为
热点，那才是该做的事。与本页「铁律」同一姿态：**宁可少一次机会，不要错**。

**为什么容易漏**：`emit-zbc`（golden 的编译路径）默认优化集**关掉 Inline**，所以 `refs/` 类目的用例
须挂 `opt_all` sidecar 才会覆盖到。详见 [测试怎么跑](../devinfra/testing.md) 的 `opt_all` 一节。

### 跨过程参数逃逸摘要（`IrEscapeSummary`）

**动机**：单函数分析里「传进任何调用的实参」一律判逃逸 → 最常见的「造临时对象传给只读它的辅助函数」
（`sum += Dist(new Point(i,i))`）享受不到栈分配。跨过程摘要打破这条保守。

**摘要 = 逐函数逐参 bool**：`paramEscapes[f][i]` = 函数 f 的**参数槽 i** 是否逃逸（`ParamEscapeTable`：
funcName→`ParamFlags(bool[ParamCount])`）。参数槽↔寄存器：`IrFunction.ParamCount` **含 this**、参数槽 i =
寄存器 i（实例方法 reg0=this=槽0）——故「param i 逃逸」= `ComputeEscapedRegs` 结果的 `esc[i]`。

**模块单调不动点（`Compute(m)`）**：摘要互相依赖（f 调 g）+ 递归 → 乐观初始化全 `false`，反复对每个有体函数跑
`ComputeEscapedRegs`（用**当前**摘要解析 call 实参）、把逃逸的参数槽置 `true`（**只增不减**），无变化即收敛。
单调保证终止；混沌迭代序不影响最小不动点。**返回参数天然逃逸**（`RetTerm.Reg` 被标 + copy 闭包传导）。

**消费（`_markEscaping` 精化）**：`CallInstr` 实参 `args[i]→callee 槽 i`、`ObjNew` 实参 `args[i]→ctor 槽 i+1`
（obj_new 前置 this=槽0）——按 callee 摘要逐个判，摘要说不逃逸即**不标**。**soundness 底线**：callee 找不到
（跨包）/ 无体 stub / `VCall`·`CallIndirect`·builtin（动态/原生，无可靠摘要）/ 实参越出摘要长度（varargs）
→ 该实参**保守全标逃逸**。宁可多标绝不漏标（漏标 = 悬垂栈引用）。

**对象的 ctor this-escape 前提**（`_ctorThisEscapes`）：`new Foo(a,b)` 带 `this`(槽0)调 ctor，对象合格需
ctor 不泄漏 this = 摘要 `table[ctor][0]==false`（跨包/无体/静态 ctor→保守判泄漏）。**这是单函数
`_ctorLeaksThis` 的推广**——ctor 只是「槽0=this」的普通函数，this-泄漏是槽0逃逸的特例，已并入通用摘要。

**对象完整合格条件**（三者皆满足）：① 结果 reg 本函数内不逃逸（用摘要解析 call 实参）；② 单赋值 temp
（`defs==1`）；③ ctor 摘要槽0不逃逸。数组无 ctor，只需 ①②。

**无运行时改动**：跨过程只让**更多**对象标 `StackAlloc`；`StackObject` 早已跨帧（per-context arena，ctor 子帧
即先例）→ 传进 callee 帧经 FieldGet 照常解析；非逃逸参数在 callee 内只读/写字段（存出去=逃逸已排除）→ 触达面
不变。误判（漏标逃逸）由运行时 frame_id 悬垂校验当场报错兜底 + `--no-opt stack-alloc` 开/关对拍在测试期抓。

**接入**（`IrOptPipeline.Run`）：模块级 pass，跑在所有 per-函数变换 + inline **之后**（分析匹配最终执行的
IR）。只置 `ObjNew/ArrayNew/ArrayNewLit` 的 `StackAlloc` 标志、不改指令流 → 不影响其它 pass，单独开也正确
（`OptSet` D2 独立性）。`Opt.StackAlloc=64`，release 开 / debug(-O0) 关；CLI `--opt/--no-opt stack-alloc`、
toml `[optimize] stack-alloc`。**dump/golden 路径排除**（`Opt.All - Opt.Inline - Opt.StackAlloc`）——同内联，
跨函数变换会改 golden 字节且脆弱，由真实 release 自建 + 专项单测覆盖。

### IR / 格式

三个分配指令加 `bool StackAlloc` + zbc 编码尾 `u8`。**bump zbc 1.28→1.29
/ zpkg 0.33→0.34**（见[格式 bump 清单](../devinfra/format-bump.md)）。

### 运行时：per-context 栈 arena（interp）

**为什么 per-context 而非 per-frame**：`new Foo` 的 ctor 在**子帧**执行、`this` 作 `Value` 传入；per-frame
arena 索引在子帧里无意义。每个线程的 `ThreadExecState` 持有自己的 arena，构造器的子帧也能经同一执行状态
解析 `this`。

- **句柄**：`Value::StackObject { idx, frame_id }` / `Value::StackArray { idx, frame_id }`（各 8B 内联，
  不撑大 24B `Value`）。`idx` 指向执行状态中的私有 arena 槽。
- **分配**：解释器构造 `OwnedObject`，共享数组操作收集元素值。执行状态将数据写进对应槽，在锁内发布长度并返回句柄。
- **访问**：FieldGet/Set、ArrayGet/Set/Len 识别栈句柄，经执行状态校验槽与创建帧号。栈对象字段存堆引用
  **不发 GC 写屏障**（栈对象非堆槽；其堆字段由根扫描保活）。
  > ⚠️ **「识别栈句柄」必须覆盖每一个接受堆对象 base 的处理器，不只是 FieldGet/Set**
  > ——这是本页同一条不变量的**第三例**
  > （前两例：根扫描的两半、JIT/OSR 的镜像）。
  >
  > `StructFieldGetPrim` / `StructFieldSetPrim`（内联 struct 字段的叶子读写）各有一条
  > `Value::Object` 臂，却**都没有 `StackObject` 臂** ⇒ base 落到 `as_struct_ref` 兜底、抛
  > `StructFieldSetPrim base: expected a struct value (StructRef), got StackObject`。
  > 实测形态：**一个带 struct 字段的普通类**，`z42c build --release`（默认 `Opt.All`）后
  > `--mode interp` 运行**必崩**，栈帧指向 ctor 的 `this.Item = t`。
  >
  > 它容易漏，是三层遮挡叠加：① debug profile 不开优化 ⇒ 没有栈对象；
  > ② golden 走**默认 emit-zbc 优化集**（StackAlloc 关），只有挂 `opt_all` 的用例才覆盖，
  > 而优化类目的形状是为触发 pass 挑的，不含「带 struct 字段的普通类」；③ **JIT 侧是对的** ⇒ jit 泳道两边都绿。
  > 「两个后端只有一个错」是现有门禁最难发现的形状。
  >
  > 判据落在 `src/tests/optimization/stackalloc_inline_struct_field/`（带 `opt_all`，覆盖
  > prim 叶子读写 / **引用叶子**读写 / copy-out / 值语义传参）+ 单测
  > `stack_object_inline_struct_field_roundtrips`。两个 ref 分支都实测过是活码
  > （逐个插 `bail!` 确认被触达，不是写了不跑的代码）。
  **字段访问接单态 inline cache**：栈对象 FieldGet/FieldSet **复用堆路径同款
  `FieldIc`**（缓存 `TypeId→slot`）——`type_desc.id` 已解析、`field_index` 按类型定 slot，故 `(TypeId→slot)`
  缓存对堆/栈**同一份有效**。命中即直接 `slots[slot]`，跳过每访问一次的 `field_index` 字符串哈希查找。
  > 栈访问并非「非热路径、直接 hashmap 即可」：对象**传进 callee 反复读字段**时哈希查找主导，使
  > 栈分配在该模式下反被堆（有 IC）反超；接 IC 后栈字段访问≈堆。实测密集字段访问 8M：**interp +5%**（jit
  > 不受影响——JIT 忽略 flag、对象走堆、本就用堆 IC）。
- **数组元素宽度与长度上限**。分配时将解析后的 `ElemKind` 映射为 `ArrayMode`，与元素类型标识一起保存在 `StackArrSlot`。
  栈数组的槽位保存完整的 `Value`（16 B/元素），因此仅长度不超过 `MAX_STACK_ARRAY_LEN`（64）的数组才进栈 arena；
  更大的数组直接走打包堆数组，以保留 1–8 B/元素的紧凑布局、解释器与 JIT（含 OSR 继承）的内联快路径以及堆上限约束。
  填充值、字面量和下标写入都经过 `ArrayMode::stored_value`，
  与堆数组解码时共用整数宽度规则。这样 `byte[]` 的低 8 位零扩展，`int[]` 的低 32 位符号扩展，
  `long[]` 保留原值。覆盖见 `src/tests/operators/int_array_width.z42`。
- **生命期（LIFO 截断）**：帧入栈 `push_frame` 记录 arena 长度基线（`VmFrame::stack_obj_base/arr_base`）；
  帧退出 `pop_frame` 截断回基线，bulk-free 该帧的栈分配。嵌套（对象 ctor 里再 `new`）自然 LIFO 正确。
- **GC**：`Value` 的 `trace_children` 视栈句柄为叶。根扫描器在 safepoint 经执行状态访问栈对象的引用字段
  和栈数组元素。访问者在 arena 锁内运行，访问期间不能触发回收或重入 arena。
  > ⚠️ **「栈对象的字段」是两半，缺一即悬垂**：
  > **引用字段**（含内联 struct 的引用叶子）存在 `bytes` 里的 8 B 引用字或型参单元的标签字。堆一侧与 `StackArena::scan_roots` 都经
  > `ScriptObject::visit_refs` 同时读两半；若某处只读 `refs`——**一个不逃逸对象的数组字段
  > 就不被任何根覆盖**：minor 在其 owner 还活着时就把它扫了，槽位复用后旧句柄静默解析到新住户
  > （`ObjRef::borrow` / `ArrRef::borrow` 的 generation 守卫报 `use-after-finalize` panic；该守卫无条件生效，
  > debug 与 release 均 panic）。**新增任何「对象引用存放位置」的表示，必须同时更新堆遍历与每个
  > arena 根扫描**——两者是同一条不变量的两个端点。
- **JIT（新分配）**：读得进新 zbc 的 `StackAlloc` 标志但**忽略**——`ObjNew`/`ArrayNew` 照常堆分配
  （`translate.rs` "JIT ignores stack_alloc in v1"）。interp-first（准则 1）：优化只服务无 Cranelift
  兜底的 interp；`interp==jit` 靠「输出相同、表示不同」成立。
- **JIT（OSR 继承的栈句柄）—— 必须处理**：⚠️ 不能以为"一个对象整个生命期在同一引擎内 → JIT 永不遇到栈
  句柄"：**OSR 是函数中途 interp→JIT 切换**（`from_interp_regs` 拷
  `frame.regs`）。若 interp 段在**循环外**已栈分配一个对象/数组（`Value::StackObject/StackArray` 存于
  `frame.regs`），回边 OSR 进 JIT 后 JIT 代码会**继承并访问**该句柄。故 JIT 的字段/元素 helper
  **必须**镜像 interp 处理栈句柄：`jit_field_get`/`jit_field_set`（对象，复用 FieldIc、栈槽无 write
  barrier）与 `jit_array_get`/`jit_array_set`/`jit_array_len`（数组）各带一条 `StackObject`/`StackArray`
  臂，经执行层的共享字段和数组操作解析。原生字段 IC 的守卫（接收者不是 `Value::Object` → 慢路）与元素快路径的 hoist
  （`jit_array_data_opt`，对非堆 receiver 返回 `ptr=null`）都把栈句柄路由到冷 helper，故修 helper 即全覆盖。**漏这条 = OSR 下 `FieldGet/FieldSet/ArraySet…: expected object/array, got Stack*`
  崩**（默认 OSR 阈值高、`--release` 才开逃逸分析 → 平时 latent）。

### 诊断（栈分配出错要能第一时间知道）

栈分配的危险失败模式 = **悬垂栈引用**（逃逸分析误判 → 栈句柄活过创建帧 → 帧退出后被读）。静默即内存破坏。
多层防线把它变成**明确报错**：

1. **frame_id 校验（核心）**：帧退出截断后，句柄 `idx` 越界 → 报错；或槽被后续帧复用、`frame_id` 不符 →
   报错 `stack-alloc <kind> handle used after its creating frame exited … escape analysis miscompiled`。
2. **逃逸汇点 debug 断言（核心）**：在分析「声称」栈句柄永不到达的汇点（FieldSet/ArraySet/StaticSet 的 val、
   ArrayNewLit 的 elems）加 `debug_assert!` → 用运行时证据反证静态分析漏判。
3. **越界永远显式**：arena 索引一律 bounds-check。
4. **`Z42_STACKALLOC=off`**：运行期一键旁路（全堆分配，免重编 triage）；`=stats` 打印命中计数。

## 闭包：一律堆分配

`MkClos` 恒在 GC 堆上分配 env 数组与 `Value::Closure`。运行时没有栈闭包表示：`Value` 没有栈闭包变体，
interp `Frame` / `JitFrame` / `VmFrame` 没有闭包 env arena，`CallIndirect` 只认 `FuncRef` / `Closure`。

- **编译器**：`IrEscapeAnalysis` 为 `ObjNew`、`ArrayNew` 和 `ArrayNewLit` 判定栈分配。
  `MkClos` 始终创建堆闭包，编码见 [zbc 操作码表](../formats/zbc.md#操作码表)。
- **为什么不做栈闭包**（2026-10-07 决策）：它只覆盖「创建后当场调用」这一种用法；把 lambda 传给别的
  函数（`list.Where(x => …)`）本来就逃逸。维护两套闭包表示要让调用协议、对象模型、OSR、GC 根扫描每次都改两条
  路径，收益却很窄。以后真要消掉不逃逸闭包的分配，做法是 JIT 里的**标量替换**（把 env 拆进寄存器），不需要
  新的值变体。

`IrEscapeAnalysis` 的规则表里 `MkClos` 只作为**逃逸汇点**出现：被捕获的 reg 一律视为逃逸（「所有捕获 reg 入种子」）。

### 与「每次迭代新绑定」的关系

reference 那条「循环变量每次迭代是新绑定」的语义**由值快照规则自动满足**，codegen 不需要为循环做
任何特殊处理：`MkClos` 在创建时把当前迭代的值**拷进** env，而不是持有对循环变量存储的引用。即使
`for` / `foreach` 复用同一个寄存器存循环变量，每次创建的闭包 env 仍是互相独立的快照。
回归防护在 `src/tests/closures/closure_l3_loops.z42`。

### 未做 / 待定

- **`--warn-closure-alloc`**：一个「报告每个堆分配的闭包字面量及其原因」的编译选项，**从未实现**，
  CLI 里没有这个 flag。
- **无捕获 lambda 的降级**：无捕获闭包在 IR 层降成函数引用（`FuncRef`），但用户视角统一是 `(T) -> R`
  ——z42 **不引入**独立的函数指针类型。

## 判定与扩展（后续可补规则）

同一「规则表 + 引擎」框架的 future 扩展（引擎不动，改规则 / 加运行时分支）：
- **字段敏感 / 部分逃逸**。
- **标量替换**（把对象炸成寄存器彻底消除分配）作第二种 lowering。
- **JIT 侧 arena 落地**。


## 关联文档
- 开关 / 管线位置：[optimization-pipeline](optimization-pipeline.md)
- 闭包的用户面捕获语义：[闭包与捕获语义](https://z42-lang.github.io/z42/reference/language/closures.html)
- 格式 bump：[格式 bump 清单](../devinfra/format-bump.md)
