# z42.doc

## 职责
`z42 doc` 的引擎：从源码的 doc 注释建符号索引，按名字查签名、文档与 `file:line`。命名空间 `Z42.Doc`。
语法级索引只解析不做语义分析（含私有成员），按文件增量缓存；索引根下 `artifacts/doc/*.idx` 的外部条目（仓库里
Rust 运行时的索引）一并并入。命令行与打印在 z42d（`src/toolchain/devtools`）。

## 功能索引

[解析](src/Parsing/) 生成 [文档模型](src/Model/)，由 [索引](src/Indexing/)、[查询](src/DocQuery.z42)、[校验](src/DocLint.z42) 及 [渲染](src/Rendering/) 使用。

| 功能 | 入口 |
|------|------|
| 一次查询（选项 → 输出文本 + 退出码） | `DocQuery.Run(DocQueryOptions)` |
| 源文件 → 条目 | `SyntaxIndexer.IndexSource(src, file)` |
| doc 原文 → 结构化公开模型 | `DocParser.Parse(doc)` |
| 生成器专用字段和公开文本 | `GeneratorDoc.Parse(doc)` |
| 版本化旁挂文件与查询 | `DocArtifact.Write` / `Read`、`DocQuery.RunArtifact` |
| 包索引 → reference 包页 markdown | `DocMd.PackagePage(pkgName, pkgPath, ix)` |
| 名字解析 / 成员 / 搜索 | `DocIndex.Find` / `Members` / `Search` |
| 输出形态 | `DocFormat.Show` / `Outline` / `Candidates` / `SearchResults` / `Json` |
| 索引根与源文件发现 | `SourceTree.FindRoot` / `Collect` |
| 增量缓存 | `IndexCache.Build(root, files, cachePath)` |
| 外部索引（Rust 运行时条目） | `ExternalIndex.LoadDir(root, <根>/artifacts/doc, pkg, ix)` |

## 如何测试验证
```bash
./xtask test stdlib z42.doc    # tests/index.z42（Doc ID / 签名 / 可见性 / 摘要）+ tests/query.z42（解析顺序 / 轮廓 / 缓存 / 示例工程）
                               # + tests/external.z42（外部索引 / Rust 路径解析 / 过期提示）
```
`tests/fixtures/sample/` 是示例工程：演示 doc 注释写法，也是端到端查询的夹具。

## 关联文档
- 机制：[文档索引与 `z42 doc`](../../../docs/internals/src/toolchain/doc.md)
- 用法：[`z42 doc`](../../../docs/reference/src/toolchain/cli-z42.md)、[doc 注释](../../../docs/reference/src/language/doc-comments.md)

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/Model/DocItem.z42` | 索引条目（Doc ID / 种类 / 签名 / 位置 / 可见性 / doc 原文）与 `DocKind` |
| `src/Parsing/DocParser.z42` | doc 原文 → `DocComment`（摘要 / 正文 / `@tag` / 链接 / 示例），`DocComment` / `DocTag` / `DocExample` 模型 |
| `src/Rendering/DocMd.z42` | 包索引 → reference 包页 markdown（页首 / 标题 / 签名总览块 / 成员参数表 / 异常 / 示例） |
| `src/Indexing/SyntaxIndexer.z42` | AST → 条目：Doc ID、默认可见性、impl 方法并入目标类型 |
| `src/Model/DocSig.z42` | 声明 → 单行签名（含默认值的源码写法） |
| `src/Indexing/DocIndex.z42` | 条目集合与查询：四级名字解析、成员、搜索 |
| `src/Model/DocFormat.z42` | 文本 / JSON 输出 |
| `src/Indexing/SourceTree.z42` | 索引根定位、源文件遍历、按最近的清单归包 |
| `src/Indexing/IndexCache.z42` | 增量缓存（核对大小、修改时间和包名，仅复用早于缓存的文件）；条目行读写（外部索引复用） |
| `src/Indexing/ExternalIndex.z42` | 读 `artifacts/doc/*.idx`（Rust 运行时条目，`xtask build docs index` 产出）并检查过期 |
| `src/DocQuery.z42` | 查询编排 |

## 依赖关系
`z42c.core`、`z42c.syntax`。被 z42d（`src/toolchain/devtools`）以 path 依赖引用并复制进其程序目录。
