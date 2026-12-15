# 从 C# 迁移

将一个接受可空文本、尝试读取整数的函数迁移到 z42。先保留原来的控制流，再调整判空和传参方式。

命名空间从 `Std` 开始。引用类型默认就能接收 `null`，在形参上加 `?` 会要求方法体先检查。用早返回替代 `?.` 和 `??` 的组合。

## 新建 `main.z42`

```z42
// examples/appendix/from-csharp/main.z42
{{#include ../../../../examples/appendix/from-csharp/main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/appendix/from-csharp/run.console}}
```

前两次调用分别得到 0 和 3。值类型不能写 `int?`，这里用 `TryParse` 的布尔结果判断成功，`ref var` 就地声明接收结果的变量。另一个迁移点是 `int` 到 `float` 可能丢失精度，需要显式转换。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/appendix/from-csharp) · [查阅相关规则](https://z42-lang.github.io/z42/reference/language/null-checks.html)
