# 泛型约束的解析与校验

> 代码：`src/compiler/z42c.symbols/src/TypeModel/ConstraintChecker.z42`、`src/compiler/z42c.symbols/src/SymbolTable/SymbolTable.z42`
>
> 相关：[泛型的实现](generics.md) · [泛型类型实参推断](generic-inference.md) · [where 语言规则](https://z42-lang.github.io/z42/reference/language/generic-constraints.html)

声明期在定义处解析 `where`，使用期再用实际类型实参检查约束。类型引用、方法绑定和签名发射消费相同的解析结果，跨包导入后也按同一套规则判断。

## 声明期登记

- `ConstraintChecker.Resolve` 按声明所在文件的命名空间和导入解析约束。对 `where` 本身的错误在这里报告，即使后续没有实例化或调用。
- 类、结构体和联合的约束存到 `SymbolTable.ClassConstraints`，接口约束存到 `InterfaceConstraints`。键保留完整类型身份，同短名或不同型参数量的声明各有自己的约束。
- 方法和自由函数由 `RegisterMethodConstraints` 按 `MethodDecl` 身份登记。对象哈希只用于选择桶，桶内按声明对象身份核对，所以同名、同型参数量的重载各自保留约束。条目分别保存方法自身的型参约束，以及该方法对所属类型型参的细化。

## 类型引用和调用点

`ConstraintChecker.CheckDeclTypeRefs` 检查字段、签名、继承列表等声明位置。体内的类型引用由 `TypeChecker._chkTypeRef` 接入。两处都把解析后的类型和所在作用域交给 `ConstraintChecker.Check`，后者遍历复合类型，并把失败诊断定位到源码引用处。

调用绑定在选定目标并得到类型实参后调用 `CheckMethod`。本地声明读符号表里的约束，导入方法读 `MethodSymbol.TypeParamConstraints`。对当前包内的方法级细化，`CheckMethodRefinedClassParams` 取接收者的实际类型实参检查声明条目中的所属类型约束。细化范围限于该方法。同一份声明期约束也供静态接口见证解析及发射器读取。

## 约束随包导入

1. 发射器把已解析的约束转换为 IR 描述。类型约束通过 [TYPE](../formats/zbc.md#type--类型描述符) 保存，函数及方法自身的形参约束通过 [SIGS](../formats/zbc.md#sigs--函数签名) 保存。编码细节以字节码规格为准。
2. `TsigReconcile` 从产物重建导出签名，`ImportedSymbolLoader` 按声明作用域恢复约束。函数类型签名中的全限定类型、类型实参和形参引用也在这一步恢复。
3. `SymbolCollector` 以实际登记的类型为准合并来源。例如类约束只有在登记的类来自依赖时才从导入表搬入，防止同全限定名的本地类继承依赖声明上的约束。类型引用和调用随后读取这些结果。见[跨包符号导入](imported-symbols.md)。
