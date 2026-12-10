# 模式匹配（Rust 风格结构化模式）

z42 的 `switch`（语句 + 表达式）与 `is` 支持一套统一的**结构化模式**：通配、常量、类型、
**record 位置解构**、属性、嵌套、裸绑定，配 `if` 守卫。record 是积类型数据载体，模式匹配是消费它的
天然方式——`Point(x, y)` 直接按主构造器声明序绑定字段，**无需 `Deconstruct` 方法、无需 `out` 参数**。

> 待办：见文末「Deferred」。

## 模式文法

```
Pattern :=
    _                              // 通配：匹配任意、不绑定
  | <literal>                      // 常量：1 / "s" / 'c' / true / null
  | <Qualified.Name>               // 常量：枚举/限定常量（Color.Red）
  | <ident>                        // 裸绑定（命中类型名则=类型模式，见「裸名歧义」）
  | <Type> <ident>                 // 类型测试 + 绑定：Point p
  | <Type> ( <Pattern>, ... )      // 位置模式（record 解构）：Point(x, y) / Point(0, y)
  | <Type>? { <field>: <Pat>, ...} // 属性模式：Point { X: 0, Y: y } / { X: 0 }
                                   // 嵌套：Line(Point(x, _), _)
  // ── 组合子 ──
  | <Pat> | <Pat> | ...            // or-模式（仅 switch 臂）：1 | 2 | 3 / Circle | Square
  | <ident> @ <Pat>                // @ 绑定：p @ Point(0, y)（绑整体 + 解构）
  | <const> ..= <const>            // 闭区间范围：1 ..= 5 / 'a' ..= 'z'（含端点）
  | > <const> | >= <const>         // 关系模式：> 0 / <= 100
  | < <const> | <= <const>
```

三个应用位点共用同一套文法：

```z42
// ① switch 语句
switch (shape) {
    case Circle(r) if r > 0:  area = 3.14 * r * r;  break;
    case Rect(w, h):          area = w * h;          break;
    default:                  area = 0;              break;
}

// ② switch 表达式
string s = p switch {
    Point(0, 0)          => "origin",
    Point(x, y) if x > 0 => "right",
    Point(x, y)          => "left"
};

// ③ is 表达式（绑定在 true 分支可见）
if (obj is Point(a, b)) { use(a, b); }
```

绑定用 **Rust 裸标识符**（z42 无 `var`）；守卫用 **`if`**（`pattern if guard`）。

## 裸名歧义：解析期形状 + 绑定期类型表

模式位置的一个裸标识符可能是「类型测试」「新绑定」或「常量」。z42 分两级唯一消解（同 Rust / C#）：

1. **解析期**按名字形状分流（不查符号表）：字面量→常量；`_`→通配；**点分名**（`A.B`）→常量；
   名字后跟 `(`→位置、`{`→属性、后跟另一 ident→类型+绑定；**单个裸名**→留待绑定期。
2. **绑定期**对单裸名查类型表：**命中类型名 → 类型模式**（`IsInstance`，不绑定）；**否则 → 新绑定**。

**关键**：常量这条路只留给字面量 / 点分名——裸单名**永不作常量**，歧义收窄成「类型 vs 绑定」二选一。
所以常量匹配必须写限定名（`Color.Red`）或字面量。

## record 位置解构

`Point(a, b)` 中位置 ↔ 字段的映射由 **record 主构造器声明序内建提供**（`Z42ClassType.OwnFieldNames`）：
第 i 个子模式匹配第 i 个声明字段。约束：类型必须是 **record**；子模式数必须等于字段数。用户不写任何
解构方法。

```z42
[Record] class Point(int X, int Y);
// Point(a, b) → a ← X, b ← Y（声明序）
// Point(0, y) → 先测 X==0，再绑 y ← Y
```

