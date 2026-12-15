# 反射与类型元数据

已知类型名时用 `typeof(T)`，已持有对象时用 `obj.GetType()` 取得实际运行时类型。二者都返回 `Std.Type`。即使变量声明为基类，`GetType()` 仍返回对象的实际类型。

## 选择成员查询方式

| 任务 | 写法 | 结果 |
|---|---|---|
| 在源码中指定某个重载 | [`methodof(Label.Format(int))`](methodof.md) | `MethodInfo`，编译时检查签名 |
| 在源码中指定字段或属性 | [`fieldof(C.F)`、`propertyof(C.P)`](fieldof.md) | `FieldInfo`、`PropertyInfo` |
| 运行时已知方法名和参数类型 | `t.GetMethod("Format", typeof(int))` | `MethodInfo?` |
| 需要枚举候选 | `GetMethods()`、`GetFields()`、`GetProperties()` | 对应成员的描述符数组 |
| 查找构造器 | `GetConstructors()` | `ConstructorInfo` 数组，构造器不在 `GetMethods()` 中 |

## 按签名查找

`GetMethod` 按名称和确切参数类型查找。省略类型列表表示查无参方法。没有匹配时返回 `null`，有多个匹配时抛出 `InvalidOperationException`。它不执行普通调用的[重载决议](overload-resolution.md)。

<!-- z42-check -->

```z42
using Std.IO;

class Label {
    public string Format(int n) { return n.ToString(); }
}
void Main() {
    var t = typeof(Label);
    var m = t.GetMethod("Format", typeof(int)).Expect("Format(int) is required");
    Console.WriteLine(m.Name);
    Console.WriteLine(t.GetMethod("Format", typeof(string)) == null);
}
```

```text
Format
true
```

第一行输出 `Format`。程序要求这个签名一定存在，因此用 [`Expect`](null-checks.md) 检查结果。第二行输出 `true`，因为没有接收 `string` 的重载。

## 继续查阅

- [特性](attributes.md)说明怎样声明和读取附加元数据。
- [泛型方法](generic-methods.md)说明怎样构造并调用闭合泛型方法。
- [标准库](../stdlib/index.md)收录 `Std.Type` 及 `Std.Reflection` 各成员的完整签名。
