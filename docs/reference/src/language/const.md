# const 编译期常量

`const` 声明一个**编译期常量**：值在编译期即已确定，**没有存储**，每处引用都被编译器直接
替换为对应字面量。它既是意图声明，也是给优化器的最强"燃料"——替换出的字面量喂给
常量折叠，并驱动常量条件的死分支消除。

与 [`readonly`](readonly-fields.md) 的区别：`readonly` 是**运行期**不可变（每实例有存储、
构造时赋一次）；`const` 是**编译期**常量（无存储、无实例、值内联到使用点）。

## 语法

const 可用于**静态常量字段**（类成员，隐式 static、无存储）与**局部常量**（方法体内）：

```z42
class Config {
    const int Max = 100;
    const int Doubled = Max * 2;         // ✓ 引用同类已定义 const
    const string Tag = "cfg-" + "v1";    // ✓ 编译期字符串拼接
    const bool Debug = false;
}

void Main() {
    const int n = 8;
    const int m = n * 4;                 // ✓ 引用已定义局部 const
    int y = m + Config.Max;              // 132（全部替换为字面量后折叠）
}
```

## 初始化器：编译期常量表达式

const 的初始化器必须是**编译期常量表达式**——由以下构成：

- 字面量：整数 / 浮点 / `bool` / `char` / `string` / `null`；
- 数值与枚举显式类型转换、一元 `- + ! ~`、二元算术 / 比较 / 逻辑 / 位运算、字符串 `+` 拼接；
- 字符串常量的 `.Length`（Unicode 标量数）与 `.ByteLength`（UTF-8 字节数）；
- 枚举成员引用（如 `Color.Red` / `Ns.Color.Red`）；
- 对同模块、跨类或跨包可见 `const` 字段（裸名 / `Class.FIELD` / `Ns.Class.FIELD`）及作用域内局部 `const` 的引用（不允许循环依赖，局部 `const` 按声明序求值）。

## 强制规则（编译期诊断）

| 情形 | 诊断 |
|------|------|
| const 声明缺初始化器（`const int X;`） | `E0416` |
| 初始化器不是编译期常量（如含函数调用） | `E0417` |
| 对 const 赋值（`Config.Max = 5;` / `n = 3;`） | `E0418` |
| 初始化器引用了非 const / 未定义或循环依赖的符号 | `E0419` |

```z42
class C {
    const int X;              // ✗ E0416：缺初始化器
    const int Y = f();        // ✗ E0417：非编译期常量
    void set() { C.X = 5; }   // ✗ E0418：不可对 const 赋值
}
void g() {
    int z = 3;
    const int W = z;          // ✗ E0419：z 不是 const
}
```

## 语义、跨包导出与优化

- **无存储**：const 字段不进对象布局、不产生静态字段槽、不发静态初始化；const 局部不占运行期变量
  （其存储若被发射，也因引用全替换成字面量而由 DCE 清理）。
- **跨包内联与契约**：`public`、`protected` 与 `internal` 类级 `const` 字段随包元数据导出编译期标量或字符串值。消费包在表达式、`const` 初始化器、默认参数值、特性实参及 `switch` / `is` 常量模式中引用导入 `const` 时直接内联字面量，并对写入统一报告 `E0418`。由于值在编译期烘入消费方字节码，提供方修改 `const` 值后须重新编译消费方才会观察到新值。
- **字面量替换**：`Config.Max` / 局部 `n` 的每处引用在 codegen 阶段直接发射
  `const.i64 100` / `const.bool …` 等，而非 `static_get` / 局部加载。
- **喂常量折叠**：替换出的字面量参与常量折叠——`const int N = 3; i < N` 中 `N` 变字面量 `3`，
  比较随之折叠；`"hello".ByteLength` 折成 `5`；`Config.Max * 5` 折成 `500`。
- **死分支消除**：`const bool Debug = false; if (Debug) { … }` 的条件变常量 `false`，
  死分支消除会把条件跳转折成无条件跳转并移除不可达分支。

## 不支持

- **const 数组与 const 对象实例**：`const` 仅支持基元标量、枚举值、`string` 与 `null`；不可变聚合表应使用 `static readonly`。

## 关联文档

- 对比：[readonly 字段](readonly-fields.md)（运行期不可变）
