# 诊断码全表

> z42 编译器可能报出的**全部**诊断码：错误（`E`）、警告（`W`）、信息（`I`），
> 外加保留但当前未接线的工作区清单码（`WS`）。

---

## 这张表怎么来的

| 步骤 | 做法 |
|---|---|
| **码的来源** | [`src/compiler/z42c.core/src/DiagnosticCodes.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.core/src/DiagnosticCodes.z42) 里的码常量 —— **这是唯一 SoT**。每一个发得出去的码都必须在那里登记，由 `xtask check diagcodes` 强制（见下） |
| **含义** | 取**发射点的诊断消息文本**，而不是常量名。常量名可能一码两义、也可能名实不符（见 `[Forward]` 一节） |
| **状态** | 对每个码做 `grep -rn 'DiagnosticCodes.<常量名>' src/` + `grep -rn '"<码号>"' src/`，排除 `DiagnosticCodes.z42` 自身与 `tests/` 目录 |
| **一致性** | `xtask check diagcodes` 直接校验登记表无重复码值、发射的码和常量引用均已登记、本页码表与登记表集合一致、状态列与实际发射面一致，以及每个活码都有测试按码号或常量名断言 |

> 🔴 **下面这张表的「状态」列不是人工 grep 的快照，而是被门禁钉住的**：
> 一个码**有**发射点却标着 `⚠️ 零发射点` / `❌ 已退役` → 红；**没有**发射点却没这么标 → 红。
> 「有发射点」= 非 tests 源里的字面量发码 ∪ `DiagnosticCodes.<常量名>` 引用；**测试里断言一个码
> 不算它活着**——那恰恰是「有测试、零发射」的形状。跑一次 `xtask check diagcodes`
> 会打出账面（活 / 零发射各几个）。
>
> 所以改这一列**不能**只改文档：要么把码接上发射点，要么承认它零发射。「常量在、本页写着 ✅、
> 而发它的 pass 已不存在」这一形由门禁看着。

### 状态列的三个值

| 记号 | 含义 |
|---|---|
| ✅ | **生效** —— 仓库里有实际发射点（给出 `file:line`），写出来的规则会真被强制 |
| ⚠️ | **已定义未接线** —— 码常量存在，但**全仓零发射点**。⚠️ **这些码当前不会被报出**：对应的违规写法编译器**不会拦**，别把它们当成生效的保护 |
| ❌ | **已退役** —— 编号曾存在，现已从源码中整体删除，仅登记以防编号被复用 |

> 🔴 **为什么必须区分**：「⚠️ 已定义未接线」的码占全表约三成。把它们写成生效规则，会让人以为
> `(int)true`、`catch (NotAnException e)` 这类写法有编译期保护——实际上编译器一声不吭地放行。

### 🔴 为什么要保证一码一义

**诊断码是用户可见契约**：拿到 `E0477` 就会来这张表查它是什么意思。一码两义 ⇒ 查到的是
**另一个诊断的解释**——比「查不到」更坏，因为它看起来是个答案。

一码两义的成因是机制而非粗心：发码点可以绕开登记表（用字面量），于是一个码能「被发射出去」却
**从不进登记表**；后来者扫登记表找空位，看不见那些字面量码，就挑中一个已被占用的号。
两个并行 PR 各自在自己的文件里写下同一个号时，git 眼里是两处互不相干的新增 ⇒ **欢快合并**。
`xtask check diagcodes` 补上这个缺席的信号；撞号按**先来后到**归位，后到者改号。

发射点优先使用 `DiagnosticCodes.<Name>`；新常量尚未进入 nightly 种子时，可以使用已登记的字面量。
种子具备该常量后再切回引用；检查不维护发射点快照、白名单或到期日期。

### 当前没有 `explain` 命令

`z42c` **没有** `explain` / `errors` 子命令。查码请直接用本页。

---

## E01xx — 词法（Lexer）

发射点全在 [`src/compiler/z42c.syntax/src/Lexer.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.syntax/src/Lexer.z42)。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0101 | 字符串字面量未闭合（普通 / raw / 插值三种都走这个码） | ✅ Lexer.z42（`_lexNumber` / `_isNumSuffix` / `_lexChar`） | `string s = "abc` |
| E0102 | [字面量转义](../language/lexical.md) · 无法识别的转义序列 | ✅ Lexer.z42（`_lexInterpolated`） | `"a\q"` |
| E0103 | 非法数字字面量 / 意外字符 | ✅ Lexer.z42（`_lexSymbol`） | `0x`（无数字） |

---

## E02xx — 语法（Parser）

发射点在 `src/compiler/z42c.syntax/src/` 下的 `Parser.z42` / `ExprParser.z42` / `DeclParser.z42` /
`TypeParser.z42` / `MemberParser.z42` / `MethodOfParser.z42`。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0201 | 该位置不接受这个 token（顶层非声明、表达式里出现无法使用的 token） | ✅ Parser.z42（`_skipToSemicolon`）、ExprParser.z42（`ObjNewExpr`） | 顶层写 `foo;` |
| E0202 | 缺少必需的 token（类型名 / `>` / 枚举成员名 / `->` …） | ✅ TypeParser.z42（`_parseTypeParams` / `_parseType` / `_parseParenType`）、DeclParser.z42（`_parseTypeDecl` / `_parseEnum`） | `class { }` |
| E0203 | 输入在构造完成前结束 | ✅ Parser.z42（`_claimDoc` / `_attachDoc` / `_claimDocAt`） | 文件以 `class C {` 结尾 |
| E0204 | 函数声明缺返回类型 | ⚠️ 零发射点 | — |
| E0205 | 表达式无法无歧义解析 | ⚠️ 零发射点 | — |
| E0206 | `params` 不是最后一个形参 | ✅ MemberParser.z42（`_parseParamList`） | `void f(params int[] a, int b)` |
| E0207 | `params` 形参类型不是数组 `T[]` | ✅ MemberParser.z42（`_parseArrowBody`） | `void f(params int a)` |
| E0208 | `params` 与 `ref`/`out`/默认值同时出现 | ✅ MemberParser.z42（`BlockStmt`） | `void f(params ref int[] a)` |
| E0209 | 只能出现在文件顶部的**指令**（`using` 导入 / 别名、`namespace`）出现在语句位置。⚠️ `using` **也是一种语句** ⇒ 这条拦截先经 `StmtParser._isUsingStmtStart()` 分流：`using (` / `using var` / `using <类型> <标识符> =` 是语句，其余才落本码 | ✅ `Parser.z42`（`ParseStatement` 开头那段拦截）| 在方法体里写 `using Std.Text;` |
| E0210 | `using` / `global using` / 类型别名 `using X = T;` 写在文件里第一个类型或函数声明**之后**。对齐 C# CS1529。与 `namespace` 的相对顺序不限 | ✅ `Parser.z42`（`_chkUsingPos`）| `class A { }` 之后写 `using Std.IO;` —— 挪到文件顶部即可 |
| E0211 | 包级全局声明位置违规：`global using`（含包级类型别名 `global using Id = T;`）与 `[ModuleInit]` 仅允许出现在包源码根唯一的 `Global.z42`（`src/Global.z42` 或扁平根 `Global.z42`）；子目录 `Sub/Global.z42`、错误大小写 `global.z42` 或同一包内出现第二份 `Global.z42` 均报本码（`[syntax] compat = "migrate"` 下可降级为 `W0302`） | ✅ `GlobalPrelude.z42`（`_validateGlobalCandidate` / `_validateRegularFile`） | 在 `src/Main.z42` 里写 `global using Std.IO;` 或 `[ModuleInit]` |
| E0212 | `Global.z42` 反向纯净锁违规：`Global.z42` 仅允许承载 `global using`（命名空间与类型别名）、顶层 `[ModuleInit]` 初始化函数以及文件自身的 `namespace` / `using`；在其中声明普通类型（`class` / `struct` / `interface` / `enum` / `union` / `delegate` / `impl`）或非 `[ModuleInit]` 函数均报本码（`[syntax] compat = "migrate"` 下可降级为 `W0302`） | ✅ `GlobalPrelude.z42`（`_validateGlobalPurity`） | 在 `src/Global.z42` 里写 `public class Helper { }` |

下面三个码编号落在 E04xx，但实际由**语法层**报出，在此一并登记（E04xx 表不再重复）：

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0442 | ① 顶层 `protected` 但文件没声明 `namespace`（`protected`=命名空间作用域，空 ns 恰是「一切 ns 的全局域」、等价 internal，声明期拒绝）；② 顶层**函数**标 `private`/`protected`（函数无引用点强制管线）。顶层 `class`/`struct`/`interface`/`enum`/`delegate` 的 `private`/`protected` 均已合法（文件/命名空间作用域，见[访问权限控制](../language/access-control.md)） | ✅ Parser.z42（顶层修饰符检查） | 无 ns 文件里 `protected class C { }` |
| E0457 | 一个文件里写了**多个**文件级 `namespace X;`，或把 `namespace` 写在类型/函数声明**之后**。不会静默 last-wins（那会导致限定名解析到错误的类型）。恢复策略：保留**第一个** ns | ✅ Parser.z42（`_expectSemi`） | `namespace A; class C { } namespace B;` |
| E0462 | `methodof(...)` 括号内**签名语法**形态错：缺 `Type.Member`、owner 带类型实参、方法带类型实参 | ✅ MethodOfParser.z42（`_parseTarget`） | `methodof(Logger)` |

---

## E03xx — 特性开关

| 码 | 含义 | 状态 |
|---|---|---|
| E0301 | 使用了被 `z42.toml` 的 `[syntax]` 段关掉的语法构造 | ✅ `Parser.z42:_requireFeature`（今天覆盖 5 个名字：`control_flow` = if/while/for/foreach/do/switch + break/continue，`exceptions` = try + throw，`bitwise` = `\| ^ & << >>`，`ternary` = `?:`，`pattern_match` = 进模式引擎的那几条路；`x is T` 不在内） |

---

## E04xx — 语义 / 类型检查

发射点全在 `src/compiler/z42c.semantics/src/`（本节表中的路径均相对该目录），
E0442 / E0457 / E0462 除外（见上一节）。**E0402 另有一处语法层发射点**
（`z42c.syntax/src/Parser/TypeParser.z42`，元组类型元数越界）—— 刻意与字面量侧同码：同一个用户
错误不该因为写在类型位还是表达式位就拿到两个不同的码。

