# diag-severity-per-item

诊断按条带级别呈现。`a.z42` 有一条错误（E0401）和一条警告（W0700），`b.z42` 只有一条警告（W0607）。

- **有错的构建**：错误段只列错误，段头的条数与段内的行数一致；`a.z42` 的警告另成一段，`b.z42` 的警告照打。
  警告呈现不看 `ErrorCount`——修完错再构建，不该才第一次看到别的文件的警告。
- **无错的构建**（换上修好的 `a.z42` 之后）：两个文件的警告各成一段。

判据用跨行的子串钉住「E0401 那一行之后紧跟的是警告段」，不写列号。Host 入口（z42b）的同一件事由
`src/toolchain/builder/tests/fixtures/z42b/diag-severity-per-item` 守。

kind = lib 是刻意的：exe 的 entry 探测与本判据无关。
