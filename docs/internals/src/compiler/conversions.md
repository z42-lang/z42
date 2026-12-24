# 类型转换的实现

> **页型**: 机制页 ｜ **代码**: `src/compiler/z42c.symbols/src/TypeModel/Conversion.z42`
> （`Classify` / `_classifyUser` / `_findConvIn` / `ProvablyFails`）· `TypeChecker.ConvertIfNeeded` · `TypeOpTyper._bindCastExpr`
> **相关**: [源代码编译流程](source-compile.md) · [架构总览](architecture.md)
>
> 用户视角的**转换规则**（哪些隐式、哪些要写 `(T)`、报什么错）在语言参考的「类型转换」页
> —— 那里是语义 SoT。本页只讲**分类器怎么判、lowering 落在哪**。
>

## 分类器的判定顺序

`_classifyBuiltin` 返回内部联合 `ConversionPath`。命中内建规则时，`Builtin(kind)` 携带转换种类，包括显式转换。只有 `SearchOperators` 才继续查找用户转换运算符。这样，显式内建转换也能阻止回退。

用户运算符查找先查源类，再查目标类。`OperatorMatch.Missing` 表示未命中，`Found(method, owner)` 同时保留方法和查找它的类。中间类型提示通过 `HasUserConversionVia` 直接使用已解析的类，避免同名类型遮蔽。

只检查类型的调用用 `Conversion.ClassifyKind` 读取种类，`Conversion.IsImplicit` 将种类投影为布尔值。显式类型的变量初始化、赋值和返回值还要生成绑定节点。`CheckAndConvert` 在同一表达式上复用 `Conversion.Plan` 的结果。联合 `ConversionPlan` 用 `Standard(kind)` 表示普通分类，用 `User(method, owner)` 保留运算符。继承来的运算符将 owner 留空，由发射端按声明类限定。

诊断使用装箱前的表达式。若装箱已生成目标类型，则直接保留装箱节点。其余表达式按分类生成隐式运算符调用或数值表示转换。调用参数可能按擦除签名装箱，检查和降级的目标类型不同，因此仍分步处理。显式强转等需要完整结果的入口继续使用 `Conversion.Classify`。

`Conversion.Classify` 的判定顺序（短路），镜像 `_isAssignable` 的分支序，保证与其布尔等价：

```
1. 任一侧 error/unknown          → Absorb
2. 恰一侧泛型形参                 → GenericErase
3. to == object                  → 值 prim 源 Boxing；否则 ImplicitRef
4. 两侧数值 prim                 → 数值矩阵（Identity / ImplicitNumeric / ExplicitNumeric）
5. from.IsAssignableTo(to)       → Identity（同名类 / 接口 / 数组 / func / 别名 prim）
6. class/instantiated → 基/接口  → 命中 symbols 上转查询则 ImplicitRef；下转则 ExplicitRef；否则 None
   6a. instantiated → 接口（G）  6b. instantiated → 裸 class（H）
   6c. instantiated → instantiated（H2）  6d. 裸 class → instantiated（I）
   6e. interface → 祖先 interface（F2）
7. object/接口 → 值 prim         → Unboxing
8. 否则                          → None
```

> 上表编号沿用旧序。后来补进 `_classifyBuiltin` 的几段短路**插在表里的这些位置**（编号不重排）：
>
> - **1 与 2 之间——任一侧是 union**：`from.IsAssignableTo(to)` 为真记 `Identity`，否则 `None`，判定到此为止，
>   union 不再往下走数值矩阵与类分支。
> - **2 与 3 之间——enum ↔ 整数、异种 enum**：`ExplicitEnum`（只显式；同名 enum 留给步 5 判 `Identity`）。
> - **3 与 4 之间**：数组 → 基类 `Array`、委托 → 族基类 `Delegate` 记 `ImplicitRef`（`Delegate` → 具体委托是 `ExplicitRef`）；
>   值类型 → 其基类（`ValueType` / `Enum`）记 `Boxing`，反向 `Unboxing`。
>
> 另有两处与表序不同：**步 7（拆箱）实际排在步 6 之前**——翻转后 object 与值基元都是 `Z42ClassType`，
> 先走 class→class 会误返 `None`；**步 8 的「否则」**先是内建 `None`，`Classify` 再回退查用户自定义转换
> （见下文「用户自定义转换的实现」），仍未命中才是 `None`。

