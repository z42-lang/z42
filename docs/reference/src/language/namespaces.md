# 命名空间与 `using`

## 语法

```
namespace_decl ::= "namespace" dotted_name ";"
using_decl     ::= "global"? "using" ( alias "=" type_expr | dotted_name ) ";"
dotted_name    ::= IDENT ( "." IDENT )*
```

- 每个文件至多一条 `namespace`（违反 → `E0457`），且必须在**所有类型/函数声明**之前（违反 → `E0457`）。
- ⚠️ **`namespace` 与 `using` 的相对顺序不受约束** —— `using` 写在 `namespace` 之前照样合法，
  且 `namespace` 正常生效。这是刻意的：`using` / `global using` / 类型别名**不算声明**
  （`z42c.syntax` 的 parser 单测钉着这条）。
- `using` / `global using` / 类型别名必须写在**所有类型/函数声明**之前（违反 → `E0210`）。
- 不支持 block-scoped namespace（`namespace Foo { ... }`）。

## 命名空间声明

```z42
namespace Demo;

class Point { }
void Helper() { }
```

声明的限定名随之改变：

| 声明 | 无 namespace | `namespace Foo` 下 |
|---|---|---|
| 顶层函数 `void Bar()` | `Bar` | `Foo.Bar` |
| 类 `class Baz` | `Baz` | `Foo.Baz` |
| 类方法 `class Baz { void M() }` | `Baz.M` | `Foo.Baz.M` |
| 构造函数 `class Baz { Baz() }` | `Baz.Baz` | `Foo.Baz.Baz` |

无 `namespace` 的文件归属默认命名空间 `main`。限定名就是栈跟踪里看到的名字，
也是清单里 `entry` 要写的名字。

## `using` 导入

```z42
using Std.IO;
using Std.Collections;
```

**规则**：

1. `z42.core` 是唯一隐式 prelude，它提供的 `Std` 与 `Std.Runtime` 两个命名空间无需 `using`。
2. **其它一切都必须显式 `using`**——包括 `Std.IO`、`Std.Collections`、`Std.Text`、`Std.Math`、`Std.Harness` 等
   同样以 `Std.` 打头的 stdlib 命名空间。
3. `using` 只管**可见性**（短名能不能直接写），不管加载哪些包：依赖包（stdlib 与清单里声明的依赖）里的
   名字随时可以被找到，名字查找第一次落到哪个包，就用哪个包。
4. **全限定名不需要 `using`**（与 C# 相同）：`Std.IO.Console.WriteLine("hi")`、`Std.Toml.TomlDocument doc;`
   不写 `using Std.IO;` / `using Std.Toml;` 也能用。所有成员形态都可以写成全限定：类型、静态方法、
   静态字段 / 属性 / `const`（`A.B.K.N`）、枚举常量（`A.B.Shade.Light`）、嵌套类型的静态成员
   （`A.B.Outer.Inner.X`）、自由函数（`A.B.f()`）。最左边的名字若是局部变量、形参或本作用域看得见的类名，
   按它解析，不当命名空间。
5. **外围命名空间隐式可见**（与 C# 相同）：写在 `namespace A.B` 里的代码，不写 `using` 就能用 `A.B` 与 `A`
   里的类型和函数。名字查找由内向外：`A.B` → `A` → `using` 进来的命名空间（含 prelude）。外围命名空间里的
   那一份**胜过** `using` 进来的同名者，不算歧义；多层外围都有时**最内层**胜出。外围按段算：`AB` 不是
   `A` 的外围。

```z42
new Object()                      // ✓ Object 在 Std（prelude）
new List<int>()                   // ✗ List 在 Std.Collections —— 必须 using
Console.WriteLine(...)            // ✗ Console 在 Std.IO —— 必须 using
```

### `using` 是**文件级**的

每个源文件**实际用到的命名空间**——不论在依赖包里还是**同一个包**里——必须被**本文件**的 `using` 覆盖
（再并上 prelude 的 `{Std, Std.Runtime}`、全局命名空间，与本文件 `namespace` 及其外围命名空间），否则报：

```
E0436: namespace `Std.Collections` is used but not imported in this file; add `using Std.Collections;`
```

源码里写出的类型名（如 `Console`、`List<int>`）报在**引用处**；按 C# 规则，这样的名字在本文件根本解析不到，
编译器只是认出它在哪个命名空间、替你指路。

「用到」按 C# 的口径算：源码里**写出**的短名——类型名（局部变量 / 字段 / 形参 / 返回 / 基类与接口列表 / 约束 /
`new` / 转换 / `is` / `as` / `typeof` / 泛型实参 / delegate 类型）、静态成员与静态调用的类名、enum 常量、自由函数调用与
函数引用。全限定写法 `A.W` **不算**用到 `A`（规则 4：它不靠 `using` 解析）。编译器**推导或合成**的类型也不算：
`[1, 2]` 生成 `List<int>`、`(1, 2)` 生成元组类型、`var x = f();` 推出的类型，都不要求 `using`。`using Id = 全限定名;`
别名的目标也不算。

