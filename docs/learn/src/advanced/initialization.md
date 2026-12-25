# 观察包、类型与对象的初始化

售票库第一次被使用时登记一次，创建每张票时分别编号。用两个工程观察这三种初始化分别在何时发生。

在同一目录下新建 `lib` 和 `app` 两个子目录。`[ModuleInit]` 放在库里，应用通过路径依赖引用它。

## 创建 `lib/z42.toml`

```toml
{{#include ../../../../examples/advanced/initialization/lib/z42.toml}}
```

## 创建 `lib/src/Global.z42`

包级初始化函数 `[ModuleInit]` 放在包源码根的 `Global.z42` 中：

```z42
// examples/advanced/initialization/lib/src/Global.z42
{{#include ../../../../examples/advanced/initialization/lib/src/Global.z42}}
```

## 创建 `lib/src/Ticket.z42`

```z42
// examples/advanced/initialization/lib/src/Ticket.z42
{{#include ../../../../examples/advanced/initialization/lib/src/Ticket.z42}}
```

## 创建 `app/z42.toml`

```toml
{{#include ../../../../examples/advanced/initialization/app/z42.toml}}
```

## 创建 `app/src/Main.z42`

```z42
// examples/advanced/initialization/app/src/Main.z42
{{#include ../../../../examples/advanced/initialization/app/src/Main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/advanced/initialization/run.console}}
```

本例先进入应用的 `Main`。第一次创建票时才触达库，因此先输出 `module`，再输出 `type`。第二次创建只执行实例构造器。把两次创建都去掉后，库没有被触达，不能依靠它替应用执行启动逻辑。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/advanced/initialization) · [查阅相关规则](https://z42-lang.github.io/z42/reference/language/module-initializers.html)