> **步 6e（F2）** 补的是 iface→iface 这条边（class→iface（F）、inst→iface（G）、class→class（E）之外）：
> 缺它时 `IBase b = derivedIface` 落到步 8 报 E0402。该缺口会在五个消费点各露一次面（赋值 / 实参 /
> 返回 / 函数位约束 `ConstraintChecker._funcPosOk` / 接口实现的返回协变
> `InheritanceResolver`），全部收敛到 `InterfaceClosure.IsInterfaceSubtype` 这**一个出口**。
>
> 判定走 `InterfaceClosure.BaseAt` 沿父接口链上溯，**不走** `SymbolTable.InterfaceDerivesFrom`：
> 后者比的是 `BaseNames` 里的字符串，既认不出两种拼写（`: IDisposable` vs `: Std.IDisposable`），
> 也在裸名化时把链上的类型实参丢了。`BaseAt` 这两件事本来就做对了（解析声明形态 + 逐层代换
> 实参），所以这条边是搭在既有机制上的，没有第二套遍历。
>
> ⚠️ **步 5 的对称陷阱**：`Z42InterfaceType.IsAssignableTo` 不能只比 `Name()`，
> 因为 `Z42InstantiatedInterfaceType.Name()` **刻意返回裸名**（元数据拼写要稳）⇒ 只比 `Name()` 会让 `IBox<int>` 与
> `IBox<string>` 在步 5 就被判成 `Identity`。这与 H2 那条「只比 `Name()` 全等」是同一个坑的
> 接口版，但后果更重：类那半是**误报**（编不过、拦住正确代码），接口这半是**静默错值** ——
> 实测 `IBox<string> s; IBox<int> i = s; int bad = i.Get();` 编译期零诊断，跑出 `bad = hello`、
> `bad + 1 = hello1`，exit 0。接口身份的判据收敛在 `Z42InterfaceType.SameInterface`
> （两侧 ns 齐备时比 FQ、否则比短名；再逐位比类型实参的规范名。一侧是**裸定义**时按名放行 ——
> 那表示实参未知，与本仓「信息不足一律放行」的口径一致）。
>
> **`Name()` 保持裸名不变**：它同时是元数据拼写与查找键，改它会打烂派发与 golden。诊断文本
> 另走 `Z42Type.DiagName`（实例化接口 → `NameWithArgs()`，其余原样），否则实参不符会打印成
> 「cannot assign IBox to IBox」。也刻意**不改 `Dump()`** —— 那是 `--dump-bound` 的既有形态。

> **步 6c（H2）** 负责 inst→inst（G/H/I 三条之外）：步 5 的 `Z42InstantiatedType.IsAssignableTo` 只比 `Name()` 全等，
> 没有 H2 则 `Bag<int> b = new SubBag<int>();` 直接 E0402。H2 的判定 = **类型实参逐位规范同名**
> （C# 类不变量：`Bag<string> b = subBagOfInt` 必须继续报错）**且** `Def` 名有子类关系。
>
> ⚠️ H2 只有在**基类链本身可走**时才有意义。更深一层是：`Z42ClassType.BaseName`
> 存**裸基类名**而非带泛型实参的文本（`"Bag<T>"`），因为它的每个消费方都拿它当 `Classes` 的键用，
> 否则 base 链会在泛型基类处**静默截断**（`IsSubclassOf` 恒 false、继承成员找不到）。详见
> source-compile.md「基类名裸名化」。
>
> **未覆盖**：基类声明处换了实参（`class Sub<T> : Bag<string>`）。`BaseName` 只存名字、不存基类
> **实参**，无从代换 ⇒ 仍报 E0402。同因 `GBase<int> b = new CSub();`
> （非泛型派生 → 泛型基类实例化，步 6d 要求 `Def` 同名）也仍不通。要修得正确需在类符号上存
> 「已解析的基类型」而非基类**名字**，属类型模型改动。