### 基础诊断

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0401 | 未定义符号：变量 / 函数 / 字段 / 方法找不到。**基元收者同样适用**（`int` / `string` / `double` / `bool` … → 各自的包装类）：`int x = 5; x.Bogus();` 报「no method \`Bogus\` on \`Int32\`」。仍然松绑定的唯一情形：包装类是**成员表为空的 stub**（懒加载 / 冷启动未载真类，候选集不完整，判「不存在」会误报）。**也覆盖泛型型参收者**：`T f<T>(T a) { return a.Bogue; }` 报「no field or property \`Bogue\` on type parameter \`T\`, and no known type declares that name」。⚠️ 判据刻意收窄到「**全仓无此成员名**」，不是「不由 `where` 约束提供就报」——后者会误报 `var m = Max(a,b); m.value` 这类对引用类型完全正常的惯用写法（实测被既有 e2e 判红）。同一变更还让「方法级 `where` 挂在既非方法级也非类级的型参名上」报本码。**也覆盖委托 / 函数类型收者**：委托值上**只有 `Invoke` 一个成员**，`f.Bogus()` 报「no method \`Bogus\` on delegate type \`Func<Int32, Int32>\`」。**不套用 prim 那条 stub 豁免**：委托的成员面是语言固定的，不存在候选集不完整的情形。**也覆盖 enum 类型名后的未知成员**：`Color.Nope` 报「enum \`Color\` has no member \`Nope\`」。**也覆盖数组收者**：`T[]` 上能调的实例方法是 `Std.Array` 的（`Clone` / `GetValue` / `SetValue`）加上 `Object` 继承来的，别的名字报「no method \`Sort\` on \`String[]\`」；名字是 `Array` 的**静态**方法时附提示改写成 `Array.Sort(…)`。`Array` 未加载 / 是成员表为空的 stub 时同 prim 一样仍松绑定。**也覆盖泛型实例化收者**：`Dictionary<string, int> d; d.Add(k, v)` 报「no method \`Add\` on \`Dictionary<String, Int32>\`」，找不到的字段同理（成员表为空的 stub、以及名字其实是方法的方法组取值仍松绑定） | ✅ MemberResolver.z42（`BoundCall` / `BoundMember`）、MemberResolver.Call.z42（`_bindMemberCall`）、MemberResolver.Prim.z42（`BindPrimNoApplicableOverload`）（prim 收者）、`MemberResolver.Prim.z42` 的 `BindArrayInstanceCall`（数组收者）、`MemberResolver.TypeParam.z42`（型参收者）、`ConstraintChecker.z42`（未知型参）、PatternBinder.z42（`BoundWildcardPattern`） | 调用未声明的 `foo()`；`int x = 5; x.Bogus();`；`T f<T>(T a) { return a.Bogue; }`；`string[] a = …; a.Sort();` |
| E0402 | 类型不匹配（含不支持的语句 / 模式、空集合字面量缺目标类型、**元组元数越界**等兜底场景） | ✅ StmtBinder.z42（`_chkCatchType` / `_bindTryCatch`）、CollectionTyper.z42（`BoundError`）、PatternBinder.z42（`Bind`）、ConstructTyper.z42（`BoundError`）（元组字面量元数）、`z42c.syntax/src/Parser/TypeParser.z42`（元组**类型**元数——语法层） | `var a = [];`、`(int,int,int,int,int,int,int,int,int) t;` |
| E0403 | 非 void 函数存在无 `return` 的路径。漏 return 的函数以前**编得过**，运行期返回 `Null`，调用方在**毫不相干的地方**崩成 `VCall: expected object, got Null` | ✅ `FlowAnalyzer._checkMissingReturn`（谓词 `NeverCompletes`） | `int f(int x) { if (x > 0) { return 1; } }` |
| E0404 | 访问控制违规：`private`/`protected` 成员跨界访问，或引用 `private`/`protected` 嵌套类型（对标 C# CS0122） | ✅ AccessChecker.z42（`_derivesFrom` / `_derivesFromOrEq`） | 类外读 `private` 字段 |
| E0405 | 非法修饰符组合（如同时写两个访问修饰符） | ✅ DeclParser.z42（`_parseModifiers`）（语法层） | `public private int x;` |
| E0406 | 整数字面量超出显式宽度类型的范围 | ⚠️ 零发射点 | — |
| E0407 | [变量作用域](../language/scope.md) · **局部变量**未赋值就读。合并规则：`if` 两支都赋才算（一支必定 return/throw 则取另一支）／`while` 体内赋值不算（可能零次执行）／`do-while` 算（必执行一次）／`switch` 取各 case 交集且须有 `default`／`try` 的赋值在 **catch 里不算**（异常可能在赋值前抛出）。字段与静态字段不在管辖（它们零初始化） | ✅ `FlowAnalyzer.z42` | `int x; return x;` |
| E0408 | [重载决议](../language/overload-resolution.md) · 重复声明。当前实际发射面是**顶层自由函数重名**（自由函数不支持重载）与成员收集期的重复成员 | ✅ DeclBinder.z42（`_defineInstanceFields` / `_bindImpl`）、MemberCollector.z42（`_passMembers`） | 同文件两个 `int f()` |
| E0409 | 把 `void` 表达式赋给变量 | ⚠️ 零发射点 | — |
| E0410 | `break` 在循环 / `switch` 外，或 `continue` 在循环外 | ✅ StmtBinder.z42（`BoundWhile` / `_chkCatchType`） | 方法体顶层写 `break;` |
| E0411 | 非法继承 | ⚠️ 零发射点（sealed 相关走 E0427–E0429） | — |
| E0412 | 接口实现不匹配：签名 / `static` 与实例形态不一致 | ✅ InheritanceResolver.z42（`_nearestBaseMethod`）、InheritanceResolver.IfaceChecks.z42（`_checkAssocBindingsComplete` / `_checkOneIfaceAssoc` / `_checkIfaceMembersComplete`） | 接口声明实例方法，实现方写成 `static` |
| E0413 | 重复的接口 `impl` 或无效的开放泛型实现目标 | ✅ `InheritanceResolver`、`ImportedSymbolLoader` | 两条 `impl IFoo for C` |
| E0420 | `catch (T e)` 的 `T` 不是 `Exception` 或其子类。写错类型会让运行期那个 catch **静默永不匹配** ⇒ 异常穿出去变成 `uncaught exception`，所以编译期校验 | ✅ `StmtBinder._chkCatchType` | `class NotEx { } … catch (NotEx e) { }`。⚠️ 本次编译解析不到 `Exception` 时不报（不链 stdlib 的编译路径拿不准）|
| E0421 | 非法的 `default(T)` 目标类型 | ⚠️ 零发射点 | — |
| E0424 | 显式转换 `(T)x` / `x as T` **必败**：两类型之间不可能有同一个对象（互不继承的类、同一泛型类的不同实例化、sealed 类 / 值类型与其未实现的接口、元素不同的数组、引用类与值类型）。可能成功的转换（下转、接口、`object` 源）不报，运行期核对 | ✅ TypeOpTyper.z42（`_rejectImpossibleCast`，判据 `Conversion.ProvablyFails`） | `class A {} class B {}` → `(B)new A()`；`(Box<int>)new Box<string>()` |
| E0443 | 类型注解引用了未定义的类型名（对标 C# CS0246） | ✅ AccessChecker.z42（`CheckTypeRef`）、ConstraintChecker.z42（`_fillBundle`）、TypeOpTyper.z42（`_bindTypeofExpr`） | `Nope x = null;` |

### `const` / `readonly` / 属性写入

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0415 | 在允许初始化的位置以外写入 `readonly` 字段、`readonly struct` 中声明非 `readonly` 实例字段或带 `set` 的实例属性、或在 `struct` 的 `readonly` 实例成员内修改 `this` 的字段与属性 | ✅ `AssignTyper.CheckWrite`、`DeclEnforcer.z42` | 普通方法里写 `this.RoField = 1;`、`readonly struct` 含可变字段、`readonly` 方法内写 `this.X = 1;` |
| E0416 | `const` 声明缺初始化器 | ✅ StmtBinder.z42（`BoundDeconstructDeclStmt`）、MemberCollector.z42（`Z42FuncType`） | `const int K;` |
| E0417 | `const` 初始化器不是编译期常量 | ✅ StmtBinder.z42（`BoundDeconstructDeclStmt`）、MemberCollector.z42（`Z42FuncType`） | `const int K = f();` |
| E0418 | 给 `const` 赋值或对它自增自减 | ✅ `AssignTyper.CheckWrite` | `K = 2;`、`++K;` |
| E0419 | 常量表达式引用了尚未定义的 `const` | ✅ StmtBinder.z42（`BoundDeconstructDeclStmt`）、MemberCollector.z42（`Z42FuncType`） | `const int A = B; const int B = 1;` |
| E0452 | 给没有 setter 的属性写入。只读自动属性仅可在构造器内通过 `this` 初始化，静态自动属性在本类静态构造器中初始化。只有 getter 的计算属性始终只读 | ✅ `AssignTyper.CheckWrite`、`DeclBinder._bindClass` | `obj.GetOnly = 1;`、`obj.GetOnly--;` |

### 转换与重载

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0425 | [重载决议](../language/overload-resolution.md) · 重载歧义：多个候选同等匹配 | ✅ OverloadBinder.z42（`_crossPkgDefault` / `_ctorKey`）、OverloadBinder.Resolve.z42（`_resolveOverloadCore`）、ConstructTyper.z42（`BoundDefault`） | 两个重载分别取 `int` / `long`，传 `byte` |
| E0426 | `new C(args)` 的实参与本地构造器形参不匹配（`params` / 默认值尾巴均已考虑）—— 防的是静默按位截断。**也覆盖「基元根本没有构造器」**：`new int(5)` / `new string(cs)` 报「takes no arguments — a primitive has no constructor」（后者附带 `String.FromChars` 的指引）。⚠️ 基元这一支**非加不可**——`new <基元>()` 现在折成零值（见[泛型约束](../language/generic-constraints.md#基元满足-new构造出来的是零值)），不拦实参的话 `new int(5)` 会被同一条折叠**静默变成 `0`** | ✅ ConstructTyper.z42（`BoundError` / `_bindCtorArgs`） | `new Point(1)`，而 `Point` 只有 `(int,int)`；`new int(5)` |
| E0437 | 无法推断 `new()` 的目标类型，或重载调用中的 `new()`、`.Branch` 等实参需要显式类型 | ✅ ConstructTyper.z42（`BoundError` / `_packParamsTail`）、OverloadBinder.z42（`_ctorKey` / `_resolveFreeOverload`） | `var x = new();` |
| E0439 | [类型兼容性](../language/compatibility.md) · 存在显式转换但用在隐式上下文（窄化 / 有损）—— 必须写 `(T)` cast | ✅ TypeChecker.z42（`_suggestVia`） | `int i = someLong;` |
| E0440 | 转换运算符声明冲突：同一 (源→目标) 重复，或 `implicit` 与 `explicit` 同对 | ✅ MemberCollector.z42（`Z42FuncType`） | 同类里同时写 `implicit operator int` 与 `explicit operator int` |

### 继承 / `sealed` / `static` 类 / `partial`

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0427 | 继承 `sealed` 类 | ✅ InheritanceResolver.z42（`_findVirtualOrigin`） | `class D : SealedBase { }` |
| E0428 | `override` 一个已 `sealed` 的 override 方法 | ✅ InheritanceResolver.z42（`_passSealedEnforce`） | — |
| E0429 | 方法级 `sealed` 没有 override 基类的任何 `virtual` 方法 | ✅ InheritanceResolver.z42（`_passSealedEnforce`） | — |
| E0430 | 同名类型的某个声明没标 `partial`（必须全部标） | ✅ DeclEnforcer.z42（`_passValidatePartial`） | `partial class C {} class C {}` |
| E0431 | 各碎片的 Kind（class / struct / interface）不一致 | ✅ DeclEnforcer.z42（`_passValidatePartial`） | `partial class C {} partial struct C {}` |
| E0432 | 基类被多个碎片声明（至多一个碎片可写基类） | ✅ StubCollector.z42（`_passQualifyIfaceNamesInScope`） | — |
| E0433 | 碎片之间重复成员（同名字段 / 同签名方法） | ✅ MemberCollector.z42（`_fillInterface` / `Z42FuncType`） | — |
| E0434 | `partial` 方法：实现找不到匹配的声明，或声明与实现签名不一致 | ✅ DeclEnforcer.z42（`_passResolvePartialMethods`） | — |
| E0435 | 嵌套类型自身标 `partial`（v1 不支持） | ✅ DeclEnforcer.z42（`_checkNestedPartial`） | — |
| E0451 | `static` 类含实例成员（方法 / 字段 / 属性 / 构造器）、声明了基类、或实现了接口（对标 C# CS0708/0710/0713/0714） | ✅ InheritanceResolver.z42（`_findVirtualOrigin`）、InheritanceResolver.IfaceChecks.z42（`_checkOneIfaceMethod`） | `static class U { public int V; }` |
| E0469 | 实例构造器没写初始化子句（⇒ 隐式 `: base()`），而基类有实例构造器却**无一可零实参调用** ⇒ 须显式 `: base(...)`（对标 C# CS7036）。派生类**没写任何构造器**时不报 | ✅ DeclBinder.z42（`_accessorSetParams`） | `class B { public B(int x){} } class D : B { public D(){} }` |
| E0470 | [参数修饰符](../language/parameter-modifiers.md) / [异步与结构化并发](../language/async.md) · `ref` 实参、`ref` 局部绑定源或 `return ref` 目标不是可取址的可写左值（属性 / 非 `ref` 索引器 / 静态字段 / 值 struct 的字段 / 只读字段 / 字面量 / 按值调用结果），将当前栈帧局部变量或按值形参按 `ref` 返回逃出栈帧，在可挂起函数中声明 `ref` 返回或跨挂起点持有局部引用，或在 `async Fn(ref x)` / `scope.Spawn(...)` / `async { ... }` / 闭包中传递或捕获 `ref` | ✅ `ExprTyper.z42`（`_chkRefArgLvalue`）、`StmtBinder.z42`、`AsyncSemantics.z42` | `void Inc(ref int x){} ... Inc(ref h.P)` / `ref int Bad(int x) { return ref x; }` / `async Inc(ref x)` |
| E0471 | [参数修饰符](../language/parameter-modifiers.md) · 使用了 `out` / `in` 作参数修饰符（形参位或调用点）。三态已收敛为单一 `ref`：`out` 的四条规则全为处理「未初始化内存」这一个例外，而槽位自动取零值消灭了该例外；`in` 的只读保证从设计时起就不完整（只约束 slot 不可重赋，不约束指向对象的内部状态）。诊断附迁移写法 | ✅ `MemberParser.z42`（形参侧）/ `ExprParser.z42`（调用点） | `void F(out int v){}` → `void F(ref int v){}` |
| E0472 | [参数修饰符](../language/parameter-modifiers.md) · 形参是 `ref` 而**实参漏写** `ref`，或函数/索引器声明为 `ref` 返回而 `return` 漏写 `ref`（或带 `set` 访问器）。否则写入会静默丢失或退化为值拷贝 | ✅ `OverloadBinder.z42`（`_checkRefSymmetry`）、`StmtBinder.z42` | `void Inc(ref int x){} ... Inc(v)` / `ref int Pick(int[] a) { return a[0]; }` |
| E0473 | [参数修饰符](../language/parameter-modifiers.md) · 形参**不是** `ref` 而实参多写了 `ref`，或非 `ref` 返回函数中写了 `return ref`。按引用与否必须由声明与调用/返回点双向显式一致 | ✅ `OverloadBinder.z42`（`_checkRefSymmetry`）、`StmtBinder.z42` | `void ByValue(int x){} ... ByValue(ref v)` / `int F(int[] a) { return ref a[0]; }` |
| E0474 | 属性的两个访问器**混合** auto 与带体（一半 `get;`/`set;`、另一半 `get { }`/`set { }`）。z42 无 C# 的 `field` 关键字，auto 半边读/写合成后备 `__prop_X`、带体半边写自备字段 → 读写错位。须**要么都 auto、要么都带体** | ✅ `MemberParser.z42`（`_parseProperty`，发 `DiagnosticCodes.MixedPropertyAccessors`） | `int P { get; set { _x = value; } }` |
| E0475 | [空值检查](../language/null-checks.md) · 把可空表达式隐式转给不可空的值类型目标。若放行，运行期才会以 `type mismatch in arithmetic: Null vs I64` 之类的**内部错误**炸出来 | ✅ `TypeChecker.z42`（`CheckImplicitConvert`） | `int? m = null; int y = m;` |
| E0476 | [空值检查](../language/null-checks.md) · 对**值类型**写 `?`（`int?` / `Guid?` / 值 struct，含泛型 struct 的实例化 `SB<int>?`）。可空只适用引用类型——`?` 对值类型会是个「看起来存在、实际为零」的标注。⚠️ `byte[]?` 这类**数组**不受限（数组是引用类型） | ✅ `TypeParser.z42`（基元关键字）/ `NullableValueTypes.z42`（struct / enum / 泛型 struct 实例化） | `int? m = null;`、`Guid? g;`、`Color? c;`、`SB<int>? s;` |
| E0477 | 取一个**重载自由函数**的引用时，目标委托类型在场，但**没有任何重载**的签名（形参逐位 + 返回）与该委托**精确相等**。诊断列出该名字下全部候选签名。见 [delegates §2.5](../language/delegates-events.md#25-重载自由函数取引用按目标委托消解) | ✅ `ExprTyper.Funcref.z42`（`_bindFuncRefTargeted`，发 `DiagnosticCodes.FuncRefNoMatchingOverload`） | `Func<string,bool> b = Parse;`，`Parse` 无 `(string)->bool` 重载 |
| E0478 | 直接解引用受检的形参、调用结果或接收该值的局部变量。先判空，调用结果先存入局部变量。见[空值检查](../language/null-checks.md)。 | ✅ `FlowAnalyzer.z42` | `int M(string? s) { return s.Length; }` |
| E0479 | [空值检查](../language/null-checks.md) · 把「可能为 null」的值 `return` 给**未标 `?`** 的返回类型。未标的返回类型意味着「调用方不必检查」，放行就等于凭空造一个洞。两条修法诊断里都给：给返回类型加 `?`（把义务传给调用方），或在这里先检查。⚠️ 只认**确定性**来源（标 `?` 的名字 / 标 `?` 的调用结果）；裸 `return null;` **不报**——那是「建议加 `?`」的反向推导，另有其码 | ✅ `FlowAnalyzer.z42` | `string M(string? s) { return s; }` |
| E0482 | 赋值或自增自减的目标没有可写存储。表达式位置的 `(A, B)` 会构造新元组，不能用来解构赋值。`ref` 实参还要求能取址，见 E0470 | ✅ `AssignTyper.CheckWrite` | `42 = a;`、`42++;`、`f() = x;` |
| E0483 | 值类型表达式与 `null` 比较（`==` / `!=`）。值类型永不含 null ⇒ 该比较是**静默恒假/恒真**。 | ✅ `TypeChecker.z42`（`_checkValueTypeNullCompare`，发 `DiagnosticCodes.ValueTypeNullComparison`） | `int x = 1; if (x == null) { }` |
| E0480 | 使用了已移除的空值运算符 —— `?.`（空条件成员访问）或 `??`（空合并）。**两者同码**：它们是同一个口子的两种写法，都把「可能为 null」静默收尾掉。诊断给迁移写法，并把表达式按等价合法形态解析完（`?.` 按 `.`、`??` 只取左侧）以免级联错（同 E0471 对 `out`/`in` 的手法）。「读设置取默认值」优先换成接受默认值的 API（全仓 70 处 `GetEnvironmentVariable("X") ?? ""` 即如此迁移）。⚠️ 顺带修掉一个真 bug：`?.` 旧脱糖把接收者**绑定两次** ⇒ `F()?.X` **调用 `F` 两次** | ✅ `ExprParser.z42` | `var v = n?.value;` / `string s = a ?? b;` |
| E0481 | 接口声明了**非法成员**——字段（静态/实例）或嵌套类型。接口只能声明方法、属性、索引器、事件、关联类型。若静默跳过（`interface I { static int X; }`）则 X 无处可用 | ✅ `MemberCollector.z42`（`_fillInterface`） | `interface I { static int X; }` |
| E0484 | 直接解引用带 `?` 的字段或属性。先保存到局部变量，再检查并使用同一次读取的结果。见[字段与属性](../language/null-checks.md#字段与属性)。 | ✅ `FlowAnalyzer.z42` | `class C { string? F; int M() { return this.F.Length; } }` |
| E0485 | 一个包里出现了**第二个** `[ModuleInit]`。包级初始化器至多一个 —— 多处装配写在同一个方法里，顺序才是显式的。诊断报在后出现的那处，并指出第一处的 `file:line`。**包级判定**：跨 CU，per-file 阶段看不见 | ✅ `ModuleInitScan.z42`（`CheckPackage`；常量 `ModuleInitDuplicate`） | 同一包两个文件各写一个 `[ModuleInit]` |
| E0486 | `[ModuleInit]` 标注目标非法：包初始化器必须是**有体、无参、返回 `void`、非泛型**的方法；类内成员还必须 `static`（顶层自由函数豁免 —— 它本就无 this、恒 `IsStatic=false`）。诊断带上「哪里不对」那一条 | ✅ `ModuleInitScan.z42`（`CheckPackage`；常量 `ModuleInitBadTarget`。⚠️ 本码原取 E0484，与「解引用标了 `?` 的字段/属性」撞 —— 那边早合入 main、保号，本码按先来后到让到 E0486） | `public class C { [ModuleInit] void Init() { } }` |
| E0488 | `foreach` 的目标**不可迭代**：既不是数组，也没有「整数索引器 + `Count`/`Length`」，也没有 `GetEnumerator()`（判定见 [迭代](../language/iteration.md)）。。若不报，发射端会径直走数组臂、对非数组对象发 `array_len`，运行期抛与用户写的 `foreach` 毫无关系的 `ArrayLen: expected array。只在**成员面可得**（类 / 接口）时发；型参 / Unknown / Error 类型的成员面为 null，判据不足以断言不可迭代 ⇒ 保守放过（宁可漏报，不误报） | ✅ `StmtBinder.z42`（`_bindForeach`；常量 `NotIterable`） | `class C { } … foreach (var x in new C()) { }` |
| E0487 | 可执行包（`kind = "exe"`）里出现了 `[ModuleInit]`。包初始化器在 `Main` 之前执行 ⇒ **失败时没有任何用户代码能捕获**（C# 同形：entry 模块的 module initializer 抛异常就是未捕获崩溃）。而 exe 本来就有 `Main` 这个天然入口，写进 `Main` 第一行能做同样的事且失败可 `try`/`catch` ⇒ 同一件事的第二种表达，禁掉。库包（`kind = "lib"`）不受限 | ✅ `ModuleInitScan.z42`（`CheckExePackage`；常量 `ModuleInitInExePackage`）。判据是 manifest 的 kind ⇒ 调用点在 `PackageCompile`（所有编译路径必经） | exe 包里写 `[ModuleInit] static void Init() { }` |
| E0489 | [空值检查](../language/null-checks.md) · override / 接口实现的 `?` 方向违规。规则是**加严可以、放松不行**：**返回类型** —— 实现方可以**去** `?`（承诺更强，经基类/接口调用的人白查一次，无害），不可以**加**（基类/接口没标 ⇒ 那条路上的调用方**没有**检查义务，加了等于标记被静默丢弃）；**形参** —— 实现方可以**加** `?`（只是对自己更严），不可以**去**（契约是「任何实现都会检查这个入参」，去掉就不检查了）。两条禁的都是**比自己兑现的契约更松**那一侧。⚠️ 只在签名已配对成功后比标记位，不重做匹配；跨包方法签名的 `?` 由导出签名双向携带，导入的基类 / 接口标记可靠 | ✅ override 半在 `InheritanceResolver.z42` 的 `_passSealedEnforce`、接口半在 `InheritanceResolver.IfaceChecks.z42` 的 `_checkOneIfaceMethod`；常量 `NullableOverrideMismatch` | `interface I { string M(); } class C : I { public string? M() { return null; } }` |
| E0490 | [空值检查](../language/null-checks.md) · `Expect(…)` 的理由参数缺失、不是字符串字面量、或是空串。`Expect("理由")` 是空检查义务的**唯一显式逃生口**，它与 C# 的 `!` 的全部区别就在这个参数：`!` 是纯编译期擦除——不检查、不留痕、不解释，出事时在离现场很远的地方崩；`Expect` 运行期**真检查**（为 null 就抛 `NullReferenceException`，消息 = 作者写下的理由），把「**为什么**你认为它非空」留在代码里，可 grep、可在 review 里数。⇒ 理由必须是**字面量**（运行期拼出来的字符串 review 时读不到）且**非空**（`Expect("")` 等于把它还原成 `!`）。⚠️ `Expect` **不是保留字**：收者类型上若有用户自己声明的 `Expect` 成员，**真成员优先**、intrinsic 不介入（全仓已有一个真的：`TomlParser.Expect(char, string)`，12 个调用点）——反向会让升级编译器**静默改变**已有调用的行为；值类型收者同样不介入（值类型永不为 null，那是个恒真检查）。⚠️ 只解除**空检查**义务，不影响确定赋值（E0407） | ✅ `MemberResolver.z42`（`_bindExpectIntrinsic`；常量 `ExpectRequiresLiteralReason`）；发射在 `OperatorEmitter._emitExpect`（`BrCondTerm` + `ThrowTerm`，全用现有指令、VM 一行不改） | `static int M(string? s) { return s.Expect("").Length; }` |
| E0467 | [变量作用域](../language/scope.md) · 同一作用域里**重复声明**同名局部变量（局部 / foreach / catch / 模式变量 / `ref var`）。对齐 C# CS0128。消息指出第一处的位置。字段、`this`、编译器合成名不参与（局部遮蔽字段合法） | ✅ `TypeChecker.DefineLocal`（常量 `DuplicateLocal`） | `int x = 1; int x = 2;` |
| E0491 | [变量作用域](../language/scope.md) · 内层作用域声明的名字与**外层**（同一函数体内）的局部变量或形参重名。对齐 C# CS0136。🔴 否则发射端按名字复用寄存器槽 ⇒ **内层那份覆盖外层的值**：`string pm = "o"; while (…) { int pm = 42; }` 之后 `pm` 读到 42；形参 `a` 被块内 `string a` 覆盖。只查到**函数边界**为止：lambda / 局部函数的形参与体内局部可以遮蔽外层名字（C# 8 起允许）；并列作用域各自声明同名、局部遮蔽字段都合法。消息指出外层那处的位置 | ✅ `TypeChecker.DefineLocal`（常量 `LocalShadowsOuter`） | `void F(int a) { if (a > 0) { string a = "s"; } }` |
| E0492 | 插值格式、对齐宽度无效或表达式后有多余 token，例如 `$"{n:Q2}"`。见[字符串](../language/strings.md)。 |
| E0493 | analyzer 或 generator 插件包加载失败。格式失配时用当前工具链重建；indexed 产物要携带其独立 zbc 文件。插件引用方式见[插件](../toolchain/compile-time-extensions.md)。 | ✅ `FrontLine.z42`（`HandlerZpkgLoadFailed`） | 在 `[dependencies]` 中引用一个缺少配套 zbc 的 indexed 插件包。 |
| E0494 | `using X;` 里的 `X` **不存在** —— 依赖的包里没有它，本包也没有声明它。不报本码的话，拼错命名空间拿到的不是「没有这个命名空间」，而是后面一堆**位置在别处**的 `E0401` / `E0443`。与 E0436（「用了却没 using」）互为反向：那条查漏，这条查错。⚠️ **父命名空间算已知**——`using Std;` 合法，即便注册的只有 `Std.IO` / `Std.Text`；无依赖目录的单文件路径整条跳过（已知集为空，否则全量误报） | ✅ `PackageCompile.z42`（常量 `UnknownNamespace`） | `using Z42.Totally.Bogus;` |
| E0495 | [运算符重载](../language/operator-overloading.md)的符号、参数个数或复合赋值声明不合法，或直接声明了复合赋值保留方法名 | ✅ `MemberParser.z42`（`OperatorNotOverloadable`） | `class C { public static void operator +=(int n) {} }` 应去掉 `static` |
| E0496 | 插件包已成功加载，但编译器未发现可用的 `Analyzer`、`Generator` 或 `ModuleGenerator`。用当前工具链重建插件并检查实现的契约。 | ✅ `PackageCompile.z42`（`HandlerZpkgNoHandlers`） | 引用格式匹配、可加载但不符合编译器当前 handler 契约的插件产物。 |
| E0497 | 用到的类型（含 enum 常量 `Color.Red`）或自由函数来自一个**第三方包**，但本工程的 `z42.toml` 没有在 `[dependencies]` 里声明它。不检查的话，编得过、跑到那一行才抛 `Std.MissingSymbolException`——一条与「你少写了一行依赖」毫无关系的运行期错误。⚠️ **标准库（`z42.` 前缀）不在管辖内**：它们随工具链分发、自动可用，`[dependencies]` 只写第三方（Rust-std 模型，见[工程清单](../toolchain/z42-toml.md)）。⚠️ **判据是「类型的归属包」，不是 `using` 的命名空间**——`Std` 这一个命名空间就由 **11 个包**共同声明，`using Std;` 完全不意味着你用了其中任何一个。⚠️ 同 FQN 多包时让位给 E0601。每个缺失的包**只报一次**（去重键是包名） | ✅ `SymbolTable.Origins.z42`（`UndeclaredDepMsg`），消费端：`SymbolCollector._chkTypeRefPkg`（声明位）/ `TypeChecker._chkTypeRefPkg`（使用位）/ `TypeChecker.ChkEnumOrigins`（enum 常量）/ `TypeChecker.ChkFuncDep`（自由函数调用与引用，按 `UndeclaredDepPkgMsg`） | 用了 `acme.web` 的类型，却没写 `"acme.web" = "1.2.0"` |
| E0498 | `using` 语句的目标类型**没有实现 `Std.IDisposable`**。判定是**名义**的（对齐 C#）：光有一个 `Dispose()` 方法**不够**，必须在基表里声明 `: IDisposable`。⚠️ 这与 **foreach 刻意不同源** —— foreach 的枚举器走鸭子类型（形状匹配 `Dispose` 成员），`using` 走名义；那个差异是裁决，不是漏改。⚠️ 判据问的是**接口闭包**（沿基类链 + 接口上溯父接口），不是直接基表：`class A : B` 而 `B : IDisposable` 时 `A` 也可 dispose。⚠️ 判据不足（型参 / `<unknown>` / 错误类型）时**保守放行**，不叠误报 | ✅ `StmtBinder._bindUsing`（判据 `_isDisposable`）| `class R { public void Dispose() { } }` 之后写 `using (new R()) { }` —— 加上 `: IDisposable` 即可 |
| E0499 | 在 `Std` 之外声明的**顶层 `class` / `struct`**，名字与内建基元的 BCL 拼写相同（`Byte` `SByte` `Int16` `Int32` `Int64` `UInt16` `UInt32` `UInt64` `Single` `Double` `Boolean` `Char` `String` `Object`）。这些名字是基元的合法写法（`Single x = 1.5f;` 成立），拿来命名自己的类型就是重定义内建类型：该类型的布局**根本不会被计算**，字段访问在运行期崩。⚠️ **不受限**：`enum` / `interface` / 嵌套类型（`class Outer { struct Single { } }`）/ `Std` 里的声明。⚠️ 往 `Std` 里声明**这 14 个名字**由 E0606 拦截；往 `Std` 里声明**别的**名字完全合法 | ✅ `DeclEnforcer._passBuiltinNameClash` | `struct Single { public int X; }` —— 改名即可（如 `Solo`）|