> **struct record 位置 / 属性解构**：位置 / 属性模式除 record class 外，
> 亦支持 **struct record**（值类型，`[Record] struct`）——覆盖 switch / is / 解构声明全位点。struct 的字段读**不经**
> auto-property getter，一律走 **blob 字节偏移 + TypeTag**（`StructFieldGetPrim`，`PatternEmitter._emitPatFieldRead`
> 按 `_isBlobStruct(container)` 分派），而非 class 的 `FieldGet`；struct 静态已知类型（值 subject）→ 不发 `IsInstance`。
>
> **嵌套 struct-record 字段**（字段本身是 struct，如 `struct Line(Point A, Point B)`）与 **boxed struct subject**
> （`object` / 接口持装箱 struct，如 `object o = point; o is Point(x, y)`）均已支持：
> - **嵌套 struct 字段**：字段本身是 struct 时，`_emitPatFieldRead` 走 `StructAlloc` + `copyRegion` 复制出一个
>   **值副本子 blob**（`ExprEmitter._copyStructOut`，非别名），供递归子模式解构；叶子基元 / 引用字段仍走单条
>   `StructFieldGetPrim`。
> - **boxed struct subject**：subject 静态非该 struct（object / 接口）时，binder 标 `Boxed`，emit 发
>   `IsInstance`（保类型安全，不匹配落 fail）→ `AsCast` **拆箱**得当前帧 arena `StructRef` 值副本 → 逐字段读
>   （`_emitBoxedStructSeq`）。runtime 侧 `IsInstance` / `AsCast`(`unbox_struct`) / `StructFieldGetPrim` 对
>   BoxedStruct 全就绪，**无新 IR / 无 runtime 改动**。
> - **不可跨 struct 匹配**：subject 是别的 value struct / 基元标量（值 struct 无多态、无装箱）→ 编译诊断 `E0402`。

## 组合子：or / `@` / `..=` / 关系

四个 Rust 组合子建在结构化引擎之上，全部**纯编译期 lowering 到既有 IR**（新增 `Ge`/`Le`/`Gt`/`Lt` 比较），
无格式 bump、无新关键字（只加 `@` / `..=` 两个词法记号）。

```z42
// or-模式：任一 alt 匹配即匹配（仅 switch 臂；is 内 `|` 仍是位或）
switch (n) {
    case 1 | 2 | 3:        r = "low";  break;
    case >= 90:            r = "A";    break;   // 关系模式
    case 10 ..= 20:        r = "teen"; break;   // 闭区间（含端点）
}
string s = shape switch {
    Circle | Square => "closed",                // 多类型 or（无绑定）
    _               => "open"
};

// @ 绑定：绑整体 + 解构
switch (pt) {
    case whole @ Point(0, y):  use(whole, y);  break;   // whole=整点, y=Y
}

// is 支持关系 / 范围（不支持 or / @）
if (v is > 0) { ... }
if (v is 1 ..= 100) { ... }
```

| 组合子 | 语法 | 语义 | 位点 |
|--------|------|------|------|
| or | `P1 \| P2 \| ...` | 任一子模式匹配即匹配 | 仅 switch 臂 |
| `@` 绑定 | `name @ P` | 绑 `name` 到整个 subject **且** 匹配子模式 `P` | 仅 switch 臂 |
| `..=` 范围 | `lo ..= hi` | `subj >= lo && subj <= hi`（含端点）；仅可全序基元 | switch 臂 + `is` |
| 关系 | `> v` / `>= v` / `< v` / `<= v` | `subj <op> v`；仅可全序基元 | switch 臂 + `is` |

### 边界（`..=` / 关系）

- **`..=` / 关系仅可全序基元**（numeric | char）：subject 静态类型非可比较基元 → 诊断。

> **or / `@` 入 `is`**：`is` 表达式支持 or `|` 与 `@` 绑定，与 switch
> 臂对等——`if (p is Circle(r) | Square(r))`（or 带绑定，`r` 真分支可见）、`if (p is c @ Circle(_))`。
> 在 `is` 里放开 or / `@` 没有风险：① `x is A | B` 若解析成 `(x is A) | B` = `bool | int`，而 z42 `|`
> 只对整数 → 恒类型错、无合法程序回归 → 放开零风险；② `@` 用「`is` 后 `Identifier @`」一 token 前瞻消解
> （类型名后永不合法跟 `@`）。binder / emitter 零改（`Bind` / `EmitMatch` 位点无关），纯 parser 层放开。

## or-模式带绑定

