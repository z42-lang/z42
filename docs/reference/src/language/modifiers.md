# 声明修饰符速查

先确定修饰的是类型、成员还是参数。下表列出常用组合及限制，详细规则以各声明页为准。

| 声明 | 常用修饰符 | 限制或含义 |
|---|---|---|
| 顶层声明 | `public`、`internal`、`protected`、`private` | 默认 `internal`。顶层 `private` 限本文件，`protected` 限本包同命名空间，见[访问控制](access-control.md) |
| 类 | `abstract`、`sealed`、`static`、`partial` | 抽象类不能直接创建，[密封类](sealed.md)不能派生，[静态类](static-classes.md)只能容纳静态成员，[分部声明](partial-types.md)可跨文件 |
| 字段 | `static`、`readonly`、`const` | [常量](const.md)在编译期确定。[只读字段](readonly-fields.md)可由相应构造器赋值，`static readonly` 属于类型 |
| 实例方法 | `virtual`、`abstract`、`override` | 引入可重写成员、声明抽象契约或实现继承的契约，见[继承](inheritance.md) |
| 运算符 | `public static` 或 `public` | 直接声明 `+=` 和 `-=` 仅用类的公开实例成员，见[运算符重载](operator-overloading.md) |
| 形参 | `ref`、`params` | `ref` 需调用处对应标注，`params` 只能是末尾数组参数，不能同时写 `ref` 或默认值 |
| 函数和方法 | `async` | 返回值与调用方式见[异步函数](async.md) |

类的普通字段、方法和构造器默认 `private`。访问权限和是否共享存储是两个维度，例如 `private static` 表示类内共享，`public readonly` 表示外部可读但不能任意写入。
