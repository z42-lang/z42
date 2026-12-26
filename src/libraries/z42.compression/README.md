# z42.compression

## 职责

提供 Gzip / Zlib / Deflate / Zstandard / Brotli / LZ4 压缩原语（`Std.Compression`）与 Tar / Zip 归档读写（`Std.Archive`）。原生实现位于独立 `cdylib`（`libz42_compression.{so,dylib,dll}`），经 native 扩展加载器按需载入。

## 功能索引

完整公开 API 与不支持项见 [z42.compression 参考页](https://z42-lang.github.io/z42/reference/stdlib/compression.html)（由源码 `///` 生成）。

| 功能 | 入口 / 文件 |
|---|---|
| 单次压缩 / 解压 | `Std.Compression.{Gzip,Zlib,Deflate,Zstd,Brotli,Lz4}`（`src/*.z42`） |
| 流式压缩管线 | `Gzip` / `Zlib` / `Deflate` / `Zstd` 的 `WrapWrite` / `WrapRead`（`src/CompressionEncoderStream.z42`、`src/CompressionDecoderStream.z42`） |
| Tar / Zip 归档 | `Std.Archive.Tar` / `Std.Archive.Zip`（`src/Tar.z42`、`src/Zip.z42`） |
| 压缩级别与异常 | `src/Compression.z42`、`src/CompressionException.z42`、`src/DecompressionLimitException.z42`、`src/ArchiveException.z42` |

## 基础用法

```z42
using Std.Compression;

byte[] compressed   = Gzip.Compress(original);          // default level 6
byte[] decompressed = Gzip.Decompress(compressed);
byte[] best         = Gzip.Compress(original, 9);

byte[] zstdEnc = Zstd.Compress(original);                // default level 3
byte[] zstdDec = Zstd.Decompress(zstdEnc);
```

处理不可信输入时可调用 `Gzip.Decompress(data, maxBytes)` 或 `Brotli.Decompress(data, maxBytes)`。上限按解压后的字节数计算，可取零。超过上限抛 `DecompressionLimitException`，不返回部分明文。需要配套的原生压缩模块。输入长度、解码器工作内存和 `WrapRead` 不受此设置限制。

## Pipeline (Stream-based)

```z42
using Std.IO;
using Std.Compression;

// Compress straight into a destination Stream:
MemoryStream dest = new MemoryStream();
Stream enc = Gzip.WrapWrite(dest);          // default level
enc.Write(plaintext, 0, plaintext.Length);
enc.Close();                                 // emits gzip footer
byte[] compressed = dest.ToArray();

// Decompress straight from a source Stream:
MemoryStream src = new MemoryStream(compressedBytes);
Stream dec = Gzip.WrapRead(src);
byte[] plain = dec.ReadAllBytes();
```

Same `WrapWrite / WrapRead` shape on `Zlib`, `Deflate`, `Zstd`. Future
`FileStream` / `NetworkStream` slot in transparently — no API change.

## Archive

```z42
using Std.Archive;

// Read existing zip:
ZipEntry[] entries = Zip.Read(zipBytes);
byte[] hello = Zip.ExtractFile(zipBytes, "hello.txt");

// Extract all entries to a directory:
int n = Zip.ExtractAllTo(zipBytes, "destDir");
// 自动 mkdir-p 父目录 + 目录条目 + Zip-Slip 防御。

// Tar write（Zip 写入用 Zip.Write(ZipEntry[])）:
TarEntry[] entries = new TarEntry[] {
    new TarEntry("readme.txt", contentBytes, 0644),
};
byte[] tarBytes = Tar.Write(entries);

// Tar extract to filesystem:
//   tar -xzf foo.tar.gz -C dest 等价 z42 流程
byte[] tarBytes = Gzip.Decompress(File.ReadAllBytes("foo.tar.gz"));
int n = Tar.ExtractTo(tarBytes, "dest");
// 自动 mkdir-p 父目录、设置可执行位、防御 ../ 路径穿越（Zip Slip）。
// in-memory buffered；真流式 pipeline 见 compression.md「不支持」。
```

See [z42.compression](https://z42-lang.github.io/z42/reference/stdlib/compression.html)
for the full API + unsupported items.

## 核心文件

| File | Type | Role |
|------|------|------|
| `Gzip.z42` / `Zlib.z42` / `Deflate.z42` / `Zstd.z42` / `Brotli.z42` / `Lz4.z42` | `static class` (`Std.Compression`) | one-shot `Compress` / `Decompress`；Gzip / Zlib / Deflate / Zstd 另有 `WrapWrite` / `WrapRead` |
| `CompressionEncoderStream.z42` / `CompressionDecoderStream.z42` | `Stream` subclasses | Stream pipeline shared by the formats |
| `Compression.z42` | `static class Compression` | level constants (`Fastest` / `Default` / `Best`) |
| `Tar.z42` / `Zip.z42` | `static class` (`Std.Archive`) | archive read / write / extract |
| `Exceptions.z42` | exceptions (namespace `Std`) | compression / archive errors |

## 如何测试验证

```bash
xtask test stdlib z42.compression
```

## 关联文档

- 用法与规则（参考手册）：[z42.compression](https://z42-lang.github.io/z42/reference/stdlib/compression.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md)
