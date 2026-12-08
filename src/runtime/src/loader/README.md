# loader/

## 职责

编排包的定位、读取、合并、惰性加载与加载上下文生命周期，以及 native 库候选路径、装入与代码寿命。二进制格式和解码由 z42-zpkg 提供，类型组装与链接状态由 metadata 提供。

## 功能索引

| 入口 | 职责 |
|---|---|
| `native_library.rs` | 原生库开库、路径策略、每 VM 映像缓存、符号解析与 Tier 1 注册入口；装载事务归 interop::install |
| `native_policy.rs` | 每 VM 原生代码来源许可、搜索目录与程序私有 native 目录（入口程序所在目录，只供程序按名请求的库），拒绝发生在探测、入口调用和缓存复用之前 |
| `decode.rs` | Z42 程序解码、会话缓存入口与 LazyLoader 默认构造 |
| `file_resolver.rs` | 宿主按逻辑文件名读取代码与启动配置 |
| `dependency_candidates.rs` | 按包声明与导入命名空间发现惰性加载候选 |
| `eager.rs` | 沿包声明和命名空间读取传递依赖，复用启动期去重登记 |
| `program.rs` | 根据文件回调或显式目录准备 prelude、启动依赖和惰性候选，在 availability 折叠后更新执行索引 |
| `prelude.rs` | 按显式搜索路径读取首个可用的标准前奏包 |
| `ffi.rs` | static/shared native 链接登记（声明在 `../../include/z42_native.h`，经 `loader` 根再导出），不操作 host 会话或错误槽 |
| `code.rs` | 通用原生映像装入、规范路径缓存、符号访问和进程代码保活；不解析消费者 ABI、不创建 VM 实例 |
| `native_paths.rs` | 组件和独立运行时库共用的通用搜索目录策略；运行时目录在前，程序私有 native 目录排最后 |
| `linked_modules.rs` | 任意合法逻辑库名的已链接自注册模块入口（`NativeModuleEntry`）与组合根入口查询及 `z42_<short>_module` 命名规则，先于动态候选；不维护具体库白名单 |
| `state.rs` | `LoaderState`：每 VM 惰性加载器、上下文、初始化队列与 VFS 依赖 |
| `fusion_inputs.rs` | 私有融合输入与惰性输入来源 |
| `package/` | VFS 读取、DecodedProgram、模块合并和执行索引准备 |
| `locate/` | namespace 候选索引、依赖定位及 probing 展开 |
| `lazy/` | 惰性包加载、符号路由、注册和调试符号 |
| `context_gc.rs` | 用弱引用访问上下文注册表，提供 GC 快照和清扫后的回收 |
| `image_cache.rs` | 会话级 zpkg 解码缓存，同一内容的并发加载共享解码与包定义，分发时为静态构造器准备每 VM 初始化状态 |
| `contexts.rs` | ContextRegistry、assembly 身份和惰性卸载关联 |
| `runtime/mod.rs` | 包和符号查询，通过装配注入的入口发布加载事件 |
| `runtime/modules.rs` | 安装启动包、登记依赖与惰性加载候选 |
| `runtime/contexts.rs` | RuntimeLoader 的上下文生命周期和反射查询，内部管理注册表锁 |
| `availability.rs` | 加载期可用性折叠 |

## 基础用法

反射的精确类型名通过 `RuntimeLoader::resolve_type` 查询。入口模块优先，未命中时再解析包依赖。已载探测保留独立入口，适用于只读取现有注册的调用方。函数同理：反射与原生回调按名取函数走 `RuntimeLoader::resolve_function`（入口模块的定义优先，其次是包），`try_lookup_function` 只查包。

按需加载发现同名冲突时记录精确名字，并置位所属 VM 函数表的冲突标记。解释器和 JIT 用该标记筛选需要精确查询的调用。

嵌入 VM 保留宿主的 `FileResolver`。应用显式载入 packed 包后，加载器按包内文件名通过该回调解析依赖。包本身可来自应用指定的 VFS 路径或字节。

常用入口为 `decode_program_file`、`decode_program_bytes`、`merge_modules` 和 `LazyLoader`，从 `z42::loader` 导入。
`ModuleSearch.Dirs` 从所属 VM 的加载器查询当前目录快照，worker 共享同一结果。
桌面启动层用 `locate::search_paths` 从入口、额外路径和 libs 构造目录，再交给 VM 的内部文件启动入口。嵌入的托管包依赖通过 `FileResolver` 读取。

包解码产出验证过的类型注册表和执行索引，入口准备直接使用它们。依赖各自登记，可用性折叠后按需更新索引。

块索引准备在实际重算每个函数的融合侧表时才读取输入。应用的加载与重载使用同一份融合设置，
会话包缓存共享函数定义并为每个 VM 重建融合侧表。独立解码入口在需要融合时读取进程默认值。

## 如何测试验证

仓库根运行 `./xtask test runtime`。定向验证：

```bash
(cd src/runtime && cargo test --workspace loader:: -- --test-threads=1)
```

## 关联文档

加载与链接顺序见 [VM 总体架构](../../../../docs/internals/src/runtime/vm-architecture.md)，上下文与卸载契约见 [加载上下文](../../../../docs/internals/src/runtime/load-context.md)。

## 核心文件

`mod.rs` 汇总加载入口；各子目录实现与原有测试同目录组织。包定位、读取、初始化准备和卸载协议的先后关系由既有调用流程保持。

路径服务只在请求具体库时运行。`native_library::open_library` 是内部入口，在执行 OS 装载前检查 PAL 支持；iOS/WASM 不支持脚本 native 动态库。可信运行时组件由部署适配器校验后请求 code 装入，不借此扩大脚本权限。格式解码归 z42-zpkg，各消费者负责自己的描述符和身份校验。

模块限定调用首次使用时才请求代码与自描述入口；目录查询不装库。独立模块的 ABI 校验和每 VM 状态归 interop，loader 不点名 compression 等库。
