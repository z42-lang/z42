# 初始化顺序与默认值

先确定初始化作用于包、类型还是对象。它们的触发条件不同，不能把所有初始化代码按文件顺序排成一列。

| 范围 | 触发时机 | 执行内容 |
|---|---|---|
| [包](module-initializers.md) | 包加载后，执行包内代码前 | `[ModuleInit]` 方法一次。跨包顺序取决于实际加载顺序 |
| [类型](static-constructors.md) | 有静态构造器时，首次读写静态字段、调用静态方法或创建实例时 | 先执行静态字段初始化器，再执行静态构造器体 |
| 只有静态字段初始化器的类 | 程序启动时 | 执行静态字段初始化器 |
| [实例](constructors.md#执行顺序) | 每次创建对象 | 实例初始化器、构造器链、构造器体 |
| [对象初始化器](object-initializers.md) | 构造器返回后 | 按书写顺序给指定成员赋值 |

## 字段的初始值

未显式初始化的整数字段为 `0`，浮点字段为 `0.0`，布尔字段为 `false`，字符字段为 `'\0'`，引用字段为 `null`。结构体字段按其成员递归取零值。局部变量使用前仍须确定已赋值。另见[默认值](operators.md)和[泛型静态字段](generic-types.md#静态字段)。

## 观察构造器链

```z42
using Std.IO;

class Trace {
    public static int Mark(int n) {
        Console.WriteLine(n);
        return n;
    }
}
class Parent {
    public Parent() { Trace.Mark(4); }
}
class Child : Parent {
    public int Value = Trace.Mark(3);
    public Child(int n) : base() { Trace.Mark(5); }
    public Child() : this(0) { Trace.Mark(6); }
}
void Main() {
    Child first = new Child();
    Child second = new Child();
}
```

两次构造各输出一轮 `3`、`4`、`5`、`6`。无参构造器委托给带参构造器，实例字段只初始化一次（3）。随后执行基类构造器（4），再完成带参构造器（5），最后回到无参构造器（6）。

## 已知限制

以下组合在类型初始化时可能抛出 `TypeInitializationException`。示例中静态构造器和无参实例构造器并存，无参实例构造器又通过 `this(0)` 委托。

```z42
class Sample {
    public int Value = 3;
    static Sample() {}
    public Sample(int n) {}
    public Sample() : this(0) {}
}
void Main() { Sample s = new Sample(); }
```

若遇到此问题，可以移除无参委托构造器，在调用处直接写 `new Sample(0)`。静态构造器抛出异常后的行为见[静态构造函数](static-constructors.md)。
