# 语言

z42 的语法规则：每页讲完一个主题，可跳读。

> 想按顺序学会写 z42 → [学习手册](https://z42-lang.github.io/z42/learn/)。
> 本部分只回答「规则是什么、怎么写、报什么错」。

## 常见问题

| 问题 | 查阅 |
|---|---|
| `C.M(x)` 一定调用静态方法吗？ | [方法声明与接收者](functions.md#方法声明与接收者) |
| 为什么 `+=` 只声明一个参数？ | [运算符重载](operator-overloading.md) |
| 为什么检查了字段仍然报 E0484？ | [可空标记与空值检查](null-checks.md#字段与属性) |
| `Box<int>` 和 `Box<string>` 是否共享计数器？ | [泛型类型与静态字段](generic-types.md#静态字段) |
| 为什么 `byte b = 48;` 可以，换成变量却报 E0439？ | [整数常量](conversions.md#整数常量) |
| 名字在当前块里能否使用，是否已经赋值？ | [作用域](scope.md) |
| 参数的书写顺序会不会影响副作用？ | [表达式求值](evaluation.md) |
| 为什么调用选中了基类签名，却执行了子类代码？ | [方法调用与分派](dispatch.md) |
| 目标类型从哪里来，值能否传入？ | [推断](inference.md)与[兼容性](compatibility.md) |
| 语法不支持时怎么改？ | [常见限制](limits.md)与[错误码](../appendix/error-codes.md) |

## 各页

**基础**

- [源文件的顶层结构](syntax.md)
- [关键字与上下文用词](keywords.md)
- [标识符、空白与字面量](lexical.md)
- [核心语法索引（EBNF）](grammar.md)
- [doc 注释](doc-comments.md)
- [基本类型与字面量](types.md)
- [局部变量、作用域与生命周期](scope.md)
- [类型推断与目标类型](inference.md)
- [可空标记与空值检查](null-checks.md)
- [类型转换](conversions.md)
- [类型兼容性与可赋值性](compatibility.md)
- [运算符](operators.md)
    - [运算符重载](operator-overloading.md)
- [表达式与求值顺序](evaluation.md)
- [控制流](control-flow.md)
- [字符串](strings.md)
- [数组](arrays.md)
- [元组](tuples.md)
- [集合字面量](collection-literals.md)

**函数**

- [函数与方法](functions.md)
- [重载决议](overload-resolution.md)
- [方法调用与分派](dispatch.md)
- [异步与结构化并发](async.md)
- [参数修饰符（`ref` / `params`）](parameter-modifiers.md)
- [命名实参](named-arguments.md)
- [委托与事件](delegates-events.md)
- [闭包与捕获](closures.md)
- [`methodof`（方法引用表达式）](methodof.md)
- [`fieldof` / `propertyof`（字段与属性引用表达式）](fieldof.md)

**类型定义**

- [类](classes.md)
- [继承与多态](inheritance.md)
- [结构体](structs.md)
- [接口](interfaces.md)
- [enum（枚举）](enums.md)
- [具名联合（union）](unions.md)
- [`[Record]` 与主构造器](record-attribute.md)
- [嵌套类型](nested-types.md)
- [partial 类型（跨文件类型定义）](partial-types.md)
- [sealed 修饰符](sealed.md)
- [static 类（只容纳静态成员）](static-classes.md)

**成员**

- [属性与索引器](properties-indexers.md)
- [readonly 字段](readonly-fields.md)
- [const 编译期常量](const.md)
- [实例构造器与初始化子句](constructors.md)
- [静态构造函数](static-constructors.md)
- [包级初始化（`[ModuleInit]`）](module-initializers.md)
- [静态成员与实例成员](static-members.md)
- [初始化顺序与默认值](initialization.md)
- [`[Forward]`（成员转发）](member-forwarding.md)
- [对象初始化器](object-initializers.md)
- [target-typed new（省略构造类名）](target-typed-new.md)

**泛型**

- [泛型类型与静态字段](generic-types.md)
- [泛型接口的方差](variance.md)
- [泛型约束（`where` 子句）](generic-constraints.md)
- [泛型方法（方法级类型参数）](generic-methods.md)

**语义**

- [所有权与内存模型](memory-model.md)
- [相等性与对象身份](equality.md)
- [迭代（foreach）](iteration.md)
- [`using` 语句](using-statement.md)
- [模式匹配](pattern-matching.md)
- [异常](exceptions.md)

**组织与可见性**

- [Namespace 与 Using](namespaces.md)
- [访问权限控制](access-control.md)
- [声明修饰符速查](modifiers.md)

**元数据**

- [特性（Attributes）](attributes.md)
- [反射与类型元数据](reflection.md)
- [`available!()` 符号可用性探测](available-macro.md)
- [常见限制与替代写法](limits.md)
