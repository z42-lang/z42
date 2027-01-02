# 嵌入 C ABI（`z42.h`）

> **代码**：`src/runtime/include/z42_host.h`、`src/runtime/src/host/`
>
> 反方向（native 代码把类型注册**进** z42）见[原生互操作契约](native-interop.md)；两边共用 `z42_abi.h` 的 `Z42Value` / `Z42Args` / `Z42Error`。

本页是**宿主开发者的契约面**：把 z42 VM 嵌进 C / C++ / Rust / Swift / Kotlin 程序时，
每个导出函数的签名、参数语义、返回码、生命周期与线程约束、以及**当前明确不支持什么**。
VM 内部怎么实现这套 ABI 不在本页。

直接运行一个 packed 应用时，初始化宿主后调用 `z42_host_run_app`，再关闭会话。需要复用已加载模块或自行解析函数时，使用 `load_bytes` → `resolve_entry` → `invoke`。从终端运行应用可以用 `z42vm <app.zbin>`。

```c
#include <z42.h>
```

宿主 API 声明位于 `z42_host.h`，可直接包含。需要组件登记或 native 模块接口时包含 `z42.h`。

嵌入所需的头文件随 **Runtime 包**（`z42-runtime-<版本>-<rid>`）发布在 `native/include/`，源码位于 `src/runtime/include/`。平台绑定和安装方式见 [workload 文档](https://github.com/z42-lang/z42/blob/main/src/toolchain/workload/README.md)。


---

## 版本与句柄

```c
typedef struct Z42Host*   Z42HostRef;     /* VM 实例 */
typedef struct Z42Module* Z42ModuleRef;   /* 已加载的 .zbc / .zbin */
typedef struct Z42Entry*  Z42EntryRef;    /* 解析后的入口 */
```

三种句柄都是**不透明**的。成功的调用返回非 NULL 句柄，调用方不得解引用、比较大小或跨进程传递。
`z42_host_shutdown` 使该会话的 Host、Module 和 Entry 句柄失效。即使已重新初始化，使用旧句柄调用会话操作也返回 `ERR_NOT_INIT`。

各平台使用同一份配置。调用方将偏移 0 的 `abi_version` 设为头文件提供的 `Z42_HOST_ABI_VERSION`，并将 `struct_size` 设为 `sizeof(Z42HostConfig)`。同一布局版本的新增字段附加在尾部，运行时只读取声明尺寸覆盖的字段。头文件和运行库的布局版本必须匹配，旧布局会在读取配置字段前收到 `ERR_BAD_CONFIG`。

---

## 初始化配置

```c
typedef enum Z42ExecMode {
    Z42_EXEC_MODE_DEFAULT = 0,
    Z42_EXEC_MODE_INTERP  = 1,
    Z42_EXEC_MODE_JIT     = 2,
    Z42_EXEC_MODE_AOT     = 3
} Z42ExecMode;

typedef void (*Z42WriteSinkFn)(const char* bytes, size_t length, void* user_data);

typedef struct Z42HostConfig {
    uint32_t      abi_version;        /* 必须 == Z42_HOST_ABI_VERSION */
    uint32_t      struct_size;        /* 必须 == sizeof(Z42HostConfig) */

    Z42ExecMode   exec_mode;

    Z42WriteSinkFn  stdout_sink;        /* NULL = 真 stdout */
    Z42WriteSinkFn  stderr_sink;        /* NULL = 真 stderr */
    void*         sink_user_data;

    Z42FileResolverFn file_resolver;
    void* file_resolver_user_data;
} Z42HostConfig;
```

| 字段 | 语义 |
|---|---|
| `abi_version` | 不等于 `Z42_HOST_ABI_VERSION` → `ERR_BAD_CONFIG` |
| `struct_size` | 调用方编译时的 `sizeof(Z42HostConfig)`。小于要求的前缀 `Z42_HOST_CONFIG_MIN_SIZE` 时返回 `ERR_BAD_CONFIG` |
| `exec_mode` | 值不在 0–5 → `ERR_BAD_CONFIG`；对应模式所需构建能力（`jit` / `aot` / `interp`）未开启或目标平台不支持 → `ERR_FEATURE_OFF`；组件来源与 AOT 镜像一致性在加载程序时校验，组件缺失、AOT 侧车损坏、包 BLAKE3 哈希失配或 `AOT` 严格模式下缺失入口镜像返回 `ERR_BAD_ZBC`。`Default`(0) 使用构建默认后端，`Interp`(1) 纯解释器，`Jit`(2) 在线 JIT，`Aot`(3) 严格全 AOT（禁止回退），`AotJit`(4) AOT 优先 + JIT 回退，`AotInterp`(5) AOT 优先 + 解释器回退（禁用 JIT） |
| `stdout_sink` / `stderr_sink` | 见 [stdout / stderr 重定向](#stdout--stderr-重定向) |
| `sink_user_data` | 原样透传给上面两个回调。一份 config 只有一个，两个 sink 共用；要分开就 init 之后用 `z42_host_set_*_sink` 各设各的 |
| `file_resolver` / `file_resolver_user_data` | 可选的[文件 resolver 回调](#文件-resolver-回调)及其宿主数据 |

程序依赖标准库或其他包时，请配置 `file_resolver`。自包含字节码可以省略回调。

> 用 C 写配置时**先 `memset(&cfg, 0, sizeof cfg)` 再填**：这是新字段向前兼容的前提。

---

## 状态码

宿主操作使用以下状态码。

```c
typedef enum Z42HostStatus {
    Z42_HOST_OK                  = 0,
    Z42_HOST_ERR_ALREADY_INIT    = 1,
    Z42_HOST_ERR_NOT_INIT        = 2,
    Z42_HOST_ERR_BAD_CONFIG      = 3,
    Z42_HOST_ERR_FEATURE_OFF     = 4,
    Z42_HOST_ERR_BAD_ZBC         = 10,
    Z42_HOST_ERR_ENTRY_NOT_FOUND = 20,
    Z42_HOST_ERR_ARG_MISMATCH    = 21,
    Z42_HOST_ERR_VM_EXCEPTION    = 30,
    Z42_HOST_ERR_FATAL           = 31,
    Z42_HOST_ERR_INTERNAL        = 99
} Z42HostStatus;
```

| 码 | 什么时候返回 |
|---|---|
| `OK` (0) | 成功。副作用：清空本线程的 last_error（`code` 归 0、`message` 变空串） |
| `ERR_ALREADY_INIT` (1) | 进程内已有活着的 VM 时再次 `initialize` |
| `ERR_NOT_INIT` (2) | 未初始化（或已 shutdown）时调用任何需要 VM 的 API，含拿失效句柄调用 |
| `ERR_BAD_CONFIG` (3) | `cfg == NULL`、`out_host == NULL`、`abi_version` 不匹配、`struct_size` 过小、`exec_mode` 越界；另外 `resolve_entry` 的 `fqn == NULL` 或非 UTF-8、`shutdown` 的 `host == NULL`也归这一档 |
| `ERR_FEATURE_OFF` (4) | 请求 `JIT` 或 `AOT`，但当前构建未开启对应 feature 或目标平台不支持 |
| `ERR_BAD_ZBC` (10) | 字节不是可解析的 `.zbc` / `.zbin`；`bytes == NULL` 而 `length != 0`；依赖包解析失败；程序准备所需组件缺失或不兼容；`AOT` 模式下发现的 AOT 镜像魔数/版本/BLAKE3 内容哈希不匹配；**IR 约束校验失败也走这一档** |
| `ERR_ENTRY_NOT_FOUND` (20) | FQN 不在模块的函数表里；`module` 句柄为 NULL；`invoke` 的 `entry` 句柄为 NULL |
| `ERR_ARG_MISMATCH` (21) | 实参个数与入口签名不符；`args == NULL` 而 `n != 0`；实参或返回值的 `Z42Value` tag 不受支持 |
| `ERR_VM_EXCEPTION` (30) | z42 侧 `throw` 跨出入口顶层；静态初始化抛异常；调用到未解析的符号（stdlib 没找到时的典型表现） |
| `ERR_FATAL` (31) | 致命 VM 错误：目前只有栈溢出。z42 代码拦不住它，`last_error` 里是带 z42 调用栈的报告。这个 VM 不能再用，先 `shutdown` |
| `ERR_INTERNAL` (99) | Rust panic 被兜住、内部锁中毒，以及其他未归类失败 |

### 详细错误信息

```c
Z42Error z42_host_last_error(Z42HostRef host);
```

`Z42Error` 来自 `z42_abi.h`：`{ uint32_t code; const char* message; }`。

- **线程局部**：拿到的是**当前线程**上一次 host API 调用留下的错误。
- `host` 参数当前不被使用，传 NULL 也可以。
- `message` 由 VM 拥有，**不要 free**；有效期只到同一线程下一次 host API 调用为止——要留就自己拷。
- 没有待决错误时 `code == 0`、`message` 指向一个稳定的空串（不是 NULL）。
- 成功调用会清空它，失败调用会设置它。所以「先判返回值，再取 last_error」这个顺序是必须的。

---

## 生命周期 API

### `z42_host_initialize_desktop`

```c
Z42HostStatus z42_host_initialize_desktop(Z42HostRef* out_host);
```

供自包含桌面应用使用。会话以当前可执行文件为定位基准，读取同目录的 `app.runtimeconfig.toml` 选择执行模式。以 `app.zbin` 为逻辑名调用 `z42_host_run_app`，依赖从 `libs/` 加载。允许在各包旁加载本机 AOT 代码，只应运行可信的发布目录。会话关闭方式与普通初始化相同。

### `z42_host_initialize`

```c
Z42HostStatus z42_host_initialize(const Z42HostConfig* cfg, Z42HostRef* out_host);
```

**进程内同时只能有一个宿主会话。** 成功时 `*out_host` 被写成非 NULL 句柄；失败时先被写成 NULL，
所以调用方不需要自己预清零。`shutdown` 之后可以再 `initialize`（可以反复循环），
但两个宿主会话**不能同时**存在——第二次会拿到 `ERR_ALREADY_INIT`。

初始化只检查执行模式的构建与平台支持，不搜索或打开执行组件库。缺库、入口及组件协议错误由 `load_bytes` 报告。

内部已串行化，从多个线程同时调用不会数据竞争；但语义上只有一个会赢。

初始化失败不更改已有宿主会话及其 stdout / stderr 回调；`out_host` 保持 NULL。

### `z42_host_load_bytes`

```c
Z42HostStatus z42_host_load_bytes(Z42HostRef host, const char* file_name,
                                  const uint8_t* bytes, size_t length,
                                  Z42ModuleRef* out_module);
```

`bytes` 可传裸 `.zbc` 或包含模块内容的 `.zbin`，缓冲只需在调用期间有效。
传入逻辑文件名后，Runtime 会通过文件 resolver 查询对应的运行配置。匿名加载传 NULL。
`out_module` 可以为 NULL。

### `z42_host_resolve_entry`

```c
Z42HostStatus z42_host_resolve_entry(Z42HostRef host, Z42ModuleRef module,
                                     const char* fqn, Z42EntryRef* out_entry);
```

`fqn` 是 NUL 结尾的 UTF-8 全限定名，两种写法都接受：

| 写法 | 例 |
|---|---|
| 点号（字节码里记录的形式） | `"Hello.Main"`、`"examples.hello.Greeter.Greet"` |
| 双冒号（可读形式，内部归一成点号） | `"examples.hello.Greeter::Greet"` |

顶层函数的 FQN 是「namespace + 函数名」，静态方法是「namespace + 类型名 + 方法名」。
空串或找不到 → `ERR_ENTRY_NOT_FOUND`。

### `z42_host_invoke`

```c
Z42HostStatus z42_host_invoke(Z42EntryRef entry,
                              const Z42Value* args, size_t n,
                              Z42Value* out_result);
```

同步调用，返回即执行完毕。注意这里**不传 `host`**——entry 句柄已经绑定了它的 VM。

- `n` 必须等于入口声明的形参个数，否则 `ERR_ARG_MISMATCH`（不做类型检查，只查个数和 tag 支持度）。
- `args` 在 `n == 0` 时可以为 NULL。
- `out_result` 可以为 NULL 表示丢弃返回值；不为 NULL 时**总会**被写入一个有定义的值——`void` 入口写入 NULL tag。
- 目前跨边界的值只支持 `Z42_VALUE_TAG_NULL` / `_I64` / `_F64` / `_BOOL`，见[当前不支持](#当前不支持)。

第一次对某个 module 的入口 invoke 时，会先跑一遍该模块合并后的静态初始化；
静态初始化失败是**粘性**的——之后每次 invoke 都报同一个 `ERR_VM_EXCEPTION`，不会拿半初始化的静态字段继续跑。

### `z42_host_poll`

```c
Z42HostStatus z42_host_poll(Z42HostRef host, Z42ModuleRef module,
                            uint32_t budget, uint32_t* out_processed);
```

非阻塞推进指定模块所属 VM 的异步任务调度器：最多处理 `budget` 个已就绪的任务续体与到期定时器，
绝不阻塞调用线程。适合需要每帧在宿主事件循环（如游戏循环、UI 主线程、WASM 宿主）中按预算推进
异步任务的场景。

- `budget == 0` 表示不限制单次排空上限，将当前所有已就绪任务一次跑完。
- `out_processed` 不为 NULL 时写入本轮实际推进的任务步数；为 NULL 时忽略该输出。
- `host` 或 `module` 无效 / 为 NULL 时分别返回 `ERR_NOT_INIT` / `ERR_ENTRY_NOT_FOUND`。

### `z42_host_shutdown`

```c
Z42HostStatus z42_host_shutdown(Z42HostRef host);
```

释放 VM 的全部状态（堆、模块表、入口表），并把配置进去的 stdout / stderr sink 摘掉。
`host == NULL` → `ERR_BAD_CONFIG`；VM 本来就没初始化 → `ERR_NOT_INIT`。

**调用 shutdown 前须等应用执行和在途的 invoke 结束。** 之后可以重新 `initialize`。

---

## 生命周期与线程模型

- **单实例**：每进程同时一个 VM。
- **调用串行化由宿主负责**。运行时内部有锁保证不出现数据竞争，但**并发调用同一个 `Z42EntryRef` 的语义是未定义的**——要并发就自己加锁。
- **sink 回调在触发输出的那条线程上同步执行**，就在 `z42_host_invoke` 返回之前。回调里不要再调 host API。
- **只有执行 `invoke` 的那条线程的输出会进 sink**。z42 程序自己起的线程写的东西不走宿主 sink。
- **`user_data` 的线程安全归宿主**：运行时只把它原样传回去，从不解引用、从不加锁。
- **panic 不跨线**：Rust panic 被兜成 `ERR_INTERNAL`，不会展开到宿主的 C 栈。

---

## stdout / stderr 重定向

iOS / Android / wasm 没有真 stdout，必须重定向。

```c
Z42HostStatus z42_host_set_stdout_sink(Z42HostRef host, Z42WriteSinkFn sink, void* user_data);
Z42HostStatus z42_host_set_stderr_sink(Z42HostRef host, Z42WriteSinkFn sink, void* user_data);
```

对外行为：

- z42 侧 `Console.WriteLine` / `Console.Write` 及 stderr 对应物统一走 sink。
- **一次写出 = 一次回调**。`WriteLine` 的换行符拼在**同一个** buffer 里一起交付，不会单独回调。
- **顺序即写出顺序**：多次 `WriteLine` 严格按 z42 程序里的调用顺序触发 sink。
- **二进制安全**：`length` 不含 NUL，buffer **不保证** NUL 结尾。回调里不要用 `strlen`。
- 回调**不得留存 `bytes`**——返回之后那段内存就不再有效，要留就拷。
- `sink == NULL`（config 里或 setter 里）= 没有宿主 sink，输出回落到进程 stdout / stderr。
  注意 setter 传 NULL 是**清空**，不是「恢复成 `initialize` 时配的那个」——要换回去就再 set 一次。
- 两个 setter 各自带自己的 `user_data`，比 config 里那个共用的 `sink_user_data` 粒度细。

移动端 facade 的惯例是绑一个累积型 sink，invoke 结束后整体取出字符串。

---

## 文件 resolver 回调

在 `Z42HostConfig.file_resolver` 提供回调，`file_resolver_user_data` 保持有效至宿主关闭。
`Z42FileRequest` 带有精确的 UTF-8 逻辑文件名和 `kind`。

| 请求类型 | 示例 |
|---|---|
| `Z42_FILE_KIND_ZPKG` | `z42.core.zbin`、包依赖清单指定的 `.zbin` |
| `Z42_FILE_KIND_ZBC` | 依赖清单指定的 `.zbc` |
| `Z42_FILE_KIND_RUNTIME_CONFIG` | `app.runtimeconfig.toml` |

回调同步使用借用的 request 和 writer。启动请求在调用线程上执行，运行期加载包的依赖时可在 VM 执行线程上调用。找到文件时调用一次 `z42_host_file_write`，它在返回前复制字节。
写入成功后返回 `Z42_FILE_STATUS_FOUND`，找不到返回 `Z42_FILE_STATUS_NOT_FOUND`，读取或写入失败返回 `Z42_FILE_STATUS_ERROR`。
回调负责来源及搜索顺序。回调报告缺失时，该文件保持未解析。读取失败或无效字节会使当前加载失败。

每次按名称加载程序都会在装配前读取对应的应用侧车。侧车的 `[runtime]` 和 `[properties]` 属于这次创建的 VM，并由它的 worker 共享。
环境变量和用户配置保持优先级。应由宿主决定的执行模式、原生加载策略与启动来源由宿主设置。
应用以 packed `.zbin` 部署。Runtime 按包内 `DEPS` 指定的精确文件名请求依赖。
应用运行期间显式加载 packed 包时，该包声明的依赖也由同一文件回调提供。
缺失的可选依赖仍可按原有延迟加载行为诊断。

---

## 运行应用

```c
Z42HostStatus z42_host_run_app(Z42HostRef host, const char* name,
                              const char* entry, size_t argc, const char* const* argv);
```

初始化时注册 `file_resolver`，再以逻辑文件名启动 packed 应用，例如 `app.zbin`。同一回调会收到应用包、可选的 `app.runtimeconfig.toml` 与包内 `DEPS` 的请求。应用入口由包指定，也可通过 `entry` 覆盖。参数经 `GetCommandLineArgs()` 交付给应用。

运行使用当前会话的执行模式和输出回调。原生 VM 在该应用的 `thread-stack-bytes` 指定的线程栈上同步执行。Wasm 在调用线程上执行。返回 `Z42HostStatus`，失败详情通过 `z42_host_last_error` 获取。每次启动创建一个程序，返回时释放该程序。应用可再次使用该会话，最后调用 `z42_host_shutdown`。

---

## 调用示例

以下回调通过逻辑文件名查找宿主已读入内存的文件。表项可来自磁盘、Android `AssetManager` 或其他资源来源。

```c
#include <z42_host.h>
#include <string.h>

typedef struct {
    const char* name;
    const uint8_t* bytes;
    size_t length;
} HostFile;

static int32_t resolve_file(const Z42FileRequest* request,
                            Z42FileWriter* writer, void* user_data) {
    const HostFile* files = user_data;  /* 以 name == NULL 结束 */
    for (; files->name != NULL; ++files) {
        if (strcmp(request->file_name, files->name) == 0) {
            return z42_host_file_write(writer, files->bytes, files->length) == Z42_HOST_OK
                ? Z42_FILE_STATUS_FOUND : Z42_FILE_STATUS_ERROR;
        }
    }
    return Z42_FILE_STATUS_NOT_FOUND;
}
```

将 `resolve_file` 设为配置的 `file_resolver`，并用 `file_resolver_user_data` 传入文件表。用 `z42_host_load_bytes` 加载应用包时传入逻辑文件名，例如 `hello.zbin`，Runtime 据此请求应用的运行配置。下载、读取和缓存依赖由宿主负责。见[可执行的桌面 C 测试](https://github.com/z42-lang/z42/blob/main/src/toolchain/workload/desktop/tests/r1_r7.c)。

---

## 链接与组件组装

选择目标 Runtime 包，按包内 `manifest.toml` 提供的归档顺序、链接参数和初始化入口链接。组件、核心和共享库使用同一构建的产物。各平台的链接方式、文件名和可用组件见 [workload 文档](https://github.com/z42-lang/z42/blob/main/src/toolchain/workload/README.md)。

桌面动态 Core 需要同包的 `z42_interp`。直接链接共享库时，加载程序前通过 `z42_component_register_shared(Z42_COMPONENT_ID_INTERP, z42_interp_init)` 登记。桌面静态归档、移动端及 WASM 的 Core 提供内置解释执行。移动端及 WASM 的静态 Core 也可登记独立的解释器分派组件。静态宿主在加载程序前调用 `z42_component_init_linked()` 登记归档携带的后端。自行组合时，若目标支持 JIT 且已链接 JIT 归档，可显式登记其工厂。

```c
#include <z42.h>
uint32_t jit_status = z42_component_register_static(
    Z42_COMPONENT_ID_JIT, z42_jit_init);
uint32_t aot_status = z42_component_register_static(
    Z42_COMPONENT_ID_AOT, z42_aot_init);
```

直接链接共享组件时使用 `z42_component_register_shared`。组件工厂及其回调须在整个进程期间有效。空工厂返回 `Z42_COMPONENT_STATUS_INVALID_ARGUMENT`，冲突登记返回 `Z42_COMPONENT_STATUS_ERROR`，重复登记同一个工厂返回 `Z42_COMPONENT_STATUS_OK`。登记不改写宿主错误槽，运行时在装配时校验构建身份和 ABI。默认静态组合的初始化入口由包清单给出。

在 iOS 真机或 C/C++ 静态嵌入场景下，通过 `z42vm --compile-aot <pkg.zpkg> --target <rid> --emit staticlib` 为入口包与依赖包生成静态归档并链接进宿主可执行文件后，在加载模块前登记每个包导出的 `Z42AotImageDescriptor` 符号（`z42_aot_image_<pkg_slug>_v1`）：

```c
extern const Z42AotImageDescriptor z42_aot_image_my_app_v1;
uint32_t img_status = z42_aot_register_static(&z42_aot_image_my_app_v1);
```

`z42_aot_register_static` 校验指针非空、对齐与 `"ZAOT"` 魔数，重复登记同一指针返回 `Z42_COMPONENT_STATUS_OK`，同一包名或同一包哈希登记不同描述符返回 `Z42_COMPONENT_STATUS_ERROR`。描述符及其引用的机器码与表在进程生命周期（或在无活跃 AOT VM 时调用 `z42_aot_clear_static()` 清理前）必须保持有效。仅当 `Z42HostConfig.exec_mode == Z42_EXEC_MODE_AOT` 时，运行时才会匹配并校验已登记的静态 AOT 镜像。

原生模块通过 `z42_native_register_static` 或 `z42_native_register_shared` 登记模块自注册入口（`Z42NativeModuleEntryFn`）。下面以静态组装的压缩模块为例。

```c
uint32_t status = z42_native_register_static(
    "z42_compression", z42_compression_module);
```

入口函数无参返回模块自身的 `const Z42NativeModule*` 描述符（动态库按统一命名 `z42_<short>_module` 导出同名入口，与静态链接共用同一自注册协议）。入口及其返回的描述符与函数表须在整个进程期间有效。登记时只记录入口指针而不立即调用，运行时在每个 VM 首次激活模块时调用入口并检查来源策略和 ABI。逻辑库名为空、包含路径分隔符、入口为空或登记冲突返回 `Z42_NATIVE_STATUS_ERROR`。相同提供方重复登记返回 `Z42_NATIVE_STATUS_OK`。原生模块的状态码独立于宿主错误槽。

CPU 采样和堆分析由可选的 profiler 组件提供。静态组装时按需调用 `z42_component_register_static(Z42_COMPONENT_ID_PROFILER, z42_profiler_init)`。CPU 采样在执行前检查组件，堆快照和保留查询在首次使用时检查。组件缺失或不兼容时报告错误。普通执行、GC 控制和运行时计数可以独立使用。

---

## 浏览器与 Node 的源码断点

### 移动端与浏览器静态组件

iOS、iOS 模拟器、Android 和 browser-wasm 运行时包提供以下组合。所有文件要来自同一 RID 和同一 SDK 构建。按照 `manifest.toml` 中的组件条目获取链接参数，组件归档放在 Core 之前。所有组合共用 `native/libz42.a`。启用调试时，额外链接并登记同目录的调试器归档。

| 组件 | 可选归档 | 静态登记 |
|---|---|---|
| 解释器分派 | `native/libz42_interp.a` | `Z42_COMPONENT_ID_INTERP`、`z42_interp_init` |
| AOT 原生执行（iOS / Android） | `native/libz42_aot.a` | `Z42_COMPONENT_ID_AOT`、`z42_aot_init` |
| JIT 优化执行（Android / iOS 模拟器） | `native/libz42_jit.a` | `Z42_COMPONENT_ID_JIT`、`z42_jit_init` |
| 堆分析 | `native/libz42_profiler.a` | `Z42_COMPONENT_ID_PROFILER`、`z42_profiler_init` |
| 调试 | `native/libz42_debugger.a` | `Z42_COMPONENT_ID_DEBUGGER`、`z42_debugger_init` |

在创建宿主前调用 `z42_component_register_static` 登记选中的工厂。注册解释器后，顶层解释帧通过该组件调度，执行状态和指令实现由 Core 管理。未注册时使用内置分派。SDK 的开发归档无需复制进应用。

原生远程调试在初始化后、模块加载前调用 `z42_host_debug_connect(host, port, timeout_ms, token)`。函数复制 32 至 128 个十六进制字符的令牌，要求端口非零且超时为 3000 至 120000 毫秒。加载时调试组件连接本机回环地址，握手失败会使加载失败。每个会话只调试一个应用，不能同时使用本地断点回调。

原生静态调试宿主先定义 `Z42_STATIC_DEBUG` 再包含 `z42.h`，登记调试组件，选择解释模式，并使用带行号的应用包。完成初始化后、加载模块前，用 `z42_host_add_breakpoint(host, "engine:/source.z42", 9, callback, cookie)` 注册断点。同一宿主使用同一组回调和上下文。回调可能在执行线程中运行，文件与函数名为仅本次调用有效的 UTF-8 字节片段。回调返回后继续执行，请勿重入虚拟机。`Z42_STATIC_DEBUG` 仅控制头文件声明。Android 默认共享库和 iOS 默认 Framework 不提供此静态调试入口。

浏览器运行时包的 `native/` 提供可重链接的静态归档。`link/link.mjs --debugger` 在同一份 Core 上链接并登记调试组件。默认模块不导出 `z42_web_breakpoint`，也不导入 `z42.debug_stop`。

浏览器远程调试使用 `await Z42VM.create({fileResolver, debug: {transport: "websocket", port: 4711, token}})`。需要启用跨源隔离的独立 Worker，先启动 IDE 调试会话。调用 `vm.dispose()` 关闭连接。

在加载带符号的 Debug 应用前，向 `new Z42VM(options)` 传入 `breakpoints: [{file: "包名:/路径.z42", line: 3}]`。未链接调试组件时设置断点会抛出 `Z42VMFeatureOff`。断点只匹配行表中的准确文件和行号。使用 `onBreakpoint(stop)` 同步接收 `file`、`line`、`column`、`functionName`。省略回调时绑定层执行 JavaScript 的 `debugger` 语句。

回调返回后解释器继续执行。不要在回调内重新进入虚拟机或销毁宿主。浏览器调试不启动 DAP 服务。

## 当前不支持

这些是**现在就会碰到的边界**，不是路线图：

| 事 | 现状 |
|---|---|
| 多 VM 实例 | 每进程一个。第二次 `initialize` 返回 `ERR_ALREADY_INIT`。`shutdown` 后可重来，但不能并存 |
| `invoke` 传 / 收 `string`、数组、对象 | 只支持 `Z42_VALUE_TAG_NULL` / `_I64` / `_F64` / `_BOOL`。其他 tag 一律 `ERR_ARG_MISMATCH` |
| 实参**类型**检查 | 只查个数和 tag 支持度，不比对声明类型 |
| 从宿主 catch z42 异常对象 | 只有 `ERR_VM_EXCEPTION` + `last_error` 里的消息串，拿不到异常对象本身 |
| 异步 / 协程式 invoke | 没有。`invoke` 一律同步；UI 线程切换由宿主自己做 |
| 运行时自动加锁 | 没有。并发调用要宿主自己串行化 |
| 卸载单个 module | 没有。只能整个 `shutdown` |

关闭宿主会释放 VM、堆和 JIT 状态。原生代码映像按进程寿命保留。宿主运行时库应至少保持映射到使用过它的线程全部退出。

链接组合代码须如实声明 static/shared 来源，提供方代码必须保留到进程退出；登记来源不是对不可信原生代码的沙箱。