or 各 alt 可以引入绑定（`case Circle(r) | Square(r):`）——不同 alt 把同名变量绑到**不同寄存器**，
到 arm body 需合流。这让 Rust 最自然的**「多变体、同处理」**成立：

```z42
int sizeOf(Shape s) {
    return s switch {
        Circle(r) | Square(r) => r,           // r 来自任一变体（同名同类型）
        Pair(a, b) | Duo(a, b) => a + b,      // 多绑定
        Circle(r) | Square(r) if r > 10 => 99,// 带守卫
        Box(Circle(r) | Square(r)) => r,      // 嵌套 or（or 作子模式）
        _ => -1
    };
}
```

**一致性约束**：各 alt 必须绑定**完全相同的变量集**（同名），且同名变量**类型完全相同**（不做 LUB / 公共
基类推断）。不一致 → 诊断：

| 情形 | 诊断 |
|------|------|
| `Circle(r) \| Square(x)` | 名字集不同 → `must bind the same set of variables` |
| `Circle(r) \| Triangle`  | `Triangle` 无绑定 → `'r' is not bound by every alternative` |
| `Circle(r) \| Wide(r)`（int vs double） | 同名不同类型 → `inconsistent type across alternatives` |

**合流机制（phi-free）**：z42 IR 无 phi 节点，绑定通常是零成本别名（指向既有寄存器）。or 各 alt 产出
不同寄存器 → 别名失效。这里用**稳定寄存器 + `Copy`**：为每个统一绑定预分配一个稳定寄存器，各 alt 匹配成功后把
该 alt 绑的变量 `Copy` 进稳定寄存器再跳 matchL；matchL 处所有绑定 = 稳定寄存器（单一一致）。**递归可组合**：
嵌套 or 先合流成自己的稳定寄存器，外层读到单一寄存器再 Copy——无需特判嵌套深度。**无绑定 or**
走逐字未改的旧 lowering（byte-identical）。

### or 与常量吞 `|` 的解析处理

模式内常量子表达式在**绑定力 45（> 位或 `|` 的 44）**解析，使 `case 1 | 2` 的 `_parseExpr` 停在 `|` 处、
把 `|` 交回模式层作 or-链——否则常量解析会把 `1 | 2` 贪吃成位或表达式 `1|2`。字面量 / 一元负号 / 点分名
（`.` 为 postfix 不受绑定力限）仍完整解析。

## 实现原理

模式横跨编译器三层，每层一族模式节点，用一条递归下降 lowering 收口到既有 IR。

```mermaid
flowchart LR
    S["源码<br/>case Point(0, y) if y>0:"] --> P["PatternParser<br/>→ Pattern AST"]
    P --> B["PatternBinder<br/>→ BoundPattern<br/>(类型解析·歧义消解·<br/>record/arity 校验·<br/>绑定注册 TypeEnv)"]
    B --> E["PatternEmitter<br/>→ 既有 IR<br/>(IsInstance/Eq/<br/>FieldGet/BrCond)"]
```

| 层 | 文件（NEW） | 职责 |
|----|------------|------|
| AST | `z42c.syntax/Pattern.z42` + `PatternParser.z42` | 模式节点族 + 名字形状分流解析 |
| Bound | `z42c.semantics/BoundPattern.z42` + `PatternBinder.z42` | 绑定后模式树（携 resolved 类型/字段索引/绑定名）+ 类型解析·歧义消解·校验·绑定注册 |
| Emit | `z42c.emission/PatternEmitter.z42` | 递归 test+bind lowering，短路 `BrCond` |

**lowering（`PatternEmitter.EmitMatch(subj, pat, matchL, failL)`）** 递归下降，匹配成功（绑定完成）跳
`matchL`、失败跳 `failL`：

