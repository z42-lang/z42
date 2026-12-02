# 自定义特性

**特性（attribute）**是随声明保存的数据。你可以给方法标注命令名和帮助文本，再用
[反射](attributes-reflection.md)读回这些信息，自动生成命令表。本章先给一个旧方法加上
弃用提示，再定义自己的特性。

## 用现成的 attribute

attribute 写成方括号贴在声明前面。在[值类型与记录](structs-records.md)里用过的 `[Record]` 就是一个例子。
另一个马上能用的是 `[Deprecated]`——它让**调用点**收到告警：

```z42
// examples/types/attributes/builtin/deprecated.z42
{{#include ../../../../examples/types/attributes/builtin/deprecated.z42}}
```

```console
{{#include ../../../../examples/types/attributes/builtin/run.console:run}}
```

告警指着**调用那一行**，并带上你写在 attribute 里的迁移说明；程序照常编译运行。

内置的 attribute 还有几个，各归各章：`[Record]` 用于定义记录，`[Test]` / `[Setup]` 用于[写测试](../practice/testing.md)，`[Suppress("<诊断码>")]` 用来局部关掉一条诊断。完整清单见
[特性](https://z42-lang.github.io/z42/reference/language/attributes.html)。

## 定义自己的 attribute

attribute 就是一个继承 `Std.Attribute` 的普通类，**类名必须以 `Attribute` 结尾**，
贴的时候把后缀剥掉：类 `RouteAttribute` 写作 `[Route]`。

```z42
// examples/types/attributes/custom/custom.z42
{{#include ../../../../examples/types/attributes/custom/custom.z42:decl}}
```

**所有状态都走构造器**——没有「一部分走构造器、一部分直接赋字段」的第二条路，
所以默认值和命名实参照常可用：

```z42
// examples/types/attributes/custom/custom.z42
{{#include ../../../../examples/types/attributes/custom/custom.z42:apply}}
```

读回来靠 `GetAttribute(typeof(...))`（不存在返回 `null`）或 `GetCustomAttributes()`
（全部，按你贴的顺序）。⚠️ **查询用真实类名 `RouteAttribute`，不是剥了后缀的 `Route`**：

```z42
// examples/types/attributes/custom/custom.z42
{{#include ../../../../examples/types/attributes/custom/custom.z42:readback}}
```

```console
{{#include ../../../../examples/types/attributes/custom/run.console:readback}}
```

拿回来的是**活的实例**：`route.Path` 就是普通的字段访问。

### 能贴在哪

类、方法、字段、自动属性、形参——五处的读法完全一样：

```z42
// examples/types/attributes/custom/custom.z42
{{#include ../../../../examples/types/attributes/custom/custom.z42:carriers}}
```

```console
{{#include ../../../../examples/types/attributes/custom/run.console:carriers}}
```

### 忘了后缀会怎样

```z42
// examples/types/attributes/custom/suffix.z42
{{#include ../../../../examples/types/attributes/custom/suffix.z42}}
```

```console
{{#include ../../../../examples/types/attributes/custom/run.console:suffix}}
```

`E0444` 点名要改成什么；跟着的 `E0443` 是同一件事的连带报告——`[Route]` 会去找
`RouteAttribute`，而那个类还不存在。

> 熟悉 C# 的读者请注意：C# 里后缀是**可选**的，`[Foo]` 与 `[FooAttribute]` 两种写法都行；
> z42 只有一种——**类名带后缀、应用剥后缀**。另外 z42 暂时没有 `AttributeUsage`，
> 也就是说 attribute 能贴在任何支持的位置上，不限制目标。

### 实参必须是编译期常量

attribute 是**数据**，所以实参只能写编译期就定死的东西：字面量、常量表达式、enum 成员、
`const` 字段、`typeof(...)`、`methodof(...)`，以及由这些构成的数组
（`new string[]{ "a", "b" }`）。写别的会报 `E0500`：

```z42
// examples/types/attributes/custom/constarg.z42
{{#include ../../../../examples/types/attributes/custom/constarg.z42}}
```

```console
{{#include ../../../../examples/types/attributes/custom/run.console:constarg}}
```

`K.FIXED` 是 `const`，所以 `Good` 那行没事；被拒的两行一个读可变静态字段、一个调方法。
这条限制有个具体的理由：attribute 实例不是编译期就造好的，而是**第一次查询它的时候**才造、
之后缓存——实参若依赖会变的状态，读回来的「元数据」就取决于谁先查。

## 合起来用：一张自己长出来的命令表

attribute + 反射最典型的用法：让代码**按数据驱动**，而不是手写一张表。下面这个小程序里，
加一条命令只需要写个方法、贴个 `[Command]`——派发和帮助都会自动带上它。

```z42
// examples/types/attributes/registry/registry.z42
{{#include ../../../../examples/types/attributes/registry/registry.z42:attr}}
```

```z42
// examples/types/attributes/registry/registry.z42
{{#include ../../../../examples/types/attributes/registry/registry.z42:commands}}
```

驱动的部分只认 attribute，不认方法名：

```z42
// examples/types/attributes/registry/registry.z42
{{#include ../../../../examples/types/attributes/registry/registry.z42:driver}}
```

```z42
// examples/types/attributes/registry/registry.z42
{{#include ../../../../examples/types/attributes/registry/registry.z42:use}}
```

```console
{{#include ../../../../examples/types/attributes/registry/run.console:use}}
```

没贴 `[Command]` 的 `Internal` 既不出现在帮助里，也派发不到——**这张表的内容由声明处决定**。

## 反射查询的边界

### 顶层函数上的 attribute 反射拿不到

贴是能贴、也能编译（编译期消费它的东西照常工作），但反射的入口都要先有一个 `Type`，
而顶层函数不属于任何类型——于是没有任何办法拿到它的 `MethodInfo`。**要反射就把它挪进某个类
当 `static` 方法**：

```z42
// examples/types/attributes/gaps/gaps.z42
{{#include ../../../../examples/types/attributes/gaps/gaps.z42:freefunc}}
```

```z42
// examples/types/attributes/gaps/gaps.z42
{{#include ../../../../examples/types/attributes/gaps/gaps.z42:freefunc-run}}
```

```console
{{#include ../../../../examples/types/attributes/gaps/run.console:freefunc}}
```

输出里只有类里那个 `Helper`——顶层那个贴了 `[Doc]` 的同名函数，反射看不见。

### 只有自动属性带得了 attribute

写了 `get { ... }` 体的**计算属性**没有后备字段，attribute 无处安放，读回来永远是空的：

```z42
// examples/types/attributes/gaps/gaps.z42
{{#include ../../../../examples/types/attributes/gaps/gaps.z42:computed}}
```

```z42
// examples/types/attributes/gaps/gaps.z42
{{#include ../../../../examples/types/attributes/gaps/gaps.z42:computed-run}}
```

```console
{{#include ../../../../examples/types/attributes/gaps/run.console:computed}}
```

## 小结

- 特性类继承 `Attribute`，类名以 `Attribute` 结尾，标注时可省略后缀，查询时用真实类名。
- 实参用编译期常量。用 `GetAttribute` 从成员上读取一个特性，或用 `GetCustomAttributes` 枚举。
- 用反射生成命令表时，把带特性的处理方法放在类上，供反射枚举。

下一部分转向**标准库实战**，从[文件与目录](../stdlib/files.md)开始。
