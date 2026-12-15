# 运算符重载

假设计数器当前是 10。你想先预览「再加 3 会是多少」，然后实际增加 5。我们给同一个类定义两种写法，`counter + 3` 用于预览，`counter += 5` 用于更新。给自定义类型定义这些符号的含义叫作**运算符重载**。

## 写一个计数器

读过[类与对象](classes.md)后，新建 `counter.z42`。留意两个方法的参数列表，找出各自从哪里读取当前计数。

```z42
{{#include ../../../../examples/types/operator-overloading/counter.z42}}
```

## 看另一个引用读到了什么

在文件所在目录运行程序。`alias` 和 `counter` 指向同一个对象，所以可以通过 `alias.Value` 检查原对象有没有变化。

```console
{{#include ../../../../examples/types/operator-overloading/run.console}}
```

- `counter + 3` 调用**静态方法**。`left` 接收 `counter`，`amount` 接收 3。方法创建了新对象，所以 `sum.Value` 是 13，原对象仍是 10。
- `counter += 5` 调用**实例方法**。左侧的 `counter` 就是 `this`，只需声明右侧的 `amount`。方法修改了原对象，因此 `alias.Value` 变成 15。返回的整数交给 `result`，先前的 `sum` 仍是 13。

`static` 决定操作数怎么传入。是否改动原对象取决于方法体。这里让 `+` 创建新对象，是为了让调用者能安全地预览结果。

## 试一试只保留 `+`

删掉整个 `operator +=` 方法，再把 `int result = counter += 5;` 换成两条语句，先写 `counter += 5;`，再写 `int result = counter.Value;`。重新运行，第二行的 `original` 会变成 **10**。

此时 `counter += 5` 按 `counter = counter + 5` 执行。`counter` 指向新对象，`alias` 仍指向旧对象。只有需要单独定义更新行为或返回值时，才需要为类编写实例重载。

更多符号与声明限制见[运算符重载参考](https://z42-lang.github.io/z42/reference/language/operator-overloading.html)。还可以在[回调与多播订阅](subscriptions.md)中看到 `+=` 返回退订凭据的用法。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/types/operator-overloading) · [下一章：枚举、具名联合与模式匹配](patterns.md)
