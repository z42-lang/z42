# 读懂常见编译错误

从诊断里的文件名、行列和错误码定位三处问题。先读 `bad.z42`，再对照修正后的 `main.z42`。

第一个文件故意保留错误。两个文件分别运行，互不引用。

## 创建 `bad.z42`

```z42
// examples/appendix/errors/bad.z42
{{#include ../../../../examples/appendix/errors/bad.z42}}
```

## 创建 `main.z42`

```z42
// examples/appendix/errors/main.z42
{{#include ../../../../examples/appendix/errors/main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/appendix/errors/run.console}}
```

`E0415` 指向构造完成后写入只读字段的位置。把每张票的编号放进构造器，共享起始编号用 `const`。`E0478` 指出可空形参尚未检查，先排除空值再取长度。`E0439` 提醒 `int` 变量不能隐式变成 `byte`，先验证范围再转换。最后的输出验证了三个修正。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/appendix/errors) · [查阅相关规则](https://z42-lang.github.io/z42/reference/appendix/error-codes.html)