同包内的跨命名空间引用同样要 `using`。

> `using` 是**文件级**的：若是包级泄漏，一个文件写了 `using Std.Text;`，整个包的文件都能用
> `StringBuilder`，删掉兄弟文件的 `using` 会让不相关的文件神秘编译失败。这与 C# / Rust / Python / Go / TS 一致。

### 多余的 `using` 会告警

与 C# 一样，多余的 `using` 报 warning（不阻断编译）：

「没用到」与上一节的「用到」同一口径：只被全限定写法引用到的命名空间，它的 `using` 也是多余的。

```
W0607: unnecessary `using Std.Text;` — nothing in this file uses it
W0607: unnecessary `using Std;` — `Std` is part of the prelude and always visible
W0608: duplicate `using A;` — it is already imported above in this file
```

本文件已有编译错误时不报这两条（解析不全，「用到」的集合不可信）。

### `global using` 与 `Global.z42` 专属契约

```z42
// src/Global.z42 —— 包级全局声明的唯一合法落点
using Std.Collections;

global using Std.IO;
global using Scores = Dictionary<string, int>;
// 包内其它文件无需再写 using，即可直接使用 Console 与 Scores
```

`global using` **包级生效**：编译期注入到包内每个文件的可见作用域（含命名空间导入与包级类型别名），满足各文件的文件级检查。`global` 是**上下文 token**，不是新关键字——只在文件顶层紧跟 `using` 时被识别。

为防止包级全局副作用散落在任意业务文件中造成隐式耦合，编译器对 `Global.z42` 施加**双向编译期契约**：

1. **正向位置锁（`E0211`）**：`global using`（命名空间或类型别名）与 `[ModuleInit]` **只允许**写在包源码根唯一的 `Global.z42`（标准布局 `src/Global.z42` 或扁平布局根 `Global.z42`）。写在普通文件、子目录 `src/Sub/Global.z42`、错误大小写 `global.z42`，或同一包内同时存在多份 `Global.z42`，均报 `E0211`。
2. **反向纯净锁（`E0212`）**：`Global.z42` **只允许**包含 `global using`、顶层 `[ModuleInit]` 初始化函数，以及服务于本文件别名目标或初始化函数体的局部 `using` / `namespace`。在 `Global.z42` 中声明普通类型（`class` / `struct` / `interface` / `enum` / `union` / `delegate` / `impl`）或普通函数，报 `E0212`。

