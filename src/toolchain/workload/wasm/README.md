# workload/wasm — @z42/wasm WebAssembly facade

## 职责

把 z42 VM 包成 WebAssembly + JS facade（`@z42/wasm`），供浏览器 / Node.js / wasm runtime 运行 packed `.zpkg`；
并含 wasm 平台 workload 的 appbuilder（`export`）、测试宿主与 R1–R7 契约测试。仅 interp，无文件系统。

## 功能索引

| 功能 | 入口 / 文件 |
|------|-----------|
| `Z42VM` C ABI 入口 | `../../../runtime/examples/z42/web.rs` |
| 值 / 错误 / resolver 的 JS 桥 | `platform/js/z42.js` |
| 浏览器远程调试 | `platform/js/z42.debugger.mjs` 随运行时放入 `native/`，仅在 `Z42VM.create({debug})` 时动态加载 |
| JS 入口 + TS 类型 | `platform/js/index.js`、`platform/js/index.d.ts` |
| stdlib resolver（`bundleStdlibNode` / `bundleStdlibBrowser` / `bundleApplicationBrowser`） | `platform/js/stdlib-resolver.js` |
| 发布 / 导出管线（`: WorkloadBase`） | `appbuilder/WasmWorkload.z42`、`appbuilder/export.z42` |
| 嵌入测试宿主 | `testhost/{index.html,run.js}` |
| 发行包验证 | [platform/tests/fixtures](platform/tests/fixtures) 中的 Rust 和 Node.js 宿主验证组件链接、断点与堆分析，由 `xtask package runtime --rid browser-wasm --verify` 调用 |
| Playwright R1–R7 + 嵌入语料 | `platform/tests/` |

## 基础用法

```ts
import { Z42VM } from '@z42/wasm';
import { bundleStdlibNode } from '@z42/wasm/stdlib-resolver';
import { readFile } from 'node:fs/promises';

const app = await readFile('app.zpkg');
const libraries = await bundleStdlibNode(new URL('./libs/', import.meta.url));
const vm = new Z42VM({
    fileResolver: name => name === 'app.zpkg' ? app : libraries(name),
    stdoutHandler: bytes => process.stdout.write(bytes),
});
try { vm.runApp('app.zpkg', undefined, []); }
finally { vm.dispose(); }
```

`Z42VMOptions`：`fileResolver`（函数或 `{ resolve }`）、`stdoutHandler`、`stderrHandler`；完整类型见 `platform/js/index.d.ts`。
浏览器用 `bundleApplicationBrowser(appUrl, librariesUrl)` 预取应用包、可选配置和库目录的 `files.json`。可选的第三个参数 `hasConfig` 传 `false` 时不请求配置，传 `true` 时要求配置存在，省略时允许配置返回 404。生成的页面会按实际部署内容传入布尔值。目录可来自远程服务。预取完毕后，`fileResolver` 在同步调用中返回已有字节。

```js
import init, { Z42VM } from '@z42/wasm/web';
import { bundleApplicationBrowser } from '@z42/wasm/stdlib-resolver';

await init();
const fileResolver = await bundleApplicationBrowser(
    new URL('https://cdn.example.com/app/hello.zpkg'),
    new URL('https://cdn.example.com/libs/'),
);
const vm = new Z42VM({ fileResolver });
try { vm.runApp('hello.zpkg', undefined, []); }
finally { vm.dispose(); }
```

构建与 demo：

```bash
rustup target add wasm32-unknown-unknown
./xtask build stdlib
./xtask test app wasm build      # rust-lld web + nodejs
./xtask test app wasm assets     # fixtures + stdlib + files.json
./xtask setup --os wasm        # 本地缺 Node 时（装到 artifacts/tools/node）
./xtask test app wasm smoke     # 期望 [host] hello, world
```

浏览器 demo：`platform/demo/web/index.html`，配任一静态服务器。

## Runtime 组装

默认发布的 `.wasm` 模块包含解释器和 compression。Runtime 包提供独立的静态组件，嵌入方可以按清单用它们重新链接最终模块。链接并登记 `libz42_profiler.a` 后，浏览器可使用堆分析。后台线程 CPU 采样需要提供相应线程支持的宿主。

限制：仅 interp；同步 invoke；marshal 仅 null / boolean / number / bigint；单实例；
`pkg-*/`、`js/stdlib/` 等生成物落宿主工程副本 `artifacts/intermediate/toolchain/workload/wasm/host/`，不写本目录。

## 如何测试验证

```bash
./xtask test app wasm
```

build + assets + pkg-nodejs Node smoke + headless chromium 的 Playwright R1–R7，期望 `7 passed`。
浏览器装到 `artifacts/tools/playwright-browsers/`。后端实现 [`scripts/src/test/app/wasm.z42`](../../../../scripts/src/test/app/wasm.z42)。

## 关联文档

- 跨平台契约：[平台嵌入契约](../../../../docs/internals/src/toolchain/platform-contract.md)
- 嵌入机制：[embedding.md](../../../../docs/internals/src/runtime/embedding.md) §6.2 / §11
- 构建与故障排查：[build-platforms.md](../../../../docs/internals/src/devinfra/build-platforms.md)

## 核心文件

| 路径 | 职责 |
|------|------|
| `appbuilder/` | workload handler + export |
| `template/` | `export` 渲染进用户工程的脚手架 |
| `platform/link/` | C ABI 组件注册与静态链接 |
| `platform/js/` | npm package surface（`@z42/wasm`） |
| `platform/demo/` | Node / 浏览器 hello-world demo |
| `platform/tests/` | Playwright 测试 |
| `testhost/` | 嵌入测试宿主 |
