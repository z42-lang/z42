# 从绑定树到 IR 的降级规则

> **代码** `src/compiler/z42c.emission/src/IRBuilder/` · `src/compiler/z42c.semantics/src/Binding/`
>
> **相关** [源代码编译流程](source-compile.md) · [泛型体特化](generic-specialization.md) · [struct 值语义](../runtime/struct-value-semantics.md)

有些语言结构由 binder 改写为现有节点，也有结构由发射器用分支、寄存器和字段操作展开。下面记录两层之间须保持一致的约束。

## 控制流与表达式

### `break` / `continue` 的合法上下文（binder ↔ emitter 对称）

`StmtBinder` 用两个计数器判定 `break` / `continue` 是否合法，二者**不等价**：

| 语句 | 合法条件 | 计数器 |
|------|---------|--------|
| `break` | 在**循环或 `switch` 臂**内 | `_loopDepth > 0 \|\| _switchDepth > 0` |
| `continue` | 只在**循环**内（`switch` 不是循环） | `_loopDepth > 0` |

`_switchDepth` 由 `_bindSwitchStmt` 只包住**臂体**（subject / guard / 模式里不可能出现 `break`）。
这条判据必须与发射端对称：`StmtEmitter._emitSwitch` 本就 `PushLoop(outerCont, endL, …)` 把 switch
登记为 break 目标（`continue` 转发外层循环），**binder 若只看 `_loopDepth`** → `switch` 内的
`break` 会被误报 `E0410`。凡改一侧必须同步另一侧。

**两个计数器都不跨函数边界**：lambda 体发射成独立函数、有自己的 `EmitContext`，其 `InLoop()` 恒 false，
而 `StmtEmitter` 对 `!InLoop()` 的 `break` / `continue` **什么也不发**。故 `_bindLambda` 在绑定体之前把
两个计数器**归零**、绑完恢复——否则外层循环 / switch 的上下文会泄漏进 lambda，让 lambda 内的
`break` 通过类型检查后**静默编译成 no-op**。

回归守卫：`src/compiler/z42c.semantics/tests/typecheck/break_context_tests.z42`（9 例，覆盖 switch/循环/
裸语句/lambda 四类上下文的正负例）。

### switch **表达式**的落空块（`result` 为什么不会被未初始化读）

`OperatorEmitter._emitSwitchExpr` 一开头就 `Alloc` 一个 `result` 寄存器，**每个被采纳的臂各自写它**，
汇合在 `endL`。于是有一个天然的洞：**没有任何臂被采纳时谁写 `result`？**

throw-on-switch-expr-no-match 之前的答案是「没人写」—— 循环走完仍未 `Ended`（= 没有兜底臂）时
直接 `Br(endL)`，`return result` 交出一个**从没写过的槽位**。现象不是崩溃、不是类型默认值，而是
垃圾值：`int a = n switch { 1 => 10 }` 在 n=5 时 `a` 打成 `null`、`a + 1` 打出 17179869186。

现在那一支发 `ConstStr` + `ToStr(subject)` + `StrConcat` + `ObjNew Std.SwitchExpressionException`
+ **`ThrowTerm`**。机制的关键不是「抛了个异常」，而是：

> **`ThrowTerm` 让这个块 `Ended` ⇒ 落空路径根本到不了 `endL` ⇒ `endL` 的每条入边都写过 `result`。**

不变式因此从「靠调用方不读」变成「按构造成立」。三条连带事实，改这段时都要记着：

- **有兜底臂时这一支不可达**（那一支 `ai = sw.ArmCount` 提前结束、块已 `Ended`）⇒ 产物
  **byte-identical**，一条指令都不多发。这也是唯一能分辨「改动是否误伤正常路径」的阴性判据。
- **ctor 键从符号表现查**（`_swxCtorFq`），不硬编码。键规则不平凡：primary ctor 注册为**裸类名**、
  非-primary 才是全签名 mangle（`OverloadBinder._ctorKey`）。
  写成 `SwitchExpressionException$1` 会在运行期变 `MissingSymbolException`（实测）。
- **消息里不放源码位置**：`Throw` 运行期已做 `resolve_line` + `populate_stack_trace`，位置免费；
  而 `Span.File` 是构建机路径，嵌进去会把它烤进 zbc 字符串池、破坏字节不动点与可复现构建。

`switch` **语句**没有这个洞（不产值），发射不变。

> ⚡ 副作用（用户可见，已记入 reference）：`IrInline._termInlinable` 白名单只有
> `Ret`/`Br`/`BrCond`、`IrPureFunctionTable._isFuncPure` 遇 `ThrowTerm` 判非纯 ⇒
> **含不穷尽 switch 表达式的函数不可内联、且非纯**。产品代码里这种站点 0 个，故 z42c / stdlib
> 自身发码不变；用户热路径上应加 `_ =>` 兜底臂。

### lambda / 局部函数体内：「本函数局部」vs「捕获」

绑定 lambda 体时，读一个名字要先判它是**体内声明的局部**还是**外层变量的捕获**（后者发
`BoundCapturedIdent`、进 `_lambdaCaps`，发射端从闭包 env 取）。判据是「名字在不在本 lambda 的局部表
`_lambdaLocals` 里」。

