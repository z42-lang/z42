# 泛型基础

用泛型可以让同一个类或函数处理多种类型。比如一个 `Box<T>` 就能用来存整数和字符串，编译器会根据每个盒子的类型检查存入和取出的值。

## 泛型类与类型参数

`class Box<T>` 里的 `T` 是**类型参数**，可以在类里用作字段、形参和返回值的类型。使用 `Box<int>` 时，`int` 就是传给 `T` 的**类型实参**。

```z42
// examples/types/generics/basic/basic.z42
{{#include ../../../../examples/types/generics/basic/basic.z42:decl}}
```

```z42
// examples/types/generics/basic/basic.z42
{{#include ../../../../examples/types/generics/basic/basic.z42:use}}
```

```console
{{#include ../../../../examples/types/generics/basic/run.console:use}}
```

`Box<int>` 和 `Box<string>` 是两个不同的类型。`n.Get()` 返回 `int`，可以直接用来做加法。`s.Get()` 返回 `string`，可以直接取 `Length`。

### 类型不匹配会被拦下

下面三行分别试图把取出的整数赋给字符串变量、把字符串存进整数盒子，以及把整个整数盒子赋给 `Box<string>` 变量。

```z42
// examples/types/generics/basic/typemismatch.z42
{{#include ../../../../examples/types/generics/basic/typemismatch.z42}}
```

```console
{{#include ../../../../examples/types/generics/basic/run.console:mismatch}}
```

构造器也按具体类型检查参数。`new Box<int>("str")` 和向 `Box<int>.Set` 传入字符串一样，都会报 `E0402`。

```z42
// examples/types/generics/gaps/ctorgap.z42
{{#include ../../../../examples/types/generics/gaps/ctorgap.z42}}
```

```console
{{#include ../../../../examples/types/generics/gaps/run.console:ctor}}
```

## 泛型方法与类型推断

自由函数和类里的方法都可以声明自己的类型参数。下面的 `pick<T>` 返回两个候选值中的一个，`nameOf<T>` 取得类型名，`zeroOf<T>` 取得默认值。

```z42
// examples/types/generics/methods/methods.z42
{{#include ../../../../examples/types/generics/methods/methods.z42:decl}}
```

```z42
// examples/types/generics/methods/methods.z42
{{#include ../../../../examples/types/generics/methods/methods.z42:use}}
```

```console
{{#include ../../../../examples/types/generics/methods/run.console:use}}
```

- `pick(true, 1, 2)` 的两个候选值都是整数，编译器据此推断出 `T` 是 `int`。
- `nameOf<int>()` 和 `zeroOf<int>()` 没有可以用来推断的实参，调用时要写出类型实参。
- 如果类和方法都声明了同名类型参数，方法体内的名称指向方法自己的类型参数。

显式传入的类型实参个数要和声明一致。`pick<T>` 只声明了一个类型参数。

```z42
// examples/types/generics/methods/arity.z42
{{#include ../../../../examples/types/generics/methods/arity.z42}}
```

```console
{{#include ../../../../examples/types/generics/methods/run.console:arity}}
```

## 在方法中读取类型

`Box<int>` 的实例方法可以用 `typeof(T)` 取得 `Std.Int32`。`Derived : Box<int>` 继承了这个方法，调用时也会得到 `Std.Int32`。

```z42
// examples/types/generics/gaps/typeofgap.z42
{{#include ../../../../examples/types/generics/gaps/typeofgap.z42}}
```

```console
{{#include ../../../../examples/types/generics/gaps/run.console:typeof}}
```

当前实现中，`Box.staticFull()` 中的类级 `typeof(T)` 会返回占位名 `"T"`。如果静态方法需要读取调用时传入的类型，可以给方法声明自己的类型参数，例如 `static string nameOf<U>()`，并在方法体里用 `typeof(U)`。

试着在 `methods.z42` 的 `Main` 中加入 `Console.WriteLine(pick(false, 1.5, 2.5));`。运行后看看 `pick` 选中了哪个值，并想一想 `T` 被推断成了什么类型。

## 小结

- 用 `Box<T>` 声明泛型类，用 `Box<int>` 指定具体类型。编译器按指定的类型检查构造、读取和写入。
- 用 `pick<T>` 声明泛型方法。编译器可以从函数实参推断类型，也可以由调用者显式传入。

如果泛型代码需要调用 `T` 上的某个方法，接着读[泛型约束与接口](generic-constraints.md)。泛型调用和类型推断的完整规则见[语言参考](https://z42-lang.github.io/z42/reference/language/generic-methods.html)。
