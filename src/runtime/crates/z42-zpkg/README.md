# z42-zpkg — 静态产物库

## 职责

crate 类型：VM 独立模块。由消费方直接通过 Cargo/Rust API 引用，不注册为 component，也不在运行时装入本 crate。

解析 zbc、zpkg 和 zsym，提供静态 IR、名称查询、调试记录与不可变包映像。不依赖 VM、执行后端、堆或宿主状态。

## 功能索引

| 入口 | 职责 |
|---|---|
| `src/format/` | magic、依赖记录、严格版本校验与构建标识 |
| `src/reader/` | 产物、节目录、指令、签名、类型与符号 sidecar 解析。字符串池读取和名称缓存见 `string_pool.rs`，按函数解码见 `lazy_body.rs` |
| `src/ir/` | 静态模块、函数、类型、指令与执行策略枚举 |
| `src/index/` | 字段和虚方法名称索引、类型名与型参标记查询。小表线性扫描，宽表使用保留插入顺序的索引 |
| `src/debug/` | 源位置、局部变量、DBUG 记录与帧位置查询 |
| `src/image.rs` | 可跨 VM 共享的不可变 PackageImage |

## 基础用法

组件通过 `z42_zpkg::reader` 解码，再由 `PackageImage::new` 冻结定义。运行时身份、链接缓存、初始化及执行状态属于消费方，不存入本库。

嵌入宿主从运行时的 `host` 门面取得公开接口和类型，例如 `z42::host::PackageImage`；组件库本身不承担宿主装配。

## 如何测试验证

在 `src/runtime/` 运行 `cargo test -p z42-zpkg`。本库是 workspace 默认成员，原有测试随实现迁入，完整 `./xtask test` 会执行其单元测试。

在 `src/runtime/` 运行 `cargo bench -p z42-zpkg --bench packed_decode -- <包路径>` 可测量
packed 包解码。省略包路径时使用仓内的多模块样例。默认项一次解码整个包，`lazy-load` 只装入
成员元数据、字符串池和待解码的函数体字节，`lazy-bodies` 复用
已读取的成员元数据，逐个解码并释放函数体，`lazy-all` 从包字节开始并同时保留函数签名和全部解码结果。
每项分别测量解码并释放的耗时、分配调用次数、累计申请字节（含重新分配时的新大小）、峰值存活字节
和释放前的输出存活字节。输入缓冲在采样前读取。

整包解码复用同一张按 STRS 索引访问的表。单个惰性函数体的稠密表预算为 128 KiB，超过时
仅缓存该函数实际引用的索引。预算只用于选择存储方式，不限制有效索引或整个函数的内存用量。
对比时可同时传入标准库和 `artifacts/xtask/xtask.zbin`，覆盖小表与大表路径。

在 `src/runtime/` 运行 `cargo bench -p z42-zpkg --bench name_index` 比较不同宽度下的批量建表、
逐项插入、查找命中和未命中。可在 `--` 后传入一个或多个 zpkg 路径，另行统计各包的声明字段数。

## 关联文档

- [VM 架构](../../../../docs/internals/src/runtime/vm-architecture.md)
- [产物格式](../../../../docs/internals/src/formats/README.md)
- [组件化运行时](../../../../docs/internals/src/runtime/componentized-runtime.md)

## 核心文件

`src/lib.rs` 汇总静态定义；`src/image.rs` 管理共享定义快照。测试保留在各实现同目录的独立文件。
