# 类型推断与目标类型

推断时先找已经写明类型的一侧。`var` 从初始化表达式取得类型，省略类名的 `new()` 从目标位置取得类型。两侧都省略会失去依据。

| 写法 | 类型信息的来源 |
|---|---|
| `var n = 3;` | 整数字面量给出 `int`，之后仍按 `int` 检查赋值 |
| `Box<int> b = new(3);` | 左侧给出[构造目标](target-typed-new.md)，构造器再按实参选择 |
| `var b = new Box<int>(3);` | 右侧给出完整闭合类型 |
| `Func<int, int> f = x => x + 1;` | 目标委托提供参数和返回类型，见[函数与方法](functions.md) |
| `foreach (var x in items)` | 按[迭代路径](iteration.md)取元素、索引器或 `Current` 的类型 |

## 泛型调用

```z42
T Identity<T>(T value) { return value; }
int Next() {
    var n = Identity(3);
    return n + 1;
}
```

把实参 `3` 与形参 `T` 对应得到 `T = int`，代入返回类型后 `n` 也是 `int`。推断后仍检查 [`where` 约束](generic-constraints.md)。类型参数没有从实参取得足够信息时，显式写出 `Identity<int>(3)` 这样的类型实参。泛型与非泛型同名时的候选筛选见[泛型方法](generic-methods.md)。

## 缺少类型信息时

- `var b = new();` 缺少构造目标。补全左侧或右侧的类型。
- Lambda 的参数类型不明确时，写出委托类型或形参类型。
- 空集合缺少元素信息时，在左侧写出数组或集合类型，见[集合字面量](collection-literals.md)。
