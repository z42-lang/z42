# 静态成员与实例成员

实例字段由各对象分别保存。静态字段由类型保存，同一类型的对象共享。对于[泛型类](generic-types.md#静态字段)，每个闭合类型分别保存静态字段。

| 要访问的成员 | 类外 | 类内 |
|---|---|---|
| 实例字段、属性 | `obj.Value` | 实例方法中用 `this.Value` 或 `Value` |
| 静态字段、属性、常量 | `Counter.Total` | `Counter.Total` 或 `Total` |
| 实例方法 | `obj.Peek()` | 实例方法中用 `this.Peek()` 或 `Peek()` |
| 静态方法 | `Counter.Reset()` | `Counter.Reset()` 或 `Reset()` |

类外访问还需满足[访问权限](access-control.md)。方法声明与特殊调用形式见[函数与方法](functions.md#方法声明与接收者)。

```z42
class Counter {
    public static int count = 0;
    const int Step = 2;
    public static int Total { get; set; }

    public Counter() { count += Step; }            // 裸名：≡ Counter.count / Counter.Step
    public int Peek() { return count; }            // 实例方法里同样可用
    public static void Reset() { count = 0; Total = 0; }
}

Counter.count = 5;       // 限定名（类外，或类内想写明时）
Counter.Total += 1;      // 限定名复合赋值
```

## 规则

在类的**任何成员体**内（实例 / 静态方法、实例 / 静态 ctor、属性 getter、索引器访问器、实例字段初始化器），
裸名 `x` 按下面顺序解析：

1. 局部变量 / 形参（含 lambda 形参）——**遮蔽优先**；
2. 在有 `this` 的上下文中，查找本类（含继承来的）**实例**字段 / 属性；
3. 静态字段 / `const` / 静态属性 / 静态方法，依次找：**本类** → 本类的**基类链** → **外层类型**（嵌套类型体内，
   含外层的基类链，逐层往外）⇒ 与「声明类.x」完全等价；
4. 枚举类型名、自由函数名（方法组）；
5. 都不是 ⇒ `E0401 undefined`。

lambda 里的裸名静态成员**不是捕获**：读到的是调用时的当前值。

## 不支持（保持 E0401）

- 经**派生类名**限定访问基类的静态成员 `Derived.baseStatic`——写 `Base.x`（静态成员不是虚的，`Derived.x`
  读到的永远是基类那一份，写成派生类名容易误读成「派生类自己的」）。
- 静态字段初始化器里用裸名引用同类其它静态成员（`static int b = a + 1;`）——写 `C.a`。

静态属性的访问器规则见[属性与索引器](properties-indexers.md)。