这张表的**唯一写入口是 `TypeEnv.Define`**：lambda / 局部函数的作用域带
`TypeEnv.FnLocals`（指向本函数的 `_lambdaLocals`），`PushScope` 继承，`Define` 顺手登记。于是体内
**任何**声明形式——`var`、foreach 变量、模式变量（`is T x` / `case C c` / 属性·位置模式）、catch 变量、
`out var`、解构——都自动算本函数局部。形参在建作用域时先把 `FnLocals` 置空，免得登记进**外层** lambda 的表。

> 若由各声明点各自 `_lambdaLocals.Put`，容易漏掉 foreach 与模式变量
> ⇒ 被当成捕获 ⇒ 外层根本没有这个变量 ⇒ 发射端往捕获槽塞 `ConstNull` ⇒
> `() => { foreach (int x in xs) { s = s + x; } }` 运行期 `type mismatch in arithmetic: I64(0) vs Null`。
> 新增声明形式只要走 `env.Define`，就不会漏。

### 闭包内的可写绑定

`ExprTyper.CaptureSlot` 对同一个名字只登记一次。`BoundCapture.IsWritten` 记录当前函数对绑定本身的赋值和自增自减。修改引用对象的字段不需要重新绑定引用。内层闭包需要的外部名字经 `StmtBinder._forwardCaptures` 逐层传递，每层独立记录写入。

普通闭包的环境数组在 `MkClos` 后保持只读。`ExprEmitter.Captures.z42` 在创建闭包时决定各槽的表示。

| 捕获 | 存储和访问 |
|---|---|
| 只读标量、对象引用 | 直接存在环境槽中。只读宽联合类型沿用装箱快照 |
| 可写绑定 | 每次创建时分配一个单元素数组，环境保存该数组的引用。读取和写回都使用同一个数组元素，异常退出前的写入也保留 |
| 帧内值结构体 | 即使只读也要将值拷贝到独立的数组元素，创建函数返回后原帧里的句柄会失效。每次调用在入口取一次该元素的句柄，循环内可以复用。整值写入原地更新元素，普通局部变量接收它时仍按值复制 |
| 立即调用的标量 lambda | 提升函数的参数已经是该次调用私有的槽，可以直接写入 |

复制函数值保留原来的环境。创建嵌套闭包时读取当前值，给新的可写绑定分配独立存储。实现不向冻结的环境数组写入，也无需在函数退出时集中写回。回归覆盖见 `src/tests/closures/private_state.z42` 和 `capture_values.z42`。

### 属性的「源名 ↔ 后备字段名」落差（binder ↔ emitter 对称）

属性在符号表中以**源名** `X` 登记一个 `FieldSymbol`，供类型检查查询。`MemberCollector` 与
`ClassDescBuilder` 共用 `FieldSymbol.BackingNameFor` 确定存储。实例和静态自动属性的私有后备字段
都叫 `__prop_X`，分别进入实例字段表和静态字段表。`extern` 属性、带 getter 体或 setter 体的属性
没有后备字段。计算属性的用户标注保存在声明类型上，自动属性的标注保存在后备字段上。

构建类型描述符时先判断是否有后备字段。计算属性只收集带反射工厂的标注，按属性和标注的声明顺序
追加在类型自身的标注之后，键为 `$Property:属性名:标注类型名`。只在遇到带标注的计算属性时创建
临时列表，扫描完成后一次转为数组。`extern` 属性不参与收集，字段可空标记也不会进入类型的标注表。

对普通赋值，`AssignTyper._bindSimple` 在查找 setter 和绑定普通写入目标时复用同一个接收者。
`ExprTyper.BindIndexer` 共用下标参数的装箱与转换，写入时在末尾追加 `value`。接口属性和索引器
通过 `InterfaceClosure.Find` 查找声明接口，按它的类型实参代换返回值并绑定派发槽。
见 `src/tests/interfaces/inherited_accessors.z42`。

绑定写入时，`AssignTyper.CheckWrite` 对原始目标统一检查存储位置、常量、只读限制和 setter 权限。
普通赋值跳过 getter 检查。需要读取旧值时，`AccessChecker.CheckGetter` 检查显式声明的 getter 权限。
前缀与后缀自增自减共用数值规则，`BoundUnary` 保留前后缀区别供发射器选择返回值。

普通复合赋值和自增自减由 `UpdateTarget` 固定读写位置。绑定时沿内联结构体字段向外找到
对象引用，或找到数组与下标。需要保存的表达式按求值顺序放进 `BoundSeqExpr` 的前置局部声明，
读取、二元重载调用和写回共用定位后的目标。即使右侧重新绑定数组或下标，也不会写到另一个元素。
已知不会被后续求值改写的局部直接复用。实例复合运算符和视图元素沿用各自的绑定入口。
见 `src/tests/operators/update_target.z42`。

`ExprTyper.BindBinaryBound` 为普通二元表达式和复合赋值检查操作数、选择重载并确定结果类型。
内建复合移位保留左侧类型。整数提升到 `int` 时，右值能隐式写入才保留左侧类型。
`AssignTyper` 将绑定结果直接交给 `CheckAndConvert` 检查写回，操作数已出错时跳过级联诊断。
见 `src/compiler/z42c.semantics/tests/typecheck/compound_conversion_tests.z42`。