> **关键设计**：数值 prim 对（步 4）**提前到结构判定（步 5）之前**——否则有损拓宽（`int→float`）
> 会被 `IsAssignableTo`（其 `_canWiden` 判其为拓宽）笼统当成 `Identity`，丢掉"有损"信息。提前后
> 数值对一律走细粒度矩阵。这只让
> **种类标签正确**，

`_isAssignable(from, to, symbols)` = `Classify(...).ImplicitOk()`。它是**纯类型**判定
（不看表达式），窄化 / 有损浮点返回 `false`；重载候选决议等复用它的地方，窄化实参"不可赋"
= 不参与该候选（与 C# 一致）。

### 隐式上下文检查：`CheckImplicitConvert`（含常量在范围内例外）

赋值 / return / 传参这些**隐式上下文**的检查由 `CheckImplicitConvert` 与 `CheckAndConvert` 共用的 `_checkImplicitKind` 完成——
比纯类型 `_isAssignable` 多一层**表达式感知**：

```
1. ConvResult.IsImplicitKind(kind)  → true（放行）
2. ExplicitNumeric ∧ 目标整数/char ∧ value 是编译期常量整数且在目标范围内 → true
      （C# 常量在范围内例外：`byte b = 48;` ✓，`byte b = 300;` ✗）
3. 存在显式转换（kind != ConvKind.None）→ 报 E0439「cannot implicitly convert 'X' to 'Y';
      an explicit conversion exists (are you missing a cast?)」
4. 否则（根本无转换）→ 报 E0402 TypeMismatch
```

> **常量例外**只覆盖**整数/char 目标**（`_constIntInRange`，复用编译器权威 `NumericLiteral.ParseInteger`）：
> 在范围内的常量窄化**逐值可证无损**，与「隐式只允许绝对无损」一致，且令 binary-format writer
> 里 `bytes[i] = 48;` 这类免于满屏 `(byte)`。**有损浮点无此例外**（`float f = 5;` 仍要 `(float)`）。
> 常量**表达式**折叠（`byte b = 40 + 8;`）不在覆盖面内（当前仅字面量 / 一元负号字面量）。

### 数值拓宽插 `ConvertInstr`：`ConvertIfNeeded`

隐式**拓宽**（`int→double`、`char→int` 等）经 `TypeChecker.ConvertIfNeeded` 处理：所有整数运行期同为
`Value::I64`，若不转换，`double d = 5` 会把 `I64(5)` 存进 F64 槽。它
在每个协变点（return / var-decl / assign / call-arg，镜像 `BoxIfNeeded`）当**运行期表示类**变化时
包 `BoundConvert` → codegen 发 `ConvertInstr`：

| from→to | 表示类 | 插 `ConvertInstr`? |
|---------|--------|:---:|
| `int→long`、`byte→int` | INT→INT（运行期同 `I64`）| ✗ no-op |
| `int→double`、`uint→double` | INT→FLOAT（`I64→F64`）| ✓ |
| `f32→f64` | FLOAT→FLOAT（运行期同 `F64`）| ✗ no-op |
| `char→int`、`char→double` | CHAR→其它 | ✓ |

> 只在表示类真变化时插——等宽整数拓宽与 `f32↔f64` 是 no-op，最小化字节扰动（z42c 自身源码不含
> 隐式 int↔float 拓宽 → 其 codegen 逐字节不变，自举不破代）。效果：`Math.Pow(2,3)` 的 int 实参
> 正确拓宽为 `F64` → Pow 遵守其 `double` 签名返 `F64(8.0)`（否则会落入 native 的 `(I64,I64)→I64`
> 分支静默返 `Int32(8)`）。


---

## 显式转换：编译期必败 / 运行期受检