| 模式 | test | bind |
|------|------|------|
| 通配 / 裸绑定 | 恒真 | 裸绑定：`name ← subj` |
| 常量 | `Eq(subj, value)` | — |
| 类型 `T` / `T x` | `IsInstance(subj, T)` | `T x`：命中后 `x ← as_cast(subj, T)` |
| 位置 `T(p_i)` | `IsInstance(subj, T)` ∧ 逐字段 | `field_get subj.f_i` → 递归子模式 |
| 属性 `T{F:p}` | `IsInstance(subj, T)`（T 可省）∧ 按名 | `field_get subj.F` → 递归子模式 |
| or `P1\|P2` | 依次试 alt：前 n-1 失败落下一 alt，末 alt 失败落 `failL` | 无绑定：子模式无绑定；**带绑定**：预分配稳定寄存器，各 alt 成功后 `Copy` 进稳定寄存器再跳 `matchL`（phi-free 合流，递归可组合） |
| `@` | 恒真 + 匹配子模式 | `name ← subj`（别名，同裸绑定） |
| `..=` | `Ge(subj, lo)` 短路 → `Le(subj, hi)` | — |
| 关系 | `Gt/Ge/Lt/Le(subj, v)` | — |

三位点的**外壳**编排 match→guard→body/result：`switch` 是 case 链（失败落下一 case），`is` 收口成
布尔结果寄存器（绑定在 match 路径写入，true 分支支配其使用）。

### 两条实现铁律

- **常量模式 byte-identical**：常量模式 lowering 严格复刻旧 `switch` 的 `Eq(subj, value)` + `BrCond` 链
  （指令序 + 寄存器分配顺序一字不差）。z42c 自身源码在自举**不动点**（gen1 == gen2）中，其常量比较
  发码必须与旧编译器逐字节相同——否则自举断链。老 `x is T` / `x is T v` 同理走完全未改动的 `IsExpr`
  路径。
- **位置/属性字段直读**：字段读用 **`field_get subj.<name>` 直接从 subject 寄存器读**，**绝不**
  `as_cast(subj)→field_get`——后者被 JIT 误编（record 值语义合成曾踩此坑）。类型模式的绑定 `as_cast`
  仅存入局部、不接 `field_get`，安全。

### 无格式变更

纯编译期 lowering 到既有 IR（`IsInstance` / `Eq` / `FieldGet` / `BrCond` / `ConstBool`），**无 zbc/zpkg
格式 bump、无新 runtime、无新关键字**（扩 `switch`；`is` 已有；守卫复用 `if`）。新语法只在测试文件出现，
上一 nightly 的 z42c 仍能编当前源（满足两-nightly 纪律）。

## 解构声明 `Point(x, y) = p`

模式匹配的**第四个应用位点**：把一个 record 直接按位置解构到**新声明的局部变量**，无需 `switch`/`is`
外壳。是 Rust `let Point{x,y} = p;` / C# `var (x,y) = p;` 的对应物——积类型数据消费的最简形态。绑定在
后续语句可见（同普通局部声明的作用域）。

```z42
[Record] class Point(int X, int Y);
[Record] class Line(Point A, Point B);

Point p = new Point(3, 4);
Point(x, y) = p;                             // x ← 3, y ← 4；x/y 在后续语句可见
int s = x + y;                               // 7

Point(_, b) = p;                             // 通配丢弃 X，只绑 b ← Y
Line(Point(ax, ay), Point(bx, by)) = seg;    // 嵌套解构
```

**不可失败（irrefutable）约束**：解构声明**没有失败分支**，故编译期强制模式不可失败——

1. **结构**：子模式**只允许** 通配 `_` / 裸绑定 `x` / 嵌套位置模式；**禁止** 常量 `0` / or `|` / 范围 `..=`
   / 关系 `>0` / 类型测试 `T x`（这些都可能匹配失败）。违反 → 编译错误。
2. **类型精确匹配**：每个位置模式的类型须与被解构值的静态类型**精确一致**（顶层=`= e` 右侧静态类型，
   嵌套=父 record 的字段类型）——保证 `IsInstance` 恒真、无需运行期类型测试。

对齐 Rust `let`（只收 irrefutable 模式；可失败要 `let-else`）。lowering **无 IsInstance、无失败分支**：
只逐字段 `field_get` 直读 + 绑定，递归下降嵌套位置（`PatternEmitter.EmitIrrefutable`）。解析用一条 lookahead
判别 `T ( ... ) =`（`StmtParser._isDeconstructDeclStart`）与函数调用语句（后随 `;`）区分。

