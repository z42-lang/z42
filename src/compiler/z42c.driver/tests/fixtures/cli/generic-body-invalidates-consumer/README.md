# 改泛型体必须失效消费方

泛型体的特化副本写入消费方编译单元。`z42c.pipeline/src/Incremental/SurfaceHash.z42` 用
`_isGeneric` 判断哪些体需要保留在声明面指纹中。若把这里的泛型体折叠成 `{}`，只改函数体就可能
错误复用旧的 `use.zbc`，让增量构建得到 7，而同源全量重建得到 107。

夹具先确认改动使 `use.zbc` 发生变化，再逐字节对比增量与全量构建的 `gen.zbc`、`use.zbc` 和 `generic.body.zpkg`。

夹具必须让特化真的发生，三个条件缺一不可：

1. 泛型体在 `gen.z42`、实例化点在 `use.z42`（跨 CU，特化副本落消费方）；
2. 类型实参是**多字段 blob struct** `P2`（`InstNeedsOwnBody` 要求实例化布局与擦除布局不同）；
3. 被改的体真的读那个 struct 的字段（否则布局差异不进指令、改体不改产物）。

阳性对照是「改完之后消费方 `use.zbc` 必须变」：不变说明特化没发生，后面的「增量 == 全量」只是因为那次编辑没生效，恒绿。
`test compiler incremental` 的逐文件 touch 轮只追加注释、decl-touch 轮只追加**新**函数，语料里也没有跨文件 blob struct 实例化，测不到这一格。
