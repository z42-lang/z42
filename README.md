# <img src="https://raw.githubusercontent.com/z42-lang/z42-lang.github.io/main/docs/logo/z42-icon.svg" width="32" align="absmiddle" alt="z42 logo"> z42

A **full-stack programming language** designed for simplicity, productivity, and performance.

- **z** — the last letter, standing for the final evolution
- **42** — the answer to the ultimate question

> 🚧 **z42 is under active development.** The language, compiler, runtime, and toolchain are evolving rapidly and are not yet stable for production use. Star the repository to follow progress.

- [Official website](https://z42-lang.github.io/) — Explore the language, read code examples, and get started with the SDK.
- [Playground](https://z42-lang.github.io/#playground) — Read about the upcoming browser-based editor and follow the [WebAssembly project](https://github.com/z42-lang/playground).
- [Benchmarks](https://z42-lang.github.io/benchmarks/) — Compare z42, C#, and Python on Linux x64 and in the browser, including execution time and memory use.

---

## Why z42?

z42 is designed to combine productive application development with an embeddable, performance-oriented runtime.

| Area | What z42 offers |
|---|---|
| **Language design** | Write concise programs and use types to model data, express contracts, and build reusable libraries. [Language reference][language-reference] |
| **Runtime and performance** | A common bytecode format supports multiple execution strategies in a managed runtime. The compiler and runtime optimize execution and memory use. [Runtime internals][runtime-internals] |
| **Cross-platform development** | Compile application logic into platform-independent packages and prepare them for distribution or embedding on different targets. [Publishing and export][publishing-and-export] · [Embedding reference][embedding-reference] |
| **Development workflow** | Use one extensible SDK from interactive exploration through project development, validation, and delivery. [Toolchain reference][toolchain-reference] |

[language-reference]: https://z42-lang.github.io/z42/reference/language/
[runtime-internals]: https://z42-lang.github.io/z42/internals/runtime/
[publishing-and-export]: https://z42-lang.github.io/z42/internals/toolchain/platform-export.html
[embedding-reference]: https://z42-lang.github.io/z42/reference/embedding/
[toolchain-reference]: https://z42-lang.github.io/z42/reference/toolchain/

---

## Quick Start

Install the latest nightly SDK.

**macOS arm64 and Linux x64 or arm64**

```sh
curl -fsSL https://z42-lang.github.io/z42/install-z42.sh | sh
```

**Windows x64 (PowerShell)**

```powershell
irm https://z42-lang.github.io/z42/install-z42.ps1 | iex
```

Open a new terminal to pick up the updated `PATH`, then create and run a project.

```text
z42 --version
z42 new hello
cd hello
z42 run
```

`z42 new hello` generates the starter program in `src/Main.z42` inside the `hello` project.
`z42 run` builds and runs it, printing `Hello, World!`. [Write your first program from scratch](https://z42-lang.github.io/z42/learn/getting-started/hello-world.html)

For building and testing z42 from source, see the [development setup guide](docs/internals/src/devinfra/dev-setup.md).

---

## Documentation

| What you want to do | Where to start |
|---|---|
| Write your first program and learn how to build, test, and ship an application. | [Learn](https://z42-lang.github.io/z42/learn/) |
| Look up language rules, library APIs, CLI flags, or project settings. | [Reference](https://z42-lang.github.io/z42/reference/) |
| Understand or change the compiler, runtime, or toolchain. | [Internals](https://z42-lang.github.io/z42/internals/) |
| Follow the repository's contribution and review workflow. | [Contributor and agent guide](docs/agent/README.md) |

---

## Repository Structure

```
z42/
├── src/
│   ├── compiler/          # z42 self-hosting compiler (.z42 source → zpkg)
│   ├── runtime/           # Rust VM (interp / JIT)
│   ├── libraries/         # Standard library (.z42 source)
│   ├── tests/             # End-to-end golden tests
│   ├── benches/           # Whole-program performance scenarios
│   └── toolchain/         # Launcher (z42), builder (z42b), REPL, workloads, devtools
├── scripts/               # SDK installers and xtask (build / test / package)
├── .github/               # CI workflows and composite actions
├── docs/                  # learn/ + reference/ + internals/ books, book/ site root,
│                          # agent/ rules
├── examples/              # Companion projects for the learn book, run by `xtask test docs examples`
└── AGENTS.md              # AI entry (cross-tool standard): thin pointer to docs/agent/
```

---

## License

z42 is released under the [MIT License](LICENSE).
