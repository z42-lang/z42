# readonly 字段

`readonly` 修饰符标记一个**构造后不变**的字段。它既是给读者的意图声明，也是给优化器的
**可信契约**——编译器据此把该字段的读（`field_get`）纳入 CSE 消重与循环外提（LICM），详见
优化管线。

## 语法

```z42
class Vec {
    readonly int x;
    readonly int y;
    public Vec(int a, int b) {
        this.x = a;   // ✓ ctor 内经 this 赋值
        this.y = b;
    }
    public int SumSq() {
        return this.x * this.x + this.y * this.y;   // 只读，随处可读
    }
}
```

字段初始化器等价于 ctor 内赋值：

```z42
class Config {
    readonly int limit = 256;   // ✓ 初始化器（注入合成/显式 ctor）
}
```

## 不变性规则（类型检查强制）

readonly 字段**只能**在以下两处赋值，其余任何位置赋值报 **`E0415`**：

1. **声明类的实例构造函数体内**，且经 `this.<field> = ...`；
2. **字段初始化器**（`readonly T f = ...;`，由编译器注入 ctor）。

```z42
class C {
    readonly int x;
    public C(int a) { this.x = a; }        // ✓
    public void set(int a) { this.x = a; } // ✗ E0415：ctor 外赋值
    public void bare(int a) { x = a; }     // ✗ E0415：裸写（隐式 this）也算
}
class D {
    readonly int x;
    public D(D other) { other.x = 1; }     // ✗ E0415：只允许 this.<field>，不允许别的对象
}
```

## 语义与优化

- readonly 是**引用不可变的字段槽**：字段本身构造后不再被赋值。它不深度冻结所指对象
  （若字段是引用类型，被指对象的内部仍可变——与 C# `readonly` 一致）。
- **跨包契约保持**：实例与 `static readonly` 字段随包元数据导出只读标记，消费包在构造器外写入导入的 `readonly` 字段同样触发 `E0415`，并享受与同模块一致的只读加载优化。
- **优化收益**：方法反复读取同模块或导入类型的 `readonly` 实例字段时，
  - **块内 CSE**：同一稳定接收者上的 `obj.x + obj.x` 只读一次；
  - **LICM**：当循环不变接收者已证明非空（如实例方法中的 `this`、支配 pre-header 的新建或已解引用对象）或读取位于循环头首个出口分支前的必执行纯前缀中（不改变零次迭代的空引用异常时机）时，`obj.x` 外提到 pre-header，每次进入循环只读一次。

## 不支持

- `readonly struct` 类型级只读契约与只读引用形参属于独立特性。
