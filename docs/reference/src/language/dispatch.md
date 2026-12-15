# 方法调用与分派

[重载决议](overload-resolution.md)根据调用处可见的签名和实参静态类型选择方法。若选中虚方法，再由接收者的实际类型决定执行哪个重写。

```z42
using Std.IO;

class Base {
    public virtual string Name() { return "base"; }
}
class Child : Base {
    public override string Name() { return "child"; }
}
string Pick(Base b) { return "Base"; }
string Pick(Child c) { return "Child"; }

void Main() {
    Base x = new Child();
    Console.WriteLine(Pick(x));
    Console.WriteLine(x.Name());
    Console.WriteLine(Pick((Child)x));
}
```

| 调用 | 输出 | 决定因素 |
|---|---|---|
| `Pick(x)` | `Base` | 变量 `x` 的声明类型是 `Base` |
| `x.Name()` | `child` | `Name` 是虚方法，实际对象为 `Child` |
| `Pick((Child)x)` | `Child` | 转换后的表达式具有 `Child` 类型 |

## 判定调用形式

- 自由函数与普通静态方法没有 `this`。实例方法通常写成 `obj.M(arg)`，也有[显式传入接收者的形式](functions.md#实例方法的静态形式接收者作第一个实参)。
- 普通非虚实例方法按选中的声明调用。`virtual` 和 `abstract` 成员可由派生类 `override`，详见[继承与多态](inheritance.md)。
- 经接口调用时，先选接口签名，再调用实现这一签名的成员。经受约束的类型参数访问接口成员，见[泛型约束](generic-constraints.md)。
- 运算符有独立的候选查找规则。尤其要区分静态二元 `+` 与实例 `+=`，见[运算符重载](operator-overloading.md)。
