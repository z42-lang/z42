# 程序集加载流程与 AssemblyLoadContext

> 当前实现见本页。[加载上下文设计](load-context-design.md)说明跨 ALC 依赖绑定和回收策略的设计取舍。

**加载入口决定谁选择 ALC。** 程序启动和 `ModuleLoader` 使用宿主的执行环境。显式加载时由调用者指定
请求方，解析器可以返回属于另一个上下文的程序集。`PluginInstance` 为每个插件版本创建自己的上下文。
同一 VM 内所有上下文共享一个托管堆。

## 加载入口与归属

| 加载入口 | 谁决定归属 | 依赖如何处理 | 调用 `SubscribeResolving` 登记的回调 |
|---|---|---|---|
| 主程序、标准库、启动及按需依赖 | VM，生命周期随 root | 启动时登记或按需解析，保留各包的执行身份 | 否 |
| `ModuleLoader.Load(path)` / `LoadBytes(bytes)` | 宿主 VM，生命周期随 root | 通过宿主加载器解析依赖，发布类型和函数 | 否 |
| `ctx.Load(path)` | 第一个返回程序集的解析器决定结果，全部未命中时归 `ctx` | 直接加载遵循 `LoadFromPath` 的规则，回调也可复用已有程序集 | 仅请求方的回调 |
| `ctx.LoadFromAssemblyName(name, minimum)` | 优先复用 `ctx` 内的程序集，其次采用解析器返回的程序集 | 按入口清单名和数字版本匹配，不自动读文件 | 本地没有绑定时调用 |
| `ctx.LoadFromPath(path)` | 调用者指定的 `ctx`，包括 `Default()` | `Default()` 发布到宿主，私有上下文只解码入口 | 否 |
| `ctx.Load(path, true)` / `ctx.LoadFromPath(path, true)` | 直接加载时归指定的可卸载 ALC | 将同目录清单依赖链接进入口 | 仅 `Load` 询问入口解析器 |
| `ctx.Load(path, shared)` | 入口归请求方，契约归原 ALC | 按清单包名复用一个契约，其余依赖按同目录规则处理 | 先询问入口解析器 |
| `ctx.LoadWithSharedDependencies(path, resolver)` | 入口归请求方，共享依赖保留原 ALC | 回调返回已加载程序集或回退到同目录 | 先询问入口解析器 |
| `ctx.Load(path, resolveDependency)` | 入口未被接管时归 `ctx` | 允许为每个依赖文件名指定路径，仍链接为一个程序集 | 先询问入口解析器 |
| `new PluginInstance(assembly, className)` | 已有程序集的所有者 | 直接使用已加载的程序集 | 否 |
| `new PluginInstance(path, className)` / `Reload` | 包装器为新版本创建 collectible ALC | 将入口和可找到的同目录清单依赖链接为一个私有模块 | 否 |

### 从请求到登记

```text
程序启动 / ModuleLoader ──→ 宿主执行注册表 ──→ 按符号查找类型和函数

ctx.Load(...) ──→ 依序执行 ctx 的入口解析器
                     ├─ 返回 Assembly ──→ 保留其原有 LoadContext，结束
                     ├─ 抛出异常 ──────→ 传播异常，结束
                     └─ 全部返回 null 或无订阅 ──→ 根据参数选择直接加载方式

直接加载
  Load(path) 或 LoadFromPath(path)             → 私有上下文只解码入口，Default 走宿主注册
  Load(path, true) 或 LoadFromPath(path, true) → 递归查找同目录依赖
  Load(path, shared)                          → 按清单包名共享指定程序集
  LoadWithSharedDependencies(path, resolver)  → 回调选择已有程序集，null 时查同目录
  Load(path, resolveDependency)                → 回调选择依赖路径，null 时查同目录
                                                ↓
                                  链接完成后调用 ContextRegistry.load_linked

new PluginInstance(path, className) → 新 ALC → LoadFromPath(path, true) → 激活
new PluginInstance(assembly, className) → 校验程序集和所属 ALC → 激活
```

托管入口在 `src/libraries/z42.core/src/Runtime/AssemblyLoadContext.z42`，回调顺序由同目录的
`AssemblyResolvers.z42` 决定。VM 侧的 `src/runtime/src/loader/runtime/contexts.rs` 中，
所有直接加载都通过 `__lctx_load_path` 调用 `load_context_program`。上下文决定归属，
链接选项决定是否处理依赖，回调只在处理依赖时选择来源。
如果回调调用了 `shared.LoadFromPath(path)`，实际登记发生在该次直接加载中，外层 `ctx.Load` 只返回结果。

### 启动和动态执行

1. `loader/program.rs` 的 `prepare_startup` 保留入口模块，准备预加载包和按需加载候选。
   文件系统模式通常先加载 prelude，再按需解析依赖。启用预加载时会先读取传递依赖。
2. `loader/runtime/modules.rs` 的 `install_startup_packages` 安装加载器，先登记入口的符号，
   再逐包登记已解码的依赖。首次使用其他符号时由[依赖懒加载器](lazy-loader.md)查找所属包。
3. 运行中调用 `ModuleLoader.Load` 或 `LoadBytes` 会走 `reload_module`，让宿主可按名称找到新增符号。
   嵌入宿主也可以提供 `FileResolver`，按逻辑文件名供给依赖字节。它负责从哪里读取，不能指定 ALC。

**宿主包身份。** `Default()` 是 ID 为 0 的常驻上下文。除预置的 `root` 外，入口、启动依赖、
已实际加载的惰性包、`ModuleLoader.Load`、`LoadBytes` 与 `Default().LoadFromPath` 登记的具名 zpkg
都可按清单名查询。尚未加载的候选文件不参与枚举。宿主程序集只记录实际注册成功的类型编号和自由函数名，
反射从当前执行表取描述符，重名冲突中落选的类型不会被当成该包的声明。裸 zbc 没有清单身份。

### 如何核对加载结果

- 从 `assembly.LoadContext.Id` 读取实际所有者。通过 `Assembly.LoadContext` 得到的句柄可能与原句柄不同，
  应按同一 VM 内的 `Id` 比较。名称可重复。
- 从 `plugin.LoadContext` 或 `plugin.ContextId` 查插件版本。入口及一起链接的依赖只有一个程序集记录。
- `ctx.GetAssemblies()` 只枚举归该上下文所有的记录。普通加载按清单名绑定，内容和依赖绑定相同时复用，
  冲突时拒绝加载。用 `ctx.LoadFresh(path)` 在可卸载上下文内加载独立副本。副本可枚举，不参加按名查找。