### 属性形态解构声明 `{ X: x } = p`

解构声明除位置形态外，支持**属性形态**——按字段名解构，可省类型、可只列部分字段：

```z42
{ X: x, Y: y } = p;          // 省类型：类型 = p 的静态类型
{ X: x } = p;                // 部分字段：只绑 x ← X（属性形态天然允许省字段）
Point { X: x } = p;          // 带类型标注（须精确 = p 静态类型，恒真无失败分支）
Line { A: Point(a, _) } = l; // 嵌套位置子模式；亦支持 { A: { X: nx } } 嵌套属性
```

同位置形态受 **irrefutable 约束**（字段子模式仅通配 / 裸绑定 / 嵌套；带类型须精确匹配）。解析用
lookahead 判别 `{ ... } =` 与 `T { ... } =`（`StmtParser._isDeconstructDeclStart`，配平 `}` 后见 `=`——
块语句后不跟 `=`，无歧义）；lowering 复用 `PatternEmitter.EmitIrrefutable` 的属性分支（逐列字段直读 + 递归）。

### 泛型 record 解构（`Box<T>` / `Pair<A, B>`）

位置与属性模式支持**泛型 record**——`Box<int>(v)`、`Pair<int, string>(f, s)`、`Box<int> { Value: v }`。

```z42
[Record] class Box<T>(T Value);
[Record] class Pair<A, B>(A First, B Second);

Box<int> b = new Box<int>(42);
switch (b) {
    case Box<int>(v):  ...    // v : int（字段类型 T 替换成实参 int）
}
Box<int>(dv) = b;              // 解构声明亦支持
if (b is Box<int>(w)) { ... }  // is 结构化模式亦支持
Pair<int, Box<int>>(o, Box<int>(iw)) = ...;  // 嵌套泛型字段
```

**机制（运行时擦除 + 编译期替换）**：`Box<int>` 解析成 `Z42InstantiatedType`（`Def = Box`，`TypeArgs = [int]`）。
binder 解开 `.Def` 走 `IsRecord` / arity 校验，字段类型（声明为 `T`）经 `MemberResolver._substGeneric` 把类
形参替换成实参（`T → int`）再递归绑定子模式——与字段访问 `b.Value` 的泛型替换同一设施。emit 侧的
`IsInstance` 测的是**构造类型** `Box<int>`（`Box<string>` 的实例不匹配），与泛型 `is` 表达式（`x is Box<int> b`）
同口径（见 [conversions](conversions.md)）；字段读按名 `FieldGet`。

> **泛型 struct record 解构** defer（诊断 `E0402`）——struct 值语义需按实例化单态化 blob 布局
> （`Box<int>` vs `Box<string>` 布局不同），首版限泛型 **class** record。

## switch 穷尽性诊断（bool / enum / 封闭类层次）

`switch`（语句 + 表达式）对**封闭域**（值集有限的类型）未覆盖全部情形且无兜底臂时报 **warning
`W0700`**（默认开启，不阻断编译）。对齐 Rust `match` 的穷尽性检查——把「漏一个 enum 成员 / 漏一个子类」
从运行期隐患提前到编译期提示。

```z42
enum Color { Red, Green, Blue }
string name = c switch {
    Color.Red   => "r",
    Color.Green => "g"
    // ⚠️ W0700: switch on enum Color is not exhaustive: missing Color.Blue
};
```

**可行域（bool / enum / 封闭类层次）**：

| 域 | 判定 |
|----|------|
| **bool** | case 覆盖 `true` ∧ `false`，或有兜底臂 → 穷尽 |
| **enum** | 常量臂的整数值集 ⊇ 全成员整数值集，或有兜底 → 穷尽（enum 成员名在绑定期降级为整数字面量，故**按整数值**比对；别名成员同值天然合并） |
| **封闭类层次** | subject 静态类型是**非 public 类**（`internal`/`private`/`protected`）且有子类时，类型模式须覆盖其全部**具体（非 abstract）子类**，或有兜底 → 穷尽 |

