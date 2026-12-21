# 加载上下文（AssemblyLoadContext / ALC 地基）

> 待办：强制清理、多路径诊断和同一 VM 内跨上下文执行尚未实施。目标架构全景见
> [`docs/internals/src/runtime/load-context-design.md`](load-context-design.md)、
> [`docs/internals/src/runtime/tiered-execution.md`](tiered-execution.md)。
> 本页写已实现部分：代码边界 + zpkg 运行时身份；惰性卸载（`Unload()` + GC 回收）。

## GC 回收适配边界

上下文身份、关联表与回收适配归 Loader。VM 装配时把 Loader 提供的回收服务交给堆。
标记完成时，GC 对已进入 Unloading 的上下文取快照。完整清扫或增量 major 的最后一个清扫切片结束时，
GC 在暂停期间遍历幸存对象，回收快照中没有被保留的上下文。快照及提供方只持有注册表的弱引用。

## 为什么需要

每个 zpkg 有独立的程序集身份。Loader 用上下文组织程序集的反射归属和卸载生命周期。入口与依赖的执行注册见[包装配与程序集身份](merge-retirement.md)。

## 模型：root + collectible

```
              ContextRegistry（VmCore.loader.context_registry）
              ┌──────────────────┬───────────────────────────┐
              ▼                   ▼                           ▼
      root context(0)     collectible "A"(1)          collectible "B"(2)
      IsCollectible=F     IsCollectible=T             IsCollectible=T
      入口与依赖逐包登记   上下文持有已加载模块          上下文持有已加载模块
      执行查找             载入的 zpkg → 反射可见         ...
```

- **root**（`ContextId(0)`，VM 存活期间常驻）承载入口与已登记的执行依赖。
- **collectible** 由 `CreateCollectible` 建立。上下文拥有自己加载的模块，回收时以整个上下文为单位。

## 对外 API（z42）

| 类型 | 成员 | 说明 |
|------|------|------|
| `Std.Runtime.AssemblyLoadContext` | `Default()`（静态） | 永驻 root 上下文 |
| | `CreateCollectible(name)`（静态） | 建可回收上下文 |
| | `Id` / `GetUnloadDiagnostics(id)` | 用 VM 内编号查询卸载状态和保留边 |
| `Std.Runtime.PluginInstance` | `Invoke` / `Reload` / `Unload` | 独立 VM 中的有状态实例 |
| `Std.Runtime.AssemblyLoadContext` | `Name` / `IsCollectible`（实例属性） | 名字 / 是否可回收 |
| | `Load(zpkgPath) -> Assembly`（实例） | 载入 zpkg（反射可见，暂不可跨 context 调用） |
| | `GetAssemblies()`（实例） | 已载入的 assembly |
| | `Unload()`（实例） | 标记 Unloading，GC 惰性回收（root 抛 `InvalidOperationException`）——见下「卸载 / 回收」 |
| `Std.Reflection.Assembly` | `Name` / `IsCollectible` / `AssemblyLoadContext` / `GetTypes()` | zpkg 的运行时反射投影 |
| `Std.Type` | `IsCollectible` / `Assembly`（新增） | 镜像 .NET `Type.IsCollectible` / `Type.Assembly`；root 类型恒 `false` |

> **语言约束**：z42 stdlib 无静态属性先例，静态成员（`Default` / `CreateCollectible`）用
> extern **方法**，实例 getter 用 extern **属性**——与 `Std.GC` 一致。故 `Default()` 是方法调用。

## 机制 / 实现

### ContextRegistry（`loader/contexts.rs`）
`VmCore.loader.context_registry: Mutex<ContextRegistry>` 持两张表：`contexts`（按 `ContextId` 索引：
name / is_collectible / assemblies）+ `assemblies`（按 `AssemblyId` 索引：name / context /
owned `Module`）。root context(0) + root assembly(0) 由 `ContextRegistry::new()` 预置。
`AssemblyLoadContext` / `Assembly` z42 对象经 `NativeData::LoadContextHandle` / `AssemblyHandle`
携句柄（仿 `Std.Type` 的 `TypeHandle`），不可用户构造。Builtin 经 `RuntimeLoader` 创建、卸载和查询
上下文。Loader 返回 ID 或拥有所有权的查询结果，注册表锁在构造托管对象前释放。

### 关键决策：关联放注册表 + Type 对象 `__asmId` 槽，不 mutate TypeDesc
`Type.IsCollectible` / `Type.Assembly` 的解析**不改 `TypeDesc`**（它只 derive `Debug`、非
`Clone`，且加载后被 `Arc` 别名进两处注册表，mutate 代价大且要改 loader build 路径）。改为：

