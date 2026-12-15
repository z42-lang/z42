# 从 Rust 迁移

把一个点复制两份，只移动其中一份。再把同样的操作用于类对象，观察两次赋值的差别。

整数写 `int`，不写 `i32`。`struct` 赋值复制字段。为了让函数修改调用者的变量，声明和调用两端都写 `ref`。

## 新建 `main.z42`

```z42
// examples/appendix/from-rust/main.z42
{{#include ../../../../examples/appendix/from-rust/main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/appendix/from-rust/run.console}}
```

第一行中 `b` 的修改没有影响 `a`。第二行中 `x` 和 `y` 指向同一个对象，修改通过两个名字都能看见。类引用赋值不会转移所有权。需要及时释放文件等外部资源时，使用 `using` 和 `IDisposable`。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/appendix/from-rust) · [查阅相关规则](https://z42-lang.github.io/z42/reference/language/memory-model.html)