### 泛型 / 约束 / 关联类型

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0422 | 类型实参不满足函数类型约束 | ✅ ConstraintChecker.z42（`_checkFuncConstraint`） | — |
| E0423 | 型参把函数类型约束与其他约束混写，或函数签名的形参数超过 255 | ✅ ConstraintChecker.z42（`_fillBundle`） | `where T : (int)->int + IFoo` |
| E0446 | 泛型方法调用 `Foo<...>()` 的类型实参数与声明的类型形参数不符；同名有多个重载时 = 没有一个重载声明这么多个类型形参（含全是非泛型重载：「is not generic」） | ✅ MemberResolver.Generic.z42（`BoundCall`）、OverloadBinder.Candidates.z42（`_resolveOverloadCands`，重载预筛） | `Swap<int, string>(a, b)`，而 `Swap<T>` 只有一个型参；`F<int>(1)`，而 `F` 只有非泛型重载 |
| E0453 | 关联类型：接口里 `type Item;` 未被实现方绑定；实现方写了不带绑定的 `type Item;`；接口自己写了绑定；`where T : IFoo<Zzz = int>` 里 `Zzz` 不是该接口的关联类型；实参绑定与约束要求不符 | ✅ ConstraintChecker.z42（`_buildSet` / `_checkFuncConstraint`）、InheritanceResolver.z42（`_passSealedEnforce`）、MemberCollector.z42（`_passMembers` / `_fillInterface`） | — |
| E0454 | 经**接口静态类型**调用形参位含 `Self` 的方法。`Self` 在形参位是逆变方向、没有唯一安全上界，放行即运行期类型混淆。替代写法是型参：`bool f<T>(T a, T b) where T : IEq` | ✅ MemberResolver.z42（`BoundCall`） | `IEq a, b; a.Same(b);` |
| E0455 | [类型推断](../language/inference.md) · 本地泛型方法在运行期使用型参，调用点未能推断出其全部类型实参。显式指定实参即可 | ✅ MemberResolver.Generic.z42（`_inferMethodTypeArgs`） | `Make()` → `Make<int>()` |
| E0463 | 在**型参收者**（`where T : IEq` 的 `T`）上调用约束接口方法时，给形参位是 `Self` 的形参传了**具体类型**实参。与 E0454 的分工：E0454 管接口静态类型收者，本码管型参收者 | ✅ OverloadBinder.z42（`CheckConstraintIfaceArgs`） | `a.Same("nope")`，`a` 的类型是 `T` |

