# <img src="docs/logo/z42-icon.svg" width="32" align="absmiddle" alt="z42 logo"> z42

z42 is a statically typed language with C#-style syntax and an embeddable runtime written in Rust.

- **z** — the last letter, standing for the final evolution
- **42** — the answer to the ultimate question

> **z42 is pre-1.0.** Nightly builds are available for experimentation, and releases may introduce breaking changes.

---

## Why z42?

| Area | What z42 offers | Read more |
|---|---|---|
| **Language design** | Write concise programs and use types to model data, express contracts, and build reusable libraries. | [Language reference](https://z42-lang.github.io/z42/reference/language/) |
| **Runtime and performance** | A common bytecode format supports multiple execution strategies in a managed runtime. The compiler and runtime optimize execution and memory use. | [Runtime internals](https://z42-lang.github.io/z42/internals/runtime/) |
| **Cross-platform development** | Compile application logic into platform-independent packages and prepare them for distribution or embedding on different targets. | [Publishing and export](https://z42-lang.github.io/z42/internals/toolchain/platform-export.html) · [Embedding reference](https://z42-lang.github.io/z42/reference/embedding/) |
| **Development workflow** | Use one extensible SDK from interactive exploration through project development, validation, and delivery. | [Toolchain reference](https://z42-lang.github.io/z42/reference/toolchain/) |

Async functions support `async`, `await`, and `sync` today. Structured task scheduling,
AOT compilation, and hot reload are planned. [Async functions](https://z42-lang.github.io/z42/reference/language/async.html) · [Design philosophy](docs/internals/src/philosophy.md)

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