**无条件兜底** = 任一臂无 pattern（`default`），或 pattern 恒匹配（通配 `_` / 裸绑定）且**无守卫**。
带守卫的臂不计入无条件覆盖（守卫可能为假）。`or`-模式 `Red | Green | Blue` 递归展开各 alt 计入覆盖。

### union 分支的穷尽检查

union 的 `switch` 表达式和语句需要覆盖所有分支及其载荷值，遗漏时报告 `E0510`。
`ReadResult.End` 匹配无载荷的分支，`ReadResult.Bytes(n)` 按位置绑定载荷。
带守卫的臂只在守卫成立时匹配，穷尽检查由无守卫的臂提供覆盖。
对 `bool` 和嵌套 union 载荷，多个臂可组合覆盖全部值。其它载荷可用绑定或通配覆盖。

单包内可以构造、复制、按值传参、返回和匹配具体 union。载荷可以包含标量、字符串、对象引用、数组引用，以及由这些值组成的结构体和嵌套 union。
构造与匹配绑定复制载荷值。复制引用时，两个值持有同一个对象的引用。匹配可以继续检查聚合字段和内层分支。
具体 union 可用作数组元素，也可用作同包非泛型类和结构体的 `private` 或 `internal` 实例字段及静态字段。数组和字段的默认值选择首分支并使用默认载荷，读取取得独立的 union 值。静态字段遵循同类其他字段的初始化顺序。分支含引用时，复制保留对同一对象的引用。相同类型的数组可以用 `Array.CopyRange` 批量复制。

union 按其大小和对齐直接存入结构体，复制结构体会同时复制它的 union 字段。含引用载荷时，GC 跟踪当前分支中的引用。

同包非泛型类和结构体的 `private` 或 `internal` 字段也可以使用 `U[]`。这两类成员类型同样适用于自动属性，例如 `internal Result Current { get; set; }`。只读自动属性可在所属类型的构造器中赋值。`U[]` 成员默认值为 `null`，赋值及复制所属结构体时会共享数组。

同一包内，闭合泛型 union 也支持构造、默认值、复制、按值传参与返回、匹配以及数组元素。不同实参产生独立的类型和布局。匹配时从被匹配值取得类型实参。

```z42
union Result<T, E> { Missing, Ok(T), Error(E) }

Result<int, string> result = Result<int, string>.Ok(42);
int value = result switch {
    Result.Missing => 0,
    Result.Ok(n) => n,
    Result.Error(_) => -1,
};
```

同包类和结构体的 `private`、`internal` 字段及自动属性可使用在声明处就已确定的 union 或其数组，例如 `Slot<T>` 中的 `Result<int, string>`。实例与静态成员都支持这种声明。`Slot<int>` 和 `Slot<string>` 各有自己的静态槽及初始化器，宿主内部可直接使用自己的静态成员。通过其他泛型类型访问静态 union 时，需要确定宿主的具体实参。

同包内部泛型类和结构体也可在实例或静态字段及自动属性中使用 `Result<T, string>` 和 `Result<T, string>[]`。在 `Slot<int>` 这样的闭合宿主上，成员的类型与布局按宿主实参确定。

```z42
class Slot<T> {
    internal static Result<T, string> Last { get; set; }
    internal Result<T, string>[] History;
}

Slot<int>.Last = Result<int, string>.Ok(42);
var slot = new Slot<int>();
slot.History = new Result<int, string>[2];
```

每个闭合宿主的静态联合值独立初始化。省略初始化器时，默认联合值选择首分支。依赖型参的数组成员默认值为 `null`，赋值及复制所属结构体时共享数组。

同包内部的非分部泛型类和结构体可以在普通成员体、构造器和字段或自动属性初始化器中，读写依赖宿主型参的联合值。构造闭合宿主时，联合字段和局部值使用该宿主实参对应的布局。

```z42
class Remembered<T> {
    internal Result<T, string> Current { get; private set; } = Result<T, string>.Missing;

    internal void Save(T value) { Current = Result<T, string>.Ok(value); }
    internal bool HasValue() { return Current is Result.Ok(_); }
}

var saved = new Remembered<int>();
saved.Save(42);
bool present = saved.HasValue();
```