### 名字解析

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0436 | 源码里写了某命名空间里的**短名**（依赖包或**同包**）却没在本文件 `using` 它（file-scoped usings；外围命名空间、prelude、全局 ns 除外；全限定写法不需要 using）。类型名报在**引用处**（类型存在，只是本文件看不见）；其余报在文件头 `(1,1)` | ✅ `CuPreprocess.z42` / `ExprTyper.z42` / `AccessChecker.z42` | `namespace B; void F() { W w = null; }`（同包 `namespace A` 声明了 `W`） |
| E0441 | 不一致可访问性：高可见性的成员 / 类型签名暴露了更低可见性的类型（对标 C# CS0050 族） | ✅ AccessChecker.z42（`CheckExposure`） | `public void f(InternalOnly x)` |
| E0456 | 非限定短名同时匹配**多个可见命名空间**里的类型（对标 C# CS0104）。当前命名空间里的那一份优先，限定写法永不歧义。嵌套位置同样判：泛型实参（`Box<Widget>`）、数组元素（`Widget[]`）、可空内层（`Widget?`）、函数类型的参数与返回。不会静默择一（那样选中哪份取决于加载顺序） | ✅ `SymbolCollector._chkTypeRefT`、`TypeChecker.ChkAmbiguousBareNameT`（判据 `SymbolTable.FirstAmbiguousBareName`） | `using A; using B;` 后裸写 `Box b = null;`，A/B 各有一个 `Box` |
| E0458 | 同一命名空间里重复声明同一个类型（同 ns、同名、同 arity，且并非全部 `partial`；对标 C# CS0101）。判据是 **(ns, 名字, arity)** 三者都相同。不会静默 last-wins（那样前一个连同成员一起消失） | ✅ StubCollector.z42（`_qualifyClassIfaces`） | 两个文件各写一个 `namespace X; class Config` |

