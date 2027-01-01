# Runtime Benchmarks (criterion)

## 职责

z42 VM 内部模块的微基准。用 [criterion](https://bheisler.github.io/criterion.rs/) 框架，自动 warmup + 多次 iter + 统计中位数与 95% 置信区间。

`cargo bench` 不会被 `cargo build` 或 `cargo test` 触发，仅在显式 `cargo bench` 时编译。

## 现有 bench 文件

| 文件 | 内容 |
|------|------|
| `interp_bench.rs` | 固定两个寄存器，对比解释器首次和预热后的调用，函数体分别含 0、16、256 次整数加法。计时排除 VM 构造、引擎绑定和销毁 |
| `vcall_bench.rs` | 无内联缓存时的虚调用解析，覆盖原生值的原名、参数个数后缀、去后缀及 Std.Object 回退 |
| `gc_cycle_bench.rs` | GC 环回收、根标记和 STW 软引用复活，覆盖大量独立目标、长链与宽对象图 |
| `gc_handles_bench.rs` | 稀疏和密集强句柄的根枚举与分代 minor 回收，以及强弱句柄分配和释放 |
| `gc_soft_cap_bench.rs` | 批量分配后的 full GC 停顿及软上限下的堆占用 |
| `package_registration_bench.rs` | 入口符号登记、依赖包首次与重复登记、打包依赖的解码和登记、初始化失败后访问无关符号的屏障开销 |

## 运行

```bash
xtask bench vm                       # Cargo 清单声明的 Criterion targets
xtask bench vm --quick               # 快速模式
xtask bench vm --base <base-tree>     # 同 runner 的 base/head 对比
xtask check bench-vm                 # 用小型 Cargo 夹具验证构建、参数和退出码传播
```

### 从类声明装配类型

在 `src/runtime` 运行内部微基准，直接调用包内类型装配入口 `build_package_type_registry`。它与 `package_registration/types_1024` 的测量边界不同，后者使用已建好的类型描述符。

```bash
cargo test --locked -p z42 --profile release-dynamic --lib vm_cost_type_assembly -- --ignored --nocapture
```

输入为不含函数的模块，按派生类在前、基类在后的顺序声明。固定 1024 个类，比较链长 1、16、128；另测 8 个独立类，以及链长 16 且每条链的根声明一个字段的情况。计时包含排序、布局和描述符构建，排除输入构造、上一次结果销毁和校验。预热一次后输出 101 次装配耗时的中位数，单位为纳秒。

### 打包依赖

`packed_register` 只计已解码依赖的注册时间，`packed_load` 包含公开接口解码和注册，`packed_load_and_drop` 还包括销毁 VM 的时间。`packed_direct` 通过 `load_module_bytes_into_vm` 直接加载并注册。所有场景均排除输入文件读取和 VM 创建。默认使用多模块夹具，也可将 `Z42_BENCH_PACKAGE` 设为本地 `.zbin` 路径。对比时两侧使用同一份输入。

在 `src/runtime` 下执行以下命令，单独测量两条加载路径从解码开始到注册完成的分配次数、累计分配量、峰值和仍存活的堆分配，统计时 VM 仍然存活。计时实验关闭 `dhat-heap`。

```bash
cargo bench -p z42 --features dhat-heap --bench package_registration_bench -- packed --test
```

## 结果位置

- 文本输出：终端
- 原始数据：`artifacts/reports/benches/criterion/<bench-id>/{new,base}/*.json`（xtask 设置共享 `CRITERION_HOME`）。没有 HTML 报告：`Cargo.toml` 里 criterion 只开了
  `cargo_bench_support`，没开 `html_reports`

## 设计约定

- 每个 bench 文件 ≤ 200 行
- 用 `criterion::black_box` 防止 LLVM 优化消除被测代码
- 名称用 `<area>/<scenario>_<size>` 风格（如 `interp/arith_loop_1k`、`gc/alloc_small`）
- 同一 bench 文件内的 group 用 `criterion_group!` 聚合
- 不在 bench 中跑 IO（避免抖动）；如需 .zbc 输入，用 `include_bytes!`

## 与 baseline 的对比

criterion 原生 `--save-baseline` / `--baseline` 做同 runner 对照（CI 见 `.github/workflows/bench-pr.yml`）；端到端场景与 baseline diff 用 `xtask bench --diff`（`xtask bench -h`）。

## 待办
- 解释器循环回边与条件分支派发
- `.zbc` 解码吞吐 bench

## 关联文档

- 怎么跑（实现内幕）：[性能基准与回归门禁](../../../docs/internals/src/devinfra/benchmarking.md)