- `Assembly.GetTypes()` 用 `make_type_object` 建 `Std.Type` 后，往其 `__asmId` 隐藏槽
  stamp 该类型所属 `AssemblyId`；`typeof(T)` / `obj.GetType()` **不 stamp**（→ Null → root）。
- `__type_is_collectible` / `__type_assembly` 读 `__asmId` → 注册表查 context 可回收性 /
  建 `Assembly`。Null/0 表示定义属于 root。构造类型的 `IsCollectible` 还要检查实参和数组元素。

观测行为与"context 挂在 TypeDesc 上"完全一致，且保住 `TypeDesc` 无锁读的写一次契约。这为将来
`type identity = (context, type)`（版本共存）留出可达路径（Type → asmId → context）。

### 加载路径分叉（`loader/runtime/contexts.rs`）
root 的执行依赖逐包登记。`AssemblyLoadContext.Load` 调用
`RuntimeLoader::load_context_program`，由 Loader 检查 context 活动状态，通过配置的 VFS 读取并解码产物，
再将模块注册到指定 context 的反射表。读取和解码在注册表锁外进行。登记时在锁内重新检查活动状态，
若卸载已开始则拒绝登记，不分配程序集编号，也不写入类型反向索引。此操作不向 root 执行注册表发布符号。Builtin 将返回的 assembly ID
包装为托管对象，并负责映射加载错误。`GetTypes()` 按 FQ 名有序返回（`assembly_types` sort，避免 HashMap 非确定序）。

根上下文的类型描述符记录各自声明的实例构造器。构造器反射按 TypeId 取得已注册描述符，入口包和
惰性加载包共用该清单。仅存于隔离上下文的类型走反射可见性边界，构造器枚举返回空集合。

### 插件发现与执行

编译器的 Analyzer、Generator 和构建器的 BuildHooks 用临时 collectible 上下文枚举类型，
在 `finally` 中请求卸载。它们仍通过 `ModuleLoader.Load` 在宿主执行，使用宿主的接口和对象。
临时上下文只管理枚举所用的副本。测试发现保存可调用的自由函数投影，仍使用默认上下文。

`PluginInstance` 适合需要按版本替换且能通过字符串交换数据的受信任插件。每个实例拥有独立的
解释器 VM、工作线程、堆、类型表和静态字段。入口包目录先于宿主标准库目录解析依赖。
宿主和插件共享进程权限以及 VFS。宿主可使用解释器或 JIT，插件不依赖宿主对象布局。

```z42
var plugin = new PluginInstance("v1/plugin.zpkg", "Demo.Entry");
try {
    string result = plugin.Invoke("hello");
    plugin = plugin.Reload("v2/plugin.zpkg", "Demo.Entry");
    string updated = plugin.Invoke("hello");
} finally {
    plugin.Unload();
}
```

插件类提供公开无参构造与 `public string Invoke(string input)`。工作线程在构造成功后才应答，
把实例固定在子堆内，串行处理请求。宿主等待时进入 GC 安全点。通道只传递拥有独立存储的字符串，
插件异常转换为宿主的 `InvalidOperationException`。替换失败时仍可使用旧实例。成功时
`Reload` 调用旧版本的 `Unload()` 并返回新实例，调用方负责发布返回值。并发发布应由宿主同步。
卸载后拒绝新调用，已获通道的调用可以完成。GC 移除上下文时释放通道，工作线程排空队列后退出；
`Reclaimed` 表示宿主已移除记录，不保证工作线程已经退出。没有卸载请求时，丢失代理也不会关闭通道。

### 用 JSON 传递请求和响应

需要传递结构化数据时，宿主和插件可分别引用 `Std.Json`。例如插件把一组计数的第一项加一。

```z42
namespace Worker;
using Std.Json;

public class Entry {
    public string Invoke(string input) {
        return JsonPlugin.Dispatch<int[], int[]>(input, (int[] counts) => {
            counts[0] = counts[0] + 1;
            return counts;
        });
    }
}
```

宿主传入数组，在自己的 VM 中解析返回值。

```z42
var plugin = new PluginInstance("worker.zpkg", "Worker.Entry");
try {
    int[] request = new int[] { 41 };
    int[] reply = JsonPlugin.Invoke<int[]>(plugin, request);
    // reply[0] 为 42，request[0] 仍为 41。
} finally {
    plugin.Unload();
}
```

