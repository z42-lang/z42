# 加载上下文（AssemblyLoadContext / ALC 地基）

> 待办：**强制清理** / whyRetained 诊断 / 跨 context 执行未实施。目标架构全景见
> [`docs/internals/src/runtime/load-context-design.md`](load-context-design.md)、
> [`docs/internals/src/runtime/tiered-execution.md`](tiered-execution.md)。
> 本页写已实现部分：代码边界 + zpkg 运行时身份；惰性卸载（`Unload()` + GC 回收）。

## GC 回收适配边界

上下文身份、关联表与回收适配归 Loader。VM 装配时把 Loader 提供的回收服务交给堆。
标记完成后，GC 将已标记对象交给本轮快照观察；完整清扫或增量 major 的最后一个清扫切片完成后，
才调用快照回收标记完成时已进入 Unloading 且未被保留的上下文。快照及提供方只持有注册表的弱引用。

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
| | `Name` / `IsCollectible`（实例属性） | 名字 / 是否可回收 |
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
  建 `Assembly`。Null/0 → root → `false`。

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

## 卸载 / 回收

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
   类型描述符的 `Arc::as_ptr` 写入 `ContextRegistry.pending`。GC 复制这份索引，无需遍历活动插件
   或历史上下文。索引不持有模块或描述符的强引用。没有程序集的上下文也能被上下文句柄保留。
2. **保留边扫描**（`unloading_count > 0` 才激活，零回归）：major GC mark 后、sweep 前，`Heap::scan_marked_contexts`
   遍历 marked `ScriptObject`，解析其**两类保留边** → 累积 `live_contexts`：
   - **活实例**：`obj.type_desc` ptr → 反查表；
   - **反射对象**：`obj.native` 为 `TypeHandle`/`AssemblyHandle`/`LoadContextHandle` 指向 collectible
     （`typeof(collectibleType)` 的 `Std.Type` 其 `type_desc` 在 root，但 native 句柄钉住 collectible——
     只看 `type_desc` 会漏，提前 free 仍被引用的 arena；这条是正确性关键）。
3. **reclaim**（sweep 后，STW 内）：从标记完成时的 `Unloading` 快照中回收不在 `live_contexts` 的 context，
   清扫切片之间进入 `Unloading` 的 context 由下轮 major 判定。回收时移除待卸载索引项，
   释放 `AssemblyEntry.module` 的强引用并标记 `Reclaimed`。仍持有模块的反射查询结束后，
   最后一份强引用才会释放。待卸载集合清空时释放索引容量，历史编号和名称仍可查询。
4. **回收峰值容量**。部分上下文仍被保留时，待卸载集合、程序集和描述符反向索引按各自的负载收缩。
   反射类型弱缓存、成员键和句柄索引清除失效投影后也沿用这一规则。容量至少为 1024 且占用不足
   四分之一时，按现有条目数的两倍请求收缩。重排发生在回收阶段，不重置句柄计数器，也不淘汰有效身份。

GC 经 `ContextReclaim` 驱动。Loader 在适配器和快照中保存对注册表的弱引用，将注册表锁留在 Loader 内。
回收只在 major collect 的完整根集合上运行。

## 边界与后续

- **不含**：**强制卸载 / tombstone/trap**（有引用就不回收）、`whyRetained` 诊断、细粒度
  hot-reload、**跨 context 执行**（collectible zpkg 只保证反射可见，其函数暂不可跨 context 调用）。
- 既有 `Std.Runtime.Runtime.LoadZpkg` / `CallStatic`（DEFERRED stub）保留不动；`AssemblyLoadContext.Load`
  是动态加载能力的正确归宿，是后续收敛的方向。

## 关联

- 目标架构：[load-context.md](load-context-design.md) /
  [tiered-execution.md](tiered-execution.md) /
  [safepoint.md](safepoint-design.md)。
