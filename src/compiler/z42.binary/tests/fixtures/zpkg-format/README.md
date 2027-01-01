# zpkg-format

## 职责
`.zbin` wire format 的字节级 golden fixture 集合。固化 `ZpkgWriter` 当前 emit 行为，防止 wire layout 在 minor bump 之间偷偷漂移。

每个 fixture 目录 = 一种代表性 zpkg layout：

| Fixture | 覆盖 |
|---------|------|
| `packed-minimal/`     | 单 class 单模块；packed 基础形态（META + STRS + NSPC + DEPS + SIGS + MODS + BLID） |
| `packed-multi-module/` | 多 .z42 → 同一 zpkg，MODS 按模块顺序引用 SIGS 并共享 STRS |
| `indexed-minimal/`     | FILE 提供路径和内容摘要，散装 `source.zbc` 提供完整模块，供 VM indexed 装载测试 |
| `sym-only-sidecar/`   | `FlagSymOnly` set；只含 META + STRS + MDBG + BLID（sym-only sidecar 形态）|

`IMPL` 仅出现在包含 impl 声明的包里，由编译器的包测试和跨包运行夹具覆盖。

## 如何测试验证
```bash
cargo test --test format_fixture_versions   # 防腐门：committed 字节的 header 版本 == 当前 ZPKG_VERSION_* / ZBC_VERSION_* 常量；fixture 陈旧 = 红
cargo test lazy_loader                      # packed-minimal 作 colocated-dep 搜路径的真实 zpkg
cargo test indexed_zpkg                     # 加载 indexed-minimal 的 indexed 主文件 + 散装 zbc
```

消费方：`src/runtime/tests/format_fixture_versions.rs`、`src/runtime/src/loader/lazy/lazy_loader_tests.rs`、`src/runtime/src/loader/package/loader_tests.rs` 和 `src/runtime/crates/z42-zpkg/src/reader/reader_tests.rs`。
`packed-multi-module` 也用于验证同一包内多个模块的签名解析。`sym-only-sidecar` 仅由版本防腐门覆盖。

## 维护流程
正当 wire format 变化时（minor bump）：按各 fixture 自带的 `<fixture>.z42.toml` 重新 build、覆写 `source.zbin`，`git diff` review 后连同 fixture 一起提交。配方入库是为了让重生步骤可复现。

```bash
# 前置：./xtask build compiler && ./xtask build stdlib（fixture 须由新 writer emit）
export Z42_LIBS=$PWD/artifacts/intermediate/libraries/flat/release
VM=$PWD/artifacts/build/runtime/release-dynamic/z42vm
DRV=$PWD/artifacts/build/compiler/z42c.driver/release/dist/z42c.driver.zbin
cd src/compiler/z42.binary/tests/fixtures/zpkg-format
for d in packed-minimal packed-multi-module sym-only-sidecar; do
  (cd $d && $VM $DRV -- build $d.z42.toml --release)
done
(cd indexed-minimal && $VM $DRV -- build indexed-minimal.z42.toml)   # indexed 是 dev-mode，不加 --release
cp packed-minimal/artifacts/release/dist/demo.minimal.zbin packed-minimal/source.zbin
cp packed-multi-module/artifacts/release/dist/demo.multi.zbin packed-multi-module/source.zbin
cp sym-only-sidecar/artifacts/release/dist/demo.sidecar.zsym sym-only-sidecar/source.zbin
cp indexed-minimal/artifacts/debug/dist/demo.indexed.zbin indexed-minimal/source.zbin
cp indexed-minimal/artifacts/debug/dist/source.zbc indexed-minimal/source.zbc
```

流程见 [格式 bump 清单](../../../../../../docs/internals/src/devinfra/format-bump.md) 步骤 9。

## 核心文件
| 文件 | 职责 |
|------|------|
| `<fixture>/source.z42`（或 `mod_a.z42` + `mod_b.z42`） | z42 源 |
| `<fixture>/<fixture>.z42.toml` | **构建配方** —— `[project].pack` 决定 packed/indexed，是否带 `--release` 决定 strip/sidecar |
| `<fixture>/source.zbin` | z42c 输出字节基线（regen 后 git diff = 实际格式变化）|
