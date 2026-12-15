# 自定义转换与拆箱

把温度读数存进 `object`，再取出并加宽到 `long`。这里要分清两步，先把温度转为整数，再把整数装箱。

`(Celsius)18` 显式调用从整数到温度的转换。反方向的 `implicit` 允许直接写 `int n = today`。赋给 `object` 时装进去的是这个整数。

## 新建 `main.z42`

```z42
// examples/types/conversions/main.z42
{{#include ../../../../examples/types/conversions/main.z42}}
```

## 运行并核对结果

```console
{{#include ../../../../examples/types/conversions/run.console}}
```

第二行的异常来自把字符串 `"18"` 当整数取出。拆箱不会解析文字。最后一行先用 `(int)boxed` 取回整数，再隐式加宽到 `long`。需要处理数字文本时，改用 `Int32.TryParse`。

[查看完整示例](https://github.com/z42-lang/z42/tree/main/examples/types/conversions) · [查阅相关规则](https://z42-lang.github.io/z42/reference/language/conversions.html)