普通实例方法、静态方法与构造器的按值参数，以及方法的返回值，也可使用依赖宿主型参的联合及其一维数组。闭合宿主上的同包调用按该宿主的实参匹配这些成员。联合值按值复制，联合数组共享引用。

同包的 `internal` 或 `private` 泛型自由函数可以在局部值、按值参数及返回值中使用依赖函数型参的联合。直接调用可显式传入类型实参，也可由实参推断。联合参数按值复制，联合数组的参数和返回值共享数组。编译器按具体类型实参为每份函数体确定联合布局。

```z42
internal bool HasValue<T>(T input) {
    var value = Result<T, string>.Ok(input);
    return value is Result.Ok(_);
}

bool found = HasValue<int>(42);
```

同包顶层的非分部、非泛型类和结构体中，`internal` 或 `private` 静态泛型方法也可在直接调用时使用依赖方法型参的联合局部值和数组。

上述泛型自由函数和支持联合值的泛型宿主成员体可以创建、遍历和按下标读写依赖型参的联合数组。每个元素采用具体联合的布局，读取元素得到独立的值。

泛型宿主中依赖型参的普通成员签名、泛型实例方法以及泛型宿主中依赖方法自身型参的成员体仍需接通布局支持。闭包捕获联合值需要装箱支持。布局依赖尚未闭合的型参时，开放调用或直接委托引用报告 `E0501`。

泛型容器中的 union 值、包含 union 的公开或跨包签名，以及将内嵌含引用 union 的结构体用于公开声明，仍报告 `E0501`。union 的反射和 union 数组的 `GetValue`、`SetValue` 需要装箱支持。

### 运行期：switch **表达式**落空抛 `SwitchExpressionException`

`W0700` 只覆盖**封闭域**——subject 是 `int` / `string` / `char` 这类**开放域**时编译期不可能
穷尽，一条诊断都没有。所以语义的兜底在运行期：

**`switch` 表达式求值时若无任何臂被采纳**（没有模式匹配，或匹配了但守卫为假），抛
`Std.SwitchExpressionException`。消息含 subject 的字符串化值（enum 打成员名）；抛出位置在
**栈回溯**里，不在消息里。

```z42
int n = 5;
int a = n switch { 1 => 10, 2 => 20 };   // 编译期无诊断（int 是开放域）
                                         // 运行期：SwitchExpressionException
                                         //   "switch expression did not match any arm; value: 5"
```

`switch` **语句**不受此约束：语句不产值，无匹配 `case` 就什么都不做，**不抛**（C# 同）。

> ⚡ **性能注意**：落空块是一条 `Throw` 终结符，而
> **含 `Throw` 的函数不可内联、且被判为非纯**（内联白名单只有 `Ret`/`Br`/`BrCond`；非纯则丢
> LICM / PureCall 提升）。⇒ **热路径上的 switch 表达式加一条 `_ =>` 兜底臂**，既表达了意图
> 也让这个函数重新可内联。有兜底臂时落空块不可达、一条指令都不发。

### 封闭类层次：为何用 `internal` 而非新的 `sealed hierarchy` 机制

穷尽性要**健全**，前提是子类集封闭：否则下游包给基类新增子类时，本包判「穷尽」的 switch 在运行期漏网。
z42 **不引入新的 `[Closed]`/`permits` 机制**——直接复用既有 `internal` 可见性：

> **非 public 基类（`internal`/`private`/`protected`）天然封闭在包内。** 别的包连它的名字都引用不了
> （`AccessChecker.CheckTypeRef` 对跨包 internal 引用报 E0404）→ 跨包既**无法继承**（派生要命名基类）也
> **无法 switch** 它 ⟹ 基类 + 全部子类 + 全部 switch **必同处一个包**，编译该包时全部可见 ⟹ 本包可见子类
> 集 = 完整子类集，穷尽判定**健全**（「兄弟包偷偷加子类」的漏网场景物理上不可能）。

**顶层类默认 `internal`** → 类层次默认即封闭、默认受检；显式标 `public` 即退出为开放世界、不检查
（下游可扩展）。对齐 Kotlin `sealed`（同 module/package 即封闭）。