`(T)x`（`TypeOpTyper._bindCastExpr`）与 `x as T`（`_bindAsExpr`）在 `Classify` 给 `None` 时分两路：

1. **可证必败** → E0424。判据 `Conversion.ProvablyFails` 先把两侧归类（引用类 / 数组 / 接口 / 值类型 /
   判不了），再按 C# CS0030 的规则判：类 ↔ 类看两定义是否在对方基链上（同一定义 ⇒ 实参不同 ⇒ 必败）；
   接口一侧只在另一侧是 sealed 类或值类型且没实现它时必败；数组不变，元素不同即必败；数组、引用类、值类型
   三者互相必败（`Array` → `T[]` 除外）。**宁放勿错**：含型参、基链有一跳解析不到、`object` 一律不判。
2. **其余引用目标** → `BoundConvert.CheckedRefCast`（`_isCheckedRefCast`：`ExplicitRef`，或 `None` 且
   `Conversion.IsRefTarget`）。发射端 `TypeOpEmitter._emitConvert` 合成 `is_instance` + 分支 + `throw`：
   null 放行，类型不符抛 `InvalidCastException`。值类型目标不走这条：基元拆箱是 `ConvertInstr`（VM
   `semantics::hard_cast_failure`），blob struct 拆箱是 `AsCast` + 结果判空（`_emitStructUnbox`：源 null 抛
   `NullReferenceException`、类型不符抛 `InvalidCastException`）。全部复用现有指令，不新增 opcode。

运行期类型测试的目标名出自 `ExprEmitter._typeTestName` 一个出口。数组目标是 `_arrayElemName(元素) + "[]"`，
而 `ArrayNew` / `ArrayNewLit` 记到数组上的元素名出自**同一个** `_arrayElemName`（本包泛型取身份名、导入泛型
带实参、基元取关键字），所以 VM 只需按名比：`dispatch::array_isa`（interp / JIT 共用）认 `Array` / `Object`，
以及元素名相同的 `X[]`；元素名是未代换型参（泛型体里 `new T[n]` 记的 `T`）或空（运行期合成的无类型数组）
时按「任一元素类型」回答。

---

## 用户自定义转换的实现


| 环节 | 落点 | 说明 |
|------|------|------|
| 关键字 | `TokenKind.z42` `Implicit`/`Explicit` + `Lexer._initKeywords` | `implicit`/`explicit` 成保留字 |
| 解析 | `MemberParser._parseMemberBody` | `implicit/explicit operator Target(Source s)` → 方法 `op_Implicit`/`op_Explicit`（静态、单参、返回=Target） |
| `(T)x` 消歧 | `ExprParser._castOperandStart` | `(Ident)operand`（operand 起于标识符/字面量/new）解析为 `CastExpr`；`(a)-b`/`(f)(x)` 仍按二元/调用 |
| 分类 | `Conversion._classifyUser` / `_findConvIn` | `SearchOperators` 时在源类与目标类的 `Methods` 上找 op_Implicit/op_Explicit（精确匹配源类型和目标类型），返回 `OperatorMatch` |
| lowering（隐式） | `CheckAndConvert` / `ConvertIfNeeded` | 对隐式用户运算符用 `_lowerOperator` 生成静态 `BoundCall`，保留方法签名和所属类 |
| lowering（显式） | `TypeOpTyper._bindCastExpr` | UserImplicit/UserExplicit → `BoundCall`；数值/引用 cast 仍 `BoundConvert` |
| 无格式 bump | — | 全部复用既有 Call opcode（同 `op_Add` 脱糖），无新 IR、不 bump zbc/zpkg |

**RegKey 唯一**：静态方法仅按参数类型 mangle（`op_Implicit$1$Foo`），两个同源不同目标的转换
（`operator int(Foo)` + `operator string(Foo)`）会撞键。转换运算符 RegKey 附返回类型消歧为
`op_Implicit$1$Foo$to$i32`（`SymbolCollector` `_isConvOp` 分支）——RegKey 是 body 绑定 / IrGen / 派发的
单一真相源，一处改全链一致。