两端按 `JsonSerializer` 的字段、属性和集合规则绑定，类型名称可以不同。通道只传 JSON 文本，
处理函数留在插件内。返回对象不引用插件堆。对象身份、循环引用、句柄和委托不属于此协议。
宿主解析非法响应时抛出 `JsonException`，插件内未处理的异常在宿主表现为
`InvalidOperationException`。响应解析失败时插件可能已经产生副作用，接口不会自动重试。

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
`Member`、`Instance` 或 `GenericArgument`。同长度路径任选一条。
栈和固定根只标 `StackFrame` 或 `Pinned`。无法解析字段或下标时只标类型或节点类别。

查询暂停当前 VM，从 GC 根广度优先遍历，按堆块去重，使用与清扫相同的上下文归属判定。
只在查询时构建队列，返回值不持有被查对象。查询不请求卸载或强制 GC，也不进入插件工作 VM。
`maxNodes` 必须为正，限制入队的对象、数组和闭包等节点数，不限制根或边扫描耗时。
若预算不足且已入队的节点中没有目标，返回 `["Truncated"]`。没有可达路径或状态不为
`Unloading` 时返回空数组。清除引用后仍需等待 GC，用 `GetUnloadDiagnostics` 确认回收。

## 卸载 / 回收

VM 存活期间，丢失最后一个托管句柄不会触发卸载。宿主应保留句柄直到发出卸载请求。
`AssemblyLoadContext.Unload()` 标记 collectible context 为 **Unloading**，由 GC 惰性回收其
arena。Erlang current/old 语义——**有活实例/反射引用就不回收，等它们自然死**（无 tombstone；
强制清理未实施）。`Unload()` 是 `void`（fire-and-forget，不保证立即回收）；root 卸载抛
`InvalidOperationException`；对 Unloading context 再 `Load` 抛异常。

### 状态机

```
Active ──Unload()──▶ Unloading ──(GC 判定无引用)──▶ Reclaimed（arena freed）
                        └─ 有活实例/反射引用 → 保持 Unloading，下轮 GC 再判
```

### 机制（GC 驱动，major STW）

1. **待卸载索引**。首次进入 `Unloading` 时，程序集成员已固定。注册表将上下文编号、程序集编号及
   已解析的 `TypeId` 和类型描述符的 `Arc::as_ptr` 写入 `ContextRegistry.pending`。GC 复制这份索引，无需遍历活动插件
   或历史上下文。索引不持有模块或描述符的强引用。没有程序集的上下文也能被上下文句柄保留。
2. **保留边扫描**。仅当有待卸载上下文时，`Heap::reclaim_contexts` 在清扫结束后遍历幸存的
   `ScriptObject`，包括增量清扫切片之间分配的对象。
   - 实例通过描述符地址保留所属上下文。持有私有实参的构造泛型实例还会按声明编号递归保留实参、
     嵌套泛型和数组元素的上下文，即使实例没有字段或容器为空。
   - 反射句柄和成员投影保留其声明与依赖的上下文。
   - 对待卸载程序集的描述符，堆只移除已无幸存对象借用的强引用。模块及其他元数据使用者仍各自持有
     自己的 `Arc`，后续分配会重新登记借用。
3. **reclaim**（sweep 后，STW 内）：从标记完成时的 `Unloading` 快照中回收不在 `live_contexts` 的 context，
   清扫切片之间进入 `Unloading` 的 context 由下轮 major 判定。回收时移除待卸载索引项，
   删除上下文和程序集条目并释放 `AssemblyEntry.module` 的强引用。仍持有模块的反射查询结束后，
   最后一份强引用才会释放。待卸载集合清空时释放索引容量，历史编号只保留状态语义。
4. **回收峰值容量**。部分上下文仍被保留时，待卸载集合、程序集和描述符反向索引按各自的负载收缩。
   反射类型弱缓存、成员键和句柄索引清除失效投影后也沿用这一规则。容量至少为 1024 且占用不足
   四分之一时，按现有条目数的两倍请求收缩。重排发生在回收阶段，不重置句柄计数器，也不淘汰有效身份。

GC 经 `ContextReclaim` 驱动。Loader 在适配器和快照中保存对注册表的弱引用，将注册表锁留在 Loader 内。
回收只在 major collect 的完整根集合上运行。

## 边界与后续

- **不含**：**强制卸载 / tombstone/trap**（有引用就不回收）、多路径诊断、细粒度
  hot-reload、**同一 VM 内跨 context 执行**（collectible zpkg 只保证反射可见，其函数暂不可跨 context 调用）。
- 既有 `Std.Runtime.Runtime.LoadZpkg` / `CallStatic`（DEFERRED stub）保留不动；`AssemblyLoadContext.Load`
  是动态加载能力的正确归宿，是后续收敛的方向。

## 关联

- 目标架构：[load-context.md](load-context-design.md) /
  [tiered-execution.md](tiered-execution.md) /
  [safepoint.md](safepoint-design.md)。
