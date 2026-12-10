# 测试、基准与示例目标

本页列出 [工程清单](z42-toml.md) 中测试、基准和示例目标的配置。编写用例和断言见 [编写与运行测试](../testing.md)。

`[tests]`、`[benches]`、`[examples]` 设置一类目标的发现规则和共享依赖。用 `[[test]]`、`[[bench]]` 或 `[[example]]` 声明单个目标的名字、源码和专用依赖。同类目标同名时采用显式声明。

## 测试与基准的执行方式

| 目标源码 | 执行方式 |
|----------|----------|
| 带 `[Test]` 或 `[Benchmark]` 的方法 | 运行器通过反射发现并运行用例。断言失败时返回非零退出码。 |
| 有唯一可用的 `Main` 或 `main` | 启动子进程执行编译器选出的入口，保留程序退出码。 |

如果目标既有标注用例又有 `Main`，`z42 test` 和 `z42 bench` 运行标注用例。这样同一份基准源码也能保留单独分析性能时使用的 `Main`。只有没有标注用例时才选择程序入口，此时同优先级有多个入口会报错。

示例也按可执行程序编译，从所选源码自动识别入口。

## 约定（自动发现）

```
<package>/
├── z42.toml
├── src/                              ← 产品代码
├── tests/
│   ├── foo_basic.z42                 ← 单文件测试（独立编译单元）
│   ├── bar_errors.z42                ← 同上
│   └── integration_roundtrip/        ← 多文件测试（dir-mode）
│       ├── source.z42                ← 由 include 匹配的源码，文件名可自定
│       └── _helpers.z42              ← 和同目录的源码一起编译
├── benches/                            ← 与 tests/ 同构
│   └── lexer_throughput.z42
└── examples/                          ← 与 tests/ 同构（默认只编不跑，见下）
    └── hello.z42
```

**约定规则**：

1. 默认匹配 `tests/*.z42`、`benches/*.z42` 和 `examples/*.z42`。每个顶层文件是一个目标，名字取不带后缀的文件名。
2. 多文件测试、基准或示例目录需要显式纳入。例如 `[tests]` 写 `include = ["tests/*.z42", "tests/parser/**/*.z42"]` 可添加名为 `parser` 的目录目标，并保留顶层文件目标。
3. 用 `z42 test --list`、`z42 bench --list` 或 `z42 test --examples --list` 按名称列出目标。目录目标会递归编译其中的 `.z42` 文件。段上的 `exclude` 同时作用于发现和编译，可用于跳过个别辅助文件或整个子目录。
4. 默认启用自动发现时，如果运行命令发现零个目标，但目录里还有应由本工程运行的源码，就会报错。这个检查会跳过已排除的源码、直属的 `fixtures/` 和自带 `z42.toml` 或具名 `*.z42.toml` 的直属子工程。可用 `z42 test tests/<子工程>` 单独运行子工程的测试。

## `[tests]` / `[benches]` / `[examples]` 段

在工程根的 `z42.toml` 中可以分别关闭测试和基准的约定发现。显式声明的 `[[test]]`、`[[bench]]` 仍然生效。如果工程把反射用例直接写在自身的 `[sources]` 中，零目标时仍会运行该工程自身。

```toml
[tests]
auto = false

[benches]
auto = false
```

要在默认文件目标之外增加多文件目录，可以这样写。`exclude` 作用于自动发现的目标，显式目标仍使用自己的 `include`。

```toml
[tests]
include = ["tests/*.z42", "tests/parser/**/*.z42"]
exclude = ["tests/parser/generated/**"]

[tests.dependencies]
"test-fixtures" = { path = "../test-fixtures" }
```

`[benches]` 和 `[examples]` 的字段与 `[tests]` 相同：默认发现 `benches/*.z42` / `examples/*.z42`，多文件示例目录通过 `[examples].include` 或 `[[example]].include` 纳入，也可以用 `auto = false` 关闭约定发现。

## `[[test]]` / `[[bench]]` / `[[example]]` 数组（显式覆盖）

测试、基准或示例都可以用 `include` 指定一个目标的源文件集。下面的 `compile_perf` 目标将两个目录内的文件一起编译。

```toml
[[test]]
name    = "compile_perf"
include = ["tests/perf/*.z42", "tests/perf/_lib/*.z42"]
[test.dependencies]               # 该 target 独享 dev-dep（三层合并优先级最高）
"z42.compression" = "0.1.0"

[[example]]
name = "streaming"
include = ["examples/streaming.z42"]
test = true                       # `z42 test --examples` 编译后运行（默认只编不跑）
```

示例按可执行程序编译（依赖父包公开面，不能访问父包的 `internal` 成员），默认在 `z42 test --examples` 下只编译不运行；`test = true` 会同时运行并按退出码判定，`--name <名>` 点名的示例无论该字段为何都会运行。

## 选择测试、基准和示例

```bash
z42 test --list
z42 test --name compile_perf
z42 bench --list
z42 bench --name throughput
z42 test --examples --list
z42 test --examples --name streaming
```

`--name` 精确选择目标。指定的名称不存在时，命令报告可用名称并返回非零退出码。`--list` 只列名称。

## 三层依赖合并

编译目标时合并三层依赖：

```
final_deps = [dependencies]
          ∪ [<plural>.dependencies]      (test→[tests]，bench→[benches]，example→[examples])
          ∪ [[target]].dependencies      (若该目标声明了独享 dep)
```

冲突解决优先级：`[[target]]` > `[<plural>]` > `[dependencies]`（精确覆盖广泛）。

测试或基准的依赖可以用 `path` 指向源码工程或已有的 `.zpkg`。源码工程按合并后的依赖配置构建，并携带传递源码依赖。`z42 test` 和 `z42 bench` 按部署策略把私有预编译包及其所需文件放进所选目标的产物目录，运行时可以直接加载。

**Release 产物**：`z42 build`忽略所有 `[tests]`/`[benches]`/`[examples]`/
`[[test]]`/`[[bench]]`/`[[example]]` 字段；release zpkg 元数据只含 `[dependencies]`。

## 编译产物布局

默认情况下，`z42 test` 将目标编译到 `artifacts/test-targets/<目标名>/dist/<包名>.test.<目标名>.zpkg`，`z42 bench` 使用 `artifacts/bench-targets/<目标名>/dist/<包名>.bench.<目标名>.zpkg`，`z42 test --examples` 使用 `artifacts/example-targets/<目标名>/dist/<包名>.example.<目标名>.zpkg`。清单配了 `[build] output_dir`、或属于某个 workspace 时，开头的 `artifacts/` 换成 `<output_dir>/tests`（`z42 bench` 是 `<output_dir>/benches`，`z42 test --examples` 是 `<output_dir>/examples`）。`--out-root <目录>` 可以替换这里的产物根。这些目录都在 `z42 clean` 的范围内。生成的 `.zpkg` 可以交给 `z42 test`、`z42 bench` 或 `z42 run` 直接运行。

## 清单校验（构建期，**不是诊断码**）

在同一类目标中为每个显式声明使用唯一的 `name`。测试与基准可以使用相同的名字。入口冲突在编译该目标时报告。 [错误码与清单错误](../appendix/error-codes.md)
