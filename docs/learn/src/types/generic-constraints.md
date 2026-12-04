# 泛型约束与接口

在[泛型基础](generics.md)中，`Box<T>` 可以原样存取 `T` 类型的值。如果一个泛型函数要计算一组图形的总面积，它还需要知道每个元素都提供 `Area()` 方法。用 `where` 就可以把这个要求写进函数签名。

## 用 `where` 声明要求

`where T : IShape` 要求调用者传入实现 `IShape` 的类型，于是 `totalArea` 可以调用每个元素的 `Area()`。`where T : new()` 要求 `T` 可以零实参构造，于是 `make` 可以调用 `new T()`。

```z42
// examples/types/generic-constraints/constraints/constraints.z42
{{#include ../../../../examples/types/generic-constraints/constraints/constraints.z42:iface}}
```

```z42
// examples/types/generic-constraints/constraints/constraints.z42
{{#include ../../../../examples/types/generic-constraints/constraints/constraints.z42:newc}}
```

```z42
// examples/types/generic-constraints/constraints/constraints.z42
{{#include ../../../../examples/types/generic-constraints/constraints/constraints.z42:use}}
```

```console
{{#include ../../../../examples/types/generic-constraints/constraints/run.console:use}}
```

常用约束如下。完整列表见[语言参考](https://z42-lang.github.io/z42/reference/language/generic-constraints.html)。

| 写法 | 对类型实参的要求 |
|---|---|
| `where T : IShape` | 实现 `IShape`，也可以通过接口继承满足 |
| `where T : Base` | 是 `Base` 或其子类 |
| `where T : class` | 是引用类型 |
| `where T : struct` | 是值类型 |
| `where T : enum` | 是用 `enum` 声明的类型 |
| `where T : new()` | 可以零实参构造。抽象类不满足 |
| `where U : T` | `U` 的实参在名义类型关系上可赋给 `T` 的实参 |

同一个类型参数的多项约束用 `+` 连接，例如 `where T : IFoo + IBar`。有多个类型参数时，各写一个 `where` 子句，例如 `where K : IEquatable where V : class`。

类未声明任何构造器时，默认构造器可以满足 `new()`。构造器的所有参数都有默认值时，也可以零实参调用。接口约束还可以引用类型参数，例如 `where T : IFoo<T>`。检查 `Good` 时，编译器将 `T` 代入成 `Good`，要求它实现 `IFoo<Good>`。

### 成员访问与编译错误

接口属性也能通过约束访问。`IHasName` 声明了 `Name` 属性，满足该接口的值就可以用在 `nameOf` 中。

```z42
// examples/types/generic-constraints/constraints/ctprop.z42
{{#include ../../../../examples/types/generic-constraints/constraints/ctprop.z42:prop}}
```

```console
{{#include ../../../../examples/types/generic-constraints/constraints/run.console:prop}}
```

下例把访问了名为 `Bogue` 的属性。编译器知道的类型都没有声明这个成员，报 `E0401`。

```z42
// examples/types/generic-constraints/constraints/typo.z42
{{#include ../../../../examples/types/generic-constraints/constraints/typo.z42:typo}}
```

```console
{{#include ../../../../examples/types/generic-constraints/constraints/run.console:typo}}
```

调用方提供的类型也会被检查。下例的 `Plain` 不满足 `enum` 约束，`NeedsArg` 的构造器需要一个参数，因此也不满足 `new()`。这两处都会报 `E0402`。

```z42
// examples/types/generic-constraints/constraints/violate.z42
{{#include ../../../../examples/types/generic-constraints/constraints/violate.z42}}
```

```console
{{#include ../../../../examples/types/generic-constraints/constraints/run.console:violate}}
```

试着在 `constraints.z42` 中实现另一个图形类型，让它提供 `Area()`，再把这个类型的数组传给同一个 `totalArea`。

## 用 `Self` 表示实现者的类型

接口里的 `Self` 表示实现该接口的具体类型。`IEq` 声明 `Same(Self other)`，因此 `Money` 实现的是 `Same(Money other)`。泛型函数可以用 `where T : IEq` 比较两个同为 `T` 的值。

```z42
// examples/types/generic-constraints/selftype/selftype.z42
{{#include ../../../../examples/types/generic-constraints/selftype/selftype.z42:decl}}
```

```z42
// examples/types/generic-constraints/selftype/selftype.z42
{{#include ../../../../examples/types/generic-constraints/selftype/selftype.z42:use}}
```

```console
{{#include ../../../../examples/types/generic-constraints/selftype/run.console:use}}
```

标准库的 `IEquatable`、`IComparable` 和 `INumber` 也使用 `Self`。

### 通过接口类型调用的限制

下面两个变量的静态类型都是 `IEq`，实际存放的是不同的实现类型。`P.Same` 要求参数也是 `P`，因此编译器拒绝通过 `IEq` 调用这个带 `Self` 参数的方法。要比较两个同类型的值，可以像上例的 `bothSame<T>` 那样，让参与比较的参数共用受 `IEq` 约束的 `T`。

```z42
// examples/types/generic-constraints/selftype/viaiface.z42
{{#include ../../../../examples/types/generic-constraints/selftype/viaiface.z42}}
```

```console
{{#include ../../../../examples/types/generic-constraints/selftype/run.console:viaiface}}
```

## 用关联类型约定成员的类型

`IStore` 用 `type Item;` 声明一个关联类型，由每个实现决定具体类型。`IntStore` 用 `type Item = int;` 将它绑定为 `int`。

```z42
// examples/types/generic-constraints/assoc/assoc.z42
{{#include ../../../../examples/types/generic-constraints/assoc/assoc.z42:decl}}
```

```z42
// examples/types/generic-constraints/assoc/assoc.z42
{{#include ../../../../examples/types/generic-constraints/assoc/assoc.z42:use}}
```

```console
{{#include ../../../../examples/types/generic-constraints/assoc/run.console:use}}
```

`IntOnly<T>` 的约束 `where T : IStore<Item = int>` 要求存储类型实现 `IStore`，并把 `Item` 绑定为 `int`。如果传入绑定为 `string` 的 `StrStore`，编译器会在局部变量声明和 `new` 表达式的两个类型引用处分别报 `E0453`。

```z42
// examples/types/generic-constraints/assoc/mismatch.z42
{{#include ../../../../examples/types/generic-constraints/assoc/mismatch.z42}}
```

```console
{{#include ../../../../examples/types/generic-constraints/assoc/run.console:mismatch}}
```

接口声明关联类型，实现类为每个关联类型提供绑定。在 `where` 子句中，用 `Item = int` 指定接受哪个绑定。

## 在泛型代码中使用运算符

`where T : INumber` 允许下面的 `sum<T>` 用 `+` 相加，并把结果作为 `T` 返回。

```z42
// examples/types/generic-constraints/operators/operators.z42
{{#include ../../../../examples/types/generic-constraints/operators/operators.z42:decl}}
```

```z42
// examples/types/generic-constraints/operators/operators.z42
{{#include ../../../../examples/types/generic-constraints/operators/operators.z42:use}}
```

```console
{{#include ../../../../examples/types/generic-constraints/operators/run.console:use}}
```

同一个 `sum` 可以计算整数和浮点数的和。自定义类型要参与这类运算，需要实现 `INumber`，并用 `static override` 实现对应的运算符。

## 小结

- 用 `where` 声明泛型代码所需的能力，例如接口方法、属性、零实参构造或数值运算。
- 用 `Self` 表达与实现者类型有关的签名，用关联类型把另一种类型的选择交给实现方。

接下来读[异常处理](exceptions.md)。约束的完整语法和检查范围见[语言参考](https://z42-lang.github.io/z42/reference/language/generic-constraints.html)。