整数寄存器使用 64 位载荷，算术指令的结果标签本身不能保证截位。`EmitContext.ArithmeticTag`
为 8 位、16 位整数和 `uint` 选择 `I32` 中间结果。`OperatorEmitter._finishArithmetic`
在运算类型和目标类型不同时复用显式转换的 `ConvertInstr`。复合赋值和前缀更新返回写入的值，
后缀更新先保存旧值。普通 `byte + int` 保留提升结果。见 `src/tests/operators/promoted_integer_updates.z42`。

写入时，`AccessEmitter._emitStoreTo` 把闭包捕获还原成存储位置，再按局部名、静态成员、实例成员或
数组元素分派。赋值、自增和递减共用这个入口。接收者、形参和隐藏返回槽由 `FunctionEmitter`
分别绑定。实例方法保留声明类型 `OwnerCt` 供成员查找，用闭合实例的布局名计算字节偏移。

裸名先查局部常量和局部变量，再由 `_ownerField` 查询实例成员。没有实例接收者或命中静态字段时
不走隐式 `this`。每个方法直接读取绑定阶段已经填好的 `OwnerCt.Fields`，保留继承来的属性信息。

| 成员 | 读写规则 |
|---|---|
| 普通字段 | 使用字段名，读取时沿用 `IsReadonly`。同名的 `get_X`、`set_X` 普通方法不改变字段访问 |
| 类的实例属性 | 根据 `FieldSymbol.IsProp` 和 `IsPropNoSetter` 派发访问器。裸写 `X = v` 和 `this.X = v` 经过同一条 `_storeClassField` 路径 |
| 只读自动属性 | `AssignTyper` 用 E0452 限制非法写入。合法的构造器写入使用 `PropBackingName` |
| 结构体 | 自动属性按布局访问后备字段。计算属性直接调用闭合类型的 getter 或 setter，接收者是结构体句柄 |
| 只有访问器的外部成员 | 没有字段符号时可以按方法表解析访问器。接口继续通过接口槽派发 |

基类的字段符号由 `_passInheritFields` 并入子类，子类方法表可能缺少继承的访问器。因此不能只靠
当前类是否声明了 `set_X` 判断写入是否会调用 setter。参见 `src/tests/classes/field_resolution.z42`、
`auto_property_access.z42` 和 `z42c.emission/tests/codegen/field_resolution_tests.z42`。

结构体的计算属性没有字段偏移。访问 `Current.Last.X` 时，`AccessEmitter._structPath` 在
`Current` 处调用 getter，以返回值为根解析 `Last.X`。结构体用直接调用，类的裸名、显式成员和
接口属性共用 `_emitGetter`。两种调用都为按值返回的结构体传入隐藏返回槽。
普通标量 getter 交由 `CallPlan.Accessor` 选择直接或虚调用。
同名参数优先于隐式接收者。相关用例见 `src/tests/structs/property_paths.z42`。

setter 对数组元素和类内可写字段复用实例方法的接收者。若接收者是嵌套在值区内的
可写结构体字段，`_storeComputedStructProperty` 保存根句柄和字段路径，复制出接收者，
调用正常返回后沿原路径写回。根表达式中的下标只求一次。结构体类型的 `value` 参数有独立副本。
见 `src/tests/structs/computed_property.z42`。

## 嵌套类型的展平（NestedFlatten）

嵌套类型（`class Outer { class Inner { … } }`）**不是**在符号收集 / IR 发射的各 pass 里各自
特判的，而是被一个**语义前置 pass** 一次性抹平：

1. **parser**：类成员位置遇 `class` / `struct` / `interface` / `enum` / `record` 关键字 → 按类型声明
   解析（其成员体递归解析成员 ⇒ 深层嵌套天然支持）。
2. **展平（`NestedFlatten`）**：把嵌套类型**提升为顶层声明**、名改 `Outer+Inner`（任意深度
   `A+B+C`）。此后符号收集 / 名解析 / TYPE·SIGS·FUNC 发射全部把它们当**普通顶层类型**处理——
   零新机制。pass 幂等（每个编译单元只展平一次）。它同时在 AST 上把嵌套类型的 base / 接口引用
   限定到 `+` 全名，于是 `class Inner : Outer.Other` 这类兄弟嵌套继承不必在下游再解释一次。
3. **名解析**：类型位置的点串 `Outer.Inner` → 转 `+` 键（`Outer+Inner`）查表；namespace 限定名
   （`Std.Console` → `Std+Console` 未注册）自然跳过，无需先判断点号是哪种含义。
4. **runtime 反射**：`GetNestedTypes` 扫已加载类型取 `<this>+<simple>`（直接子）；
   `GetDeclaringType` / `IsNested` 从 `+` 派生；`Type.Name` 的简单名同时按 `.` 和 `+` 取末段。

**格式代价为零**：嵌套关系纯从名字派生（找 `+`），类型元数据不加字段 ⇒ 无 zbc / zpkg bump
（与数组 `[]` 后缀、构造泛型 `<>` 串同一设计路数）。

