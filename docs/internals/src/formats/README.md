# 产物格式

zbc（字节码）、zpkg（包）、IR —— **编译器与运行时之间的协议**：z42c 产出、z42vm 消费。
两边的人都要查，所以独立成部分。

| 格式 | 是什么 | 权威实现 |
|---|---|---|
| [zbc](zbc.md) | 单个编译单元的字节码 | `src/compiler/z42.package/src/BinaryFormat/` ↔ `src/runtime/crates/z42-zpkg/src/reader/` |
| [zpkg](zpkg.md) | 包元数据、模块段体或独立 zbc 的目录，以及可选的调试符号容器 | `src/compiler/z42.package/src/ZpkgWriter.z42`、`Package/Writing/ZpkgIndexedWriter.z42` ↔ z42 和 Rust 读端 |
| [IR](ir.md) | 指令集与类型映射 | `z42.package/src/Ir*.z42` |

## strict-pin：没有跨版本兼容

**z42vm 精确匹配 writer 的 major + minor**，不匹配直接拒读——没有 fallback、没有兼容层。
需要重建工具链或 fixture 时，按下面的格式变更清单操作。

> 格式 bump 的完整 checklist（改哪些文件、commit 前自检命令）与 bump 后本地重建 / 重生 fixture，
> 都在书里：[格式 bump：清单与本地验证](../devinfra/format-bump.md)。