### 编译期宏 / `methodof` / 属性与生成器

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0444 | `: Attribute` 的类名必须以 `Attribute` 结尾 | ✅ DeclEnforcer.z42（`_passAttributeSuffixEnforce`） | `class My : Attribute { }` |
| E0445 | `: Analyzer` 的类名必须以 `Analyzer` 结尾 | ✅ DeclEnforcer.z42（`_passAnalyzerSuffixEnforce`） | — |
| E0447 | `: Generator` 的类名必须以 `Generator` 结尾 | ✅ DeclEnforcer.z42（`_passGeneratorSuffixEnforce`） | — |
| E0448 | generator 只能改它 trigger 命中的声明（Augment / Replace 越界） | ✅ GeneratorDriver.z42（`_mergeFieldOps` / `_buildEdit` / `RunModules`） | — |
| E0449 | generator 的 consumes / produces 依赖成环，拓扑分层无法定序 | ✅ GeneratorDriver.z42（`GenOutcome`） | — |
| E0450 | 编译期宏 `name!()` 误用：未知宏名 / 参数类型不符 / 出现在非参数默认值位 | ✅ DeclBinder.z42（`_bindMethodBodyCore`）、ExprTyper.z42（`BoundError` / `_bindExpr`） | 形参默认值写 `nope!()` |
| E0459 | `methodof(T.M)` 的目标方法不存在，或没有重载匹配给出的参数类型列表。诊断会列出该名字下全部可用重载 | ✅ TypeOpTyper.z42（`BoundError`） | `methodof(Logger.Nope)` |
| E0460 | `methodof` 无法唯一确定目标：给了参数类型列表却匹配到多个，或省略了参数列表而候选 ≥ 2。**绝不静默择一** | ✅ TypeOpTyper.z42（`BoundError`） | `methodof(Logger.Log)`，`Log` 有两个重载 |
| E0461 | `methodof` 的目标是**指不了**的方法：用户定义的运算符与转换在源码里没有名字（`op_*` 是编译器内部拼写） | ✅ TypeOpTyper.z42（`_bindTypeofExpr`） | `methodof(Vec.op_Addition)` |
| E0500 | store-meta attribute 的实参不是**编译期常量**。允许：字面量 / 常量表达式 / enum 成员 / `const` 字段 / `typeof(..)` / `methodof(..)`，以及由这些构成的数组。attribute 工厂在**首次反射查询**时才执行，依赖运行期状态会让读回的元数据取决于谁先查 | ✅ DeclEnforcer.AttrArgs.z42（`_acCheckAttrs`） | `[Tag(K.Make())]`、`[Num(K.Mutable)]` |
| E0502 | 基类型**成环**：类直接或经若干层基类派生自己，或接口经父接口继承自己。对齐 C# CS0146 / CS0529。每个环只报一次（报在环上最先被检查的那个类型），报错后清掉它的基类型断环 | ✅ `SymbolCollector._passRejectBaseCycles` | `class A : B { }  class B : A { }`、`class A : A { }`、`interface I : J { }  interface J : I { }` |
| E0503 | 泛型实例化**展不完**：值类型的每个实例化各有一份代码，泛型体里用到自身、且类型实参更深一层（`struct Rec<T>` 里用 `Rec<Rec<T>>`）时，编译 `Rec<int>` 需要 `Rec<Rec<int>>`，如此无穷。报在该泛型的声明处。引用类型（`class`）实例化共用代码，同样的写法不触发 | ✅ SpecializationGuard.z42（`Exceeded`） | `struct Rec<T> { public T V; public Rec<Rec<T>> Next() { return new Rec<Rec<T>>(); } }` |
| E0504 | 禁止显式继承值类型：struct 的 `:` 后只能写接口，类不能派生自 struct、`Std.ValueType` 或 `Std.Enum`。报在派生类型的声明处，报错后按「无基类」继续检查 | ✅ `SymbolCollector._rejectStructBase` | `struct B : A { }`、`class C : SomeStruct { }` |
| E0505 | `kind = "plugin"` 的插件工程里**没有任何类实现插件契约**（`Z42.Analyzers.Analyzer` / `Z42.Generators.Generator` / `Z42.Generators.ModuleGenerator`，或继承 `Z42.Build.BuildHooks`）。插件包提供哪几类由构建按实现的契约推导、写进 zpkg 头能力位；一类都没有的包对任何宿主都是空转，故在**构建插件本身**时即报，而非等使用方加载后发现零 handler（E0496）。判据看本包类型的全名基类与接口（经本包内基类传递） | ✅ `PackageCompile.z42`（常量 `PluginNoContract`） | `kind = "plugin"` 的工程里只有一个普通类 |
| E0506 | 在**推不出类型**的值上调方法（如无类型标注、也没有目标类型的 lambda 形参 `(x) => x.Run(1, 2)`）。推不出类型就选不了重载：此前静默降级成按裸名的运行期派发，只认得同名重载里的第一个（对 `x` 调 `Substring(0, 3)` 会派到单参的 `Substring(int)`），运行期才报签名不符。修法是给该值写出类型。字段 / 属性读与下标不报（按名取无歧义）；已报过错的值不再级联报本码 | ✅ MemberResolver.z42（`ReportUnknownReceiver`） | `var f = (x) => x.Run(1, 2);` |
| E0507 | `fieldof(T.F)` 的目标不是可见的实例/静态字段：不存在、其实是属性（诊断给出 `propertyof(T.F)` 写法）、或是 `const` 字段（编译期折叠、无运行期槽，`GetFields` 也从不列出它）。诊断列出该类型上可用的字段名 | ✅ TypeOpTyper.z42（`_bindFieldOfExpr`） | `fieldof(Logger.Nope)`、`fieldof(Logger.Prop)`（Prop 是属性） |
| E0508 | `fieldof(...)` / `propertyof(...)` 括号内形态错：缺 `Type.Member`、任何一段带类型实参（泛型类共享一份字段布局，`Box<int>.F` 与 `Box<string>.F` 是同一个槽）、或成员后带参数列表（字段/属性无重载，名字即身份） | ✅ MethodOfParser.z42（`_parseDataMember`） | `fieldof(Logger)`、`fieldof(Box<int>.Item)`、`fieldof(Logger.Level(int))` |
| E0509 | `propertyof(T.P)` 的目标不是属性：不存在（含跨包访问器回落后仍无 `get_P`/`set_P`）、其实是字段（诊断给出 `fieldof(T.P)` 写法）。诊断列出该类型上可用的属性名 | ✅ TypeOpTyper.z42（`_bindFieldOfExpr`） | `propertyof(Logger.Nope)`、`propertyof(Logger.Level)`（Level 是字段） |
| E0510 | union 的 `switch` 遗漏一个或多个分支，或遗漏分支的一些载荷值 | ✅ UnionCoverage.z42 | 只匹配 `ReadResult.End` 的 `switch` 漏掉 `ReadResult.Bytes(_)` |
| E0511 | union 载荷形成无限大小的内联值环，或布局超过可表示的字节数 | ✅ StubCollector.Union.z42 | `union Tree { Empty, Child(Tree) }` |
| E0512 | `[MustDispose]` 标注形态或目标不合法：贴在 `class` / `struct` 以外的声明（方法 / 字段 / 属性 / 形参 / `interface` / `enum` / `delegate`）上、传入了实参或类型实参、或同一声明重复贴了多个 `[MustDispose]` | ✅ `DeclEnforcer.MustDispose.z42`（常量 `MustDisposeMalformed`） | `[MustDispose] void F() { }`、`[MustDispose("x")] class G { }` |
| E0513 | `[MustDispose]` 值未由 `using` 语句直接接管或发生逃逸：表达式结果被裸丢弃、赋给非 `using` 局部变量或模式变量、对 `using` 变量重新赋值、存入字段 / 属性 / 索引器 / 数组 / 元组 / 泛型类型实参、作为方法 / 委托 / 局部函数形参或调用实参传递、向上转型擦除为 `object` 或接口（如 `IDisposable`）、在未绑定进 `using` 的临时表达式上直接访问成员、被 lambda / 局部函数 / 方法组捕获、或从函数中 `return` 已受 `using` 管辖的局部变量或 `this`（工厂方法直接 `return new Guard(...)` 或转发新构造实例合法） | ✅ `MustDisposeCheck.z42`、`MemberCollector.z42`、`SymbolCollector.z42`、`TypeChecker.z42`、`StmtBinder.z42`、`AssignTyper.z42`、`ExprTyper.z42`、`ExprTyper.Funcref.z42`、`TypeOpTyper.z42`、`MemberResolver.z42`、`MemberResolver.Generic.z42`（常量 `MustDisposeViolation`） | `var g = MakeGuard();`、`MakeGuard();`、`using IDisposable d = MakeGuard();` |
| E0514 | ❌ 已退役：原「未消费的显式 `async` 调用」编译错误；顺序调用已统一为透明挂起，无需显式消费前缀，编号不复用（占号常量 `RetiredAsyncUnconsumed`） | ❌ | — |
| E0515 | 禁挂起边界或非法 `await` 目标：在构造器、初始化器、`.cctor`、`[NoSuspend]` 上下文或隐式对象协议方法（`ToString` / `Equals` / `GetHashCode`）内执行可挂起调用，或对非 `Task` / `Task<T>` 表达式写 `await` | ✅ `AsyncSemantics.z42`、`AsyncSemantics.Fork.z42`、`DeclBinder.z42`、`StmtBinder.Foreach.z42`（常量 `AwaitOutsideAsync`） | `[NoSuspend] int F() { return Step(); }`、`await 42` |
| E0516 | ❌ 已退役：原「非法的 `sync` 桥接上下文或目标」编译错误；`sync` 前缀语法已移除，编号不复用（占号常量 `RetiredSyncInsideAsync`） | ❌ | — |
| E0517 | 异步签名或 `[NoSuspend]` 契约违规：以可挂起实现覆写或实现标注了 `[NoSuspend]` 的基类/接口成员（方法、属性、索引器、`impl`）、误用 `[NoSuspend]` 标注目标、在声明/类型/Lambda 上书写非法的 `async` 修饰符、或让已取址的 `ref` 实参跨越同一调用内的挂起点 | ✅ `Parser.*.z42`、`DeclParser.z42`、`MemberParser.z42`、`StmtParser.z42`、`TypeParser.z42`、`ExprParser.Lambda.z42`、`HandlerRegistry.z42`、`StubCollector.z42`、`MemberCollector.z42`、`SymbolCollector.Methods.z42`、`MaySuspendInfer.Contracts.z42`、`InheritanceResolver.Contracts.z42`、`ExprTyper.z42`（常量 `AsyncSignatureInvalid`） | `[NoSuspend]` 接口方法的实现体内调用 `Task.Yield()`、`Mut(ref x, Step())` |

