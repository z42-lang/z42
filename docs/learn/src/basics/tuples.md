# 元组

要把**两三个值临时凑在一起**——比如一个函数想同时返回「成功没有」和「结果是多少」——
专门定义一个类太重了。元组就是为这个准备的。

前面讲函数时已经用过它做多返回值，这一章补全规则。

## 写法

```z42
// examples/basics/tuples/basic/basic.z42
{{#include ../../../../examples/basics/tuples/basic/basic.z42:code}}
```

```console
{{#include ../../../../examples/basics/tuples/basic/run.console:run}}
```

- 类型写成 `(int, string)`，值写成 `(7, "hi")`，**形状一样**。
- 取值按位置：`Item1`、`Item2`……**从 1 开始数**，不是 0。
- 元组是**值类型**，赋值是复制，不涉及堆分配。

### 给元素起名字

字面量写成 `(X: 3, Y: 5)`，类型写成 `(int X, int Y)`。上面的 `point.X` 和 `point.Item1` 读到同一个值。
名字只帮助访问字段，解构仍按位置进行。名称在同一层不能重复，也不能使用 `Item1` 到 `Item8`。

### 最多 8 个元素

```z42
// examples/basics/tuples/basic/toobig.z42
{{#include ../../../../examples/basics/tuples/basic/toobig.z42}}
```

```console
{{#include ../../../../examples/basics/tuples/basic/run.console:toobig}}
```

## 一次返回多个值

这是元组最常见的用途：

```z42
// examples/basics/tuples/multi/multi.z42
{{#include ../../../../examples/basics/tuples/multi/multi.z42:decl}}
```

```z42
// examples/basics/tuples/multi/multi.z42
{{#include ../../../../examples/basics/tuples/multi/multi.z42:call}}
```

```console
{{#include ../../../../examples/basics/tuples/multi/run.console:run}}
```

> ⚠️ **解构前面不加 `var`**——写 `(ok, len) = TryLength(...)`，这一句同时声明了 `ok` 和 `len`。
> 循环头的写法不同，遍历元组序列时写 `foreach (var (ok, len) in results)`。

## 解构

把元组拆成几个变量，按**形状**对应：

```z42
// examples/basics/tuples/destructure/destructure.z42
{{#include ../../../../examples/basics/tuples/destructure/destructure.z42:code}}
```

```console
{{#include ../../../../examples/basics/tuples/destructure/run.console:run}}
```

元组可以**套元组**，解构时照着形状写括号就行；也可以逐层用 `ItemN` 取。

## 在 `switch` 和 `is` 里当模式用

元组的形状可以直接当**模式**，某一位写常量就是「这一位必须等于它」：

```z42
// examples/basics/tuples/patterns/patterns.z42
{{#include ../../../../examples/basics/tuples/patterns/patterns.z42:code}}
```

```console
{{#include ../../../../examples/basics/tuples/patterns/run.console:run}}
```

`_` 表示「这一位不关心」。模式的完整规则（类型模式、关系模式、守卫）留到「枚举与模式匹配」
那一章，也可查语言参考的
[模式匹配](https://z42-lang.github.io/z42/reference/language/pattern-matching.html)。

## 什么时候别用元组

临时组合几个值时，具名元组能让调用处写出 `size.Width` 这样的代码。
如果同一组数据在多个接口之间反复传递，需要独立的类型身份、校验规则或方法，可以定义类或记录类型。
即使两个元组的元素名称完全不同，只要对应位置的类型相同，它们仍然是同一种类型。

## 小结

- 类型 `(int, string)`、值 `(7, "hi")`，取值 `Item1` / `Item2`，**从 1 开始**。
- 可以给元素起名，元组包含 **2 到 8** 个元素。
- 普通解构声明写 `(a, b) = pair;`，循环头写 `foreach (var (a, b) in pairs)`。
- 可以嵌套，解构与 `ItemN` 都能逐层用。
- 能在 `switch` / `is` 里当模式，`_` 表示不关心这一位。
- 值多了就定义类——别让读者数位置。

语言基础到这里就结束了。下一部分进入**类型与抽象**，从类与对象开始。
