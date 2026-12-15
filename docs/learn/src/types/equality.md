# 相等性、哈希与字典键

售票处用排号和座号登记姓名。查询时重新创建一个座位对象，怎样才能查到原来的订单？

`Dictionary` 要求键满足 `IEquatable`。这里让两个 `Equals` 入口都按排号和座号比较，`GetHashCode` 也只读取这两个字段。

## 新建 `main.z42`

```z42
// examples/types/equality/main.z42
{{#include ../../../../examples/types/equality/main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/types/equality/run.console}}
```

两个对象的身份不同，内容相等，哈希码也相同，因此能查到 Lin。哈希相同仍要比较内容。键放入字典后若改变参与哈希的字段，后续查找可能失败，因此这里用 `readonly` 固定座位。试试同样哈希值的座位 `(2, 39)`，它和 `(3, 8)` 仍是两个不同的键。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/types/equality) · [查阅相关规则](https://z42-lang.github.io/z42/reference/language/equality.html)