### `[Forward]` 转发生成（⚠️ 常量名与实际发射不符，以本表为准）

`DiagnosticCodes.z42` 里 `ForwardTargetNotFound = E0464` / `ForwardNotRenderable = E0465` /
`ForwardAmbiguous = E0466` 这组**常量名与实际发射不一致**（`ForwardSkipped` 的值是 I0466）。
实际发出来的是下面四个，含义取自
[`ForwardGenerator.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.plugin/src/Generation/ForwardGenerator.z42)
的诊断文本：

| 码 | 实际含义（按发射点消息） | 状态 |
|---|---|---|
| E0464 | 转发面**渲染不出等价签名**：目标成员是 `private`（不该把别人的私有实现抬到自己的公开面上），或它声明在**另一个包**（跨包元数据既不带参数名也不带 `ref`/`out`，丢掉 `ref` 会**静默**产生错误语义）。修法：改用 `partial` 声明档 | ✅ ForwardGenerator.z42（`_notRenderable`） |
| E0465 | 转发目标**不可转发或不唯一**：点名了 Object 协议方法（`ToString` / `Equals` / `GetHashCode` / `GetType`——转发它们会让外层类报告内层的身份），或该名字在目标类型上有**多个重载**（转发要生成一个具名方法，无法代选） | ✅ ForwardGenerator.z42（`_emitNamedTier`） |
| E0468 | `[Forward]` 形态 / 用法错：字段类型不是 class/interface、没有可转发的成员面；`[Forward(...)]` 实参既非 `typeof(接口)` 也非 `methodof(类型.成员)`；`typeof(X)` 里 X 不解析成接口；`methodof(类型.成员)` 点名的成员**不在该字段的类型上** | ✅ ForwardGenerator.z42（`Generate` / `_emitIfaceTier` / `_emitNamedTier`） |
| **I0466**（Info） | 外层类已自己声明了同名成员 → `[Forward]` **跳过不生成**。这不是错误（用户的实现优先），但必须说出来——否则「贴了 `[Forward]` 却没生效」是一个没有任何解释的缺席 | ✅ ForwardGenerator.z42（`_emitNamedTier` / `_infoIfOwnerDeclares`） |
| E0466 | 常量 `ForwardAmbiguous` | ⚠️ 零发射点（重载歧义实际发的是 E0465） |
| I0467 | ❌ **已退役**：常量 `ForwardSkipped` 的值是 I0466，本号空出，**不复用**（占号常量 `RetiredForwardSkipped`）。⚠️ **前缀不同即不同码**（本行上方 E0466 与 I0466 并存即先例），所以退役的是 `I` 前缀的 0467，**`E` 前缀的 0467 不受牵连、仍是可分配空号** |

### 保留编号

| 码 | 说明 |
|---|---|
| E0438 | 预留给「值 struct 自引用」诊断。常量 `StructSelfReference` **已登记占号、零发射点**；当前由布局计算兜底防崩，自引用 struct 退化为引用语义、不报错 |

> **保留 ≠ 只写在这里**。保留号和退役号一样要在 `DiagnosticCodes.z42` 里登记成常量——占号若只活在本页，`xtask check diagcodes` 就看不见它，下一个扫登记表找空位的人会把它当空号拿走。
> 规则 ⑤ 现在盯着这件事。

---

## E05xx — IR 代码生成

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0501 | 当前用法需要尚未接入的运行时支持 | ✅ PackedUnion.z42、ExprEmitter.z42 | 对 union 类型 `ReadResult` 使用 `typeof(ReadResult)` |

---

## E06xx — 包与 import 解析

发射点在 `src/compiler/z42c.semantics/src/`。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0601 | **同一个 FQN 被多个依赖包声明**。与 E0456 的分工：E0456 管「同**短名**跨 ns」（限定写法即可消歧），本码管「**FQN 本身**重复」——写全限定名也分不开，被遮蔽那份在 z42 里没有任何写法能指到。否则字母序靠前的包赢，输的那份连同全部成员从未存在过，报错还答非所问（「no method X on Widget」） | ✅ SymbolCollector.z42（`_rejectClassCycle`）、TypeChecker.z42（`_chkTypeRef` / `_collectUsings` / `ChkEnumOrigins`） | 两个依赖包各声明 `Demo.Ns.Widget` |
| E0602 | `using <ns>;` 声明的 namespace 没有任何已加载包提供 | ⚠️ 零发射点 —— **未解析的 `using` 当前不会被报出** | — |
| E0605 | 非 `z42.*` 包在自己源码里声明 `namespace Std.*`（或裸 `Std`） | ⚠️ 零发射点 | — |
| E0606 | **本包声明的类型遮蔽了某个导入包的同 FQN 类型**。失败形态与 E0601 一样（被遮蔽那份根本指不了），但冲突的两份里有一份是本包自己写的、改名随时可以 ⇒ 定为 error 而非 warning | ✅ SymbolCollector.z42（`_rejectClassCycle`）、TypeChecker.z42（`_chkTypeRef` / `ChkEnumOrigins`） | 本包写了与依赖包逐字相同的 `Demo.Ns.Widget` |
| W0603 | 依赖扫描层：消费一个 NSPC 占用了 `Std.*` 的第三方 zpkg | ⚠️ 零发射点 | — |

---

## E09xx — 编译器内部 / 原生互操作 / 测试框架

### E0900 编译器内部错误

| 码 | 含义 | 状态 |
|---|---|---|
| E0900 | 编译器内部不一致。当前唯一发射点：宏注册表认了某个宏名、但绑定层没有对应分支 | ✅ ExprTyper.Macro.z42（`_bindMacroCall`） |

### E0901–E0916 原生互操作（⚠️ 部分未接线）

> `extern` ↔ `[Native]` 的配对、`[Native(...)]` 的形态与落点（E0903 / E0904 / E0907 / E0919）已在符号收集期强制。
> 其余几条仍是**全仓零发射点**——`pinned` 块里写 `return`、`.z42abi` manifest 有问题，
> 这些当前编译器**都不会拦**（`pinned` 与 manifest 通路本身也还不存在）。

| 码 | 含义 | 状态 |
|---|---|---|
| E0901 / E0902 | **已退役**。原 `UnknownNativeName`（`[Native("__name")]` 不在 VM dispatch_table 内）与 `NativeArityMismatch`（`extern` 形参数与注册项不一致）。两个编号由占号常量 `RetiredUnknownNativeName` / `RetiredNativeArityMismatch`（零发射点，仅防复用）占住 | ❌ |
| E0903 | `extern` 方法 / 属性缺少 `[Native]` 标注 | ✅ DeclEnforcer.Native.z42（`_nvCheck`） |
| E0904 | `[Native]` 标注用在非 `extern` 的声明上（有体方法、类、字段……） | ✅ DeclEnforcer.Native.z42（`_nvCheck`） |
| E0907 | `[Native(...)]` 形态错：没有入口名（无实参 / 只有 `lib` / 空串）、未知键、值不是字符串字面量、同一个键给了两次、有 `type` 却没有 `lib`，或同一声明贴了两个 `[Native]` | ✅ DeclEnforcer.Native.z42（`_nvCheck`） |
| E0919 | `z42.core` 以外的包里，`[Native]` 没写 `lib =`。只有 `z42.core` 能绑裸 VM builtin；其余包的 native 要写它成对的 native 库或运行时组件名（如 `lib = "z42_compression"`），没有专属 native 库的包改调 `z42.core` 的公开 API。只在包编译时判（单文件编译 / REPL 无包名，不判） | ✅ DeclEnforcer.Native.z42（`_nvCheck`） |
| E0908a | `pinned p = <expr> { ... }` 中 `<expr>` 类型不是 `string` | ⚠️ 零发射点 |
| E0908b | `pinned` 块体内含 `return` / `break` / `continue` / `throw` | ⚠️ 零发射点 |
| E0909 | `.z42abi` manifest 读取失败：文件不存在 / IO 失败 / JSON 不合法 / `abi_version` 不符 / 缺必需字段 | ⚠️ 零发射点 |
| E0916 | native import 合成失败：`import T from "lib";` 中 T 不在 manifest 的 `types[]`；manifest 的 `params`/`ret` 用了白名单外的类型形态；`*const c_char` 出现在 ret 位；同名 type 被两条 import 声明但 lib 不同；找不到 `<lib>.z42abi` | ⚠️ 零发射点 |

> **运行期** marshal 失败不走错误码：VM 直接抛
> [`Std.InvalidMarshalException`](https://github.com/z42-lang/z42/blob/main/src/libraries/z42.core/src/Exceptions/InvalidMarshalException.z42)，
> 脚本侧用 `catch (Std.InvalidMarshalException e) { ... }` 处理，读 `Message` / `StackTrace` 字段。
> 触发场景：字符串含 interior NUL 投到 `*const c_char`；`PinPtr` 源不是 `String` / `Array<u8>`；
> `PinPtr` 数组元素不在 `0..=255`。

### E0918 `[MethodImpl]`

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0918 | `[MethodImpl(...)]` 贴在没有体的声明上（类、字段、`extern` / 抽象方法……），实参不是恰好一个，或选项不在 `MethodImplOptions` 的 `NoInlining` / `NoOptimization` 两项之内（两项可用 `\|` 组合） | ✅ DeclEnforcer.MethodImpl.z42（`_miCheck`） | `[MethodImpl(MethodImplOptions.AggressiveInlining)] int f() { return 1; }` |

### E0911–E0920 测试框架

发射点全在
[`TestAttrEnforcer.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.symbols/src/Declarations/TestAttrEnforcer.z42)
的 `_passTestAttrEnforce`（纯语法检查，不依赖符号表）与相邻的 `_passTestAttrSemantic`。

