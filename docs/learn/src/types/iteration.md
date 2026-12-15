# 让自己的集合支持 foreach

让一个数列按需产生 10、20、30。只取前两项就退出，观察谁负责清理游标。再给同一个数列加下标，比较两次循环的输出。

每次 `GetEnumerator()` 都创建一个独立游标。`MoveNext()` 先推进位置，返回 `true` 时才读取 `Current`。

## 新建 `main.z42`

```z42
// examples/types/iteration/main.z42
{{#include ../../../../examples/types/iteration/main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/types/iteration/run.console}}
```

第一轮在 20 处 `break`，仍会调用 `Dispose()`，因此出现 `closed`。第二轮的 `Indexed` 继承了枚举器，但同时有整数索引器和 `Count`，`foreach` 优先按下标读取 1、2。试着把 `Count` 改名为 `Size`，第二轮就会改用游标。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/types/iteration) · [查阅相关规则](https://z42-lang.github.io/z42/reference/language/iteration.html)
