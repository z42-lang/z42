# attribute 管线（store-meta 一支）

> 相关实现见 `z42c.symbols/src/Declarations/AttributeSynth.z42`、`z42c.symbols/src/Declarations/HandlerRegistry.z42`、
> `z42c.semantics/src/Binding/MacroRegistry.z42`、`z42c.plugin/src/AnalyzerDriver.z42`、`z42c.syntax/src/SyntaxTree/SuppressionSet.z42`。

用户面的写法（后缀约定、五个反射载体、`#suppress`、caller 宏）见 reference 的
[自定义 Attribute 与反射](https://z42-lang.github.io/z42/reference/language/attributes.html)。本页写**编译器怎么把
`[X]` 变成运行期能读回的活实例**。

> 范围：本页只讲 **store-meta** 一支——即「`[X]` 是纯元数据，运行期经反射读回」。
> 编译期 **handler** 体系（`Analyzer` / `Generator` / `ModuleGenerator` 契约、`AnalyzerDriver` /
> `GeneratorDriver`、外部 analyzer zpkg 加载、有界多轮）的全貌尚未上浮到本书。

## 三路分流：`HandlerRegistry.KindOf`

每个 `[X]` 先分类，这是整条管线的**唯一入口判据**（HandlerRegistry.z42（`StoreMetaClassName`））：

| kind | 判定 | 处理 |
|---|---|---|
| **Directive** | `IsDirectiveAttr`：`Native` / `Suppress` / `Deprecated` / `Record` / `MethodImpl` / `MustDispose`（`HandlerRegistry.z42`）| 靠**名字**识别，不需要用户建 backing 类；不合成反射工厂 |
| **Handler** | `IsModuleInitHandler`：`[ModuleInit]` | 编译器内建，聚合成包级产物 |
| **StoreMeta** | 其余全部（含测试家族 `[Test]` 等，类在 z42.harness `TestAttributes.z42`） | 按 D8 后缀约定展开成 `<name>Attribute` 类，合成反射工厂 |

后缀展开只有一处：`HandlerRegistry.StoreMetaClassName(appliedName)`（HandlerRegistry.z42（`IsSuppressDirective`）），被
`AttributeSynth._synthFactory` 的 `new <cls>(args)` 与 `ClassDescBuilder` 的 `IrAttrRef` 类型名
两处消费。directive / handler **豁免后缀**，也不走这条路。

> Directive 里 `Suppress` 是纯编译期的，`Deprecated` / `Record` / `Native` / `MustDispose` 则各自有持久化。
> 「归 directive」只保证 `KindOf != StoreMeta`（⇒ 不合成反射工厂），不代表不写产物。

## Factory thunk：活实例不依赖 Activator / Invoke

attribute 的构造在编译期**全部已知**（已知类、已知构造器、常量实参），所以不需要运行时的泛型
实例化。`AttributeSynth`（AttributeSynth.z42，parse 之后 / typecheck 之前的 AST 级下降）
为每一处 `[Foo(args)]` 合成一个**无参工厂自由函数**：

```z42
[Route("/u", method: "POST")] class C { ... }
  ⇣
public Attribute __attr$cls$C$0() { return new RouteAttribute("/u", method: "POST"); }
```

泛型 attribute `[X<A, B>]` 的类型实参由 parser 收成完整的 `TypeExpr[]`（`Attr.TypeArgs`），工厂照搬进
`new XAttribute<A, B>(...)` ⇒ 活实例是真正的实例化（类级 `typeof(T)` 读得回实参），解析与个数错误按普通
`new` 在应用处报。持久化的 attr-ref 类型名仍是定义名（`XAttribute`）——运行期只按 `$` 前缀过滤它，实例
一律由工厂产出，不按名字构造。

工厂名记进 `Attr.FactoryFunc`。工厂 key 的前缀区分载体：
`cls$<C>` / `mth$<C>$<M>` / `fld$<C>$<F>` / `fn$<F>`，参数级再加 `$prm$<j>`。

**工厂的返回类型写成 `Attribute` 基类**——于是普通 typecheck 顺带把 attribute 契约检了大半，
而且错误锚点落在**应用处**：

- 类不是 `Attribute` 派生 → `return` 上转型失败；
- 构造器对不上 → 正常的重载解析报错。

代价是这两条的诊断文本是通用的（`cannot return X` 等）而不是专用的「X 不是 attribute」。
那半仍是 Deferred（`attribute-future-dedicated-diagnostics`）。

🔴 **「实参不是常量」不能靠工厂 typecheck 推断，而由专门的 pass 强制**。推断「非常量实参会在无参工厂的作用域里变成未知标识符」——**只对局部变量
成立**：静态字段读、方法调用、`new` 在工厂作用域里都解析得好好的，于是
`[Tag(K.Make())]` / `[Num(K.Mutable)]` 一路放行（实测零诊断）。而工厂是**首次反射查询时**才
执行的 ⇒ 那种实参读回什么取决于谁先查、以及那一刻的可变状态。
`DeclEnforcer._passAttrArgConst`（`DeclEnforcer.AttrArgs.z42`）在收集期按白名单强制，
码 `E0500`；白名单与理由见[特性](https://z42-lang.github.io/z42/reference/language/attributes.html)。
⚠️ 该 pass 的遍历面必须与 `AttributeSynth._process*` 一致（后者决定谁被合成工厂 = 谁的实参会被
执行），加新载体时两处都要动。

挂载点是 `HandlerRegistry.RunAst(cu)`：parse 之后、符号收集之前对每个 CU 跑 `AttributeSynth`。

## 持久化：attr-ref 进 zbc，property 例外

编译期只往产物里写 (`type_name`, `factory_func`) 两个字符串引用，不写实例。各载体的落位：

| 载体 | zbc 段 | 运行期落进 |
|---|---|---|
| class | TYPE 段每 class 记录 | `TypeDescCold::custom_attributes` |
| field（实例 + 静态）| TYPE 段每字段记录 | `TypeDescCold::field_attributes` |
| method / 顶层函数 | SIGS 段每 function 记录 | `FunctionCold::custom_attributes` |
| parameter | SIGS 段每函数的**逐参数** attr 块（含实例方法的隐式 `this` 空槽）| `FunctionCold::param_attributes` |
| **property** | **没有自己的 wire** | —— 见下 |

逐字段偏移见 [zbc 格式](../formats/zbc.md)。

### 内部哨兵：借这条通道运编译器自己的元数据

attr-ref 块存的是两个字符串引用，所以**任何**「每个成员一位 / 一小串」的编译器元数据都能
骑它过包边界，而不必扩 zbc 格式。约定是 `type_name` 以 `$` 打头（`$` 在标识符里非法 ⇒ 与
用户 attribute 零撞名），反射侧一条通用的 `$` 前缀过滤（`corelib/core/reflection/attributes.rs`）
把它们整体挡在 `GetAttributes()` 之外。

`ClassDescBuilder` 写入以下内部标记，导入器和运行时按用途分别读取。

| 哨兵 | 挂在 | 载的是 |
|---|---|---|
| `$Deprecated` | 类 / 字段 / 方法 / 自由函数 | `[Deprecated]` + 消息（`FactoryFunc`）|
| `$Cctor` | 类级 | 静态构造器的发射函数名 |
| `$ReflectionBase` | 类级 | 开放泛型基类的反射类型表达式 |
| `$Property:<属性名>:<标注类型名>` | 声明类型的 TYPE 记录 | 计算属性的用户标注，`FactoryFunc` 保留标注工厂引用 |
| `$Default` / `$Caller:<kind>` | 形参级 | 默认值 ConstBlob / caller 宏种类 |
| `$ByRef` / `$RefSig` | 形参级 | `ref` 形参 + **完备性**标记 |
| `$Nullable` / `$RetNullable` | 形参级 / 方法级 / 字段级 | `?` 标记（形参、返回位、字段与属性）|
| `$IfaceNull` | **类级**（接口的 TYPE 记录）| 接口成员的 `?` 标记 |
| `$IfaceByRef` / `$IfaceRefSig` | **类级**（接口的 TYPE 记录） | 接口方法的 `ref` 参数和签名完备性 |
| `$IfaceVariance` | **类级**（接口的 TYPE 记录） | 按类型形参顺序记录方差，`o` 协变、`i` 逆变、`-` 不变 |
| `$MustDispose` | **类级**（class / struct 的 TYPE 记录） | `[MustDispose]` 强制词法 `using` 消费标记（`TsigReconcile` → `ExportedClass.IsMustDispose` → `ImportedSymbolLoader` → `Z42ClassType.IsMustDispose`） |
| `$InferredAsync` | 方法 / 自由函数级 | 编译器静态推导出的可挂起效应位（`MaySuspendInfer` 推导；反射 `MethodInfo.MaySuspend` 与消费方契约检查读取） |
| `$NoSuspend` | 方法 / 自由函数 / 构造器 / 委托 `Invoke` 级 | `[NoSuspend]` 禁挂起契约标记 |
| `$NoSuspendDelegate` | 方法级（返回位）/ 形参级 / 字段级 | 返回值、形参或字段的委托类型携带 `[NoSuspend]` 契约 |
| `$IfaceNoSuspend` / `$IfaceNoSuspendDelegate` | **类级**（接口的 TYPE 记录） | 接口成员的 `[NoSuspend]` 契约与返回/形参委托 `[NoSuspend]` 契约（载荷 `"<方法下标>"` 或 `"<方法下标>:r"` / `"<方法下标>:<形参下标>"`） |
| `$MaySuspendIr` | 方法 / 自由函数级（反极性） | 包编译期（`PackageCompilation`）对未能被 `IrNoSuspendTable` 静态证明不挂起、且未标 `$InferredAsync` / `NoInlining` 的具体函数打标；未携带该哨兵的具体非异步函数在导入侧进入 `ImportedStaticNoSuspend`，供消费方跨包解锁 `StackAlloc` 与 `IrLoopAllocReuse`，纯同步函数零额外字节 |

接口方法的标记使用类级属性。接口成员的签名既不在 SIGS（接口方法没有函数体 ⇒ 没有
`IrFunction`），也不在字段表里，而在 TYPE 记录的**接口方法块**（`name / ret / pcount /
is_static / ptypes` 五条平行数组）——那个块**没有任何 attr 槽**。而类级 attr 块是**无条件**
写的、接口的记录早就带着它且一直空着，于是标记改挂类级，`FactoryFunc` 编成
`"<方法下标>:r"`（返回位）或 `"<方法下标>:<形参下标>"`。下标对齐靠的是生产方
（`ClassDescBuilder._interfaceDesc` 的 `_IfaceMethodBuf`）与消费方
（`TsigReconcile._rebuildInterface`）遍历的是同一个数组、同一个顺序。
`$IfaceByRef` 使用形参下标，`$IfaceRefSig` 只记录方法下标。缺少完备性标记的包将该方法的
参数传递方式保留为未知，供接口匹配和调用点检查使用。

> 扩这条通道前先问一句「这位真的没地方放吗」：`$IfaceNull` 之所以值得，是因为接口方法块
> 里加一个 `u8` 要动 zbc 格式（`is_static` 那次就是这么加的，走了 zbc 1.41 的 minor bump），
> 而哨兵零格式 bump。反过来，形参 / 方法 / 字段这三层**本来就有** attr 槽，硬塞进类级只会
> 让寻址凭空多出一层下标。


> **「顶层函数」这一格的写端要单独走一条路径**：`IrGenMemberEmitter` 给类方法填 `irf.Attrs`，而自由函数走的是另一条发射路径
> `IrGenAuxEmitter.EmitFreeFunctions`，它一进循环就 `DeclFacts._unwrap` 剥掉 `AttributedDecl` 外壳
> ——attribute 列表只挂在外壳上，剥了就再也取不回。于是自由函数的 attr 块恒为空，
> 与「这个函数没写 attribute」**字节全等**，无错无警。教训与 `ParamAttrs` 那半同源：
> **两条发射路径各写各的，漏一条不会有任何东西喊疼**。

**自由函数的弃用要走满四棒**，缺一棒就静默失效（这也是它拖了数月没人发现的原因——
每一棒单看都「有实现」）：`IrGenAuxEmitter` 填 `irf.Attrs` → `TsigReconcile.Rebuild` 把
`$Deprecated` 哨兵搬进 `ExportedFunc.IsDeprecated` → `ImportedSymbolLoader` 拷进 `MethodSymbol` →
`MemberResolver` 的自由函数调用分支调 `CheckDeprecatedM`。**最后一棒是纯同包的**：
`MemberCollector` 收顶层函数时也得问 `HandlerRegistry.HasDeprecated`，否则连同包调用都不报。

**属性反射**使用统一的索引。自动属性的标注保存在私有后备字段 `__prop_<Name>` 上。计算属性没有后备字段，
编译器把标注写入声明类型的 `$Property` 记录。VM 注册类型时按属性名归集这些记录，
将两种来源的标注都存入 `field_attributes`。`__member_attributes` 根据属性句柄取得声明类型和属性名，
用 `__prop_<Name>` 查询标注。查询不执行 getter，类型自身的标注列表也不会包含这些内部记录。

## 反射时构造

`MemberInfo.GetAttributes()` 调用 `__member_attributes`，从成员的声明元数据读取 attribute 引用。
每次查询通过 VM 执行引擎调用工厂函数，返回一批新实例。每次激活有独立的 `Frame`，跨 zpkg 的工厂函数由
lazy loader 解析。

## `#suppress` / `[Suppress]`：两条路，都不写产物

- **`#suppress <Id> ["reason"]` / `#restore <Id>`** —— 源码指令。`#` 词法产 `Hash` token。
  parser 在语句列表 / 顶层声明列表的边界收集成 `CompilationUnit.SuppressRegions`
  （`SuppressRegion{RuleId, Start, End}` 字节区间；**AST-only，不序列化**）。判定是
  `at.Start ∈ [Start, End)` 且规则 Id 全等——**精确匹配、无通配**（通配归 `z42.toml` 的 `[lints]`）。
  规则 Id 缺失时诊断 + 返回空串，抑制退化为无效（安全方向）。
- **`[Suppress("<Id>","reason")]`** —— directive：`HandlerRegistry.IsSuppressDirective` 认它、
  `KindOf` 判 `Directive`，于是 `AttributeSynth` 不合成工厂（**不写 blob**）、`StubEmitter` 不烘
  （**不入 descriptor**），也**不需要存在一个 `SuppressAttribute` 类**。`AnalyzerDriver` walk 到带
  `[Suppress]` 的声明时把 Id 压入**活跃栈**、退出时弹出。
  > ⚠️ 这里**不能用 `decl.Span`**：本 parser 的 decl span 只覆盖起始 token，用它圈范围会漏掉整个体。
  > 活跃栈按 AST 结构走，圈定的是真正的子树。

两条路汇合在 `DiagSinkImpl.Report`（AnalyzerDriver.z42 持有 `SuppressionSet Supp`）：
**severity 决策之前**先查 `SuppressionSet.IsSuppressed(ruleId, at.Start)`，命中即整条丢弃、
根本不进 `DiagnosticBag`。

## 编译期宏：哨兵译法

四个 caller 宏（`caller_member` / `caller_line` / `caller_file` / `module_path`）与
`available` 共用一套机制，注册表是 `MacroRegistry.z42`。

**parser 侧不新增任何 token 或 AST 节点**：`name!()` 被译成既有的
`IdentExpr("$macro:" + name)` 哨兵（ExprParser.z42（`TypeofExpr` / `ObjNewExpr`））。`$` 在真标识符里非法 ⇒ 零撞名。
带参形态 `name!(x)` 由 postfix 循环自然产出 `CallExpr(IdentExpr(哨兵), args)`。

> 为什么要这么绕：这样 `z42c.semantics` 只靠既有的 `IdentExpr.Name` 就能识别，
> **不新增任何 syntax→semantics 的跨包符号** —— 避开 F2 冷启动 stale-cache
> （见 `two-gen-bootstrap-regressed-blocks-format-bumps` 的教训）。同理，`MacroRegistry` 全部
> 留在 `z42c.semantics` **包内**。

`MacroRegistry` 的两张表：

- `PositionOf(name)` —— **宏白名单的单一真相**：caller 族 → `"param-default"`，`available` → `"expr"`，
  未知 → `""`（即 `E0450`）。⚠️ `KindOf` 返回 `""` **不等价于**「未知宏」（`available` 也返回 `""`），
  判未知一律用 `PositionOf`。
- `KindOf(name)` —— caller 族内部的 kind（`member` / `line` / `file` / `module`）。
- `ParamTypeOk(kind, typeName)` —— 定义侧类型校验（`line` 要 `int`，其余要 `string`）。

**发码**：`DeclBinder._validateCallerMacroDefaults` 发 `DiagnosticCodes.CallerMacroInvalid`。
⚠️ **新码的引入纪律**：新增的 `DiagnosticCodes` 常量不能在同一个 PR 里被引用（上一版
z42c 的 `z42c.core` 里还没有它，见[编译器自举](self-hosting.md)
的分阶段引入纪律）。所以新码先用字面量一轮，跨一个 nightly 进种子后再切回常量引用，
`xtask check diagcodes` 校验字面量已经登记。

**持久化**：caller 宏的默认值编成 `$Caller:<kind>` 的 param attr-ref 哨兵（`FactoryFunc` 为空），
骑既有的 param attr 通道，**零格式 bump**。`IrParamDefault.Caller()` 读回、`ImportedSymbolLoader`
填 `Z42FuncType.ParamCallers`。
**注入**在调用点：`OverloadBinder._callerLiteral` 在实参省略时注入 enclosing member / line / file /
namespace 的字面量——所以跨包调用注入的是**消费方**的上下文。

`available` 不走哨兵持久化，它在 codegen 直接变成一条 `Builtin` 指令、加载期被 VM 折成常量，
见[符号可用性折叠](../runtime/availability-folding.md)。

## 活的设计约束：成员访问的静默 `Unknown` 松绑

`MemberResolver` 在几处对「解析不出来的成员访问」**不报错**，而是松绑成
`BoundMember(..., Z42UnknownType)` / `BoundCall(..., sig=null)`，把真正的解析交给运行期：

| 位置 | 场景 |
|---|---|
| MemberResolver.z42（`BoundMember`） | 泛型型参（`TKey` / `TValue`）上的成员访问 |
| MemberResolver.z42（`BoundMember`） | 泛型实例化类型上找不到字段也找不到 `get_X` |
| MemberResolver.z42（`BoundMember`） | prim wrapper 类上找不到字段也找不到 `get_X`，**且**包装类成员表为空（stub）或该名字其实是个方法（方法组取值） |
| MemberResolver.z42（`BoundCall`） / MemberResolver.z42（`BoundCall`） | class 收者 / 泛型实例化收者的方法调用查不到 → `sig=null` |
| MemberResolver.z42（`BoundCall`） | 型参收者的方法调用，Object 与约束接口都查不到 → `sig=null` |
| MemberResolver.Prim.z42（`BoundCall`） | prim 收者的方法调用查不到，**且**包装类成员表为空（stub） → `sig=null` |

**这不是可以顺手收紧的小 fix。** 这条逃生通道被大量**合法写法**依赖——enum 成员访问、类名静态成员、
异常内建属性、字符串上的 extern 属性、链式反射等。实测：即便只对非 Unknown/Error 接收者
收紧、并保留 poison cascade 抑制，也会把 **26 个合法 golden 程序**变成编译错误（横跨 enums /
statics / exceptions / strings / reflection）。真正的修法是让 typechecker 对上述每一类成员**完整静态
建模**，是多子系统工程。

> **prim 收者那两条已经收紧。**上面「26 个 golden
> 变红」的实测是**对所有收者一起收紧**；prim 这一支单独拿出来收，判据窄得多，实测零回归：
>
> - 收紧的前提是**候选集完整**——`env.Symbols.HasClass(wrapper)` 拿到的是主符号表里的真包装类，
>   成员面是全的，够格判「这个名字不存在」。成员表为空的 stub（懒加载 / 冷启动未载真类）仍然松绑。
> - 「名字不存在」与「名字在、但没有重载适用」是两句不同的诊断，共用 E0401。
> - 为什么非收不可：`int x = 5; x.Bogus();` 若不收，**编译期零诊断**，崩在运行期
>   `VCall: expected object, got I64(5)` —— 不可 catch 的内部错误。而同样的写法在用户类上报 E0401、
>   在数组上报 E0402，**只有基元这一条路是松的**，不对称本身就是它是漏写而非设计的证据。
> - 「要保 `string.Length` 经 DepIndex 解析」不是保留松绑的理由：
>   `String.Length` 是真实声明的 extern 属性，getter 查找本就命中。

> 注意 `sig == null` 的连带后果：`OverloadBinder.CheckArgTypes` 第一行就是 `if (sig == null) return;`
> ⇒ 走到松绑分支的调用**实参一律不检查**。「型参收者
> 查约束接口方法」这一支已不松绑（拿到真签名 + `E0463`），剩下的仍然是松的。
> 全落空的**属性**访问（非方法）会报 `E0402 member access on non-class`，不静默。

## Deferred

- `attribute-future-dedicated-diagnostics` —— 「实参须为常量」那半已由 `E0500` 强制（见上）；待做的是「X 不是 attribute」「构造器对不上」——
  它们仍借工厂 typecheck 报通用错误，需要专用码 + negative 测试 harness。
- `attribute-future-attributeusage` —— target / 重复性限制。要做成声明上的一等子句（不是 C# 那种
  自循环元属性），默认 `AllowMultiple=true`、无隐式继承。
- `attribute-future-generic-and-typed-lookup` —— 泛型 attribute 类 + `GetAttribute<T>()` 泛型糖。
- `attribute-future-raw-args-view` —— factory-thunk 只给活实例，没有 C# `CustomAttributeData` 那种
  「不实例化就读原始 ctor 实参」的视图。

## 关联文档

- 用户面写法：[自定义 Attribute 与反射](https://z42-lang.github.io/z42/reference/language/attributes.html)
- wire 布局：[zbc 格式](../formats/zbc.md)
- `available!()` 的运行期折叠：[符号可用性折叠](../runtime/availability-folding.md)