强制五条规则：**零接收者**（顶层自由函数或 `static` 方法）、**返回 `void`**、**无参数**、
**非泛型**、**有方法体**。位置违规只报一条即返回；其余四条各报一次。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0911 | `[Test]` 违反五条规则之一；含 `[Case]` 三查（只贴 `[Test]` / 贴了须有形参 / 每行套数 = 形参数） | ✅ TestAttrEnforcer.z42（`_teCode`） | `[Test] [Case(1, 2)] void t(int a) {}` |
| E0912 | `[Benchmark]` 违反同五条规则（**脱糖后**判定：form-2 `void f(Bencher b)` 合法） | ✅ TestAttrEnforcer.z42（`_teCode`） | — |
| E0913 | `[ShouldThrow]` 缺类型实参，或该类型**可解析但基类链到不了 `Exception`**。⚠️ 类型解析不到时**刻意不报**（跨包 / 符号表不完整会误伤） | ✅ TestAttrEnforcer.z42（`_tsCheck`） | `[ShouldThrow(typeof(int))]` |
| E0914 | `[Skip]` 缺 `reason` 或 reason 为空串；或 `[Skip]`/`[Ignore]`/`[Case]` **孤儿使用**（同声明上没有 kind attr） | ✅ TestAttrEnforcer.z42（`_teArgChecks` / `_teOrphanCheck`） | `[Skip] void t() {}` |
| E0915 | `[Setup]` / `[Teardown]` 违反同五条规则 | ✅ TestAttrEnforcer.z42（`_teCode`） | — |
| E0917 | `[Timeout]` 缺 `milliseconds`（或该实参非整数字面量），或其值 ≤ 0 | ✅ TestAttrEnforcer.z42（`_teArgChecks`） | `[Timeout(0)] [Test] void t() {}` |
| E0920 | `[Test(data: …)]` 运行期数据行形态三查：`data:` 只贴 `[Test]`（基准不跑参数化数据行）；与 `[Case]` 互斥（行来源要么运行期生成要么逐行常量）；贴了须有形参。provider 的签名形状（静态类零参 → `List<object[]>`）运行期发现时校验 | ✅ TestAttrEnforcer.z42（`_teDataChecks`） | `[Test(data: methodof(F.r))] [Case(1)] void t(int a) {}` |

> E0913 / E0914 / E0917 防的是**静默降级**——编译器读不到合法实参若取默认值继续走
> （skip 没理由、超时静默失效、抛出类型永不匹配），会把问题全推到运行期且症状指不回病灶。

### E0921–E0923 `[StructLayout]` / `[FieldOffset]` / `[InlineArray]` / 堆外互操作

发射点在
[`DeclEnforcer.StructLayout.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.symbols/src/Declarations/DeclEnforcer.StructLayout.z42)、
[`DeclEnforcer.NativeInterop.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.symbols/src/Declarations/DeclEnforcer.NativeInterop.z42)、
[`TypeChecker.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.semantics/src/TypeChecking/TypeChecker.z42)
与
[`StubCollector.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.symbols/src/Declarations/StubCollector.z42)。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E0921 | `[StructLayout]`、`[FieldOffset]` 或 `[InlineArray]` 形态或配对错：贴在不支持的声明上（如 `[InlineArray]` 贴在非 `struct`、`[StructLayout]` 贴在 `static class`/`interface`/`enum`）；带类型实参；`[InlineArray(N)]` 实参不是单个正整数常量（`N >= 1`）或与 `Explicit`/`CUnion` 混用；`[StructLayout]` 位置实参不是合法的 `LayoutKind` 成员；未知或重复的命名实参；`Pack` 不在 `{0, 1, 2, 4, 8, 16}`；`Align` 不为 `0` 且不是 `1..=64` 的 2 的幂；`Size < 0`；`[FieldOffset]` 实参不是单个非负整数常量；非 `LayoutKind.Explicit` 类型中的字段贴了 `[FieldOffset]`；`LayoutKind.Explicit` 类型中的直接实例字段（或自动属性）缺少 `[FieldOffset]`；或同一类型（含 `partial` 多分片）/ 字段重复贴多个上述布局特性 | ✅ DeclEnforcer.StructLayout.z42、StubCollector.z42 | `[StructLayout(LayoutKind.Sequential, Pack = 3)] struct S { public int X; }`、`[InlineArray(0)] struct B { int _e; }` |
| E0922 | `[StructLayout]` 或 `[InlineArray]` 与字段的布局安全或尺寸约束冲突：`[InlineArray(N)]` 结构体的非静态实例字段数不等于 1；`CUnion` 或 `Explicit` 用在泛型类型上；`CUnion` 类型的直接字段包含托管引用类型或内含引用的嵌套 `struct`；`Explicit` 类型中的托管引用（或内含引用叶子）未按 8 字节对齐或与其他字段字节区间重叠；含托管引用或型参字段的类型指定了 `Pack < 8`（非 0）；显式 `Size > 0` 小于字段排布所需的字节范围，或未满足引用（8 字节）/ 显式 `Align` 的整数倍要求 | ✅ DeclEnforcer.StructLayout.z42 | `[StructLayout(LayoutKind.CUnion)] struct Bad { public int I; public string S; }`、`[InlineArray(4)] struct Empty { }` |
| E0923 | `extern` 实例字段或 `Ptr<T>` 违反堆外非托管内存契约：`extern` 字段声明在 `struct` / `static class` / 泛型类上；`extern` 字段同时带 `static` / `const` 或托管初始化器；`extern` 字段或 `Ptr<T>` 的目标类型不是不含托管引用且非 `LayoutKind.Auto` 的非托管值类型；或含 `extern` 字段的类显式指定 `LayoutKind.Auto` | ✅ DeclEnforcer.NativeInterop.z42、TypeChecker.z42 | `class Bad { public extern string S; }`、`Ptr<string>` |

---

## E10xx — 调用实参绑定

