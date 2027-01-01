# 加载上下文（Load Context）：zpkg 重载 / 卸载 / 内存回收

> 当前行为与代码入口见[程序集加载流程与 ALC 归属](load-context.md#加载入口与归属)。
> 本页区分已实现的显式加载、共享静态和实例方法绑定和后续的完整类型绑定。
> 待办：`whyRetained` 完整诊断（同一根的全部分支 / 框架边常驻注册）、完整的跨 context 调用和原地更新尚未实施。共享堆上的同步反射调用支持整实例替换。已实现部分（`AssemblyLoadContext` 运行时模型 + zpkg 身份 `Std.Reflection.Assembly` + `Std.Type.IsCollectible`/`.Assembly`；惰性卸载）见 [load-context.md](load-context.md)。
>
> **生命周期约束**：仅显式 `Unload()` 后才允许回收。有活引用时保留可观察的类型、代码和状态。
> `ClearCaches()` 仅清理可重建的缓存及已登记的清理动作。强制使活对象失效的 tombstone 方案不进入本设计。
> 跨程序集的实现边界及迁移顺序见[程序集绑定与调用设计](load-context-binding.md)。

> 本文设计 z42 的 **AssemblyLoadContext（ALC）式机制**：把 zpkg 加载进可卸载的上下文，实现代码重载更新，并对不再使用的已加载 zpkg **卸载、回收内存**（含运行时内部 metadata / 缓存池）。
>
> 复用 [tiered-execution.md](tiered-execution.md) 的回收+诊断基建（安全点 + 可达性 + 保留边注册 + `inspect_artifacts`），同一地基服务 **tier 回收 / hot-reload / zpkg 卸载** 三件事；组件框架见 [componentized-runtime.md](componentized-runtime.md)；落实 [vm-architecture.md](vm-architecture.md) "多实例 / ALC-like → 全局态 per-handle 化" 的延后项。

---

## 1. 目标
- 把 zpkg 加载进**上下文（context）**；同一逻辑 zpkg 可有新旧多版本上下文并存（重载更新）。
- 不再使用的上下文可**卸载并回收内存**——包括用户堆对象 **和运行时内部态（类型 metadata、method table、interned 串池、反射缓存、JIT 码 / interp tier 产物）**。
- 卸载失败时**能诊断"被谁引用了"**（.NET ALC 最大痛点的根治）。

---

## 2. .NET ALC 分析：哪些接受、哪些必修

| # | .NET ALC 问题 | z42 取舍 |
|---|---|---|
| 1 | 卸载非确定 / 合作式（GC 驱动，不能强制） | **接受**：z42 也走 GC 惰性卸载（不追求确定性强制卸载） |
| 2 | 引用泄漏静默阻止卸载 | **靠诊断治**（见 §5），不靠强制卸载 |
| 3 | **无法诊断"谁钉住"** | **必修，核心差异化**（§5）：z42 自有 GC → 可报告保留根 |
| 4 | 全有全无 + 跨 ALC 类型身份割裂 | **接受/特性**：context 整体卸载即可；`type identity = (context, type)`，新旧 context 类型分离是**重载所需的刻意特性** |
| 5 | native 资源不自动回收 | **修**：context 持有的 native 句柄 teardown 时显式释放（§6） |
| 6 | 静态状态丢失 | **接受 + 可选迁移钩子**（§7） |
| 7 | 执行中不能卸载 | **接受**：安全点 + 无活跃帧才回收（复用 tiered §6） |
| 8 | **内部运行时缓存泄漏**（反射缓存/Type 缓存钉住 ALC） | **修，重点**（§4）：内部缓存按 context 分区或弱引用，绝不自钉 |

> 一句话：z42 ALC ≈ .NET ALC 形态（惰性 collectible 卸载 + per-context 类型身份 + 整体卸载），**唯一也是关键的加法 = 内建保留根诊断 + 内部缓存不自钉铁律**。

---

## 3. 上下文模型

- **卸载单元**是 ALC。一个上下文可拥有多个程序集，宿主按生命周期分组。需要分别卸载的版本应放入不同的 ALC。
- **声明身份**取决于实际定义。同名类型可以来自不同程序集。显式调用 `LoadFresh` 可加载同一个路径的独立副本。
  因此不能仅靠上下文名、路径或类型全名判断类型相同。
- **托管对象**在同一 VM 的共享堆上分配，GC 从同一组根追踪引用。上下文负责程序集、私有静态状态和执行计划的生命周期。
  例如宿主静态字段保存的插件对象会阻止该插件回收。
- **共享契约**可以由宿主提供。插件引用宿主的接口声明时，双方可通过[共享接口](load-context.md#直接加载时的登记与调用)
  使用同一个托管对象。插件重新声明的同名私有接口具有自己的身份。

### 加载请求和程序集归属

.NET 的 `AssemblyLoadContext.Load(AssemblyName)` 和 `Resolving` 允许解析器返回其他上下文的程序集。
z42 沿用返回程序集决定归属的规则，显式加载以 zpkg 路径为输入。当前
[`SubscribeResolving`](load-context.md#由宿主选择-zpkg-归属) 在默认读盘前调用，时机接近 .NET 的 `Load` 重写。
.NET 的 `Resolving` 事件则在常规按名解析失败后触发。
直接指定归属时调用 `LoadFromPath`。同一个程序集始终只有一个所有者，跨上下文复用不会转移所有权。

对照 [.NET AssemblyLoadContext 源码](https://github.com/dotnet/runtime/blob/main/src/libraries/System.Private.CoreLib/src/System/Runtime/Loader/AssemblyLoadContext.cs)，
z42 将入口解析、清单依赖选择、登记拆成三个步骤。入口解析器可以直接返回已有程序集。
入口未被接管时，所有路径加载都进入同一个 VM 入口，在登记前校验所属上下文和共享依赖。
常见的单契约用法是 `client.Load(path, contracts)`。它按清单名选择依赖，不需要宿主重复写文件名。

按名请求参照 [.NET 的 LoadFromAssemblyName 和 Resolving](https://github.com/dotnet/runtime/blob/main/src/libraries/System.Private.CoreLib/src/System/Runtime/Loader/AssemblyLoadContext.cs)，
先查当前上下文，未绑定才调用解析器。已有绑定不满足最低版本时抛错。外部结果由调用方持有，不引入跨上下文的强引用缓存。
路径请求先调用解析器，允许宿主重定向真实存在的文件。两种请求共用订阅和递归检查，回调通过 `AssemblyRequest` 区分请求。

普通加载在注册表锁内按入口清单名绑定唯一编号。锁外完成解码、回调和链接，锁内复核上下文状态、内容标识、
依赖文件及目标编号。并发发布时等价结果复用既有编号，冲突则拒绝。绑定随上下文卸载，清缓存不会改变绑定。
Default 的类型编号和自由函数名来自宿主注册路径，读取类型时等待继承修正完成。

程序集和上下文的托管身份按注册表编号复用。构造托管对象可能触发 GC，因此先释放注册表锁，
在锁外分配，再在该编号的弱引用槽中复查并发布。并发查询可以看到同一个存活对象，
弱引用槽自身不会阻止回收。用 `LoadFresh` 加载同一文件会得到不同编号，版本选择器可区分
同一程序集的重复引用与同版本的独立副本。

#### 显式复用同一程序集

假设 A、B 都要读取公共契约的元数据。宿主可以先在 S 中直接加载一次，再让两个解析器返回同一个结果。

```z42
var a = AssemblyLoadContext.CreateCollectible("A");
var b = AssemblyLoadContext.CreateCollectible("B");
var shared = AssemblyLoadContext.CreateCollectible("S");
try {
    var contracts = shared.LoadFromPath("contracts.zbin");
    var subA = a.SubscribeResolving((requester, request) => {
        if (request.Path == "contracts.zbin") { return contracts; }
        return null;
    });
    var subB = b.SubscribeResolving((requester, request) => {
        if (request.Path == "contracts.zbin") { return contracts; }
        return null;
    });
    var first = a.Load("contracts.zbin");
    var second = b.Load("contracts.zbin");
    Assert.True(Object.ReferenceEquals(first, second));
    Assert.Equal(shared.Id, second.LoadContext.Id);
} finally {
    a.Unload();
    b.Unload();
    shared.Unload();
}
```

两个解析器都捕获了 `contracts`。卸载 A 会移除 A 的订阅，B 仍可向活动的 S 请求该程序集。
若先请求卸载 S，新的解析会拒绝返回 S 的程序集。B 的回调仍可能通过闭包阻止 S 回收，
可以调用 `subB.Dispose()` 或卸载 B 来断开这条引用。其他强引用也必须释放。
这个例子只处理显式的 `a.Load` 和 `b.Load`，没有为插件字节码建立依赖绑定。

#### 插件清单依赖的绑定

宿主可以[选择依赖路径](load-context.md#选择清单依赖路径)，也可以[共享已加载的清单依赖](load-context.md#共享已加载的清单依赖)。
选择文件时，`decode_private` 将文件链接进入口模块。选择程序集时，`PrivateImports` 记录清单符号对应的目标程序集，
只允许绑定已登记的目标，因此原生模块引用按登记顺序指向更早的程序集，不形成环。
解析回调在锁外执行，`ContextRegistry::load_linked` 在发布前复查双方状态。

反射签名通过 `SignatureScope` 从绑定中取得原始类型描述符和程序集编号。直接调用经 `invoke_cold_call`，
虚调用经接收对象的虚表查找，两者都在 `shared_call` 中进入目标程序集的私有计划。实例调用核对接收对象的
类型描述符，静态调用由目标执行类型初始化。`PrivateImports::link` 把直接调用绑定到目标模块及其行号，行号不进入宿主函数表。
托管程序集句柄和私有静态引用采用相同的条件标记规则，诊断路径标明依赖文件名。
即使原生模块仍有执行计划缓存，请求方也只在活动或仍可达时保留该句柄。

[共享实例构造](load-context.md#在插件中构造共享程序集的实例)使用调用方模块的清单绑定。
解释器将模块句柄传给 Core，后者复用反射分配逻辑，在共享堆上记录目标声明的类型编号。
构造器按所属程序集的私有计划运行，调用方的分配站点不缓存外部类型描述符或函数编号。

私有基类可来自显式共享的依赖。`link_private_bases` 在发布前用原始基类描述符合并字段布局和虚表，
导入的基类不登记为当前程序集的声明。构造前沿链校验布局并从基类到派生类执行类型初始化。
布局链接和运行时继承链都先查本地精确名称。未命中时，`private_binding::imported_base`
只在当前模块的显式导入中查找定义。共享泛型定义要求实参数量匹配、每个实参都是受支持的标量，
且定义没有静态字段或类型初始化器。实参随继承关系传递，不写入共享描述符。
`private_binding::lineage` 每跨过一个程序集，按当前声明的绑定继续解析。每个模块内以本地声明数限制遍历，
跨模块按发布顺序严格递减。宿主调用 `GetType()` 直接使用 `Std.Object` 的实现。

`ContextRegistry` 按描述符地址维护非拥有的程序集索引，回收时同步移除。
`SharedTarget::bind_virtual` 沿实际对象的祖先链匹配调用方可见的契约。选择实现后，在实施该方法的程序集内执行，
避免遍历不相关依赖。运行时遇到的派生程序集只在本次调用中借用，不加入请求方的导入表。
详见[程序集绑定与调用设计](load-context-binding.md)。

宿主可在共享依赖回调中指定数字版本下限。泛型方法和更完整的宿主契约仍待支持。
若将来允许发布后再绑定，还要处理原生模块之间的环，保证各方请求卸载且没有外部根时能一起回收。

以下是目标绑定图。箭头表示对另一个程序集的依赖，括号内是它的所有者。

```text
PluginA (A) ──┬──→ Json v1 (A)
              └──→ Contracts (S) ←──┐
PluginB (B) ──┬──→ Json v2 (B)      │
              └─────────────────────┘
```

| 验收场景 | 预期行为 |
|---|---|
| A、B 引用同一个契约版本 | 两方绑定到 S 中同一声明，契约类型身份相同 |
| A、B 引用不同版本的 Json | 各自解析到本地版本，静态字段和调用目标独立 |
| A 已卸载并失去最后一个引用 | A 和其私有 Json 可回收，B 仍可使用活动的 S |
| S 请求卸载，B 仍依赖 S | 拒绝新绑定，保留既有绑定所需的元数据，诊断能从 B 指向 S |
| 解析器返回不兼容版本或加载期间目标开始卸载 | 拒绝发布该绑定，请求方不留下指向失效目标的缓存 |

---

## 4. 内部态与缓存池回收（重点）

### 两类内部态
1. **纯内部、不外露**（ClassDesc/TypeDesc、method table/vtable、字段布局、`Module.interned_strings` 串池、反射结果缓存、`Length/CharAt` 元数据缓存、method token/签名缓存）→ 放 **context-owned arena**。**非 GC 对象**，生命周期绑 context；context 判定可回收的那刻**随 arena 确定性 free**，不另走 GC。
2. **外露成 GC 对象**（`Type`/`MemberInfo`/`typeof` 结果）→ GC 对象，走 GC-lazy + 诊断（同用户堆）。

### 铁律：缓存自己不能变成那条泄漏边
.NET 最阴的内部泄漏 = 全局缓存强引用了 context 的类型数据 → 永久钉住。z42 强制：

> **任何 root/global 缓存，若按 context 数据建条目 → 要么 context-keyed 且 unload 时 purge，要么只持弱引用。绝不在全局缓存里强引用 context 的 metadata / Type。**

context 自己 arena 内的缓存随 arena 整丢，无所谓；跨 context / 全局缓存必须 context-aware。

### z42 现有内部缓存定性（均需 context-aware）
| 内部缓存/池 | 处置 |
|---|---|
| 类型 metadata（ClassDesc/TypeDesc）、method table、字段布局 | context arena，teardown 整丢 |
| `Module.interned_strings` 串池 | per-context arena，整丢 |
| 反射缓存（GetFields/Methods/Properties、attribute、MemberInfo） | context arena；全局二级缓存 → context-keyed purge |
| `Length/CharAt` 元数据缓存 | 绑类型 metadata，随之走 |
| cross-zpkg 调用缓存 `OnceLock<Arc<Function>>` | 注册表按 context 清 |
| `typeof`→Type 对象缓存 | 外露 GC 对象 → weak 或 context-keyed |
| method token / 签名解析缓存 | context arena |
| JIT 码 / interp tier 产物 | tiered §7 可回收 arena，按 context 标记 |

---

## 5. 保留根诊断（核心差异化）

> **已泛化实现**：本节的「保留根诊断」不绑定 AssemblyLoadContext，做成**通用**
> `Std.Diagnostics.Heap`（任意对象）——见 [`docs/internals/src/runtime/heap-diagnostics.md`](heap-diagnostics.md)。
> 已实现**第 2 层堆路径路线的 L1（直接引用者）+ L2（保留根，类别级）**（按需反向图堆扫描 + 触发 GC 保准）；
> [卸载路径查询](load-context.md#查询阻止卸载的引用链)按上下文 ID 从根正向查找最短路径。
> ALC 多路径查询可区分栈帧、私有静态字段和共享依赖绑定。遍历时只记录引用类别、名称和程序集编号，
> 注册表遍历结束后才为命中路径补充上下文名及入口清单信息。暂停期间只复制编号、类别和字符串，
> 同一对象的多个来源共享后续步骤。恢复 VM 后再生成文本或分配结构化报告，构造中的托管对象
> 在后续分配期间临时固定。两种结果都不持有程序集对象。
> 第 1 层框架边常驻注册仍待实施。

### 为何 z42 能、.NET 不能
z42 **自有 GC**：可达性扫描时能记录"引用从哪来"；.NET GC 不暴露 root 来源，用户只能外部 profiler 硬挖。z42 做成内建、context-aware。

### 第 1 层：框架边报告（便宜，随时可查）
结构性保留边**有限可枚举**（都经组件框架注册槽），按 context 列出：cross-zpkg 调用缓存、类型注册表/方法表、observer/handler/lazy_loader 注册、泛型单态实例、JIT/tier 产物、**内部缓存边（类型 metadata 被全局强引用 / 反射缓存条目 / interned 串表持有者 / typeof-Type 缓存）**、native（dlopen 句柄 / FFI 回调 / 未解 pinned）。= Erlang `check_process_code` 的泛化。

### 第 2 层：堆保留路径报告（较重，按需经 GC walk）
抓普通用户代码持引用那类（.NET 式 static/event/闭包泄漏）：对 context 内仍可达对象，计算**从 context 外部到它的保留路径**，报出"哪个外部对象/线程栈帧/根 持有它"。
- 实现：倾向**平时零开销、诊断时 on-demand 反向可达**（profiler 式 retaining paths）；必要时 GC mark 顺带 root-source-tagged 出"外部入边集合"做常态轻量版。

### 暴露面
- 运行时 API：`Std.Diagnostics.whyRetained(ctx)` / `retainers(ctx)`（挂 `Std.Runtime` 族）。
- dev 工具：`z42vm --diagnose-context <id>`；或经 observer 在卸载迟迟不发生时自动 dump。
- 与 tiered-execution 的 `inspect_artifacts()` **统一同一保留边模型**。

---

## 6. native 资源（修 .NET #5）
context 持有的 native 扩展库句柄（ext.rs dlopen 的 `libz42_*`）teardown 时**显式 dlclose**；FFI/pinned 边界（`feedback_interop_pinned`：String/Array pinned 零拷贝给 native）卸载前**确保无在途 native 调用 + 解除 pinned**；native 侧持有的回调指针登记为保留边，未释放则诊断报出。

---

## 7. 静态状态迁移（.NET #6）
默认"卸载即弃状态"（明确，不静默）；hot-reload 需保状态时提供**显式迁移钩子**（旧 ctx → 新 ctx 搬迁），不像 .NET 完全甩给用户。

---

## 8. 卸载流程

1. 宿主显式调用 `Unload()`。上下文从 `Active` 进入 `Unloading`，拒绝新增程序集，移除解析订阅并清理缓存。
   切换版本时，宿主负责发布新版本的引用。旧版本的现有引用仍指向原程序集。
2. 共享堆的 major GC 检查待卸载上下文的保留引用。没有外部保留时，Loader 移除程序集和上下文记录，
   释放相应的私有状态。`CreateCollectible` 创建的上下文在请求卸载前保持活动。
   `CreateAutomatic` 从初始句柄分配完成后就参加同一套可达性检查。若在增量清扫期间追加了程序集，
   本轮快照无法识别它的实例，回收要等待下一轮。自动模式拒绝长期订阅，避免静态回调表持有上下文。
3. 如果仍未回收，使用 `GetUnloadDiagnostics(id)` 观察状态，再用 `GetUnloadPaths(id)` 定位引用。
   释放引用后由后续 GC 重新判断。具体机制见[卸载与回收](load-context.md#卸载与回收)。

第 4 至 7 节的元数据集中释放、完整框架边诊断、原生资源清理及状态迁移属于目标设计。

---

## 9. 决策记录
| # | 决策 |
|---|---|
| a | 按 ALC 整体卸载，按程序集中的声明区分同名类型及其版本 |
| b | 显式请求卸载，GC 确认可回收后释放；**必须有保留根诊断**（§5） |
| c | **内部态/缓存池同等回收**（§4）：context arena 确定性 free + 缓存不自钉铁律 |

---

## 10. 交叉引用
- 回收 / 诊断 / 帧迁移 / hot-reload 共用基建：[tiered-execution.md](tiered-execution.md)
- 组件框架（observer / 注册槽 → 边可按 ctx 摘除）：[componentized-runtime.md](componentized-runtime.md)
- per-context 全局态 / ALC 延后项出处：[vm-architecture.md](vm-architecture.md)
- 诊断事件总线（`whyRetained` / context 生命周期事件 emit 于此）：[diagnostics.md](diagnostics.md)
- 卸载所依赖的统一 safepoint 协议 + 精确 GC（可靠卸载的前提）：[safepoint.md](safepoint-design.md)
