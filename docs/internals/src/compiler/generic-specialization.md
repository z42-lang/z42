# 泛型体特化与实例布局

> **代码** `src/compiler/z42c.emission/src/Emission/IrGen.z42` · `src/compiler/z42c.emission/src/Emission/CallEmitter.z42`
>
> **相关** [泛型的实现](generics.md) · [struct 值语义](../runtime/struct-value-semantics.md)

实例化类型和执行其操作的函数体必须使用相同的字节布局。特化工作表把能发现新实例的两类工作项处理到不动点。

## 为什么必须特化「体」，而不只是「类型」

z42 的 IR 把**字节偏移烘焙进指令**（`struct_fget_prim %0 @8`）。实例化**类型**拿到了自己
的布局，但泛型**体**若仍只编一份、按擦除布局烘焙 ⇒ 两者对同一批字节的理解不同。

## 类型代换、调用目标与发射

| 关注点 | 出口 | 说明 |
|---|---|---|
| 类型代换 | `ExprEmitter._canonTypeName` / `_isConcreteTypeArg` | **所有**布局名都由它们推导，故代换只需在这两处消解（`IrGen.SpecTypeArgs`） |
| 调用点改派 | `CallEmitter._specializeGenericBody`（直接调用）/ `_specializeVCallName`（vcall） | 与发射端必须拼出逐字节相同的名字 |
| 发射 | `IrGen._emitSpecializedFreeFn` | 自由函数 / 静态方法 / 实例方法三形态共用 |

## 不动点：两类工作项必须互相喂

```
工作项 ::= 实例化类型 G<A,B>
         | 泛型体实例 f:A[:B…]
```

特化一个**体**会发现新实例化（体内 `new Loc<T,int>` 代换后成了真实例化）；特化一个**实例化**的
成员又会调用新的泛型体。**分成两个循环就会漏**，故共用 `IrGen.Generate` 尾部那一个不动点。

## 特化名为什么用 `:` 而不是 `<…>`

`RegKey` **本身就可能含尖括号** —— 类型重载 mangling 把形参拼写编了进去
（`ReadSecondS$1$Loc<T,int>`），再套一层 `<…>` 就没法无歧义解析。`:` 在标识符与类型名里都不可能
出现，故切分恒确定。

## vcall 不需要动 vtable

`vcall_resolve` 的解析链里有一条「从接收者运行期类型起、按 `<类型>.<方法名>` 走基类链查
`func_index`」的回落（4c），故改派**简单名**即可命中 `Demo.Helper.Second:P2`；命中后照常装 IC，
热路径不受影响。

⚠️ 配套约束：**特化名不沿基类链继承**。一份特化按**某一个声明**所在类型的布局烘焙了偏移，
虚派发落到基类的特化体就是**静默调错实现**，故 4c 对含 `:` 的名字只认接收者自己那一层。

## 两条防挂死

1. **有错误就不进代码生成**（`CuCompile.GenerateIfClean`，见[包级编译流程](source-compile.md#包级编译流程逐步)）。病态源码的类型实参可以无限加深，
   有错误时连特化都不会开始。`Generate` 只有两个调用点：包构建 `CuCompile._compileCu` 与单文件
   `IrDump.BuildModuleDOpt`（`--emit-zbc` / `--dump-ir` / IR dump 单测都走它），都经 `GenerateIfClean`。
2. **工作表上限** `IrGen.SpecializationCap`。每个特化要发一整个函数体，上限取 2000 而非两万 ——
   取太高等于还是挂死。**良型**代码也能撞上：值类型实例化各有一份代码，`struct Rec<T>` 的体里用到
   `Rec<Rec<T>>` 就展不完。`SpecializationGuard` 另设**嵌套深度上限** `DepthCap = 100`（工作项入表时
   `Note` 按键量深度，O(键长)）——只靠总量上限时实测要 85 秒才报：实例化名随深度线性变长，总开销近平方。
   任一触发即报 **E0503**（深度触发报那一项、总量触发报最长那一项的定义处；每个 `IrGen` 只报一次、
   随后两个不动点都 `break`），产物因 `ErrorCount > 0` 不落盘。
   诊断经 `IrGen.Diags` 出去，上面两个调用点都设了它；`Diags` 为 null 时退回抛异常（防御用）。
   ⚠️ 不能改成静态的「禁止递归泛型」规则：引用类型实例化共用代码、不进工作表，同形状的
   `class Rec<T>` 展开有界、今天能编能跑。

## 包级登记表与文件级绑定体

`IrGen` 由 `CuCompile._compileCu` **按编译单元**创建，而闸门用的本包类集 `LocalClassSet`（FQN 键，按类型对象判）是**包级**的。
**凡是「包级判据 + 按 CU 的数据」就是一处 bug**。故泛型体登记表由
`IrDump.BuildPackageCus` 扫全包 CU 建好后注入，与 `layouts` 同为并行段**只读**共享；
`Generate` 仅在未注入时按本 CU 自扫（单文件 dump / 测试路径），两条路共用
`IrGen.ScanGenericBodies`，判据只有一份。

登记表的键是**发射出的函数名**（自由函数 `ns.RegKey`、方法 `ns.Owner.RegKey`），调用点拿自己的目标名
（`_specializeGenericBody` 的 `func`；实例方法用接收者类型的声明 ns 拼）去查。键必须带 ns：包里两个
命名空间各有一个 `Util.Tag<T>` 时，短键 first-wins 会让另一份的调用**静默特化出前一份的体**
（cross-zpkg `generic_body_crossns_collision`）。`GenericBodySrc.BodyKey` 另存 model 里的短体键——
`SemanticModel` 按 CU 建、一个 CU 一个 ns，短键在其内唯一。

## 方法约束解析

方法的 `where` 在声明文件的作用域解析。符号表按 `MethodDecl` 身份保存结果，
区分同名重载，也供实参检查、静态接口见证和签名发射读取。类级型参的方法约束也保存于该方法的声明条目，
校验时使用接收者的实际类型实参。


登记条目带有声明文件的 `SemanticModel`。并行发射前，编译器准备本轮需要的泛型声明绑定体，包括 IR 命中缓存的声明文件。这样调用文件可以读声明文件中的绑定体，仍按本文件的实参特化。
