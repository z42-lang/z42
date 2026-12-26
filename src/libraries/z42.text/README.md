# z42.text — 文本处理库

## 职责

z42 文本处理类型。**纯脚本实现** —— 严格遵循 [`src/libraries/README.md`](../README.md)
"VM 接口集中在 z42.core" 规则，本包不声明任何 `[Native(...)] extern` 方法。

## 功能索引

公开 API 完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/text.html)。导入 `Std.Text` 即可使用。多语言搜索示例见 [search.z42](../../../examples/stdlib/text/search.z42)。

## 核心文件

| 文件 | 类型 | 说明 |
|------|------|------|
| `StringBuilder.z42` | `StringBuilder` | 可变字符串缓冲（Script-First，`string[]` 收集片段，单片段复用或 `String.ConcatParts` 批量拼接） |
| `Levenshtein.z42`   | `Levenshtein` static class | 编辑距离 + 归一化相似度（fuzzy search / 拼写纠错） |
| `Strings.z42`       | `Strings` static class | 字符串 shaping 静态工具 |
| `Unicode.z42`、`UnicodeCategory.z42` | `Unicode`、`UnicodeCategory` | 通用类别、默认大小写映射与折叠 |
| `Normalizer.z42` | `Normalizer` | NFC 与 NFD，共用递归分解、韩文音节处理和稳定的规范排序 |
| `GraphemeSequence.z42` | `GraphemeSequence`、`GraphemeCursor` | 默认扩展字素簇遍历，按原文返回片段 |
| `UnicodeData.z42`、`UnicodeSequenceData.z42` | 内部表 | Unicode 17.0.0 的属性区间和映射 |

> 正则在 [`z42.regex`](../z42.regex)，不在本包。

## 实现备注

`StringBuilder` 内部用 `string[]` 收集 Append 片段（按 2× 扩容），ToString 时
多片段经 `String.ConcatParts(parts, count)` 一次原生拼接；单片段直接返回已有不可变字符串。
空字符串追加直接返回当前构建器，
不占用片段槽，也不触发扩容。

随机访问与就地编辑成员（索引器 `this[int]` 的 setter、`Length` setter、`Insert`/
`Remove`/`Replace`）不能直接落在分段 buffer 上，故先 `ToString()` 收敛成单段字符串
再 `_setSingle` 重置为一段，单次编辑 O(n)——契合 StringBuilder「大量 Append、偶发编辑」
的使用画像。索引器 getter 走分段遍历（O(段数)），不做 collapse。

## Unicode 数据

`Unicode` 使用 [Unicode 17.0.0 字符数据库](https://www.unicode.org/Public/17.0.0/ucd/UCD.zip) 生成的表，按 [Unicode License v3](LICENSE-UNICODE.txt) 分发。生成器将原文件转换为十六进制记录。构建与运行无需下载数据库。处理单位为 Unicode 标量。默认大小写规则不根据地区变化，不做规范化。现有 `Char` 的字母和数字分类及 `string` 大小写转换保留 ASCII 语义。

在本目录执行以下命令。将官方 UCD.zip 完整解压到 `ucd`，保留 `auxiliary`、`emoji`、`extracted` 等子目录。压缩包的 SHA-256 为 `2066d1909b2ea93916ce092da1c0ee4808ea3ef8407c94b4f14f5b7eb263d28e`。

```sh
z42 run --mode jit tools/generate_unicode.z42 -- ucd src
# 重建 SDK 后，用包含新表的版本运行规范化、字素边界和逐标量核验
z42 run --mode jit tools/verify_unicode.z42 -- ucd
```

属性记录保存区间起点与通用类别，并标记 Cased 和 Case_Ignorable，用于词尾 Σ。映射记录按源码位排序，目标大于 U+10FFFF 时表示扩展表下标加 0x110000。扩展表每项存两到三个标量，最后一位为零时输出两个。升级数据版本时同步修改生成器版本检查和公开文档，检查新增条件与展开长度，重新生成并验证。

[UAX #15](https://www.unicode.org/reports/tr15/) 规范化仅使用无标签的分解映射，反向合成表排除 Full_Composition_Exclusion。用 `NormalizationTest.txt` 的五列核对 NFC 和 NFD，并验证 Part 1 未列出的标量保持原样。

[UAX #29](https://www.unicode.org/reports/tr29/) 的字素表合并 Grapheme_Cluster_Break、Extended_Pictographic 和 Indic_Conjunct_Break。枚举器一次展开标量数组，逐簇向前扫描，用 `auxiliary/GraphemeBreakTest.txt` 核对边界。完整示例见 [graphemes.z42](../../../examples/stdlib/text/graphemes.z42)。

## 如何测试验证

```bash
xtask test stdlib z42.text    # 本库全部 [Test]
```

`tests/stringbuilder_retention.z42` 检查清空和编辑收敛后的片段数组尾槽，并验证 Unicode 与快照独立性。

## 关联文档

- 用法与规则（参考手册）：[z42.text](https://z42-lang.github.io/z42/reference/stdlib/text.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)

## 依赖关系
仅依赖 `z42.core`。
