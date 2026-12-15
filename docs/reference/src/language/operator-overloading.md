# 运算符重载

**一元、二元和转换运算符写成 `public static` 方法。直接重载 `+=`、`-=` 时，写成 `class` 的 `public` 实例方法。**
区分这两种写法的关键是左操作数从哪里传入。静态方法显式接收所有操作数，实例方法通过 `this` 访问左侧对象。

| 表达式 | 声明示例 | 显式参数 |
|---|---|---|
| `-v` | `public static Vec operator -(Vec v)` | 操作数 |
| `a - b` | `public static Vec operator -(Vec a, Vec b)` | 左、右操作数 |
| `a += n` | `public int operator +=(int n)` | 右操作数 |
| `a -= n` | `public void operator -=(int n)` | 右操作数 |
| `int n = c;` | `public static implicit operator int(Celsius c)` | 源值 |
| `(Celsius)n` | `public static explicit operator Celsius(int n)` | 源值 |

重载保留[运算符的优先级与结合性](operators.md#优先级与结合性)。转换声明把目标类型写在 `operator` 之后，查找与适用场景见[类型转换](conversions.md#用户自定义转换user-defined-conversions)。

## 一元与二元重载

`class` 和 `struct` 都可以声明静态重载。`+`、`-` 按形参个数区分一元和二元，同一个类型可同时提供两种形态。

```z42
struct Vec {
    public int X;
    public Vec(int x) { this.X = x; }
    public static Vec operator -(Vec v) { return new Vec(-v.X); }
    public static Vec operator -(Vec a, Vec b) { return new Vec(a.X - b.X); }
    public static bool operator <(Vec a, Vec b) { return a.X < b.X; }
}
```

- `-v` 在操作数类型上查找。`a - b` 从**左操作数的类型**查找，按两个实参选择[重载](overload-resolution.md)。定义 `Vec + int` 不会自动得到 `int + Vec`。
- 返回类型取自选中的方法。上例中 `-v` 和 `a - b` 返回 `Vec`，`a < b` 返回 `bool`。`==` 和 `!=` 分别查找，建议成对实现。
- 任一侧是 `string` 时，`+` 优先按字符串拼接处理。普通用户类型没有匹配的重载时，按内置运算规则检查。泛型形参上的二元运算见[泛型约束](generic-constraints.md#运算符如何在型参上派发)。

### 符号与方法名

同一个符号可按形参个数对应不同方法。下表分别列出一元、二元和复合赋值的映射。

| 一元符号 | 方法名 |
|---|---|
| `-` | `op_UnaryNegation` |
| `+` | `op_UnaryPlus` |
| `!` | `op_LogicalNot` |
| `~` | `op_OnesComplement` |

| 运算符 | 方法名 | 运算符 | 方法名 |
|---|---|---|---|
| `+` | `op_Add`      | `==` | `op_Equality` |
| `-` | `op_Subtract` | `!=` | `op_Inequality` |
| `*` | `op_Multiply` | `<`  | `op_LessThan` |
| `/` | `op_Divide`   | `>`  | `op_GreaterThan` |
| `%` | `op_Modulo`   | `<=` | `op_LessThanOrEqual` |
| `&` | `op_BitwiseAnd` | `>=` | `op_GreaterThanOrEqual` |
| `\|` | `op_BitwiseOr` | `<<` | `op_LeftShift` |
| `^` | `op_ExclusiveOr` | `>>` | `op_RightShift` |
| `>>>` | `op_UnsignedRightShift` | | |

## 复合赋值重载

| 复合赋值 | 保留方法名 |
|---|---|
| `+=` | `op_AddAssign` |
| `-=` | `op_SubtractAssign` |

`+=` 和 `-=` 各自独立。仅 `class` 可以声明，修饰符只能是 `public`，必须有方法体和一个必填的按值参数。不能使用 `static`、`ref`、`params` 或默认参数。

1. 左侧类型声明了对应的实例重载时，左侧只求值一次，右侧作为实参。调用后不把返回值写回左侧。返回 `void` 时只能单独调用，返回其他类型时可以接收结果。
2. 没有对应声明时，`x += y` 按 `x = x + y` 处理，`-=` 同理。此时可以调用静态二元重载，结果需要写回。带副作用的下标或接收者可能求值两次，见[复合赋值](operators.md#复合赋值)。

```z42
class Signal {
    private MulticastAction<int> _callbacks = new MulticastAction<int>();

    public IDisposable operator +=(Action<int> handler) {
        return this._callbacks.Subscribe(handler);
    }

    public void operator -=(Action<int> handler) {
        this._callbacks.Unsubscribe(handler);
    }
}
```

`IDisposable token = signal += handler;` 按上例注册处理器，并取得退订凭据。`signal -= handler;` 则没有返回值。更多示例见[委托与事件](delegates-events.md)。

## 不支持

- `++`、`--`、`&&`、`||` 和 `*=` 等不能直接重载。`x *= y` 可以通过二元 `*` 和赋值完成。
- 不支持的符号、错误的参数个数（例如给 `!` 两个参数）、不符合上述要求的复合赋值声明都会触发 [E0495](../appendix/error-codes.md)。`op_AddAssign` 和 `op_SubtractAssign` 是保留名称，声明时用 `operator +=` 和 `operator -=`。
