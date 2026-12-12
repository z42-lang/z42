# 名称绑定、作用域与符号冲突

> **代码** `src/compiler/z42c.symbols/src/SymbolTable/` · `src/compiler/z42c.symbols/src/Declarations/` · `src/compiler/z42c.semantics/src/Binding/`
>
> **相关** [源代码编译流程](source-compile.md) · [调用绑定](call-binding.md) · [跨包符号导入](imported-symbols.md)

## 类型身份与查找顺序

类与接口分别以全限定名登记到 `ClassesByFqn` 与 `InterfacesByFqn`。本包声明由 `StubCollector` 填命名空间，导入声明由 `ImportedSymbolLoader` 填。短名解析依次查当前及外围命名空间、全局名、显式 `using`、prelude。限定名直接按 FQN 查找。发射名取声明类型的命名空间，和引用文件的位置无关。

同名类型可以有不同的泛型参数个数。需要区分时，泛型声明的键加 `$N` 后缀，`N` 是型参个数。符号收集与导出提取共用包级 `MultiArityNames`，同一组声明分布在一个文件或多个文件时使用同一判据。

基表项要区分基类和接口。符号侧的 `StubCollector` 与发射侧的 `ClassDescBuilder` 共用 `SymbolTable.InterfaceKeyOf`，按声明文件的作用域解析。跨包接口关系保留命名空间，避免把类实现的接口或接口父链误连到同短名的另一份声明。闭合泛型接口的约束校验还要保留实际类型实参。

## 自由函数

`FunctionsByFqn` 按限定后的注册键登记符号，同命名空间内同名的重载共用候选组。绑定取 `ResolveFuncNs` 选出的命名空间，也支持以命名空间限定目标。最终选中的命名空间保存在 `BoundCall.FreeNs` 或 `BoundFuncRef.FuncNs`，发射端据此生成限定名。[重载与派发键](call-binding.md)

## 冲突诊断

| 形态 | 诊断与时机 |
|---|---|
| 同一文件重复声明或者把文件级 `namespace` 写在类型或成员声明后 | E0457，解析器保留第一条命名空间用于恢复 |
| 同包同命名空间内重复声明同名同参数个数的类型 | E0458，兼容的 partial 碎片由合并规则处理 |
| 同命名空间内重复声明同签名的自由函数 | E0408，符号收集按完整签名判重 |
| 不同命名空间内多个可见声明的短名相同 | E0456，使用裸名且无法按作用域选出唯一声明时触发，可用限定名消歧 |
| 两个依赖包导出相同的全限定名 | E0601，在引用该名字时触发 |
| 本包声明遮蔽导入包的同全限定名 | E0606，在引用该名字时触发 |

E0601 和 E0606 需要独立的符号来源信息。`SymbolCollector` 合入符号时保留来源，用于诊断，即使查找表只保留一份声明。类型注解和类型表达式分别经符号收集与语义检查的入口。静态成员、自由函数、枚举常量在各自的表达式绑定入口检查来源，枚举常量随后才折叠成整数。

## 文件级 using 校验

`TypeChecker.Infer` 为每个文件建立 `NsUseRecorder`。源码中的类型、自由函数、静态成员和枚举常量按绑定结果记录使用的命名空间。全限定名仍可为产物登记依赖，无需额外的 `using`。编译器合成的引用也无需手工导入。

`IrDump.EnforceFileScopeAll` 在回填缓存元数据后运行 `CuPreprocess` 的文件级检查。缺少必要的 `using` 时报告 E0436。缓存命中的文件同样需要 `UsedNs` 和 `UsedDepNs`，例如同包另一个文件删掉全局导入后，使用方仍须重新通过作用域校验。依赖候选是另一项产物，见 [跨包符号导入](imported-symbols.md)。