```z42
abstract class Shape { }              // 顶层默认 internal → 封闭
[Record] class Circle(int R) : Shape;
[Record] class Square(int S) : Shape;
[Record] class Triangle(int B, int H) : Shape;

int area = s switch {
    Circle(r)    => 3 * r * r,
    Square(side) => side * side
    // ⚠️ W0700: switch on closed type Shape is not exhaustive: missing Triangle
};
```

覆盖判定：具体类 `C` 被覆盖 = 某类型模式命中 `C` 本身，**或**命中它的某个祖先（`case Shape s:` /
`case AbstractMid:` 经 `IsSubclassOf` 吞整棵子树）。`abstract` 基类/中间层**不入**必须覆盖集（值的运行期
类型恒为具体叶子）——靠 `Z42ClassType.IsAbstract`（`StubCollector` 从 `abstract` 修饰符回填）排除。

> **设计事实**：
> - **不走 analyzer 框架**：analyzer 跑在 AST(syntax) 层，拿不到 subject 的已解析类型与子类索引；
>   穷尽性判定落在 **binder 语义阶段**（`ExhaustChecker._report` / `_reportClosedHierarchy`，经
>   `DiagnosticBag.Warning` 上报）。子类集由遍历 `SymbolTable.Classes` + `IsSubclassOf` 现算（无需持久化）。
> - **健全但非全能**：只覆盖**包内**封闭层次。做不了「**公开**的封闭 sum type」（public 基类导出给下游
>   做穷尽匹配，如 Rust `pub enum`）——那需要把封闭标记持久化进 zpkg + 跨包强制，留作将来独立 `[Closed]`
>   follow-up（与本机制正交、可叠加：给 public 轴加标记，internal 类型的检测不变）。
> - **无格式 bump**：`IsAbstract` 是 semantics 内存标志；封闭性纯用既有 `Visibility`（已持久化、已跨包
>   强制）+ 本包 `IsSubclassOf`，不新增任何持久化位。

## `with` 表达式（record 非破坏式更新）

`p with { Y = 99 }` 产出一个**新 record**——除指定字段外逐字段拷贝原值（Rust `Point { y: 99, ..p }` /
C# `p with { Y = 99 }` 对应物）。record 是不可变积类型，`with` 是「基于旧值造新值」的头号人体工学特性。

```z42
[Record] class Point(int X, int Y);
Point p = new Point(1, 2);
Point q = p with { Y = 99 };        // q = Point(1, 99)，p 不变
Point u = p with { X = 8 } with { Y = 9 };   // 链式
```

**脱糖（读原字段作 ctor 实参 + 替换覆盖项）**：`p with { Y = 99 }` → `$t = p; new Point($t.X, 99)`——
按主构造器声明序逐字段，覆盖项用 `with` 里的值、其余读原对象字段，收口进既有 `BoundSeqExpr`（`ConstructTyper._bindWith`）。

> **为何读字段作 ctor 实参、而非「new 默认 + 逐字段 set」**：record 主构造器字段常为 readonly/init-only，
> `new` 后赋值会撞可赋值性校验（E0415）。走 ctor 实参既避开只读问题、又天然产出不可变新值。target 先绑
> 临时 `$t` 求值一次（非破坏式更新不重复求值 target 副作用）。

适用 **record class**（`IsRecord && !IsStruct`）；覆盖字段须是该 record 的主构造器字段。非 record → 诊断；
未知字段 → 诊断。struct record `with`、`..base` 结构更新为后续特性。`with` 是后缀表达式（绑定力 85，同
`switch` 后缀），新增关键字**零格式 bump**（token 末尾追加不入 zbc）。

## Deferred（后续独立特性）

- 泛型 **struct** record 位置解构（需单态化 blob 布局；泛型 class record 已支持，见上「泛型 record 解构」）
- `with` 的 struct record / `..base` 结构更新；`init`-only 访问器
- **公开（public）封闭 sum type** 的穷尽性（需把封闭标记持久化进 zpkg + 跨包强制，独立 `[Closed]`
  follow-up；包内封闭层次已支持，见「封闭类层次」）
- 接口层次 / 泛型基类的穷尽性（v1 只做非泛型 class 基类）