> 自举纪律：z42c / stdlib 源码**不使用**嵌套类型，`NestedFlatten` 对它们零改动 ⇒
> 自举字节不动点零扰动。

面向用户的规则见 [嵌套类型](https://z42-lang.github.io/z42/reference/language/nested-types.html)。

## 继承链的不变量：无环、无层数上限（E0502）

编译器里沿继承链走的循环有二十来处（子类判定 / 成员查找 / 重载适用性 / 虚派发判定 / devirt 目标 /
导出字段合并 / 父接口闭包 …）。它们共同依赖一条**收集期建立的不变量**：

1. **无环**：`SymbolCollector._passRejectBaseCycles` 跑在 `BindTypeRefs` 之后（基类句柄已绑）、任何沿
   继承链走的 pass 之前，挂在唯一的收集序列 `CollectAll` 上（`Collect` / `CollectWithImports` 只是它的单 CU 包装）。类沿
   `BaseOf` 走、接口沿父接口图做可达性，走回起点即报 E0502，并**清掉起点的基类型**断环。每个环只报一次。
   同一个 pass 先判 **struct 不参与继承**（`_rejectStructBase`，E0504）：struct 有基类、或类的基类是 struct，
   同样报错并清掉基类。不拦的后果是布局错位——struct 的字段布局不含基类字段（写基类字段时 emitter 崩），
   类按引用布局读 struct 基类的字段会**静默读错偏移**。
2. **无层数上限**：环断开后链必然有限，所以走查循环**不设层数上限**，只经 `SymbolTable.NextBaseHop`
   计跳——超过 10 万跳只可能是不变量被破坏（某条环没断 / 名字回落绕回自身），此时**抛内部错误**。

不要回到「`hops < 32` 到上限就当链到头」：那会让深于上限的类层次**静默**丢继承成员（`IRoot r = deep;`
误报 E0402、父接口方法 E0401），而且没设上限的那一半循环在真有环时直接死循环。

另一条纪律：**每跳走句柄（`BaseOf`），不按 `BaseName` 短名重查**。跨 ns 同短名（`A.Foo : B.Foo`）按短名
查会查回自己 —— 那是一条假环，过去被层数上限掩盖。导入侧的 `TsigReconcile._rebuildClass` 对 zbc 里的
基类链同理：链长不设上限，按 FQ 名判出环即视为包损坏（源码里的环编译期就报了）抛错。

## 数组类型（`Z42ArrayType`）的检查

`T[]` 在语义层是 `Z42ArrayType { Elem }`（Z42Type.z42（`HasAssocType`），
**不变，无协变**）。TypeChecker 侧三条：`new T[n]` 校验 `n` 为 `int`；`arr[i]` 校验 `arr` 是数组
类型、`i` 是 `int`，结果类型取元素类型；`.Length` 仅允许在数组类型上访问、返回 `int`。
多维下标 `a[i, j]` 报 E0402（ExprTyper.z42（`_bindLambdaArg`），提示改用 `a[i][j]`）。

## IR 生成（IrGen）

Bound 树 + `SemanticModel` → `IrModule`。逐个类方法与顶层函数交给 `FunctionEmitter` 发射为寄存器式 IR 函数，汇总类描述与字符串池成 `IrModule`。函数以 `Class.Method`（类方法）或函数名（顶层函数）为键。

生成入口 `IrGen.Generate(cu, model, optSet)` 同时接收编译单元和语义模型。前者提供声明与源码信息，后者提供已绑定的函数体和符号表。可以用 `--dump-bound` 和 `--dump-ir` 对照同一段源码。

### 从调用表达式到调用指令

| 阶段 | 保留的信息 | 由谁决定 |
|---|---|---|
| 语法 | `CallExpr.Callee`、按源码顺序排列的 `Args`、显式 `TypeArgs` 和 `Span` | 解析器记录写法，省略类型实参时数组为空 |
| 绑定 | `BoundCall.Kind`、接收者、`MethodName`、接口槽、适配后的实参和返回类型 | `MemberResolver` 与 `OverloadBinder` 完成[重载决议与派发键选择](call-binding.md)，处理命名实参、默认值和 params |
| 泛型绑定 | `MethodTypeArgs` 和并行的 `MethodTypeArgFwd` | `MemberResolver._applyMethodTypeArgs` 接受显式或推断结果。转发外层方法型参时保存其在**调用方**的下标 |
| 发射 | `CallInstr.Func` 或虚调用槽、实参寄存器、运行期类型实参 | `ExprEmitter.VisitCall` 将普通调用交给 `CallEmitter`。直接调用按需在实参前放接收者、末尾放结构体返回槽。转发下标编码为 `$mta:<idx>` |
| 错误恢复 | 原始诊断和空模块 | 前端已有类型错误时，`CuCompile.GenerateIfClean` 跳过整个编译单元的 IR 生成，避免对恢复节点继续发射 |

发射端仍需根据已选键限定命名空间、查依赖索引、选择特化体或做去虚化。这些步骤解决物理目标和布局问题，不能用寄存器类型重新选择源语言重载。普通调用的入口位于 `z42c.emission/src/IRBuilder`，同包的 `Lowering` 目录负责接口桥、模块初始化和记录类型等合成。

源码定位沿用绑定节点的 `Span`，`StmtEmitter` 按语句调用 `TrackLine`，同一语句中的多个调用可以共享行表条目。局部函数提升时仍要读取 `BoundLocalFunction.Decl` 的形参和修饰符，函数体则取自已绑定的 `Body`。这些信息无需通过重新遍历原始调用表达式获得。

### 引用转换的非空判断

当 `x` 的静态类型为 `object`、`T` 为普通引用类或接口时，`(x as T) != null` 和 `null != (x as T)` 直接发射 `is_instance`。只求值一次 `x`，沿用 `as` 的类型名解析，保留闭合泛型实参。需要转换结果、结构体拆箱或记录类型相等比较时仍走原路径。

### 操作数的值与局部槽

`Pair(x, x = 2)`、`x + (x = 2)` 和 `[x, x = 2]` 都要保留第一次读到的 `x`。发射器若只记录寄存器编号，等到指令使用它时，局部槽可能已经被覆盖。

`BoundExpr.PreservesLocals` 表示求值期间可证明不会改写局部槽。绑定节点在构造时汇总子表达式的标记，发射时无需重复遍历右子树。新节点默认按可能写入处理。该标记只用于判断能否复用操作数，不能据此删除或移动表达式。

- 二元运算、下标和赋值用 `ExprEmitter._emitBefore` 检查下一步求值。数组访问要保留求下标前的数组引用，赋值还要保留定位写入位置前的右值。短路运算仍由控制流决定是否求右侧。
- 数组字面量和 `CallEmitter._emitArgs` 从末尾跳过连续的只读表达式。普通调用、函数值调用和立即调用的 lambda 都按绑定后的形参位置发射实参，随后求接收者，因此接收者也可能覆盖最后一个实参读过的槽。

`ExprEmitter._emitOperand` 在求值前记下 `NextReg`。标量和对象引用的结果寄存器若小于这个界限，就可能借用了已有槽。后续求值可能写入时先用 `CopyInstr` 保存，独立临时寄存器可直接使用。`ref` 保留地址。回归用例见 `src/tests/basic/argument_snapshots.z42` 和 `operand_snapshots.z42`。

结构体实参即使排在最后，方法体也可能修改它。调用和属性 setter 共用 `ExprEmitter._copyArgument`。结构体按布局复制到独立值区，联合类型由 `_snapshotUnion` 处理紧凑值与宽值槽。直接传入 `new` 的结果时已有独立值区。setter 单独接收 `value`，对它的修改不会改变赋值表达式的结果。

构造器初始化子句 `this(...)` 和 `base(...)` 在 `BoundCall.Receiver` 中保存当前实例。`Args` 只含显式或补齐的实参。发射直接调用时才把接收者放到首位，因此委托构造器能初始化原实例，同时按值复制结构体参数。回归用例见 `src/tests/structs/by_value_arguments.z42`。

### 结构体的直接返回

调用方为按值返回的结构体分配已清零的隐藏返回槽（sret）。当函数直接执行
`return new P(args);`，且构造类型和返回类型使用相同的已知结构体布局时，
发射器按原顺序求出实参，再把返回槽作为构造器的 `this`。这样可以省去被调函数内的
`struct_alloc` 和 `struct_copy`，调用方仍持有独立的值。

直接返回普通函数或静态方法的结果时（如 `return Make(n);`），发射器在解析调用目标和
实际返回布局后，可把同一返回槽传给被调用函数。只有最外层调用可以复用它。
例如 `return Make(Make(n).x);` 中，内层调用保留独立的临时槽。
实例方法、委托间接调用、异步结果转换和宽联合不走这条转发路径。

返回已有变量时仍复制值。动态类型参数构造、需要擦除转换的返回值以及
`try`、`catch`、`finally` 内的返回沿用原有路径。构造器可能在写入部分字段后抛出异常，
这时捕获异常的分支必须能返回一个干净的值。

### 宽联合的返回与解构

对带引用的宽联合，直接返回分支构造表达式时，`StmtEmitter` 先求出所有实参，再将完整值写入调用方的隐藏返回槽。需要执行 `finally` 或做擦除转换时仍走常规返回路径。声明局部变量时，只有调用产生了本次求值新分配的独立值槽，才将该槽绑定到局部。借用其他局部或参数时仍按值复制。

`PatternEmitter` 在单个分支模式内复用连续绑定所读的同一载荷字。切换存储单元或经过可能执行用户代码的子模式后，下一次读取重新取值。布尔字段按字节偏移直接生成真值位，读取时在原位置比较整个字节。执行用例见 `src/tests/types/reference_union.z42`。

### 闭合联合集合的数组快照

闭合联合实参通过 `ExprEmitter._rtArgName` 注册具体布局，同时保留名义类型名。
`ToArray` 和 `Dictionary.Values` 沿用普通方法调用。集合内部的擦除型参数组保留装箱值，
由库在导出独立快照时调用 `Array.Snapshot`。运行时根据源数组的元素名查找已注册的内联布局，
按名义类型和布局验证装箱值，并复制当前分支的完整存储映像。普通读取继续复用已有的装箱值。

### 方法体的查找键是两端**手拼**的，落空必须大声失败

`SemanticModel` 只存「键 → 已绑定的体」，键是 `ownerKey + "." + methKey` 这样**手拼的字符串**：
写端在 `DeclBinder` 有 7 处各拼一遍（普通方法 / ctor / 属性 get·set / 索引器 get·set / 自由函数），
读端在 `IrGenMemberEmitter` / `IrGenTypeEmitter` / `IrGenAuxEmitter` 约 10 处各重拼一遍，
**没有共享的键构造器**（只有 `OverloadResolver.MethodKeyOf` 覆盖了 `methKey` 那一半）。

而发射侧同时还有**另外两套名字**：`emitKey`（会被改写成 `IrStaticCtor.MethodKey` 或
`methKey + "$struct"`）与 `irName`（FQ / 实例化名）。三套名字 + 两处特例改写。

> 🔴 **落空的后果若不处理就是「零诊断丢掉整个方法」**：`md.HasBody` 为真（AST 亲口说有体）而
> `bodyM.HasBody(key)` 为假时，若那个 `if` **没有 else** ⇒ 这个方法一个字节都不发，
> 编译成功，直到运行期才以 `undefined function …` / `MissingSymbolException` 现形 ——
> 位置离原因很远，而原因是**编译器自己的键构造 bug**，不是用户的错。
>
> 所以那里 `throw` 一条内部不变式（同 `OverloadResolver.MethodKeyOf` 的不变量），消息里同时打出两个键。

> 🔴 **有错误就不进代码生成**（`CuCompile.GenerateIfClean`）：本文件有 parse / 类型检查错误，或包里有收集期
> 错误（收集期诊断要到并行段之后才分发到各文件，故由 `CompileCuTask.PkgHasErrors` 单独带进来）⇒ 不调
> `IrGen.Generate`，回空模块（产物本就不落盘）。于是 emission 只处理通过检查的程序，内部**不为绑定器的错误
> 恢复节点设守卫**：没绑的体、没建的布局（如撞内建基元拼写的 `[Record] struct Single`，E0499 ⇒ `StructLayout`
> 判它是标量、根本不建布局）都到不了 emitter。曾经的形态是 emitter 里一族 `!HasTypeErrors` 守卫，漏一处就把
> 「一条诊断」变成「编译器崩栈、诊断一个字都没打出来」（实测：struct 上拼错字段名）。
> 代码生成在有错时也没有别的产出要交：依赖集来自绑定期 + `DepUseCollector`，using 告警在有错时本就跳过。

> 🔴 **访问器与方法同源**：属性 get/set、索引器 get/set 四处读端也必须用 `ownerKey` 拼键、体从
> `SpecBodyModel ?? model` 取、落空走同一个 throw（`_requireBody`）。
> 若读端拼 `c.Name + ".get_X"`、只查本 CU 的 `model`、查不到静默跳过，而写端（`DeclBinder`）用的是 `ctKey`
> （arity-mangle 时是 `Name$N`），那么同包里既有 `class Box` 又有 `class Box<T>` ⇒ `Box<T>` 的计算属性 / 索引器
> 一个字节都不发，运行期才 `VCall: function Box$1<int>.get_X not found`。

**改键的纪律**：动 `methKey` 的拼法必须同时看写读两端。代码里有一条注释记着实测教训 ——
「只改**发射名**，不能改 `methKey`：两者一起改会让 `model.HasBody` 落空 → 函数根本不发射」。

### 字节布局表（StructLayout）是包级单例，不随 CU 重建

`StructLayout`（struct blob 布局 / class 合成内联布局 / 对象全字段布局）由
`StructLayout.BuildFromSymbols(symbols)` **一次性全量预计算**：先抽符号表里每个类型的
`OwnFieldNames`/`OwnFieldSpellings`，再依次填满 `_cache`（struct）、`_inlineCache`、
`_objectCache` 三张表。ClassDescBuilder（写 zbc 布局块）与 ExprEmitter/AccessEmitter/
PatternEmitter（烘焙 `struct_fget_prim` 等指令的立即数 offset）**同源查这一张表** → 写侧与
读侧偏移必然一致。

这张表的输入只有 `SymbolTable.Classes` / `SymbolTable.Interfaces`，二者是**包级**数据：

- 唯一的写入口 `Z42ClassType.AddOwnField` 只在 `SymbolCollector`（本包源码）与
  `ImportedSymbolLoader`（跨包导入符号）阶段调用，二者都在 per-file 编译循环**之前**跑完；
  `TypeChecker.Infer` / `IrGen.Generate` 全程不写。
- 每个 CU 拿到的 `model.Symbols` 是 `SymbolTable.WithAliases` 的**浅拷贝视图**——只换
  `CurrentAliases`，`Classes`/`Interfaces` 与包级表**共享同一引用**。

所以「逐 CU 各建一份」与「整包建一份」结果恒等。故布局表由 `IrDump.BuildPackageCus`
在 per-file 循环前算一次，经 `CuCompile._compileCu` 注入 `IrGen.Layouts`；`IrGen.Generate`
只在**未注入**时（单文件 `--dump-ir` / 单测路径）自行计算。

> **为什么这不是可有可无的微优化**：若每个 CU 都把**整包 + 全部导入符号**的布局重算一遍
> ——以拆出 `z42c.symbols` 之前的 `z42c.semantics`（95 个文件）为测量对象，就是重建 95 次，实测占该编译总指令数的 31.8%。
> 提出循环后指令数 165.0 G → 114.7 G（−30.5%）、峰值 RSS 2.96 GB → 1.42 GB（−52%），
> 产物逐字节不变。

**并行安全：基表只读，按需计算进各 CU 的视图**。预计算只覆盖**定义名**；泛型**实例化名**
（`Pair$1<P>`）的布局（`LayoutOf` / `InlineLayoutOf` / `ObjectLayoutOf` 的实例化分支）只能在代码生成
时按需算，那一步要写缓存与环检测在途集（`_inProgress`）。若并行 worker 直接共享基表：两个 worker 同算
一个实例化时，后到者在在途集里看见先到者的键、误判为递归自含而拿到**空布局**
（`FieldIndexOf` = -1 ⇒ `struct field path: layout lookup failed`，CI 上偶发）；`StrMap` 并发读写本身也
不安全。故 `CuCompile._compileCu` 给每个 CU 一个 `StructLayout.ForkView()`：定义表与基表的预计算缓存
只读共享，未命中时回落基表，按需算出的布局只进视图自己的缓存。基表在 `BuildFromSymbols` 之后不再被写。
新增惰性计算路径时，缓存读必须同样「先查自己、再查基表」，写只写自己。
`z42c.semantics/tests/layout` 的 `test_views_compute_same_instantiation_concurrently` 用真线程压这条
（退回共享基表时几乎每次都红）。

### try/catch/finally 的控制流下沉（finally 非局部退出）

z42 无独立的 finally 执行机制——`StmtEmitter._emitTry`（语句 & 控制流簇，从 `FunctionEmitter` 分出）把 `finally` **desugar 成普通基本块**，接到每条离开 try 区域的边上：

| 退出边 | finally 如何接上 |
|--------|------------------|
| try 体正常 fall-through | `try_end → br finally → after` |
| 各 catch 子句 fall-through | `catch_start … → br finally` |
| 未捕获异常（无 user catch 时） | 合成 `"*"` catch-all → 内联 finally → `rethrow`（异常表回卷） |
| **`return` / `break` / `continue`（非局部退出）** | 见下 |

前三条是结构化 fall-through / 异常回卷，天然经过 finally。**非局部退出**（try 体或 catch 体里的 `return` / `break` / `continue`）会直接发射终结指令离开当前块——若不特殊处理就**跳过 finally**（例如 `Std.Json`/`Std.Toml` 递归深度守卫 `try{return}finally{_depth--}` 的 `_depth` 会只增不减而误报 nesting too deep）。

正确下沉靠 **finally handler 栈**（状态 `FunctionEmitter._finBodies`/`_finDepth` 存于 hub、内层在顶；推/弹/内联在 `StmtEmitter`）：

- `_emitTry` 在发射 try 体 + catch 体**前** `_pushFinally(t.Finally)`、发射 finally 三处副本**前** `_popFinally`（副本本身不含自己）。
- `return`：先求值返回值（**finally 运行前**捕获，`_finDepth>0` 时物化到独立寄存器，使 finally 对局部的写不污染返回值——镜像 C#/Java），再 `_emitPendingFinallys(0)` 内→外内联发射**全部**外层 finally，最后 `RetTerm`。
- `break`/`continue`：`_emitPendingFinallys(floor)`，`floor` = 目标循环入栈时记录的 finally 栈深（`EmitContext` 循环栈每层存 `BreakFinFloor`/`ContFinFloor` 两个底——`switch` 的 `continue` 转发外层循环，continue-floor 继承外层，故与 break 分开），只跑跨越目标层边界的 finally。
- 发射 `finally[i]` 时把 `_finDepth` 临时截断到 `i` → finally 内部的 `return` 只跑更外层、绝不自我重入；某层 finally 自身非局部退出（块 `Ended`）即止。嵌套 try-finally、return-in-finally 覆盖 supersede 语义。

**关键不变量（自举）**：`_finDepth==0`（无 finally 包裹）时发射路径不变 → z42c 自身零 `try/finally`，故 gen1==gen2 不动点不受影响。用例见 `src/tests/exceptions/finally_nonlocal_exit`。

### foreach 三-path 下沉（数组 / 索引 / IEnumerable）

直接遍历整数范围字面量时，`StmtBinder._bindRangeLoop` 将已绑定的两个端点依次保存。
右开区间发射计数 `for`，闭区间在执行用户代码前推进或终止游标，避免最大值加一。
用变量保存的范围仍走枚举器。`ref foreach` 用隐藏数组和下标构造循环，
`RefLocalBinder` 把局部引用读写还原为数组元素访问，不持有裸地址。

其余 `foreach (T x in coll)` 按目标静态类型走**三-path 决策树**（`StmtBinder._bindForeach`，优先级从上到下、首个命中即用）：

1. **数组**（`coll` 是 `Z42ArrayType`）→ `ArrayLen` 求长 + `ConstI32` 计数器 + `ArrayGet` 取元素（`_emitForeach` 计数器循环）。
2. **整数索引器**：按优先级选择 `Count` 或 `Length`（字段、属性或方法），循环前求值一次。接收者或元素是非标量结构体时，`_bindStructIndexLoop` 保存接收者，再把计数、下标读取和循环体绑定为普通 `for`。这样结构体方法使用直接调用，具体结构体返回值使用隐藏返回槽，擦除类型参数的索引器沿用普通下标的拆箱规则。其余索引器走 `_emitForeach` 的计数循环。
3. **IEnumerable 协议**（既非数组、也无 `get_Item`+`Count`，但有 `GetEnumerator()`）→ **binder 脱糖**（`_bindForeachEnumerable`）成既有 AST：
   ```
   { var __e = <coll>.GetEnumerator();
     try { while (__e.MoveNext()) { <T> x = __e.Current; <body> } }
     finally { __e.Dispose(); } }
   ```
   再交 `_bindStmt`——**复用** struct 值返回（sret）/ try-finally 栈（上节）/ break-continue-return 经 finally / 方法·属性派发**全部既有 lowering**，零新 Bound 节点、零新 emitter。`__e` 取 `GetEnumerator()` 的**具体 struct 类型**（pattern-based 无装箱），`__e.Current` 是 struct 属性 getter（经 `get_Current` 静态 Call / sret-aware）。

**关键不变量（自举）**：path 1/2 的 `_emitForeach` 完全不动、path 3 的脱糖只在 IEnumerable-only 类型上触发——z42c 源自身 foreach 均走数组/索引 path，从不进脱糖分支 → gen1==gen2 逐字节不动点不受影响。无新 IR 指令 / 无格式 bump（`GetEnumerator`/`MoveNext`/`get_Current`/`Dispose` 全是既有 `Call`/`VCall`）。`ListEnumerator<T>`/`DictionaryEnumerator<K,V>` 是 `Std.Collections` 的 `[Record] struct`（值语义、迭代零堆分配）。用例见 `src/tests/basic/foreach_ienumerable.z42`。

> **配套要求**：foreach 脱糖用的 `__e.Current` 依赖 struct **属性 getter** 读的两点：① 成员不能一律当字段发 `struct_fget_prim @-1`（见 [struct 值语义](../runtime/struct-value-semantics.md)）；② imported 泛型 struct 属性 getter 返回类型须经 `_substGeneric` 替换（否则松绑 `Unknown` → sret 失配；`MemberResolver` 的 `Z42InstantiatedType` 成员访问分支处理属性 getter + 替换）。

## sealed 调用的去虚化

`InheritanceResolver._passSealedEnforce` 在覆盖关系确定之后检查 sealed 类及方法。发射时，`CallEmitter._emitCall` 在 `Opt.Devirt` 启用时尝试将目标唯一的虚调用降级成直接 `Call`，让后续 `IrInline` 有机会内联。

`EmitContext.DevirtReceiverClass` 对泛型实例取定义类。`ResolveSealedTarget` 沿接收者基链查找相应注册键的最近声明。接收者类型为 sealed 或命中声明为 sealed override 时，且目标有可确定的函数名，才生成直接调用。复用声明类的命名空间和条件 arity 后缀，保证函数名与发射端一致。

跨包导入的成员表可能在派生类下列出继承的方法。`_depHasFunction` 按目标函数的真实全限定名在依赖索引中校验，别名命中不能当作声明。继承行的派生类名查不到已发射函数时继续沿基链寻找实际声明。找不到确切目标时保留 `VCall`。

## 热路径的发射选择

- 同步且立即调用的 lambda 可以将标量捕获放到函数参数前部，直接发射 `Call`。异步调用、需要结构体返回槽、捕获引用或总参数超过 16 个时保留通用调用路径。
- `new` 构造的结构体实参已拥有独立槽，直接交给被调方。局部实参默认复制。内联后若副本仅用于紧随其后的基元字段读取，复制传播会让这些读取直接访问源槽。中间存在写入、调用或其他用途时保留副本。
- 泛型方法特化时，已确定为内建标量的数组元素跳过 `__box_struct`，擦除体和用户结构体保留快照。
- 插值按源序求值并完成格式化。8 至 255 段调用 `__str_concat_parts` 一次拼接，其他长度用二元拼接。数组字面量计数字段为一个字节。
- 以 32 位整数为目标的长 `switch` 语句，若标签为严格递增的整数常量且无守卫、默认分支缺省或位于末尾，则二分缩小范围后在叶子顺序比较。其余模式仍逐臂匹配。
- 在上述有序分支中，若标签是等距非负 `int`，步长为 2 的幂（包括 1），且每个分支只返回从某个非负值开始逐一递增的 `int` 字面量，则先检查上下界和间隙，再由标签序号加上起始返回值。越界和间隙仍进入原来的未命中路径。有待执行的 `finally`、结构体返回槽或擦除转换时保留二分路径。