> **存量工程迁移**：在 `z42.toml` 配置 `[syntax] compat = "migrate"`（或 CLI 传入 `z42c build --syntax compat=migrate`）可将 `E0211` / `E0212` 临时降级为迁移警告 `W0302` 并照常完成构建，便于逐步把散落的全局声明收口至 `src/Global.z42`；详见[插件、诊断与编译开关](../toolchain/project-extensions.md#syntax--语法特性与升级兼容开关)。

全包没有任何文件用到某条 `global using <ns>;` 时报 `W0607`（报在声明那一行）。写在它自己命名空间的文件里（`namespace A;` 的 `Global.z42` 里写 `global using A;`）是正常写法，不报——它是给包里别的文件用的。

## 类型别名 `using Id = T;` 与 `global using Id = T;`

给类型起一个**文件级**（`using Id = T;`）或**包级**（`global using Id = T;`，须位于 `Global.z42`）别名，用来压缩长泛型类型、消歧同名类型或做语义命名：

```z42
using UserId = int;                       // 基本类型（文件级）
using Row    = Dictionary<string, int>;   // 压缩长泛型
using Names  = List<string>;

class Account { public UserId Id; }       // 字段 / 参数 / 返回 / 局部 / new 位置皆可
UserId next(UserId c) { return c + 1; }
Row r = new Row();                        // 泛型别名可作 new 的类型
```

- **语法**：`using`（或 `global using`）后紧跟 `Identifier =` 即别名声明。目标可以是任意类型表达式，含泛型实参、数组、可空与函数类型。
- **语义**：别名与目标类型**完全互通**——`UserId` 就是 `int`，可以互相赋值，也可通过别名访问目标类型的静态成员与枚举常量。
- **作用域与自足性**：
  - `using Id = T;` 只在声明它的文件里生效；
  - `global using Id = T;`（仅限 `Global.z42`）对**本包全部源文件**生效，且按 `Global.z42` 自身的作用域解析并固化目标类型——消费文件**无需**额外 `using` 目标类型所在的命名空间；
  - 若某文件同时声明了同名文件级 `using Id = OtherType;`，本文件内局部别名优先；若局部别名与包级别名指向同一目标类型，报冗余警告 `W0608`；
  - 别名本身**不跨包导出**。
- 别名在类型解析处即被替换，因此它对重载、赋值兼容性都不产生任何额外区分。
- 类型形参优先于别名：类里有 `T` 时，`using T = int;` 不会影响 `T` 的解析。

## 多文件 / 多包编译

包编译器把每个源文件当一个编译单元（CU）处理，分三步：

1. **全量解析**——所有 CU 解析成 AST，收集各自的 `using`。
2. **符号收集**——校验 `Global.z42` 双向契约，把 `global using` 命名空间与包级类型别名注入本包各 CU，再将依赖包的导入符号与本包各 CU 的类 / 接口 / 函数形状一起收集进符号表。
3. **类型检查 + 代码生成**——绑定函数体；名字按命名空间规则判可见性（`using` / 全限定名 / 外围命名空间）。

**参与名字查找的包**：stdlib 与清单 `[dependencies]` 声明的包全体，与 `using` 无关。依赖了却没声明的包，
写了它的 `using` 时同样能被找到，用到它的符号报 `E0497`（补声明）。同包内多个 CU 互相可见，无需彼此 `using`。

## 入口函数

编译器从目标源码的导出函数中自动识别入口。多个可执行目标共享源码时，各个 `[[exe]].include` 选择参与该目标入口识别的文件。编译器按以下顺序选取第一个含有候选的层级。

1. 以 `.Main` 结尾的全限定名
2. 裸 `Main`
3. 以 `.main` 结尾的全限定名
4. 裸 `main`

**同一层级出现多个候选即为歧义**，编译失败：

```
z42c build: multiple Main candidates; select one with [sources].include or separate [[exe]] targets
```

`kind = exe` 但一个候选都没有：

```
z42c build: kind=exe but no Main() found
```

入口名会被烤进 `.zpkg`。直接用 `z42vm` 跑一个没有烤入口的模块，必须把函数名作为第二个位置参数传进去。

## 诊断

| 码 | 何时出现 | 状态 |
|---|---|---|
| `E0211` | `global using` / `[ModuleInit]` 出现在非根 `Global.z42` 文件，或包内存在多份 / 子目录 `Global.z42` | 生效 |
| `E0212` | `Global.z42` 内声明了普通类型或非 `[ModuleInit]` 函数 | 生效 |
| `W0302` | `[syntax] compat = "migrate"`（或规则设为 `"warn"`）下的语法升级兼容迁移警告 | 生效 |
| `E0436` | 本文件用到某命名空间（依赖包或同包）却没 `using` 它 | 生效 |
| `W0607` | 不必要的 `using`：没用到，或指向 prelude / 本文件 namespace 及其外围；`global using` 全包没有文件用到 | 生效 |
| `W0608` | 重复的 `using` 或类型别名：同文件写了两次，或与包级 `global using` 重复 | 生效 |
| `E0401` | 名字在任何依赖包里都找不到 | 生效 |
| `E0601` | 同一个**全限定名**被两个以上的**依赖包**声明——限定名也分不开它们，谁都选不中 | 生效 |
| `E0606` | 本包声明的类型**遮蔽**了某个导入包的同全限定名类型——被遮的那份无论怎么写都指不到 | 生效 |
| `E0494` | `using <ns>;` 指向的命名空间不存在（依赖的包里没有它，本包也没声明） | 生效（`using Z42.Totally.Bogus;` → E0494）|
| `E0602` | 同上语义的旧码 | **未实现且已被 E0494 取代**：有码无发射点 |
| `W0603` | 非 stdlib 包（不以 `z42.` 开头）占用 `Std` / `Std.*` 命名空间 | **未实现**：有码无发射点 |

`E0601` 与 `E0606` 的分工：前者是两个**第三方依赖**打架，下游既没用到也无权修，所以只在实际引用该类型时才报；
后者冲突的两份里**有一份是本包自己写的**，改名随时可以，因此是 error 而非 warning。

### 语法错误

| 情形 | 消息 |
|---|---|
| `namespace` 出现在类型/函数声明之后 | `E0457: \`namespace\` must appear before any type or function declaration in the file` |
| 同一文件两条 `namespace` | `E0457: a file may declare only one namespace (\`A\` was already declared above) — split the file, or move all declarations under a single namespace` |
| `using` 出现在顶层声明之后 | `E0210: \`using\` must appear before any type or function declaration in the file — move it to the top of the file`（`global using` 同款，消息里写 `global using`）|

### 缺 `using` 怎么补

z42c 的报错会精确点名缺失的命名空间，按提示手动补一行即可。

## 示例

```z42
namespace Demo;

using Std.IO;

class Point {
    int X;
    int Y;
    Point(int x, int y) { this.X = x; this.Y = y; }
    string ToString() { return $"({this.X}, {this.Y})"; }
}

void Main() {
    var p = new Point(3, 4);
    Console.WriteLine(p.ToString());
}
```

生成的限定名：`Demo.Point.Point`、`Demo.Point.ToString`、`Demo.Main`；入口 = `Demo.Main`。

## 相关

- [访问控制](access-control.md)——`public` / `internal` 与包边界；顶层 `protected` 以**同名命名空间**为可见域
- [错误码](../appendix/error-codes.md)
