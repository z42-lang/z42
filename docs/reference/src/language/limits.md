# 常见限制与替代写法

| 想写的形式 | 可用写法 | 规则或诊断 |
|---|---|---|
| `int?` 表示缺失 | 使函数返回成功标志，结果通过 `ref` 传出 | [值类型](types.md)，E0476 |
| `a?.B`、`a ?? b` | 保存到局部变量再显式分支 | [空值检查](null-checks.md)，E0480 |
| 后缀 `x!` 断言非空 | 判空或 `x.Expect("理由")` | [空值检查](null-checks.md)，无效理由报 E0490 |
| `out` 或 `in` 形参 | 需要写回时用 `ref`，仅传值时用普通参数 | [参数修饰符](parameter-modifiers.md) |
| 直接重载 `*=` | 提供二元 `*` 并让结果可以赋回左侧 | [运算符重载](operator-overloading.md)，E0495 |
| 在可执行包上使用 `[ModuleInit]` | 在 `Main` 里显式调用初始化函数 | [包级初始化](module-initializers.md)，E0487 |
| `var x = new();` | 在左侧或构造表达式写出类型 | [类型推断](inference.md) |

查其他诊断时按编号进入[错误码表](../appendix/error-codes.md)。