- 需要卸载时，对可卸载的实际所有者调用 `Unload()`。请求方卸载不会连带卸载回调返回的其他 ALC。
  `CreateCollectible` 创建的活动上下文即使没有引用也不会自动卸载。用数字 ID [查询保留路径](#查询阻止卸载的引用链)可避免诊断工具长期保存句柄。

## GC 回收适配边界

上下文身份、关联表与回收适配归 Loader。VM 装配时把 Loader 提供的回收服务交给堆。
标记完成时，GC 对已进入 Unloading 的上下文取快照。完整清扫或增量 major 的最后一个清扫切片结束时，
GC 在暂停期间遍历幸存对象，回收快照中没有被保留的上下文。快照及提供方只持有注册表的弱引用。
GC 与保留路径诊断共享不可变的归属索引。仍有读者时，注册表通过写时复制发布变更，
因此清扫切片之间新增的程序集和卸载请求不会进入旧快照。确定回收名单后，GC 先释放本轮快照再删除索引项。

## 对外 API（z42）

| 类型 | 成员 | 说明 |
|------|------|------|
| `Std.Runtime.AssemblyLoadContext` | `Default()`（静态） | 永驻 root 上下文 |
| | `protected AssemblyLoadContext(name, automatic = false)` | 子类构造器（可继承），对标 .NET 自定义 ALC 模式 |
| | `protected virtual Load(AssemblyRequest)` / `OnUnloading()` | 子类解析钩子与实例级首次卸载清理钩子 |
| | `CreateCollectible(name)`（静态） | 创建可卸载上下文，支持 `using var` 在作用域结束时调用 `Dispose()` 请求卸载 |
| | `CreateAutomatic(name)` | 按外部可达性回收，不支持长期订阅 |
| | `GetActiveContextIds()` | 按创建顺序返回活动上下文编号，含 Default，不保留句柄 |
| | `LoadFresh(path, includeLocalDependencies = false)` | 跳过入口解析，加载独立副本 |
| | `LoadResolved(path, resolver, fresh = false)` | 同次加载可混用路径、共享和拒绝策略 |
| | `Id` / `GetUnloadDiagnostics(id)` | 用 VM 内编号查询卸载状态和保留边（亦可通过 `Std.Diagnostics.Heap` 调用） |
| `Std.Runtime.PluginInstance` | `Instance` / `Invoke` / `Reload` / `Unload` | 宿主堆上的有状态实例 |
| `Std.Runtime.AssemblyLoadContext` | `Name` / `IsCollectible`（实例属性） | 名字 / 是否可回收 |
| | `Load(zpkgPath) -> Assembly`（实例） | 先询问解析器，全部未命中时直接加载 |
| | `SubscribeResolving(resolver) -> IDisposable` | 按上下文登记可撤销的解析器 |
| | `LoadFromAssemblyName(name)` / `LoadFromAssemblyName(name, minimum)` | 按包名解析，省略最低版本时使用 `0.0` |
| | `LoadFromPath(zpkgPath) -> Assembly` | 跳过回调，直接加载到当前上下文 |
| | `Load(path, includeLocalDependencies)` | 先解析入口，未命中时按选项加载 |
| | `Load(path, sharedDependency)` | 共享一个契约程序集，按包内名称匹配 |
| | `LoadWithSharedDependencies(path, resolver)` | 为清单依赖返回已加载的程序集 |
| | `Load(path, resolveDependency)` | 为本次加载的清单依赖指定文件路径 |
| | `LoadFromPath(path, includeLocalDependencies)` | 直接加载，可将同目录依赖和入口链接为一个程序集 |
| | `GetAssemblies()`（实例） | 已载入的 assembly |
| | `Unload()`（实例） | 标记 Unloading，触发一次 `OnUnloading()`，GC 惰性回收（root 抛 `InvalidOperationException`）——见下「卸载 / 回收」 |
| `Std.Reflection.Assembly` | `Name` / `IsCollectible` / `LoadContext` / `GetTypes()` | zpkg 的运行时反射投影 |
| `Std.Type` | `IsCollectible` / `Assembly`（新增） | 镜像 .NET `Type.IsCollectible` / `Type.Assembly`；root 类型恒 `false` |

> **语言约束**：z42 stdlib 无静态属性先例，静态成员（`Default` / `CreateCollectible`）用
> extern **方法**，实例 getter 用 extern **属性**——与 `Std.GC` 一致。故 `Default()` 是方法调用。

## 机制 / 实现

### ContextRegistry 与无锁归属（`loader/contexts.rs`）
`VmCore.loader.context_registry: Mutex<ContextRegistry>` 持两张表：`contexts`（按 `ContextId` 索引：
name / is_collectible / assemblies）+ `assemblies`（按 `AssemblyId` 索引：name / context /
owned `Module`）。root context(0) + root assembly(0) 由 `ContextRegistry::new()` 预置。
`TypeDesc.owner_assembly` 在既有 6 字节 padding 中内联 4 字节原子槽 `AssemblySlot`（零结构体增长），默认 `AssemblyId::ROOT`，在 `load_linked` 发布可回收程序集时写入所属 `AssemblyId`；热路径判定类型归属与 `typeof(T)` 元数据查找直接无锁读取，无需维护全局反向哈希表或竞争注册表锁。
`AssemblyLoadContext` / `Assembly` 经 `NativeData::LoadContextHandle` / `AssemblyHandle` 携句柄；用户子类通过 `protected AssemblyLoadContext(name, automatic)` 经 `__lctx_init` 在私有 `_handle` 槽位持有底层 `LoadContextHandle` 并将子类实例弱引用注册到 `projection`，兼顾 GC 可达性追踪与零 `ScriptObject` meta 字变更。

### 可回收程序集的 `Default` 标准库回退与 JIT 回收

可回收程序集在执行 `Call`、`ObjNew`、`VCall`、只读 `StaticGet`、`IsInstance` 与 `AsCast` 时，若目标符号属于未被本模块或导入表遮蔽的 `Std.*` 标准库框架，自动回退到常驻 `Default` 宿主模块执行（镜像 .NET 子 ALC 回退 `System.*` 的语义）；非 `Std.*` 宿主类与跨上下文对象仍严格隔离，不发生同名串用。

每个可回收程序集在执行层拥有按 `AssemblyId` 隔离的独立 `OptimizingTier`（Cranelift JIT + OSR），热方法与热循环可直接晋升到原生机器码，无需退回纯解释执行。GC 回收可卸载上下文时同步调用 `reclaim_assembly_plans`，销毁该程序集对应的 JIT 引擎并释放其可执行代码页（`munmap`），同时随 `Module` 析构释放只读 `RMET` `mmap` 映射，确保反复加载/卸载零原生内存泄漏。

每个表项只弱引用其托管对象。只要调用方持有该对象，`assembly.LoadContext` 会返回原上下文，
`type.Assembly` 和 `context.GetAssemblies()` 也会返回同一程序集对象。可以用
`Object.ReferenceEquals` 验证。托管对象被收走后，下次查询可以重新创建它。
同一路径的两次直接加载拥有不同程序集编号，仍是两个独立声明。

### 类型如何找回程序集

`Assembly.GetTypes()` 在生成的 `Type` 对象上记录 `__asmId`。普通宿主类型省略该值时归 root。
对带私有声明身份的实例，`obj.GetType()` 从实例身份恢复定义及其程序集，因此可通过
`obj.GetType().Assembly.LoadContext.Id` 查到插件所属上下文。实现见 `corelib/core/object.rs` 的
`obj_get_type_impl` 和 `reflection/type_object/identity_projection.rs` 的 `type_from_identity`。

构造泛型的定义和类型实参可能来自不同上下文。例如宿主的 `List<T>` 以插件类型为实参时，
泛型定义仍归宿主。判断可回收性和跟踪引用时，还需递归检查类型实参和数组元素。

### 按包名复用已加载的契约

如果契约统一放在一个上下文中，宿主只需指定清单包名和最低版本。磁盘文件可以改名。

```z42
var api = contracts.LoadFromAssemblyName("demo.privateversion", new Version(1, 9));
var plugin = client.Load(path, api);
```

1. 先查 `contracts` 的唯一普通绑定。例如 `1.10.0` 满足 `1.9`。已有版本低于下限时直接失败。
2. 没有绑定时，解析器按登记顺序收到 `AssemblyRequest`。其 `IsByName` 为真，`Name` 为清单名，
   `MinimumVersion` 为请求下限，`Path` 为包名加 `.zbin`。首个非空结果必须属于活动上下文且满足名称和版本。
3. 全部未命中时抛出 `InvalidOperationException`。不会自动搜索当前目录，也不会把外部结果缓存到请求方。
   跨多个可卸载上下文挑选最高兼容版本可用 `SelectSharedDependency`。

### 由宿主选择 zpkg 归属

宿主可以在请求方登记解析器。下面将指定路径交给另一个上下文，其余请求留给请求方。

```z42
var app = AssemblyLoadContext.CreateCollectible("app");
var shared = AssemblyLoadContext.CreateCollectible("shared");
var token = app.SubscribeResolving((requester, request) => {
    if (request.Path == "contracts.zbin") { return shared.LoadFromPath(request.Path); }
    return null;
});
try {
    var assembly = app.Load("contracts.zbin");
    Assert.Equal(shared.Id, assembly.LoadContext.Id);
} finally {
    token.Dispose();
    app.Unload();
    shared.Unload();
}
```

`Load` 传入请求方和 `AssemblyRequest`，路径请求的 `Path` 为原始路径，`MinimumVersion` 为空。按登记顺序采用首个非空结果。
请求方不会登记副本，也不自动缓存返回值。需要复用时，宿主应保存并返回同一程序集。
所有回调都返回 `null` 时由请求方按本次加载参数直接加载。回调抛出的异常直接传播。
同一线程在解析中再次请求相同上下文和相同路径会抛出 `InvalidOperationException`，
包括经过其他上下文绕回的情况。请求方或返回程序集所属上下文已开始卸载时也会拒绝解析。

解析器与缓存清理分别使用 `ContextCallbacks<T>`，按上下文编号登记。每次解析在锁内取快照，
锁外调用用户代码。当前线程的嵌套请求在 `finally` 中恢复，失败后可再次请求同一路径。
`Dispose()` 可重复调用，只移除本次订阅，不改变已取出的快照。`ClearCaches()` 保留加载策略。
`Unload()` 自动移除该上下文的订阅。root 永驻，宿主应主动撤销其订阅，以释放委托捕获的插件对象。

解析订阅用于显式的 `Load` 和 `LoadFromAssemblyName`。启动依赖、`ModuleLoader.Load` 和
`PluginInstance` 内部链接不经过此回调。逐依赖绑定见[上下文设计](load-context-design.md)。

### 选择清单依赖路径

如果只需更换依赖文件，可以给这一次 `Load` 传入同步函数。下面让入口使用另一个目录的
`demo.privateversion.zbin`，其他依赖仍在各自的请求包旁查找。

```z42
var group = AssemblyLoadContext.CreateCollectible("workers");
try {
    var assembly = group.Load("v1/demo.isolated.zbin", (requester, file) => {
        if (file == "demo.privateversion.zbin") {
            return "v2/demo.privateversion.zbin";
        }
        return null;
    });
    var worker = new PluginInstance(assembly, "Isolated.Entry");
    string reply = worker.Invoke("hello");
} finally {
    group.Unload();
}
```

1. 先执行 `SubscribeResolving` 登记的入口解析器。若已返回程序集，就不再读取入口或调用依赖回调。
2. 否则要求当前 ALC 可卸载。加载器解码入口，递归处理清单中的简单 `.zbin` 文件名。
   `requester` 是直接引用该依赖的包的实际路径，`file` 是清单文件名。
   回调在注册表锁外执行，可以查询已加载程序集。本次加载结束后加载器不保存委托。
3. 返回非空路径时，加载器通过 VFS 读取指定文件。文件不存在时加载失败。返回 `null` 时，
   加载器在 `requester` 所在目录查找。若该目录没有文件，其他请求包仍可为同名依赖触发回调并查找自己的目录。
   若所有请求方都没找到文件，执行需要该符号的代码时仍可能失败。
4. 无论路径来自回调还是同目录查找，文件都必须是有效的 zpkg，包内声明的名称必须等于清单文件名去掉
   `.zbin` 后的名称，否则加载失败。入口改名后仍按包内名称识别自身。
5. 同一次链接中，同一请求包对同名依赖只查询一次。首次成功绑定后，后续请求方直接复用该绑定。
   例如入口和子包都依赖 `common.zbin`，入口目录没有该文件时，重定向到其他目录的子包仍能提供它。
   链接完成后只登记一个程序集。回调抛出的异常原样传播，卸载中或链接失败时不会登记本次入口。
   回调自己发起的其他加载有独立的生命周期。

若一个入口既要重定向私有依赖，又要复用契约，使用 `LoadResolved`。回调返回 `DependencyResolution.FromPath(path)`、
`DependencyResolution.Share(assembly)`、`DependencyResolution.Reject(reason)` 或 `null`（同目录查找）。
拒绝立即中止加载。若一个请求方没找到文件，另一个后来选择共享程序集，加载器也会检查先前请求方要求的符号。
`fresh = true` 跳过入口回调并创建独立副本，仍调用依赖解析器。
需要不同版本时可分别加载两个入口。需要共享已加载程序集时见[共享已加载的清单依赖](#共享已加载的清单依赖)。

### 共享已加载的清单依赖

共享单个契约时，宿主先加载依赖，再把返回的程序集直接传给 `Load`。
需要按请求包选择多个契约时使用 `LoadWithSharedDependencies`。
例如，两个插件在各自的上下文中执行，同时使用同一个计数器。

```z42
var common = AssemblyLoadContext.CreateCollectible("counter");
var a = AssemblyLoadContext.CreateCollectible("a");
var b = AssemblyLoadContext.CreateCollectible("b");
try {
    var counter = common.LoadFromPath("shared/demo.privateversion.zbin");
    var first = a.Load("a/demo.isolated.zbin", counter);
    var second = b.Load("b/demo.isolated.zbin", counter);
    var left = new PluginInstance(first, "Isolated.Entry");
    var right = new PluginInstance(second, "Isolated.Entry");
    left.Invoke("a");
    right.Invoke("b");
} finally {
    a.Unload();
    b.Unload();
    common.Unload();
}
```

- 入口仍先经过 `SubscribeResolving`。未被接管时，依赖回调收到直接请求包的路径和清单文件名。
  返回 `null` 沿用同目录查找。成功绑定后，本次链接中同名依赖复用同一个目标。
- 返回的程序集必须属于活动的可卸载 ALC。加载器校验包内名称和清单引用的公开类型，
  拒绝与本地声明重名的类型。登记前在锁内复查请求方和目标状态。失败时不登记入口。
  共享程序集保留原来的所有者，不出现在请求方的 `GetAssemblies()` 中。
- 调用依赖于清单中的精确符号。当前支持公开非泛型类型上的公开非泛型静态方法和实例方法。
  除实例本身外，跨程序集方法的参数和返回值限于 `string`、`int`、`long`、`bool`、`double`、`char`，也可返回 `void`。
  加载时不协商版本。首次执行前检查可达的直接调用。虚方法在取得实例后检查目标声明和方法体。
  静态构造器、静态字段和解释器计划都归目标程序集所有。支持通过下述方式构造共享实例，暂不支持跨程序集直接读写静态字段。
- 目标调用 `Unload()` 后拒绝新绑定，已有调用方仍可使用它。共享堆的 GC 追踪请求方到程序集句柄的引用，
  `GetUnloadPath(id)` 可显示 `dependency demo.privateversion.zbin`。清理缓存不会撤销有效绑定。
  请求方卸载并失去最后一个外部引用后，这条边不再阻止目标回收。显式管理的目标也必须显式请求卸载。

### 按版本选择共享依赖

`Assembly.PackageName` 和 `Assembly.PackageVersion` 来自入口包清单，重命名文件不改变它们。
没有可卸载入口清单时这两个属性返回空串。依赖表只记录文件名和符号，最低版本由宿主提供。
下面在解析回调中选择版本，`older` 和 `newer` 是已加载的程序集。

```z42
var choices = new Std.Reflection.Assembly[] { older, newer };
var plugin = client.LoadWithSharedDependencies("plugin.zbin",
    (parent, file) => file == "demo.counter.zbin"
        ? AssemblyLoadContext.SelectSharedDependency(file, new Version(1, 9), choices)
        : null);
```

选择器只考虑活动可卸载上下文中清单名匹配、版本可由 `Std.Version` 解析的候选。
它按数字分段比较，允许跨主版本，选择不低于下限的最高版本。没有匹配或最高版本对应多个不同候选时，
抛出 `InvalidOperationException`，避免回退到同目录的不兼容副本。需要限定主版本或接受预发布版本的宿主
可以自行比较清单属性。装载器仍会验证符号并在发布时复查状态。已绑定的依赖不随候选集改变。

### 在插件中构造共享程序集的实例

当 `LoadWithSharedDependencies` 的回调为 `demo.counter.zbin` 返回一个程序集后，
插件可以在自己的方法中直接构造该依赖声明的公开类。例如，下面的工厂属于插件，计数器属于共享依赖。

```z42
namespace CounterClient;
using CounterLib;

public class Factory {
    public Counter Make(int start) {
        return new Counter(start);
    }
}
```

- `new` 使用调用方清单中的类型绑定，按构造器的完整名称和实参数量选择公开重载。
  支持普通非泛型类。除 `object` 外，每级基类须由本程序集或其显式共享的依赖声明。暂不支持含内联结构体字段的类。
  构造器可通过 `base(...)` 调用直接基类构造器，跨程序集传入的构造器参数限于前述基础类型。
  构造器体和可达调用也要通过私有代码检查。没有绑定时不会尝试宿主同名类型。
- 无参调用只有在编译时未记录已知构造器且目标类没有声明构造器时，才可以直接使用字段初值。
  如果编译时已知的构造器在目标版本中丢失，执行前检查会拒绝该方法。
- 类型初始化、实例构造器和静态状态都归共享程序集。构造器抛出异常时，调用方收到异常，目标寄存器保持原值。
  实例在 VM 共享堆分配。`GetType().Assembly` 指向共享程序集，工厂所在的程序集可独立卸载。
  共享程序集开始卸载后，已有绑定仍可构造实例。宿主保留实例时，卸载诊断仍能显示该引用。

### 传入共享程序集的实例

例如，宿主用 `Activator.CreateInstance(counterType)` 从共享程序集创建了一个计数器。
插件方法 `Advance(Counter value, int step)` 调用 `value.Add(step)` 时，实例状态保留在原对象中。
宿主可用反射传递该对象。下面的 `callerType` 属于请求方程序集，`counterType` 属于回调返回的依赖。

```z42
object counter = Activator.CreateInstance(counterType);
object caller = Activator.CreateInstance(callerType);
var advance = callerType.GetMethod("Advance", counterType, typeof(int));
int result = (int)advance.Invoke(caller, new object[] { counter, 2 });
```

反射参数、返回类型和重载查找都使用绑定的声明。即使两个上下文加载同一文件，另一个副本的实例也不能用作
`Counter` 参数。传入 `null` 后，实际调用实例方法时会抛出 `NullReferenceException`。

例如，插件只引用 `Counter`，宿主可以传入同一共享程序集中的 `Leaf : DoubleCounter : Counter`。
若 `DoubleCounter` 重写了 `Counter.Next()`，插件调用 `counter.Next()` 和宿主通过
`Counter.Next` 的 `MethodInfo.Invoke` 调用都会执行该重写。未重写的方法沿用基类实现。
`GetType()` 返回共享程序集中的 `Leaf`。请求方卸载后，宿主保留的实例仍能阻止所属程序集回收，可用 `GetUnloadPath` 定位。

### 两个插件共享一个基类

宿主将定义 `Counter` 的程序集加载到 S。A 定义 `Leaf : Counter`，B 只引用 `Counter`。
宿主分别加载 A 和 B 时，两次回调都为契约包返回 S 中的**同一个 Assembly**。A 和 B 不必互相引用。

- 将 A 的对象传给 B 的 `Step(Counter value)`，`value.Next()` 会执行 A 的重写，未重写的成员仍在 S 中执行。
  同一规则适用于基类的反射调用。普通类的 `is`、`as`、`IsAssignableFrom` 和反射参数检查使用声明身份。
- 如果 A 绑定的是另一份同名契约，B 不接受这个对象。清理缓存不会重新选择契约。
  B 同时导入多个可见声明且同名槽指向不同方法时，调用因歧义被拒绝。
- A 调用 `Unload()` 后，宿主仍可通过已保存的实例调用 B。清空宿主引用且没有其他保留根时，
  后续 GC 可以回收 A，B 和 S 可继续使用。下一次加载 A 得到新的声明。

### 直接加载时的登记与调用

可卸载上下文的 `AssemblyLoadContext.LoadFromPath` 调用
`RuntimeLoader::load_context_program`，由 Loader 检查 context 活动状态，通过配置的 VFS 读取并解码产物，
再将模块注册到指定 context 的反射表。读取和解码在注册表锁外进行。登记时在锁内重新检查活动状态，
若卸载已开始则拒绝登记，不分配程序集编号，也不写入类型反向索引。此操作不向 root 执行注册表发布符号。Builtin 将返回的 assembly ID
包装为托管对象，并负责映射加载错误。`GetTypes()` 按 FQ 名有序返回（`assembly_types` sort，避免 HashMap 非确定序）。

所有上下文共用宿主 VM 的托管堆。私有类型通过声明编号和所属程序集区分。
`Activator.CreateInstance` 和 `ConstructorInfo.Invoke` 在宿主堆上构造实例，
`MethodInfo.Invoke` 和属性访问器按程序集定位函数。宿主可以直接传入对象，插件保存并返回的仍是原引用。
同名程序集的实例不能互换。调用期间固定反射句柄或实例，保证 GC 能看见活动调用的保留边。

私有代码使用按程序集分开的解释器执行计划。宿主启用 JIT 时，私有入口按本程序集内的函数编号计数。
默认由 JIT 在第 `Z42_JIT_THRESHOLD` 次调用时尝试编译，冷调用和不支持编译的函数仍由本程序集的解释器执行。
若显式设置 `Z42_JIT_INTERP_TIERUP` 为正数，入口改由解释器按该阈值计数，每次调用只计一次。
带 `ref` 实参的入口保留解释器路径。提升后，GC 在函数不再有活跃帧时向原解释器请求回收基线字节码。
首次调用在计划表中登记条目，释放表锁后创建解释器。同一条目上的并发调用共享创建结果，
不同程序集可以并行创建。创建失败后，后续调用可重试。若清理期间已有调用在创建解释器，
该调用仍可使用原条目，完成时不会把它写回表中，也不会删除后来登记的新条目。
回收程序集时先释放执行计划，
再释放其借用的模块。静态字段按模块存储，未注册到宿主静态表。私有代码当前支持普通非泛型类、
同步控制流、标量运算、字符串、实例字段、数组访问、包内静态调用和同一私有模块内的实例方法调用。
入口执行前检查其可达的直接调用。实例调用在拿到接收对象后，先比对类型描述符身份，再按虚表槽或
声明名解析本模块的方法。目标必须由接收类型或其已绑定的基类声明，首次执行前也要检查方法体和可达的直接调用。
同名的宿主类型或其他上下文的对象不能代替该类型，查找失败也不会转向宿主函数表。
空接收者抛出 `NullReferenceException`，跨上下文接收者抛出 `InvalidOperationException`。

私有模块内的普通类可以通过本模块声明的接口调用自身实现的方法。调用前按接口声明核对实例方法名、
参数数量和接口类型实参数量。分派时使用编译器按签名建立的完整接口槽，例如
`Demo.IHandler<string>#Handle`。这能区分同名重载和同一接口的不同闭合类型。
接收者必须属于当前私有模块并实现该槽。缺少精确映射时抛出 `InvalidOperationException`，
不会尝试擦除类型实参、调用同名方法或查找宿主实现。调用结果不写入宿主的虚调用缓存。

宿主可以用 `is`、`as` 或显式转换取得插件实例实现的共享接口。例如，插件引用标准库的
`IFormattable` 时，宿主可以直接传入格式字符串。

```z42
IFormattable formatter = plugin.Instance as IFormattable;
if (formatter != null) {
    string text = formatter.ToString("x");
}
```

这里的共享接口必须能在宿主解析，插件包内不能再声明同名类型。当前支持无继承、非泛型的公开接口，
要求至少有一个成员，且每个成员都映射到普通插件类的公开非泛型实例方法。参数和返回值按内置类型
逐项匹配，允许返回 `void`。调用时根据接收者的类型描述符定位所属程序集，在该程序集内检查并解释执行
精确槽对应的方法。宿主使用 JIT 时也遵循同一规则。

转换保留原对象身份。调用 `plugin.Unload()` 后，已保存的接口引用仍然可以调用，并继续阻止回收。
可用 `AssemblyLoadContext.GetUnloadPath(id)` 查找保存它的宿主字段。清空最后一个强引用后，
后续 GC 才能回收已请求卸载的上下文，并移除类型描述符到程序集的索引。该索引本身不持有对象。

### 共享泛型基类和挂起帧

普通派生类可通过 `class Leaf : Box<int>` 继承共享包的泛型类。加载器按导入表找到 `Box` 的真实声明，
复用字段布局，按具体实参设置零值并校验基类构造器。反射的 `BaseType`、继承方法签名和虚调用保留实参，
因此从 `Box<int>` 取得的成员不能用于 `Box<string>` 实例。只支持前述标量实参，泛型基类不能声明
静态字段或类型初始化器。开放泛型基类链、包级初始化器、开放泛型接口及私有泛型方法执行仍不支持。

通过 `MethodInfo.Invoke` 调用的私有方法可以使用 `Std.Threading.Task.Yield()`，也可调用会主动让出执行的共享方法。
每个挂起帧记录自己的程序集，恢复时使用该程序集的解释器计划。挂起的静态方法即使没有活跃对象参数，
也能阻止已请求卸载的上下文被提前回收。诊断中的 `Continuation` 表示这种引用。
若挂起期间清除了执行计划，恢复时按程序集编号找到仍存活的原模块，用它重建解释器计划。
构造器、初始化器、解析回调和 `PluginInstance.Invoke` 保持同步。尚未开放任意任务等待、异步 I/O 或创建任务。


已支持的宿主泛型以私有类型为实参时，仍按实参声明跟踪生命周期。

### 私有类型初始化

每个带类型初始化器的私有程序集在加载时建立自己的 `CctorRegistry`。仅加载或枚举类型不会执行用户代码。
首次创建实例、调用静态方法或读写静态字段时，VM 在该程序集的解释器中执行编译器生成的初始化方法。
静态字段初值先于显式静态构造器生效。即使两个上下文加载同一个文件，各自的初始化也只执行一次。

同一线程在初始化器内再次访问本类型时可以看到当前已写入的值，其他线程通过 VM 的初始化等待机制等待。
初始化失败时，登记表保存错误文本，后续访问继续抛出 `TypeInitializationException`，不会重试或返回部分写入的值。
该记录与程序集一起释放，不在宿主登记表中留下类型或异常对象。调用 `ClearCaches()` 不会重置初始化状态。

### 私有静态字段与 GC

当前支持标量以及声明为 `object`、字符串、数组或模块内普通类的静态字段。引用槽初始为
`null`，保存宿主堆上的原引用。内联结构体静态存储仍不在此执行范围内。
编译器已生成具体类型描述符时，闭合泛型按完整类型名持有静态槽和初始化状态。
例如 `Box<int>.Count` 和 `Box<string>.Count` 各自初始化。未提供全部实参或仍包含类型参数的声明不分配槽。
运行时不为反射动态构造的类型补发描述符，也不因此开放私有泛型方法执行。
静态引用的卸载诊断保留完整类型名，例如 `StaticField PrivateClosed.Box<int>.Saved`。

同名类型由不同程序集加载时，各自持有自己的静态槽。`ClearCaches()` 不清空这些字段。

- `CreateCollectible` 创建的活动上下文的引用槽是强根。`CreateAutomatic` 的静态槽按条件追踪。
- minor GC 保守扫描全部私有引用槽。只有 major GC 判定卸载资格。
- major GC 在常规标记和软引用处理完成后检查待卸载上下文。已标记的实例、类型、成员、
  泛型实参或上下文句柄可以激活所属上下文的静态引用。新标记的对象可以继续激活其他上下文。
  每个上下文只激活一次。仅经静态字段相互引用的两个待卸载插件无法自行激活。
- 增量标记开始时扫描活动槽，覆盖旧值时执行 SATB 写屏障，标记结束时重新读取活动槽。
  如果静态引用目标都已标记，无需额外遍历堆。进入清扫前解除未激活上下文指向未标记对象的引用，避免后续切片读到已回收的对象。标记期间已经可达的对象
  可能存活到下一次 major GC。

`GetUnloadPath` 和 `GetUnloadPaths` 会将活动插件的静态字段标为根，例如
`StaticField Demo.Entry.last [context=1, assembly=2] name="client" package="demo" version="1.0.0"`。
当该插件也请求卸载时，
只有从其他根到达它的引用链才能继续经过这个字段。

### 插件发现与执行

编译器的 Analyzer、Generator、构建器的 BuildHooks 和测试发现都通过 `Default().LoadFromPath` 加载 zpkg。
它们直接使用该程序集的宿主类型或函数，无需临时副本或按全名重新查找。插件代码随宿主驻留。

按路径构造 `PluginInstance` 时，包装器创建独立的可卸载上下文，并调用 `LoadFromPath(path, true)`。
`loader/package/mod.rs` 的 `decode_private` 负责链接同目录依赖。
`Runtime/PluginInstance.z42` 只在指定程序集的 `GetTypes()` 中查找入口类，用
`GetMethod("Invoke", typeof(string))` 选择公开实例方法。包装器在构造前通过反射预检方法体的直接调用，
再用 `Activator.CreateInstance` 创建对象。这样即使替代版本缺少共享方法，原实例也可继续使用。
包装器缓存选中的 `MethodInfo`，在实例锁内通过反射同步调用。普通 `MethodInfo.Invoke` 仍支持挂起。
插件与宿主共享进程权限和 VFS，只能加载受信任的代码。通过 `plugin.Instance` 取得托管对象后，
可用反射传递对象引用。直接调用由调用者同步。

```z42
var plugin = new PluginInstance("v1/plugin.zbin", "Demo.Entry");
try {
    string result = plugin.Invoke("hello");
    plugin = plugin.Reload("v2/plugin.zbin", "Demo.Entry");
    string updated = plugin.Invoke("hello");
} finally {
    plugin.Unload();
}
```

插件类提供公开无参构造与 `public string Invoke(string input)`。`PluginInstance.Invoke` 对同一实例串行调用。
替换失败时仍可使用旧实例。成功时 `Reload` 调用旧版本的 `Unload()` 并返回新实例，调用方负责发布返回值。
卸载请求后包装器拒绝新调用，已接受的调用可以完成。继续持有包装器、实例或反射成员都会延迟回收。
未调用 `Unload()` 时，即使包装器和实例都已不可达，程序集仍保持活动。

### 宿主指定程序集和卸载单元

上面的路径构造方式适合独立替换一个版本。宿主需要控制装载位置时，可以先取得 `Assembly`。
只需枚举类型、反射调用或通过共享接口使用实例时，可以直接操作程序集和对象。
`PluginInstance` 是针对固定 `Invoke(string)` 入口的可选包装器。

```z42
var group = AssemblyLoadContext.CreateCollectible("workers");
try {
    var first = group.Load("v1/plugin.zbin", true);
    var second = group.Load("v2/plugin.zbin", true);
    var a = new PluginInstance(first, "Demo.Entry");
    var b = new PluginInstance(second, "Demo.Entry");
    string one = a.Invoke("hello");
    string two = b.Invoke("hello");
} finally {
    group.Unload();
}
```

第二个参数 `includeLocalDependencies` 控制同目录清单依赖的链接。省略或传 `false` 时只加载入口。
传 `true` 时，直接加载要求目标 ALC 可卸载。每个入口与其同目录依赖一起登记为一个程序集，
不会为每个依赖调用解析器。两个目录中同名的依赖可以分别保留自己的静态字段。

`Load(path, true)` 先询问入口解析器。回调返回现有程序集时直接采用该结果，不追加依赖。
回调也可以调用 `target.LoadFromPath(path, true)`，将入口和同目录依赖一起加载到指定上下文。
此时应由 `target` 的所有者管理卸载。无回调命中时，才按请求方的参数直接加载。

| 创建方式 | 谁负责卸载 | 构造失败时 |
|---|---|---|
| `new PluginInstance(path, className)` | 包装器拥有新上下文，可调用 `Unload`、`Reload` | 请求卸载新上下文 |
| `new PluginInstance(assembly, className)` | 宿主拥有上下文，包装器的 `Unload` 和 `Reload` 抛出 `InvalidOperationException` | 原程序集继续登记，已有实例不受影响 |

包装器持有程序集句柄。激活与调用都按该句柄的程序集编号查找模块，并在加载器锁内检查所属上下文仍为活动状态。
同一 ALC 内的同名类型按各自声明区分。用同一程序集创建多个实例时，它们共享静态字段，各自拥有实例字段。
卸载整个 ALC 后，所有关联包装器都拒绝新调用。需要独立卸载的插件应分配到不同的 ALC。

### 无强引用的卸载观察

保存 `AssemblyLoadContext.Id` 或 `PluginInstance.ContextId`，放下所有对象后用
`AssemblyLoadContext.GetUnloadDiagnostics(id)` 查询。记录按递增编号存入有序表，编号在 VM 内不复用。
未分配的编号返回 `Unknown`，已分配但已移除的返回 `Reclaimed`。首次卸载请求至首次参与清扫之间
返回 `Unloading`，之后附上上轮的上下文、程序集、类型、成员、实例和泛型实参保留边计数。
同一对象可能产生多条边。计数只描述上次清扫，不代表当前可达性。

### 查询阻止卸载的引用链

调用 `AssemblyLoadContext.GetUnloadPath(id, maxNodes = 100000)` 可按当前强引用图定位一条最短路径。
例如宿主静态字段保存了一个对象，其数组的第二项仍持有上下文，返回的字符串数组依次为
`StaticField Demo.Holder.Saved`、`Demo.Holder.Items`、`Array[1]`、
`Std.Runtime.AssemblyLoadContext`、`Context`。最后一项也可能是 `Assembly`、`Type`、
`Member`、`Instance`、`GenericArgument` 或 `Continuation`。同长度路径任选一条。
栈和固定根只标 `StackFrame` 或 `Pinned`。无法解析字段或下标时只标类型或节点类别。

查询暂停当前 VM，从 GC 根广度优先遍历，按堆块去重，使用与清扫相同的上下文归属判定。
只在查询时构建队列，返回值不持有被查对象。查询不请求卸载或强制 GC，执行期间不调用插件代码。
`maxNodes` 必须为正，限制入队的对象、数组和闭包等节点数，不限制根或边扫描耗时。
若预算不足且已入队的节点中没有目标，返回 `["Truncated"]`。没有可达路径或状态不为
`Unloading` 时返回空数组。清除引用后仍需等待 GC，用 `GetUnloadDiagnostics` 确认回收。

### 通用强引用链与卸载报告

`Std.Diagnostics.Heap.GetRetentionReport(weak)` 和 `AssemblyLoadContext.GetUnloadReport(id)`
共用 `Std.Diagnostics.RetentionReport` 和同一套根搜索。前者按弱句柄匹配一个对象或数组，
后者匹配所有能保留指定上下文的对象。只跟踪 ALC 包装对象的弱句柄会漏掉实例、泛型参数等来源。
两种查询都遵循 GC 对插件静态字段的规则，卸载中的静态字段只有在所属上下文从外部可达时才继续跟踪。
查询只在暂停期间比较身份，不升格弱句柄，不在正常执行时维护反向引用表。

宿主和调试器可以调用 `AssemblyLoadContext.GetUnloadReport(id, maxPaths = 16, maxNodes = 100000)`。
例如，下面按请求方的上下文编号查找它对共享契约的绑定。调用者只需保存两个上下文的编号。

```z42
var report = AssemblyLoadContext.GetUnloadReport(contractId);
foreach (var path in report.Paths) {
    foreach (var step in path.Steps) {
        var source = step.Source;
        var target = step.Target;
        if (source != null && target != null && source.ContextId == clientId) {
            Console.WriteLine(source.ContextName + " uses " + target.PackageName + " " + target.PackageVersion);
        }
    }
}
```

| 成员 | 含义 |
|---|---|
| `RetentionReport.Paths` | 每个来源的一条最短路径。未找到路径、弱句柄失效或指定上下文不在卸载中时为空 |
| `RetentionReport.IsTruncated` | 路径或节点预算不足。已返回的路径仍有效，此时不能凭空数组判断已无引用 |
| `RetentionPath.Steps` / `Reason` | 从根到目标的步骤。对象或数组命中为 `Target`，卸载查询为保留原因，如 `Assembly`、`Instance` |
| `RetentionStep.Kind` / `Name` | 引用类别和名称。依赖的名称为清单文件名，字段的名称包含类型前缀，只有类别时名称为空串 |
| `RetentionStep.TypeName` / `FieldName` | 对象或实例字段所在对象的运行时类型名、静态字段所属类型名，以及不带类型前缀的字段名。无对应信息时为空串 |
| `RetentionStep.ArrayIndex` | 指向下一跳的数组元素下标，从 0 开始。非数组步骤或没有匹配元素时为 -1 |
| `RetentionStep.Source` / `Target` | `Dependency` 给出请求方和提供方。插件的 `StaticField` 仅给出所属程序集，其他步骤均为空 |
| `RetentionAssembly` | `ContextId`、`ContextName`、`AssemblyId`、`PackageName`、`PackageVersion`。缺少清单信息时相应字符串为空 |

例如上文的 `Demo.Holder.Items` 对应 `TypeName == "Demo.Holder"`、`FieldName == "Items"`，
下一步的 `Array[1]` 对应 `ArrayIndex == 1`。闭合泛型静态字段保留类型实参，
如 `PrivateClosed.Box<int>.Saved` 的类型名为 `PrivateClosed.Box<int>`。
同一对象或数组的多个位置指向下一跳时，只标出遍历中首个匹配的位置。

查询和 `GetUnloadPaths` 使用相同的遍历与正数预算。两次调用各自观察当时的引用图。
报告不含插件句柄，可以在清除宿主引用和 GC 回收后继续读取。需要确认回收状态时查询 `GetUnloadDiagnostics(id)`。

### 多个引用来源与缓存清理

`GetUnloadPaths(id, maxPaths = 16, maxNodes = 100000)` 返回字符串数组，每条文本用
` -> ` 连接一个根到目标的最短路径。例如两个静态字段同时缓存同一个实例时，可以同时看到
`StaticField Host.First -> Demo.Entry -> Instance` 和
`StaticField Host.Second -> Demo.Entry -> Instance`。帧寄存器匹配时显示方法名，
调试信息可用时附文件和行列。临时存储和固定根可能只有类别，路径不包含对象内容。

多路径查询按根类别、根对象和访问对象去重，两个根走到同一个对象时分别计入预算。
同一根上的多条分支只取一条最短路径。同一对象的静态字段别名和匹配的栈帧分别列出。
达到节点或路径上限且有未检查项时，末尾附加 `Truncated`。查询暂停 VM，宜按需诊断。

共享契约无法回收时，先用契约所属上下文的编号查询 `GetUnloadPaths(id)`。例如下面这条路径
表示 `client-b` 加载的 `demo.isolated` 仍然绑定着 `shared` 中的契约。

```text
dependency demo.privateversion.zbin from [context=4, assembly=8] name="client-b" package="demo.isolated" version="0.1.0" to [context=5, assembly=6] name="shared" package="demo.privateversion" version="1.10.0" -> Std.Reflection.Assembly -> Assembly
```

- `dependency` 表示已发布的共享依赖绑定。`from` 指向请求方，`to` 指向契约提供方。两个客户端
  共享同一程序集对象时仍分别列出。清理缓存不会解除绑定，需要让相应客户端结束使用并卸载。
- `StaticField` 表示静态字段。插件字段附带所属上下文和程序集信息，宿主字段保留原有名称。
  同名上下文以编号区分。包名和版本取自入口清单，缺失时省略。
- `Truncated` 仅表示搜索未完成。此前返回的路径有效，排查其他来源时可调大预算。
  保留这些诊断字符串不会阻止回收。

```z42
var context = plugin.LoadContext;
context.RegisterCacheCleanup(() => { Host.Cache = null; });
long id = context.Id;
plugin.Unload();
```

参照 [.NET 的 Unloading 通知](https://github.com/dotnet/runtime/blob/main/src/libraries/System.Private.CoreLib/src/System/Runtime/Loader/AssemblyLoadContext.cs)，
宿主可以为 `CreateCollectible` 创建的活动上下文登记一次性清理动作。清理动作只在显式请求时执行。
回调在托管堆上保存，执行前先从表里取走整个批次，在锁外按登记顺序执行。
一个回调抛出异常会记入错误日志，后续回调继续执行。请避免在回调中捕获无关对象。

`context.ClearCaches()` 清理私有执行计划和直接调用记录的接收者类型编号，保留包名绑定。
加载器在同一次加锁期间取得上下文的程序集编号和 GC 跟踪的模块列表（含静态引用或私有导入）。
清理期间若有新模块加入该列表，加载器会复制列表。接收者在注册表锁外清理。
随后发布的程序集由下次清理处理。
同一模块内的同步嵌套调用沿用当前执行上下文持有的计划。即使另一线程清理了缓存并为同一程序集
建立新计划，嵌套调用也不会切换到新计划。进入宿主或其他程序集后，返回或抛出异常时恢复外层计划。
清理缓存与 GC 卸载都在执行计划表锁内移除对应条目，释放锁后再释放计划引用。
大型稀疏计划表按卸载索引的规则收缩。
此方法还会执行已登记的清理动作，返回尝试执行的数量。清理动作需要重新登记。
`Unload()` 先禁止新加载及新登记，再执行清理。两种路径都会移除该上下文可重建的解释器计划。
活动调用持有自己的计划，静态状态和存活的反射句柄保持有效。清理操作不会代替 GC，
也不会重写未登记的宿主字段。观察回收时应先离开持有插件对象和上下文的作用域。

宿主可能提前移除某个缓存。如果清理回调捕获了缓存或插件对象，登记表也会保留这些引用。
使用 `SubscribeCacheCleanup` 可以撤销单次登记。下面的 `token` 通过上下文编号、通道弱引用和槽号定位登记，
即使宿主继续保存它，也不会因此阻止卸载。

```z42
IDisposable token = context.SubscribeCacheCleanup(() => { cache.Clear(); });
// 宿主提前淘汰这个缓存。
cache.Clear();
token.Dispose();
```

`Dispose()` 幂等，只撤销对应的一次登记，不执行回调。清理与撤销并发时，以登记表锁内的操作顺序为准。
`ClearCaches()` 或 `Unload()` 已取走的批次会执行完毕。活动上下文的回调可重新登记，
新动作留到下次清理。进入卸载后拒绝新登记。

## 卸载与回收

使用 `CreateCollectible` 时，丢失最后一个托管句柄不会触发卸载。宿主应保留句柄直到发出卸载请求，或使用 `using var`。
使用 `CreateAutomatic` 时，上下文从创建起就参加 major GC 的可达性检查。活的程序集、类型、成员、实例及共享依赖
能保留上下文。单独保存编号、私有静态字段自环不能保留它。失去外部引用后可从 Active 直接进入 Reclaimed。
清扫期间新增的程序集在下一轮完整扫描后再判断。自动模式不支持全局解析订阅或缓存清理回调，避免回调捕获自身；
需要长期回调时请使用显式模式。两种模式都支持 `Unload()`，不会在 GC 中调用用户代码。
`AssemblyLoadContext.Unload()` 把可卸载上下文标为 **Unloading**，移除解析订阅并清理已登记的缓存。
方法返回时仍可能有存活的实例或反射引用。GC 在确认没有保留引用后才回收该上下文。
对 root 调用 `Unload()` 或对正在卸载的上下文调用 `Load` 都会抛出 `InvalidOperationException`。

### 状态机

```
Active ──Unload()──▶ Unloading ──(GC 判定无引用)──▶ Reclaimed
                        └─ 有活实例/反射引用 → 保持 Unloading，下轮 GC 再判
```

### 机制（GC 驱动，major STW）

1. **待卸载索引**。首次进入 `Unloading` 时，程序集成员已固定。注册表将上下文编号、程序集编号及
   已解析的 `TypeId` 和类型描述符的 `Arc::as_ptr` 写入 `ContextRegistry.pending`。GC 共享这份索引的只读快照，无需遍历活动插件
   或历史上下文。索引不持有模块或描述符的强引用。没有程序集的上下文也能被上下文句柄保留。
2. **保留边扫描**。仅当有待卸载上下文时，`Heap::reclaim_contexts` 在清扫结束后遍历幸存的
   `ScriptObject`，包括增量清扫切片之间分配的对象。
   - 实例通过描述符地址保留所属上下文。持有私有实参的构造泛型实例还会按声明编号递归保留实参、
     嵌套泛型和数组元素的上下文，即使实例没有字段或容器为空。
   - 反射句柄和成员投影保留其声明与依赖的上下文。
   - 对待卸载程序集的描述符，堆只移除已无幸存对象借用的强引用。模块及其他元数据使用者仍各自持有
     自己的 `Arc`，后续分配会重新登记借用。连续使用同一描述符的对象只需查询一次候选集合。
     候选集合清空后仍逐个检查对象的保留边。
3. **reclaim**（sweep 后，STW 内）：遍历标记完成时的快照，直接查询本轮保留边计数表。
   命中的上下文更新诊断计数，其余上下文仅在没有新增程序集时回收。
   清扫切片之间进入 `Unloading` 的 context 由下轮 major 判定。回收时移除待卸载索引项，
   删除上下文和程序集条目并释放 `AssemblyEntry.module` 的强引用。仍持有模块的反射查询结束后，
   最后一份强引用才会释放。待卸载集合清空时释放索引容量，历史编号只保留状态语义。
4. **回收峰值容量**。部分上下文仍被保留时，待卸载集合、程序集和描述符反向索引按各自的负载收缩。
   反射类型弱缓存、成员键和句柄索引清除失效投影后也沿用这一规则。容量至少为 1024 且占用不足
   四分之一时，按现有条目数的两倍请求收缩。成员槽表按存活数计算占用，压紧时保留
   [原始句柄编号](reflection-type-identity.md)，避免插件再次装入时重新分配历史空槽。
   重排发生在回收阶段，不重置句柄计数器，也不淘汰有效身份。

GC 经 `ContextReclaim` 驱动。Loader 在适配器和快照中保存对注册表的弱引用，将注册表锁留在 Loader 内。
回收只在 major collect 的完整根集合上运行。

## 问题与后续

- **不含**：**强制卸载 / tombstone/trap**（有引用就不回收）、枚举同一根的全部路径、细粒度
  hot-reload。
- `Runtime.LoadZpkg` 和 `Runtime.CallStatic` 当前抛出 `NotImplementedException`。
  需要按路径加载时，按上表选择 `ModuleLoader` 或 `AssemblyLoadContext`。
- 使用 `PluginInstance(path, className)` 时不能指定共享依赖，可先绑定再使用程序集构造函数。见[逐依赖绑定设计](load-context-design.md#插件清单依赖的绑定)。

## 关联

- 目标架构：[加载上下文设计](load-context-design.md) /
  [tiered-execution.md](tiered-execution.md) /
  [safepoint.md](safepoint-design.md)。
