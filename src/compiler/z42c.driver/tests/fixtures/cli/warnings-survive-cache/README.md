# typecheck 警告活过缓存命中

这类缺陷不动产物一个字节 —— 增量与全量的 zbc 相同，丢的只有终端上的警告行，所以判据看 **stderr**；
`test compiler incremental` 的「产物对账全绿」与「警告一条看不见」可以同时成立。

先确认冷构建报告 `W0700`，再分别检查两条警告回放路径。

- **整包命中**时，`z42c.driver/src/Build/BuildRun.z42` 在打印 `no changes; preserved` 并提前返回前，
  逐文件把缓存中的警告写到 stderr。
- **部分命中**时，`z42c.pipeline/src/Incremental/IncrementalMetadata.z42` 从缓存元数据中提取诊断，
  `z42c.pipeline/src/Session/PackageCompile.z42` 将其回填到复用的编译单元。

两个文件缺一不可：警告在 `a.z42`，可被单独改动的 `b.z42` 用来制造部分命中（`cached: 1/2`）—— 单文件工程只能试出全命中那一格。
kind = lib 是刻意的：exe 还有 Main / entry 探测，在 preserved 路径上多跑一段，与本判据无关。
analyzer 那一层诊断（不进 meta，只能靠不早退）由 `analyzer-diag-survives-cache` 守。
