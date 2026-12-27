# z42.encoding

## 职责

提供严格 Unicode 编解码及 Hex、Base64、Base32 等字节与文本转换。脚本实现，UTF-8 复用 core 的字符串存储原语。

## 功能索引

公开 API 完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/encoding.html)（由源码 `///` 生成）。

| 功能 | 入口 / 文件 |
|---|---|
| 十六进制 / Base64 / Base32 | `Std.Encoding.{Hex,Base64,Base64Url,Base32,Base32Hex,Base32Crockford}` |
| Unicode 编解码 | `Std.Encoding.{Utf8,Utf16,Utf32,Encoding}` |
| UTF-8 分块读写 | `Std.Encoding.{Utf8Encoder,Utf8Decoder}` |
| UTF-16 分块读写 | `Std.Encoding.{Utf16Encoder,Utf16Decoder}` |
| UTF-32 分块读写 | `Std.Encoding.{Utf32Encoder,Utf32Decoder}` |

## 核心文件

| 文件 | 职责 |
|------|------|
| `src/Hex.z42` | `Std.Encoding.Hex` — Encode / EncodeUpper / Decode |
| `src/Base64.z42` | `Std.Encoding.Base64` — RFC 4648 §4 标准 Base64（含 `=` padding） |
| `src/AsciiDecoder.z42` | Hex、Base64 和 Base32 系列共用的解码表构造与字符校验 |
| `src/Base64Codec.z42` | Base64 和 Base64Url 共用的位转换和尾部处理 |
| `src/Base64Url.z42` | `Std.Encoding.Base64Url` — RFC 4648 §5 URL-safe Base64 |
| `src/Base32.z42` / `src/Base32Hex.z42` / `src/Base32Crockford.z42` | Base32 三个字母表变体（RFC 4648 标准 / Extended Hex / Crockford） |
| `src/Base32Codec.z42` | 三种 Base32 共用的位转换、长度计算和目标区间校验 |
| `src/Utf8.z42` | UTF-8 字节计数、字符串区间写入与字节区间严格解码 |
| `src/Utf8Encoder.z42` | 把同一字符串分次写入可复用的字节缓冲区 |
| `src/Utf8Decoder.z42` | 跨块保留最多三个未完成的 UTF-8 字节 |
| `src/Utf16.z42` | `Std.Encoding.Utf16` — `GetBytesLE/BE` + `GetStringLE/BE`；surrogate pair + 严格校验 |
| `src/Utf16Encoder.z42` | 大小端 UTF-16 分块写入，支持单字节窗口 |
| `src/Utf16Decoder.z42` | 跨块拼接码元和代理对，严格校验代理序列 |
| `src/Utf32.z42` | `Std.Encoding.Utf32` — `GetBytesLE/BE` + `GetStringLE/BE`；定宽 4 bytes/codepoint，拒 surrogate / >U+10FFFF |
| `src/Utf32Encoder.z42` | 依次写出 UTF-32 字节，支持任意大小的目标窗口 |
| `src/Utf32Decoder.z42` | 跨块拼接 UTF-32 码元并校验标量范围 |
| `src/Encoding.z42` | `Std.Encoding.Encoding` 提供 UTF-8、大小端 UTF-16 和 UTF-32 实例，供字符流使用 |

## 入口点
公开 API 的完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/encoding.html)（由源码 doc 注释生成）。

使用 `Encoding.GetByteCount` 计算目标空间，用 `GetBytes(s, destination, offset)` 写入已有数组。
目标区间和异常行为由 `tests/encoding_destination.z42` 覆盖。

`Utf32Encoder.Read` 和 `Utf32Decoder.Decode` 支持按字节分块，默认小端，构造时可选择大端。
最后一块传入 `flush = true` 检查截断。单字节窗口、字节序和失败重试见 `tests/utf32_streaming.z42`。

`Utf8` 的字符串区间按 Unicode 标量计，数组区间按字节计。分块写出用 `Utf8Encoder.Read`，
接收任意切分的字节块用 `Utf8Decoder.Decode`，最后一块传入 `flush = true` 检查截断。
示例见 `tests/utf8_ranges.z42` 和 `tests/utf8_streaming.z42`。

`Utf16Encoder` 和 `Utf16Decoder` 采用相同的分块方式，默认小端，构造时可选择大端。
字节序固定，BOM 作为普通字符保留。单字节窗口和失败后重试见 `tests/utf16_streaming.z42`。

`Hex`、`Base64`、`Base64Url` 和三种 Base32 都用 `GetEncodedLength(input.Length)` 计算编码所需的字节数。
`Encode(input, destination, offset)` 将 ASCII 字节写入已有数组并返回写入数。
`Hex.EncodeUpper` 也支持相同参数。偏移越界或空间不足时抛出 `ArgumentOutOfRangeException`，
保留目标数组原有内容。边界和填充行为见 `tests/ascii_destination.z42`。

解码时，`GetDecodedLength(text)` 校验输入并返回所需字节数。
复用已有数组时可直接调用 `Decode(text, destination, offset)`，返回值是实际写入的字节数。
输入格式错误、偏移越界或空间不足时，目标数组保持原样。示例见 `tests/decode_destination.z42`。

`Base64Url` 直接使用 `-` 和 `_`，编码不写入 `=`。解码允许省略部分或全部末尾填充，
例如 `Zg`、`Zg=`、`Zg==` 都解码成单字节 `f`。带 `+` 或 `/` 的标准变体请用 `Base64`。
两种字母表、目标区间和填充边界见 `tests/base64url.z42`。

`Base32` 和 `Base32Hex` 使用大写字母，编码长度包含末尾填充。`Base32Crockford` 不写填充，
解码时忽略连字符和大小写，接受 `I`、`L` 代表 `1` 及 `O` 代表 `0`。示例见 `tests/base32_destination.z42`。

## 如何测试验证

```bash
xtask test stdlib z42.encoding    # 本库全部 [Test]（含 tests/encoding_destination.z42）
xtask bench stdlib z42.encoding   # 编解码和写入已有数组
```

## 依赖关系

→ `z42.core`（byte / char / string / Exception / FormatException）。本包零 extern；UTF-8 经 core 的存储复制/严格字符串构造实现。

## 错误处理

非法输入抛 `Std.FormatException`：
- Hex.Decode 奇数长度 / 非法字符
- Base64.Decode 非法字符 / 长度错误 / 内部 padding
- Base64Url.Decode 非法字符 / 长度除以 4 余 1 / 内部或过量填充
- Base32 和 Base32Hex 解码时字符、分组长度或填充非法
- Base32Crockford 解码时字符非法或去除连字符后长度除以 8 余 1、3、6
- Utf8.GetString 截断 / overlong / surrogate / 超界 / 非法首字节

## 关联文档

- 用法与规则（参考手册）：[z42.encoding](https://z42-lang.github.io/z42/reference/stdlib/encoding.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)