发射点在 [`OverloadBinder.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.semantics/src/OverloadResolution/OverloadBinder.z42)。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E1001 | union 分支构造的位置实参出现在命名实参之后 | ✅ OverloadBinder.z42 | `ReadResult.Range(start: 1, 2)` |
| E1002 | union 分支构造的命名实参使用了未知的载荷字段名 | ✅ OverloadBinder.z42 | `ReadResult.Range(first: 1, end: 2)` |
| E1003 | union 分支构造重复使用同一个命名实参 | ✅ OverloadBinder.z42 | `ReadResult.Range(start: 1, start: 2)` |
| E1004 | union 分支构造的位置实参与命名实参指定了同一载荷字段 | ✅ OverloadBinder.z42 | `ReadResult.Range(1, start: 2)` |
| E1005 | 实参太少：缺位形参没有默认值。**也覆盖函数类型值的调用**：`(int,int) -> int add; add(1)` 报本码（否则少传让形参拿到 `Null`、崩在**别处**，栈顶指 lambda 体而非调用点）。⚠️ 委托形参写了默认值**不生效**（`delegate void D(int a, int b = 5)` 调 `d(1)` 得 `b=null`），故按精确个数判；型参收者（`where T : Func<..>`）**不校验**（擦除后形参表不可信） | ✅ OverloadBinder.z42（`_withDefaults`）、`_checkFuncValueArity`（函数类型值） | `void f(int a, int b)` 调成 `f(1)`；`(int,int) -> int add; add(1)` |
| E1006 | 实参太多（非 `params` 调用）。**也覆盖函数类型值的调用**：`(int) -> int f; f(1, 2)` 报本码（否则多余实参被**静默丢掉**，比崩溃更坏） | ✅ OverloadBinder.z42（`_withDefaults`）、`_checkFuncValueArity`（函数类型值） | `void f(int a)` 调成 `f(1, 2)`；`(int) -> int f; f(1, 2)` |

> E1005 / E1006 共用一条专门消息：**实例方法被写成静态形式调用**时，提示第一个实参是接收者。

---

## E11xx — `available!()` 宏

发射点在 [`ExprTyper.z42`](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.semantics/src/TypeChecking/ExprTyper.z42)。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| E1101 | `available!(X)` 的目标解析到多个重载，无法唯一确定（v1 不支持签名消歧） | ✅ ExprTyper.z42（`BoundError`） | `available!(Logger.Log)`，`Log` 有重载 |
| E1102 | `available!(...)` 的参数不是符号引用（传了字面量 / 任意表达式），或参数个数不为 1 | ✅ ExprTyper.z42（`BoundError` / `BoundSymAvailable`） | `available!(1)` |

---

## W0xxx — 警告

警告不改变退出码，只写到 stderr。驱动层的警告打印门在
[Main.z42（`Main`）](https://github.com/z42-lang/z42/blob/main/src/compiler/z42c.driver/src/Main.z42)。

| 码 | 含义 | 状态 | 触发示例 |
|---|---|---|---|
| W0302 | 语法升级兼容迁移警告：当配置 `[syntax] compat = "migrate"`（或具体迁移规则如 `global_file_scope = "warn"`，或 CLI `--syntax compat=migrate`）时，将收紧的新语法规则违例（如 `E0211` / `E0212`）临时降级为警告输出（消息携带 `[<原错误码> -> compat=migrate]` 前缀）并照常完成编译，便于存量代码逐步迁移 | ✅ `GlobalPrelude.z42`（`_emit`） | `compat = "migrate"` 下在 `src/Other.z42` 写 `global using Std.IO;` |
| W0603 | 包声明了保留命名空间（依赖扫描层软网） | ⚠️ 零发射点 | — |
| W0604 | 捕获的值快照被赋值 | ⚠️ 零发射点 —— 规避写法（`bool[1]` 单元格）在 stdlib 里有沿用，但编译器当前**不报**这条 | — |
| W0607 | 不必要的 `using`（对标 C# CS8019 / IDE0005）：本文件没有任何地方用到它；或它指向本来就可见的 prelude（`Std` / `Std.Runtime`）/ 本文件 namespace 及其外围。判「用到」与 E0436 同一份集合。本文件已有编译错误时不报（解析不全，会误报）；generator 生成的源文件不报（它的 using 是编译器从宿主文件抄来的）；`global using` 按**全包**判：没有任何文件用到才报（报在声明处），写在自己命名空间的文件里不算多余。级别可按码在清单 `[lints]` 里调（升 error / 关掉），也可用 `#suppress W0607` 区间豁免，见[编译期扩展](../toolchain/compile-time-extensions.md) | ✅ `UsingLint.z42`、`GlobalUsingLint.z42`（决策在 `UsingLintGate.z42`） | `namespace B; using A; int F() { return 1; }` |
| W0608 | 重复的 `using`（对标 C# CS0105）：同一文件里写了两次；或包里已有同名 `global using`。级别同样可按码在 `[lints]` 里调 | ✅ `UsingLint.z42` | `using A; using A;` |
| W0609 | ❌ 已退役：原「`[dependencies]` 的 `path` 用了 `${compiler_libs}` 路径宏」过渡期 warning。宏已删除，旧写法当场报错并给出按名写法；编号不复用（占号常量 `RetiredCompilerLibsMacroDeprecated`） | ❌ | — |
| W0610 | 清单 `[dependencies]` 声明了标准库包。stdlib 总是可用（从 SDK 的 `libs/` 解析），不需要声明；照常构建，只提示删掉这一行。`path` 依赖、`deploy = "copy"`（要把它复制进 exe 自包含）与 workspace 成员之间的依赖不报 | ✅ `ManifestChecks.z42`（z42c 与 z42b 共用） | `[dependencies]` 里写 `"z42.io" = "0.1.0"` |
| W0611 | ❌ 已退役：原「`[plugins]` 的**按名**条目与 `.zpkg` path 条目已被 `[dependencies]` 取代」观察期 warning（deps-plugin-routing）。观察期结束形态删除：现在写这两类条目直接按清单错误报并给改法；编号不复用（占号常量 `RetiredPluginsArtifactForm`） | ❌ | — |
| W0612 | ❌ 已退役：原「`[plugins]` 的**源码 path** 形态（单个 `.z42` / 无清单源目录）已被源集条目取代」观察期 warning。同上：形态删除、解析点硬错；编号不复用（占号常量 `RetiredPluginsSourcePath`） | ❌ | — |
| W0700 | `switch` 不穷尽：对 `bool` / `enum` / 封闭类型做 `switch` 时漏了分支，且没有 `default` | ✅ ExhaustCheck.z42（`_report` / `_reportClosedHierarchy`） | `switch (b) { case true: ... }`，`b` 是 `bool` |
| W0701 | 解构声明的绑定名遮蔽了当前类的字段 / 属性：`(A, B) = (a, b);`（花括号体里）声明的是两个**新局部**，随即离开作用域，一个成员都没动。局部遮蔽字段本身合法，单看语法挑不出毛病——只能靠「遮蔽了同名成员」这个信号拦。仅在有 `this` 的上下文里查。表达式位置的同一写法由 **E0482** 直接报错 | ✅ `StmtBinder.z42`（发 `DiagnosticCodes.DeconstructShadowsMember`） | `class C { int A; void M(int a) { (A, _) = (a, 0); } }` |
| W0702 | ❌ 已退役：原「对静态已知同步的调用写冗余 `await`」告警；`await` 已收敛为仅消费 `Task` / `Task<T>` 句柄，非 `Task` 目标直接报 `E0515`，编号不复用（占号常量 `RetiredRedundantAwait`） | ❌ | — |
| W0703 | 联合匹配臂已被前面的无守卫模式覆盖 | ✅ UnionCoverage.z42 | 在 `U.Item(_)` 之后匹配 `U.Item(1)` |
| W0801 | 孤立的 doc 注释块：`///` / `//!` 后面没有声明认领它（方法体里的 `///`、文件中段的 `//!`、悬空块） | ✅ `DocLint.z42`（`xtask check doc-lints`） | 方法体里写 `/// 说明` |
| W0802 | `@param` / `@typeparam` 的名字不在声明的签名里 | ✅ `DocLint.z42` | `/// @param y …` 而 `F(int x)` |
| W0803 | 文档链接 [`Sym`] 或 `@throws` 类型无法解析 | ⚠️ 零发射点：需要语义信息，归编译器 DocChecker pass（后续 PR） | — |
| W0804 | 未知 doc tag 或生成器文案分组与字段格式错误，支持的写法见 doc 注释参考页 | ✅ `DocLint.z42` | `/// @deprecated …` |
| W0805 | `public` 声明缺 `///` 文档（含接口与枚举成员的隐式 public；record 位置参数用参数级 `///`）。stdlib 经 `xtask check doc-lints` 门禁 | ✅ `DocLint.z42` | `public void F() { }` 头上无 `///` |
| W0806 | 文档里有历史注记：日期（`(2026-05-31)` 式）或 spec 名（`add-xxx:` 式）。历史归 git blame | ✅ `DocLint.z42` | `/// add-random: 引入` |
| W0807 | 摘要缺失（首段为空）或超长（>80 字，细节挪正文） | ✅ `DocLint.z42` | `///` 后直接空行 |
| W0808 | 同一命名空间有多个文件写了 `//!`（约定只放包主文件一份） | ✅ `DocLint.z42` | 两个文件都写 `//! …` 且 `namespace Std.X;` |

---

## I0xxx — 信息

| 码 | 含义 | 状态 |
|---|---|---|
| I0466 | `[Forward]` 跳过某成员：外层类已自己声明了同名成员，用户的实现优先（详见上面的 `[Forward]` 小节） | ✅ ForwardGenerator.z42（`_emitNamedTier` / `_infoIfOwnerDeclares`）（发 `DiagnosticCodes.ForwardSkipped`） |
| I0467 | ❌ 已退役，编号不复用 —— 见 `[Forward]` 小节 |

---

## WSxxx — 工作区清单（⚠️ 大部分未接线）

> 🔴 这一组码由已删除的 C# `Z42.Package.ManifestErrors` 抛出。自举后只有 WS001 / WS005 / WS031 有发射点。
> 下表保留编号登记。WS001 / WS005 / WS031 已由工作区规划以错误行报出；其余**当前不生效**：循环依赖（另有无码的 `circular member dependency` 错误）、policy 冲突、
> include 环 / 超深 / 路径越界、模板变量错误，工作区构建都不会拦。
>
> 📌 **另有 `WS012` / `WS040`–`WS043` 不在下表**（dev-target 清单校验：缺 `name`、
> 同 kind 重名、glob 无匹配）。它们与上面这些**不是一回事**——那几条**规则今天真的
> 生效**，只是由 xtask 发现层以构建工具的错误行报出、不走诊断码，文案与实现见
> [z42.toml 参考的「清单校验」节](../toolchain/test-targets.md#清单校验构建期不是诊断码)。
> **码号不再使用、也不复用。**（`WS012` 连规则都没保留，理由同处。）

| 码 | 原含义 | 状态 |
|---|---|---|
| WS001 | 两个 member 声明同一 `[project] name` | ✅ 由工作区规划以错误行报出（不走诊断码） |
| WS002 | `-p` 与 `--exclude` 同时指定同一 member | ⚠️ 零发射点 |
| WS003 | Member `<name>.z42.toml` 含 `[workspace.*]` / `[policy]` / `[profile.*]` 段 | ⚠️ 零发射点 |
| WS005 | 同一 member 目录有两份 `*.z42.toml` | ✅ 由工作区规划以错误行报出（不走诊断码） |
| WS006 | Member 间依赖图含环 | ⚠️ 零发射点 |
| WS007 | Manifest 在 workspace 子树内但未被 `members` 命中（原为 warning） | ⚠️ 零发射点 |
| WS010 | Member 显式声明的字段值与 workspace `[policy]` 锁定值冲突 | ⚠️ 零发射点 |
| WS011 | `[policy]` 段含未知字段路径 | ⚠️ 零发射点 |
| WS020 | Include 链含直接或间接循环 | ⚠️ 零发射点 |
| WS021 | Preset 文件含禁止段 | ⚠️ 零发射点 |
| WS022 | Include 嵌套深度超过 8 层 | ⚠️ 零发射点 |
| WS023 | Include 指向的文件不存在 | ⚠️ 零发射点 |
| WS024 | Include 路径含绝对系统路径 / URL / glob | ⚠️ 零发射点 |
| WS030 | `[workspace]` 段出现在非 `z42.workspace.toml` 文件 | ⚠️ 零发射点 |
| WS031 | `default_members` 引用了未匹配的成员 | ✅ 编排器（`z42 build` / `test` / `bench` / `clean` / `run` / `publish` / `export`）在工作区上规划时以错误行报出（不走诊断码）；z42c 不看 `default_members` |
| WS032 | Member 写 `xxx.workspace = true` 但根 `[workspace.project]` 未声明该字段 | ⚠️ 零发射点 |
| WS033 | `[workspace.project]` 字段类型错误 / 不可共享字段被声明 | ⚠️ 零发射点 |
| WS034 | Member 引用未在 `[workspace.dependencies]` 中声明的依赖 | ⚠️ 零发射点 |
| WS035 | 已废弃的 `version = "workspace"` 语法 | ⚠️ 零发射点 |
| WS036 | `z42.workspace.toml` 同时含 `[workspace]` 与 `[project]` | ⚠️ 零发射点 |
| WS037 | 路径模板含未知变量（含 `${env:NAME}`） | ⚠️ 零发射点 |
| WS038 | 模板嵌套 / 未闭合 / 非法字符 | ⚠️ 零发射点 |
| WS039 | 模板变量出现在不允许的字段（如 `version`） | ⚠️ 零发射点 |

> WS004 已归并入 WS010，编号不再使用。

---

## 已退役的编号空间

| 编号 | 说明 |
|---|---|
| `Z####` | 原运行期错误编号，已整体退役。VM 运行期错误现在通过类型化 z42 异常表达（`Std.InvalidMarshalException` 等）；catch by class 后读 `Message` / `StackTrace` 字段 |
| `E0901` / `E0902` | 见 E09xx 节 |
| `WS004` | 归并入 WS010 |
| `W0609` | 已退役：`${compiler_libs}` 路径宏的过渡期 warning，宏随即删除。编号不复用（占号常量 `RetiredCompilerLibsMacroDeprecated`） |
| `I0467` | 已退役：常量 `ForwardSkipped` 的值是 I0466，本号空出。编号不复用（占号常量 `RetiredForwardSkipped`；`E` 前缀的 0467 是另一个码，仍可分配） |

---

## 新增一个码

本表随编译器诊断登记更新。运行期异常通过异常类型、消息和堆栈定位。参见[异常](../language/exceptions.md)。
