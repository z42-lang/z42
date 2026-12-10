# 跨包符号导入

> 代码：`src/compiler/z42c.pipeline/src/DepScan.z42`、`src/compiler/z42.package/src/TsigReconcile.z42`、`src/compiler/z42c.symbols/src/Symbols/ImportedSymbolLoader.z42`

## 依赖扫描和元数据重建

`DepScan.ScanDirs` 扫描编译会话给出的库目录。它输出三份供消费方使用的数据：

- `DependencyIndex` 将调用键映射到候选定义，供跨包绑定与发射查找。
- 命名空间和包文件名的对应表为归属不明的引用提供候选集合。
- `ExportedModuleZ` 保存包的类型、函数及跨包 `impl` 签名，并与来源包名并行传递。它是内存中的模型，由 `TsigReconcile` 根据 `TYPE`、`SIGS` 和可选的 `IMPL` 重建。

packed 主包的 `TYPE` 在 `MODS` 内，indexed 主包的 `TYPE` 来自 `FILE` 指向的独立 zbc。跨包父类型查找通过重建世界进行，读取和重建的缓存边界见[工程模型](project-model.md#跨成员依赖扫描-memo)。

扫描按稳定次序登记，prelude 优先，同档按 Ordinal 比较。对采用 first-wins 的索引，登记顺序本身就是可重复构建所需的输入。遇到版本失配的文件时，`ZpkgReader.Open` 返回空并向 stderr 给出重建指引。同一版本组合的告警去重，扫描可继续处理其余候选。

## 符号表装载

1. **登记骨架**。先为类、接口和枚举建立类型骨架，成员随后可以引用其他模块或包的类型。候选来自 prelude、标准库、已声明依赖，以及提供文件所用命名空间的包。
2. **填充成员**。填入字段、方法、接口成员、委托和自由函数。类成员填充按类型分组，同一 partial 类型各分片保持原顺序。类型视图保留限定名和来源包，短名可见性由文件的命名空间及 `using` 决定。
3. **处理 `impl`**。记录活动候选提供的实现归属，并将 prelude 或命名空间已激活的实现合入对应导入类型。目标按 FQN 查找，找不到目标时跳过。已有的同键方法优先，新接口身份去重。实现侧代码生成以目标类型的声明限定名确定函数符号，方法体留在定义该实现的包内。

骨架和成员按两档处理。prelude 以及匹配 `using` 或外围命名空间的候选先登记，其余候选随后登记，使全限定查找能遍历完整的候选范围，同时保持短名和泛型 arity 的确定性。两个包定义同一 FQN 时，来源表保留歧义信息供使用点诊断。

导入非泛型 `public union` 时，`TsigReconcile` 从 TYPE 的 `$UnionCases` 恢复分支签名。分支签名参与骨架填充，载荷含结构体时等待类字段填充结束再计算布局。运行时通过定义包解析 `$union.<FQN>`，其中保存实际值布局和分支引用图。

## 写出依赖声明

`ZpkgDeps.Build` 从各编译单元的依赖引用收集包名、命名空间与被引用的符号键。类型检查记录源码中的外部符号，绑定树的 `DepUseCollector` 补齐通过推断得到接收者类型的调用。已知归属时只登记定义包，未知时记录扫描中该命名空间的全部提供包。`Z42C_TRACE_DEPS=1` 会报告归属不明的条目。

跨包 `impl` 成功加入方法或接口关系时，导入阶段记录提供包，确保运行时可找到方法体。普通 `using` 和未使用的清单依赖都不会生成条目。测试和基准目标还记录父包。字段编码见 [zpkg DEPS](../formats/zpkg.md#deps--依赖表)，运行时如何使用这些数据见[依赖懒加载](../runtime/lazy-loader.md)。
