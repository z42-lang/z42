# 关键字与上下文用词

下表按用途列出词法关键字。关键字区分大小写。某个词被词法分析器识别，不代表它在任意声明或表达式中都可以使用。例如，按引用传参使用 `ref`，不能根据关键字表推断支持 `out` 形参。

| 用途 | 关键字 |
|---|---|
| [基本类型](types.md) | `sbyte` `byte` `short` `ushort` `int` `uint` `long` `ulong` `float` `double` `bool` `char` `string` `object` `void` |
| 字面量 | `true` `false` `null` |
| [声明与组织](syntax.md) | `namespace` `using` `class` `struct` `enum` `interface` `delegate` `var` |
| [访问控制](access-control.md)与成员修饰 | `public` `private` `protected` `internal` `static` `partial` `readonly` `const` `abstract` `extern` `sealed` `override` `virtual` |
| [参数](parameter-modifiers.md)与约束 | `ref` `params` `where` |
| [控制流](control-flow.md) | `if` `else` `while` `do` `for` `foreach` `in` `break` `continue` `switch` `case` `default` `return` |
| [异常](exceptions.md) | `try` `catch` `finally` `throw` |
| [异步](async.md) | `async` `await` |
| 构造、检查与[运算符](operator-overloading.md) | `new` `is` `as` `with` `operator` `implicit` `explicit` |
| [反射](reflection.md) | `typeof` `methodof` `fieldof` `propertyof` |
| 其他词法关键字 | `pinned` `import` `out` `impl` |

## 由上下文解释的词

| 写法 | 在哪里有特殊含义 |
|---|---|
| `let` | [可失败解构](pattern-matching.md)的 `let 模式 = 值 else { ... };` 语句开头 |
| `union` | [具名联合](unions.md)的声明开头 |
| `this`、`base` | [实例构造器](constructors.md)的初始化子句，分别委托给本类或基类构造器 |
| `get`、`set` | [属性与索引器](properties-indexers.md)的访问器 |

`record` 是普通标识符。声明记录类型使用 [`[Record]`](record-attribute.md)。`int` 是关键字，`Int32` 是对应的包装类型名，`i32` 不属于内建类型名。
