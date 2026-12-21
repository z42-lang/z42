# 调用绑定、重载与派发键

> **代码** `src/compiler/z42c.semantics/src/Binding/` · `src/compiler/z42c.symbols/src/Declarations/MemberCollector.z42` · `src/compiler/z42c.emission/src/IRBuilder/Calls/CallEmitter.z42`
>
> **相关** [名称绑定](name-binding.md) · [方法派发、JIT 桥接与内建调用](../runtime/dispatch-and-jit-bridge.md)

绑定用接收者和实参选择声明、保存目标的注册键，发射端用该键生成调用指令。跨包导入与运行时派发需使用同一键。

## 基元包装类型的调用

基元接收者的实例调用在对应的标准库包装类型上绑定。`MemberResolver` 利用 `OverloadBinder` 检查同参数个数的候选，存在多个候选时按实参类型决议。命中的符号提供完整的 `RegKey` 和返回类型。发射端用基元关键字标记接收者，VM 用包装类和方法键找目标。

## 重载决议：默认值形参、命名实参、params 两种形态

> 语言规则见 [命名实参](https://z42-lang.github.io/z42/reference/language/named-arguments.html)。

`OverloadResolver.Resolve` 只认「形参个数 == 实参个数」。在它之上，`OverloadResolver.Map` / `ResolveMapped` 按 C#
的规则把实参**映射**到形参再判适用：

```text
Map(候选 m, 实参形态 a):
  位置实参 i 依次占形参 i；params 尾位上：实参个数 == 形参个数且实参是数组 ⇒ 正常形态，否则逐个按元素类型（展开形态）
  命名实参按名占位；名字不存在 / 已被占 ⇒ 不适用（导入方法没有真实形参名 ⇒ 不适用）
  被占形参：实参类型可赋值；实参无类型（target-typed new() / lambda 的延迟位）⇒ 通配
  未占形参：params 尾位 ⇒ 展开形态（零个）；有默认值（Default / $Default / caller 宏）⇒ NeedsDefaults；否则不适用
ResolveMapped: 适用集里找唯一「支配所有其它」的候选
  X 支配 Y ⟺ 逐实参所映射的形参 X 不差于 Y 且至少一处更具体（_betterAtPos）；
            逐实参全平手时，X 不需默认值而 Y 需要；或二者相同而 X 非展开、Y 展开
  无唯一支配者 ⇒ E0425 歧义
```

`ResolveMapped` 仅在本次决议内复用落选候选的实参映射。每次尝试重置默认值和展开标记，命中后保留该候选的映射，直到出现第二个可用候选才分配比较数组。位置实参占据连续前缀，只有命名实参需要额外的占位表。

**接入点只在既有路径失败或会选错的地方**：

| 路径 | 何时走映射决议 |
|---|---|
| 方法 `OverloadBinder._resolveOverload` | ① 有命名实参且候选 ≥ 2；② 没有形参个数恰好相等的非 params 候选、且存在「少给实参靠默认值」的候选——与既有 params 决议的结果一起比较 |
| 构造器 `ConstructTyper._bindCtorArgs` | 候选 ≥ 2，且有命名实参、或精确 arity 的按类型决议没选出来 |

实参形态由 `OverloadBinder._argShape` 建：命名实参判据与 `_bindCall` 的延迟判据同一份（`ExprTyper.IsNamedArg`）；
构造器路径在决议前就地绑定非延迟实参取类型（有命名实参时不把 `a: "b"` 当成对变量 `a` 的赋值绑定）。

不做映射时的形态：`M.F("a")` 对 `F()` + `F(string a, int n = 2)` 报找不到方法；`new C("a")` 同形**编译通过、运行期选中无参构造器**；
`Q("a")` 对 `Q(string a, int n = 2)` + `Q(params object[])` **静默选中 params**；命名实参在多重载时报 E0437 + `undefined`。

## 构造器重载：选重载时的试绑是**试探性**的

`ConstructTyper` 在多个实例 ctor 之间选重载时，先**不带目标类型**地试绑一遍实参拿类型，选定后再按
形参类型 `BindWithTarget` 重绑一遍——实参因此总是被绑两次。第一遍是试探：它产生的诊断在决议结束后
整体 `TruncateTo` 丢弃（同 Parser 回溯），延迟位（target-typed `new` / lambda / 重载函数引用）不在试探段
绑定，交给按实参映射（arity / 形参名）的 `ResolveMapped`。这两件事缺一不可：
否则 `new C(undefinedThing)` 报两条 E0401；`new C(new())` 对 `C(P)` + `C(int,int)` 报假的 E0437。
决议本身报的「歧义」诊断在截断**之后**发，不会被吞。

## prim 类型的静态字段读（`int.MaxValue`）

裸类型名的静态字段读（`Type.FIELD`）绑定走 `MemberResolver._bindMember`（MemberResolver.z42（`_bindMember`））：`target` 是类名（非变量）且该类有同名 `static` 字段 → 产 `BoundStaticGet`，emit `StaticGetInstr @<FQN>.<field>`，运行期由 VM 启动的 `<ns>.__static_init__` pass 初始化（`src/runtime/crates/z42-interp/src/interp/run/mod.rs` `init_static_fields`，机制同 `Std.Math.Pi`）。

**问题**：标量基元（`int` / `double` / …）在符号表里**只以包装名 keying**（`Int32` / `Double`，`SymbolTable.Classes`），关键字别名 `int` 的 `HasClass("int")` 为 false → 该分支跳过 → `int.MaxValue` 落到实例 `FieldGet`（受者为裸类型名求值出的 Null）→ 运行期 `FieldGet: not an object or known value type, got Null`。

**做法**：MemberResolver.z42（`_bindMember`） 在 `HasClass` 前有一步——`!HasClass(name) && PrimModel.IsBuiltin(name)` 时把 `name` 归一到 `PrimModel.Wrapper(name)`（`"int"→"Int32"`），并用归一后的包装名产 `BoundStaticGet`（其 `QualifyClass` 得 `Std.Int32`、匹配 `Std.Int32.__static_init__` 写入的键）。于是 `int.MaxValue` 与 `Int32.MaxValue` 绑定到同一静态字段。跨包 `Int32.MaxValue` 本就走 `HasClass("Int32")` 命中的原分支（static 字段随 zbc 类型段导入），无需改动。const 字段不适用（跨包不序列化值、`IsStatic` 亦为 false）——故 `Int32.MaxValue` 等采用 `static` 字段（值单一真相源在 `Primitives/*.z42`，经 `__static_init__` 落地；`Double.NaN`/`±Infinity` 借 `BitConverter` 在 init 期构造，const 折叠做不到）。

## 调用实参的类型检查（与赋值同一条门）

调用实参的可转检查与**赋值 / `return` / 变量初始化走同一条门**——`Conversion.Classify(from, to).ImplicitOk()`，
经 `TypeChecker.CheckImplicitConvert`，因此**没有实参专用的诊断码**：无转换报 `E0402`，
存在显式转换但缺 cast 报 `E0439`（并自动继承「常量在范围内例外」，`TakeByte(48)` 与 `byte b = 48;` 同待遇）。

**汇聚点**：`OverloadBinder.BindArgsToSignature`（`z42c.semantics/src/OverloadResolution/OverloadBinder.z42`）。
全仓 20+ 处调用它，覆盖 free / local-fn / static / instance / interface / instantiated /
prim-wrapper / indirect 全部调用形态；每处都在构造 `BoundCall` **之前**、默认值填充与 params 打包
**之前**——即实参仍是「原始位置形状」的时刻。

关键不变量：**`sig != null` ⟺ 签名已知 ⟺ 可检查**。传 `sig = null` 的调用点（错误路径、懒加载
stub 接收者 loose-bind、`Z42ErrorType`/`Z42UnknownType` 接收者、泛型形参接收者查无 Object 方法）
签名确实不可知。因此无需逐站点接线，也不会漏站点。

```
CallExpr ─► MemberResolver._bindCall / _bindMemberCall
                      │
                      ▼
     OverloadBinder.BindArgsToSignature(args, rawArgs, n, sig, env)
         ① 回填延迟位（target-typed `new` / lambda 实参）
         ② CheckArgTypes：定长段逐位；params 尾位按元素类型
                      │
                      ▼   CheckImplicitConvert(arg, paramType, …, "argument")
              Conversion.Classify(...).ImplicitOk()
```

两条**不经**该汇聚点、需单独接线的路径：**构造器位置实参**（`ConstructTyper` 自绑实参，复用
`CheckArgTypes` 以统一处理 params 尾位）与 **`_adaptArgs` 的命名实参 / 可选参**（就地 `CheckArg`）。
构造器另有 arity 检查（`E0426`）。

诊断的 span 指向**实参本身**而非调用点；同一调用里多个不符实参**逐条**报，不在第一条短路。

> **类型保真度是这条检查的前提**：**`ImportedSymbolLoader`** 跨包读回时不能把结构化类型降级成「名字对但种类错」的 `Z42ClassType`，否则传参检查会误报：
>
> | 降级形态 | 后果 |
> |---|---|
> | 方法级型参 `T` → 名叫 `"T"` 的普通类 | 擦除放行不触发（型参名在 SIGS 的 tp 块里，须由 `ZpkgReader` 读出保留） |
> | 委托 `Action` / `Func<…>` → 同名普通类 | lambda 实参拿不到 `Z42FuncType` 目标；`Func<int>` 与 `Func<Int32>` 判不相等 |
> | 限定名 `Std.Type` → 名叫 `"unknown"` 的类 | `"unknown"` 本是**哨兵**，被物化成类后 `Conversion` 的 Absorb 守卫失效 |
>
> 它们只在**传参**处暴露，因为赋值上下文很少跨包构造出这些形状。
>
> 另：`--emit-zbc` 路径必须输出编译诊断，否则「binder 报的错没人看见」。

**残留洞**（有意，代码内均有注释指向去处，不静默）：

| 洞 | 原因 |
|---|---|
| 懒加载 stub 接收者 loose-bind | 签名不可知，运行期经 DepIndex 解析 |
| `Z42ErrorType` 接收者 | 级联抑制（上游已报过错） |
| `Z42UnknownType` 接收者 | 签名不可知。**方法调用**报 `E0506`（`MemberResolver.ReportUnknownReceiver`）：裸名只认得重载集的 primary，按名派发会静默选错重载；字段 / 属性读与下标仍松绑定（按名取无歧义，`ref var b` 之后读 `b` 的字段等合法写法依赖它） |
| **enum 位** | z42 现行 enum-as-int 模型自身不自洽（成员是 `long`、类型名是孤立类，转换格里无边相连）——在调用点补 cast 只会掩盖它；待办：独立的 enum 区分类型改造 |

> **泛型自由函数**：跨包调用泛型自由函数（`T IdOf<T>(T a)` 在包 A，包 B 调 `IdOf(7)`）要求型参 `T` 不退化成普通类
> （否则连**擦除放行**都不触发，报 `E0402: cannot assign int to T`，显式类型实参也不救）。承载位是 zbc SIGS 的 tp 块与
> `IrFunction.TypeParams`，经 `ExportedFuncZ` 的槽 + `TsigReconcile` 的搬运 + `ImportedSymbolLoader` 的型参上下文还原
> ——与「方法级型参 `T`」那一行同款。零格式 bump。

## 实例派发键稳定化（primary 裸键 / 非-primary 全签名键）

方法的**派发键**（= IR 函数名 = 签名导出名 = `Call`/`VCall` 目标 = DepIndex 注册键）若随**兄弟集**三档漂移：唯一方法 → 裸名 `IndexOf`；同 arity 重载 → `IndexOf$1`；同 arity 不同类型 → 全 mangle `IndexOf$1$string`。**问题**：给一个原本唯一的方法**新增一个重载**，会让**既有那个方法**从裸 `IndexOf` rekey 成 `IndexOf$1$string`——而上一个 nightly 种子里烘焙的调用点仍发裸 `IndexOf` → 运行期 `VCall/Call` 落空。这是 E0436/E0433/first-wins 别名一整类「键随兄弟集漂移」补丁的共同根因，也卡住 stdlib 加重载（如 String 补齐）。

**根因洞察**：一个字符串键在扛两件互斥的活——① overload 决议标识（编译期，要区分同名重载、且**稳定于兄弟增删**）；② 多态派发槽（运行期虚/接口/协议/foreach，要 base·派生·实例化三方**替换不变**的裸槽）。rekey 破坏**只发生在 unique→overloaded 的跃迁**。

**方案（`MemberCollector._fillClass`）**：每个 `(owner, name)` 重载集里——

```
primary（声明序第一个同名成员） → key = 裸名          （多态与协议的规范槽）
非-primary（后续同名兄弟）        → key = MangleKey(全签名)（如 IndexOf$1$char；加/删只动自己、不碰 primary）
```

`emittedInst`（`StrMap`）跟踪每名是否已出 primary：首个同名裸键，后续取 `OverloadResolver.MangleKey`。**关键性质 additive——所有唯一方法逐字节不变**：接口/泛型虚/协议 `op_*`·`CompareTo`/foreach 的 `GetEnumerator`·`MoveNext`·`Current`/委托目标几乎都是唯一方法，全保裸键，而非「先全 rekey 再逐个救」。只有真正的同名多重载（少见，多为非多态如 `Substring` 系 arity 重载）的非-primary 成员取全键，此后永久 additive。

primary = **声明序第一个**同名成员（跨 partial 碎片按碎片加载序，确定）。纪律：**新增重载一律追加在既有之后**，否则 primary 易主 → 既有 primary rekey（写入 spec 场景 + 由「不改 z42c 源既有重载声明序」保证）。

调用点 emit（`MemberResolver`）：静态可决议的具体重载 → 发 `ms.RegKey`（primary 裸 / 非-primary 全键）；多态派发（虚/接口/泛型参数接收者）→ 发裸规范槽。**prim-wrapper 接收者不再有 arity 快路径**——统一走 `_resolveOverload` 取 `RegKey`（不能用 `_sameArity<2` 时的 `Name$arity` 分支，那会对非-primary 重载发错 arity 键致段错误）。

**四个必须镜像的落点**（辐射面收敛到「非-primary 重载的可达性」，有界可枚举）：

| 落点 | 处理 |
|------|------|
| **ctor 键**（`OverloadBinder._ctorKey`） | `Box$argCount` 查不到非-primary 全键（如 `Box$2$i32$i32`）→ 按 `argCount` 在本类 ctor 里找匹配者返其 `RegKey`（否则 `new Box(3,4)` 发裸 `Box` → ObjNew 命中 primary arity-1 ctor → 错 ctor） |
| **协议豁免名重载**（`ToString`/`Equals`/…） | 协议豁免名**也走 primary/非-primary**：规范签名（声明序首个）= primary 裸（VM vtable/DepIndex 硬查锚点保住）；其重载（`ToString(string)`）= 非-primary 全键（否则全裸 last-wins 撞车——`guid.ToString("D")` 派发到无参 `ToString` 丢 format） |
| **VM vtable 槽**（`type_desc.rs derive_simple_method_name`） | 返回**完整键、不再剥 `$` 后缀**——否则同名多个虚重载塌进一槽（H4：`o.F(int)` 与 `o.F(int,int)` 撞）。`merge_with_base` 的 override 匹配 + JIT `vtable_index` 同用此键 |
| **碰撞守卫**（`MemberCollector` `sigSeen`） | primary=裸、非-primary=全键，`G(string)`/`G(string?)` 的 `RegKey` 不相同 → `DeclBinder` 按 `RegKey` 判重会漏判 → 故在此按**全签名 MangleKey**（含 nullable/alias 归一）自查：同全签名 ≥2 报 E0408。协议豁免名 + 转换运算符跳过（各有专属冲突检测） |

**格式**：加/删重载永久 additive、不再 bump。

## 注册键的单一 owner（写侧唯一入口 + 读侧不变量）

上一节那套键规则**不能被手抄**（手抄会长成「先试 `md.RegKey`，空则试 `Name$arity`，再空则退回裸名」这种多份兜底，改键规则时漏同步其中一份就会拿错 symbol）。

收敛成两个口子，各自只有一个实现：

| 方向 | 唯一实现 | 职责 |
|------|---------|------|
| **写** | `SymbolCollector.RegisterMethod(ct, md, sym, key)` | `sym.RegKey = key` + `md.RegKey = key` + `ct.Methods.Put(key, sym)` 三件事绑成一个动作 → 结构上不可能「注册了却没填键」（若只 `Put` 不写，impl-block 方法的 `RegKey` 会恒空、逼出一圈兜底） |
| **读** | `OverloadResolver.MethodKeyOf(md)` | 直接返回 `md.RegKey`；**为空即抛**，不再按名字猜 |

**为什么读侧宁可抛也不回落**：猜出来的裸名在 primary/非-primary 规则下可能恰好命中**另一个同名重载**（primary 才是裸键）——编译成功、跑起来才派发错人。派发缺陷的典型失败模式就是这种「静默派发到错误目标」，编译期炸出调用栈远好过运行期查半天。

**不变量**：凡进入语义层的 class/struct/impl 方法，`RegKey` 必非空。两类容易误判为反例的：

- **impl-block 方法**：不参与 primary/非-primary，恒用裸名（并入需 rekey + 格式 bump，是独立的语义扩展）；由 `_passImpls` 走写侧入口补齐。
- **被擦除的 decl-only partial**：它自己不注册符号，但 `MemberCollector` 的擦除分支**照样写键**——消费方（导出签名 / 暴露检查）要问的是「该解析到哪个键」，答案正是实现碎片注册的那个。两侧键一致：静态走全签名 mangle（只依赖签名）；实例恒裸名（decl-only 不进 primary tracker）。**同名重载分处两碎片时不成立**，但那是 partial v1 的既有限制（重载须同碎片）。

回归守卫：`src/compiler/z42c.pipeline/tests/fixtures/cross-zpkg/partial_crosscu_export/`（跨-CU partial 的导出面）+ `src/tests/partial-types/partial_static_method.z42`（`static partial`）。

- **协议豁免方法无法承载「行为发散」的重载**：对象协议方法
  （`ToString` / `Equals` / `GetHashCode` / `GetType` / `get_Item` / `set_Item`，见
  `SymbolCollector.IsProtocolExempt`）恒以**裸名**注册——VM / DepIndex 按裸字面名走 vtable **单槽**多态
  派发（装箱相等、字典哈希、字符串插值、反射、索引器语法都靠它），故这些名不许 mangle。于是同名多重载
  （如 `Equals(object?)` + `Equals(string)`）的 RegKey 全部塌缩为裸键 `"Equals"`，`ct.Methods.Put` 后写覆盖
  前 → `OverloadsOf` 只剩一个 → 调用点重载解析看不到另一个。
  - **后果**：无法让协议方法的两个重载承载**不同**行为；仅当两者语义等价（如 `Std.String` 两 `Equals`
    同指 `__str_equals` native，塌缩隐形）时可用。非协议 type-based 重载不受影响（各得唯一 mangle 键）。
  - **正解（C# 模型）**：解耦「运行时规范协议槽」（一个裸名槽，如 `Equals(object?)`）与「供调用点解析的
    完整重载集」——全部重载按签名存表、标记其一为协议规范槽供 VM/DepIndex 裸名查、调用点按静态实参类型
    解析、运行时多态走规范槽。属 VM + 编译器（可能连带 vtable 布局 / DepIndex / zbc·zpkg 格式）工程，非局部改动。
  - **触发条件**：出现真实需要「行为发散的协议重载」的用例（罕见——对象协议契约本就要求
    `Equals(object)` 与 `Equals(T)` **一致**，此限制大体与契约同向）。
  - partial 的跨碎片重复成员检测按完整签名判重（按 RegKey 判重会把协议重载误报成 E0433），但底层单槽塌缩仍在。


## 自由函数的重载

收集器为每个 `(命名空间, 基名)` 的首个声明保留裸注册键，其余重载在注册键中编码形参类型。候选按基名分组，重复签名报 E0408。跨包导出携带完整注册键，导入时从键恢复候选组，发射走命中的原键。
