# zpkg 包格式

> 代码：`src/compiler/z42.package/src/`（`ZpkgWriter.z42`、`ZpkgWriterIndexed.z42`、`ZpkgReader.z42`）
> 读端：`src/runtime/crates/z42-zpkg/src/reader/`（`zpkg.rs`、`zpkg_index.rs`、`sidecar.rs`）

zpkg 把一个包的元数据和编译单元组织成一个容器。**packed** 把模块段体写入主文件，**indexed** 写入模块目录并引用独立的 `.zbc` 文件。剥离调试信息的 packed 包可以配套一个 `.zsym`，它使用同一容器头和独立的段集。

## 编码约定

多字节整数使用小端。除非另有标注，池索引是指向本文件 `STRS` 的 **从零开始的 u32** 下标。
`str` 表示 `u16` 字节长度加 UTF-8 字节。嵌入的段体沿用 [zbc 的编码](zbc.md#约定)，字符串引用使用所在容器的字符串池。

## 文件布局

### 文件头（16 字节）

| 偏移 | 字段 | 类型 | 含义 |
|---:|---|---|---|
| 0 | magic | 4 字节 | `ZPK\0` |
| 4 | major | u16 | 格式主版本 |
| 6 | minor | u16 | 格式次版本 |
| 8 | flags | u16 | 见下表 |
| 10 | sec_count | u16 | 段目录条目数 |
| 12 | reserved | u32 | 写端置零 |

| flags 位 | 含义 |
|---|---|
| 0 | `Packed`。主包置位使用 `MODS`，未置位使用 `FILE`。 |
| 1 | `Exe`。可执行包。 |
| 2 | `SymOnly`。纯符号文件。zpkg sidecar 使用 `Packed \| SymOnly`，值为 `0x05`。 |
| 3、4、5 | 插件能力位，依次为 Analyzer、Generator、Hook。 |
| 6–7 | 包类型码。0 为 lib，1 为 exe，2 为 plugin，3 为 harness。 |
| 8–15 | 写端保留为零。 |

### Section 目录

目录紧跟文件头。每条占 12 字节，包括 4 字节 ASCII tag、文件起点算起的 `u32 offset`、`u32 size`。写端从 `16 + sec_count × 12` 开始连续写入段体。

### Section 顺序

| 模式 | 固定段顺序 | 按序追加的可选段 |
|---|---|---|
| packed | `META STRS NSPC DEPS SIGS MODS` | `IMPL`、`PLGS`、`BLID` |
| indexed | `META STRS NSPC DEPS SIGS FILE` | `IMPL`、`PLGS` |
| zpkg `.zsym` | `META STRS MDBG BLID` | — |

有导出模块记录时写 `IMPL`，有携带插件时写 `PLGS`。剥离且产出 sidecar 的主包追加 `BLID`。读端按 tag 定位所需的段。

## Sections

### META — 包元数据

依次为 `str name`、`str version`、`str entry`。无入口的包使用空的 `entry`。

### STRS — 字符串池

使用 [zbc STRS](zbc.md#strs--字符串池segment-dict) 的 segment-dict 编码。packed 主包的全部模块共享一个池。indexed 主包只保留主文件各段引用的字符串，每个散装 zbc 使用自己的池。sidecar 使用独立的符号池。

### NSPC — 命名空间表

`u32 ns_count`，随后是 `ns_count` 个命名空间池索引。

### DEPS — 依赖表

`u32 dep_count`，随后依次是每条依赖：

```text
file_idx       u32                 依赖包文件名
ns_count       u16
ns_idx         u32 × ns_count      本包引用到的命名空间
sym_count      u32
sym_idx        u32 × sym_count     由该包定义的被引用符号
```

符号键为类型或自由函数的限定名，去掉泛型实参 `<…>` 与签名后缀 `$…`。

### SIGS — 全局签名表

`u32 fn_count` 后依模块及模块内函数的顺序平铺签名，条目复用 [zbc SIGS](zbc.md#sigs--函数签名) 编码。每个模块的记录用 `first_sig_idx` 和 `fn_count` 指定自己的区间。

### MODS — 模块体（仅 packed）

`u32 module_count` 后逐模块写入：

```text
ns_idx         u32     命名空间
src_idx        u32     源文件路径
src_hash_idx   u32     源码哈希
fn_count       u16
first_sig_idx  u32     在全局 SIGS 中的零基起点
func           u32 字节长度 + FUNC 段体
type           u32 字节长度 + TYPE 段体
dbug           u32 字节长度 + DBUG 段体
regt           u32 字节长度 + REGT 段体
```

四个段体复用 zbc 编码，引用主包共享的 `STRS`。没有类型记录时 `TYPE` 长度为零，缺少或剥离调试信息时 `DBUG` 长度为零。源码哈希为 `mmh3:<32 hex>`，用于增量变更检测。

### FILE — 模块目录（仅 indexed）

`u32 module_count` 后逐模块写入 `ns_idx:u32`、`src_idx:u32`、`src_hash_idx:u32`、`fn_count:u16`、`first_sig_idx:u32`、`zbc_hash_idx:u32`。

`src_idx` 指向包目录下的相对源文件路径，替换扩展名为 `.zbc` 得到对应的散装文件。运行时按完整 zbc 文件的 **BLAKE3-128** 十六进制值比对 `zbc_hash_idx` 指向的字符串。

### IMPL — 跨包 impl 块

```text
module_count   u16
每个模块：
    ns_idx      u32
    impl_count  u16
    每个 impl：
        target_idx     u32          目标类型限定名
        trait_idx      u32          接口限定名
        type_arg_count u8
        type_arg_idx   u32 × type_arg_count
        method_count   u16
        methods        method × method_count
```

模块条目按位置与 `MODS` 或 `FILE` 的模块对应，同一命名空间可以出现在多个条目中。每条 `method` 依次记录：

```text
name_idx       u32
ret_idx        u32
visibility_idx u32
flags          u8      bit0 static / bit1 virtual / bit2 abstract
min_arg_count  u16
param_count    u8
params_from    u8      变长形参的零基下标，0xFF 表示没有
params         { name_idx:u32, type_idx:u32 } × param_count
```

方法体位于所属模块的 `FUNC`。缺少此段表示没有跨包 impl 记录。

### PLGS — 携带插件表

`u32 count` 后逐条写入 `{ name_idx:u32, version_idx:u32 }`。每条标识一个随包声明的插件及其版本。

### MDBG — 调试信息（仅 sidecar）

`u32 module_count` 后逐模块写入 `ns_idx:u32`、`func_count:u32`、`frame_name_idx:u32 × func_count`、`dbug_len:u32` 及对应长度的 zbc `DBUG` 段体。模块顺序沿用主包顺序，`frame_name_idx[i]` 与本模块第 `i` 个函数的调试条目对应。

帧键形如 `Name(t0,t1)`，包含函数名与参数类型。缺少参数类型记录时使用 `?` 占位。段体内的字符串引用指向 sidecar 自己的 `STRS`。

### BLID — Build ID

固定 16 字节。写端先把主包末尾的 `BLID` 置零，对整个主包计算 **MurmurHash3 x86_128**，再将结果回填主包与 sidecar 的 `BLID`。读端比较两个已存的值来配对。

## 读写校验与版本边界

工程包读端拒绝 `SymOnly`；符号文件专用读端要求该位。主包、sidecar 都要求文件头的 major 和 minor 精确匹配读端。indexed 包引用的独立 zbc 还要通过 zbc 的版本检查。版本以[读写常量](../devinfra/format-bump.md#版本常量坐标唯一真相表)为准，zpkg 与 zbc 格式变更联动。

## 相关机制

- [跨包符号导入](../compiler/imported-symbols.md)
- [运行时包加载](../runtime/merge-retirement.md)与[调试符号](../runtime/diagnostics.md#调试符号与离线符号化)
- [格式变更与验证](../devinfra/format-bump.md)
