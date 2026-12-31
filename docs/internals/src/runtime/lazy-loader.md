# LazyLoader：zpkg 依赖懒加载与命名空间解析

> 代码：`src/runtime/src/loader/`
> 相关：[VM 总体架构](vm-architecture.md) · [加载上下文](load-context.md) · [缺符号不再静默](missing-symbol.md)

## LazyLoader：zpkg-based 依赖懒加载

VM 读取编译映像时接受 `.zbin` 和 `.zpkg`。两种后缀共用格式版本、文件头与 Indexed 成员校验。
依赖按清单记录的文件名精确查找，宿主收到原文件名及相同的文件类别。仅改名不会重写已编译的依赖边。
SDK 隐式预加载的标准库仍为 `z42.core.zpkg`。

### 为什么是 zpkg-based

**为什么不是 namespace-based**：若 Call miss 时从 FQ func_name 提取 namespace
前缀，调 `resolve_namespace` 在 libs 目录找**唯一**一个声明该 namespace 的
zpkg。若 ≥2 个 zpkg 共享同 namespace → `bail!("AmbiguousNamespaceError")`。

**为什么不行**：与 C# BCL 对齐后，`Std.Collections` namespace 同
时出现在 `z42.core.zpkg`（List / Dictionary）和 `z42.collections.zpkg`
（Queue / Stack）。namespace-based 模型会拒绝这种合法情况。

**zpkg-based 模型**：对齐 C# CLR 的 AssemblyRef 模型 —— **zpkg 是加载
单位，namespace 是逻辑分组**，多 zpkg 可共享同 namespace。

### 核心数据结构

```rust
struct LazyLoader {
    search_dirs: Vec<PathBuf>,     // 按序解析依赖 zpkg 文件名的目录列表
    loaded_zpkgs: FxHashSet<String>,                  // 已加载 zpkg 文件名
    declared_zpkgs: FxHashMap<String, ZpkgCandidate>, // 声明但未加载

    type_registry: FxHashMap<String, Arc<TypeDesc>>,  // FQ name → TypeDesc
    impls: FxHashMap<String, Vec<String>>,            // target FQ → [trait FQ]（各包 IMPL 段汇总）
    symbol_owners: FxHashMap<String, String>,         // 符号键 → 定义它的 zpkg 文件（各包 DEPS 符号表汇总）
    short_symbols: FxHashMap<String, Option<String>>, // 短名 → 唯一全名（反射短名查找用）
    // …另有 newly_loaded 暂存区、「确定解析不出」的负缓存、歧义名登记，
    //   以及 VmCore 的 cctor registry 与 FuncTable / TypeTable / StrTable 的 Arc ——
    //   FuncTable 就是函数注册表（FQ name → FnId → Function，见上文 `funcs`），
    //   各包的字符串池追加进 StrTable（见上文 `strings`），类型入表时顺带登记 cctor
}

struct ZpkgCandidate {
    file_path: PathBuf,
    namespaces: Vec<String>,  // 该 zpkg 导出的 namespace 列表（从 NSPC section 读）
}
```

已加载包的同名冲突由 `LazyLoader` 保存，首次登记冲突时置位所属 VM 的 `FuncTable` 标记。
解释器在标记置位后才锁定加载器查询精确名字。JIT 的原生字段读取经组件桥取得标记地址，因此已生成的代码也能看到之后登记的冲突。
同一 VM 的 worker 共享该地址，独立 VM 使用各自的标记。

> **解析 vs 生命周期分层**：
> `loader/locate/namespace_index.rs` 扫描各搜索目录，从 zpkg 的 NSPC 段提取候选。
> 候选扫描校验 STRS 字符串池的全部段索引，只构造 NSPC 所引用的命名空间字符串。
> 按文件名发现候选时同样只构造 NSPC 字符串，并额外校验包版本、META 和 DEPS 的包名、命名空间与符号索引。
> 一次加载中的裸 `.zbc` 命名空间查询共享延迟建立的候选快照，首次查询时扫描，后续按命名空间精确匹配。
> 搜索目录顺序优先，同目录按文件名排序。快照随本次查询操作释放，后续加载可以发现新包。
> 已声明的文件依赖按包名定位。按需加载候选由 `declared_zpkgs` 和 `loaded_zpkgs` 管理。

### 类型查询与补全

对象分配、异常构造、泛型方法的结构体分配、静态字段检查和接口槽回退通过 `RuntimeLoader::resolve_module_type` 查询调用模块中的声明。
调用模块可能与入口模块不同。静态初始化和零值、结构体字段路径与布局转换、数组分配和批量操作使用入口模块的 `resolve_type`。
即使没有安装惰性加载器，入口模块中声明的值类型也保留其布局。数组分配与元素装箱按同一顺序查询，先查特化实例，找不到时再查泛型定义。
嵌套联合字段优先使用帧槽保存的描述符。数组元素视图沿用分配时的类型查询规则。
数组转换检查会识别入口模块中已声明的无命名空间类型，只有尚未绑定的形参才能匹配其他实参。
两条路径都由 `resolve_declaration` 沿 TypeId 读取已发布的描述符，避免在基类补全后继续使用旧字段表。
跨包基类尚未合并时，只有已解析且同一 TypeId 的完整定义才能替换当前声明。其他加载上下文中的同名类型不能参与补全。

名称绑定由加载器负责。泛型实例判断经 `TypeQueries` 查询，每个宿主线程用 64 个槽缓存最近结果。相邻目标键连续排列，不同定义与实参按不同步长分散到槽中。完整键和上下文代次均匹配才能命中。槽只保存整数和布尔值。冲突回查上下文的共享表，显式重载换代并释放表容量，旧查询不能回填新表。

类型参数、数组元素和目标类型键的线程缓存共用泛型实例的代次。重载按此顺序锁住三张查询表，再切换实例代次并移出旧表，避免线程把旧答案记到新代次。普通查询一次只锁一张表，在锁外计算，写回前在锁内复核代次。

### Call miss 触发策略（引用表精确路由 → 策略 C → 回退 B）

```
try_lookup_function(func_name):        # RuntimeLoader 先查 per-thread fn_lookup_cache，再取 lazy_loader 读锁探测
  if 函数注册表（FuncTable.by_name）has func_name → return hit
  if 负缓存命中 → return None

  # 引用表精确路由（lazy_loader/symbols.rs）：引用方的 DEPS 记着「这个名字由哪个包定义」
  key = symbol_key(func_name)          // 剪掉 `<…>` 泛型实参与 `$…` 签名后缀
  owner = symbol_owners[key]（精确：类型 / 自由函数）
       或 symbol_owners[key 去掉末段]、[再去一段]（成员名 → 所属类型，非精确）
  if owner:
    load_zpkg_file(owner)
    if 函数注册表（FuncTable.by_name）has func_name → return hit
    if 精确: 记负缓存; return None     # 定义包里没有 = 真缺符号，不再加载别的包

  # 策略 C：按 namespace 前缀筛选候选 zpkg（静态引用之外的名字：反射、运行期拼出的名字）
  ns = namespace_prefix(func_name)   // e.g. "Std.Collections.Stack.Push" → "Std.Collections"
  for zpkg_file in declared_zpkgs:
    if zpkg_file not in loaded_zpkgs
       and zpkg.namespaces 含 ns 或以 ns. 开头:
      load_zpkg_file(zpkg_file)
      if 函数注册表（FuncTable.by_name）has func_name → return hit

  # 策略 B 回退：若策略 C 无匹配，遍历所有剩余 declared-but-not-loaded，
  # 并迭代到不动点（加载一个包会把它自己的依赖登记成新候选）
  loop over declared_zpkgs - loaded_zpkgs:
    load_zpkg_file(zpkg_file)
    if 函数注册表（FuncTable.by_name）has func_name → return hit

  记入「确定解析不出」负缓存; return None  # 真正 undefined
```

引用表路由对应 .NET 的 TypeRef ResolutionScope：引用方元数据直接写明定义所在的程序集（AssemblyRef），
运行期从不按命名空间猜。z42 的「引用方元数据」是每个包的 DEPS 符号表（编译器在绑定期按符号归属包记录，
见 [zpkg DEPS](../formats/zpkg.md#deps--依赖表)）；入口包的在 boot 时播种（`ProgramInputs.eager_deps`），其余包的在
它被加载时并入，所以「当前能执行的代码」引用到的名字总能精确路由。

- **精确 / 非精确**：名字本身（去泛型实参 / 签名后缀后）就是登记的类型或自由函数 ⇒ 精确，定义包缺失或符号在包里找不到时即判缺
  （.NET 的 MissingMethodException / TypeLoadException）。只命中所属类型的成员名不判缺：方法可能来自别的包的
  `impl` 块或基类，交给后面的策略。
- **同名多主**：先登记者胜（两个包定义同一个全名是编译期 E0601 的地盘）。
- **反射短名**（`Type.GetType("Foo")` 一类不带点的名字）：`short_symbols` 里唯一对应的全名先精确加载；
  查不到才走全量加载兜底。

策略 C 按 namespace 前缀筛选候选 zpkg，只服务没有静态引用的名字。前缀先剪掉泛型实参与签名后缀
（`Std.List<Std.Int32>`、`F$1$Std.List<int>` 里的点不算命名空间分隔）。

策略 B 是安全网，处理 zpkg 元数据不完整 / 用户 zbc 的 import_namespaces
不全等边界情况。

### Call 站点 token：FnId

`ResolvedTokens.method_tokens[site]`（`AtomicU32`）存被调函数的 `FnId`。入口函数的 `FnId` 等于
`module.functions` 下标，惰性包函数的 `FnId` 排在其后，所以一个 u32 就够得着所有已登记的函数。

- **解析期按名填**（[resolver.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/metadata/resolve.rs)）：
  `module` 是 FuncTable 的入口模块时（`FuncTable::is_entry`，生产路径恒成立），名字经 `FuncTable::id_of` 解析——
  先入口模块、再已登记的惰性函数，与调用路径冷解析同一优先级。惰性包里的函数首执解析时自己的包已登记，
  **包内调用一开始就绑好**；调入尚未加载的包的站点留 `UNRESOLVED`。只查不加载。签名容不下本站点实参数的目标
  不填（与首次绑定同一判定，见 [missing-symbol.md](missing-symbol.md)）。
- **调用**：

```
token 已绑定:
  t < module.functions.len() → module.functions[t]       # 入口函数（= FnId）
  否则                        → ctx.funcs().get(FnId(t))  # 惰性函数，无锁
token = UNRESOLVED（bind_callee，冷路径）:
  module.func_index 命中 → 签名判定 → 写回下标
  否则 try_lookup_function（可能加载包）→ 签名判定 → 写回 Function.id
  都没有 → MissingSymbolException
然后：包初始化屏障 → cctor 屏障 → （JIT 运行中）计数 / 已编译则转 JIT 原生码 → 歧义判定 → 执行
```

- **对非入口模块**（单元测试里 `VmContext::new()` 配一个手搭模块）：token 只会是该模块自己的下标——
  解析期不按 FuncTable 填，冷路径也不缓存惰性目标（它的 `FnId` 可能与模块下标同号）。上面「t 在模块范围内取
  模块函数」的读法对两种情形都对。
- **写回是 `Relaxed`**：token 指向的槽位在写回之前已由 `SegVec` 的 Release 发布，读者 `get` 用 Acquire。
- **静态初始化排空**：命中 token 不经过 `try_lookup_function`，也就不顺带排空待加载类型队列。
  这与已绑定的入口函数调用一样：队列只由函数解析（resolver 在发布 `resolved` 前排空）和包加载（加载它的
  `try_lookup_*` 在释放锁后排空）填入，到执行调用时已排空。golden `static_init_concurrent`（cross-zpkg）守这一点。
- **JIT 共用这组 token**：JIT 的槽位按 `FnId` 索引，所以已绑定的 token 直接烘焙成 `Call` 的 `method_id`
  （`translate/ic.rs` `method_id_at`，惰性目标也一样），未绑定的站点在运行时读同一个 token 单元，首次按名绑定也走
  同一个 `bind_callee`（见下文「JIT cross-zpkg 调用解析」）。解释器按 token 调用时也计数，惰性函数与入口函数一样
  到阈值升层、编译后转原生码。
- **函数引用同理**（P1-2 PR 8）：`LoadFn` / `MkClos` 站点有自己的 token（`fn_ref_tokens`，同一套预填与首执
  绑定规则，不做签名检查），值里存目标 `FnId`，`CallIndirect` 按 id 派发。见下文「闭包 dispatch」。

### 惰性加载函数的 token 首执解析

上面所有 per-site 缓存（`method_tokens` / `vcall_ic` /
`field_ic` / `builtin_tokens` / `static_field_tokens` / `obj_new` / `fn_ref_tokens` / `site_index`）
都挂在 `Function.resolved: OnceLock<ResolvedTokens>`，由
[`resolve::resolve_module`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/metadata/resolve.rs) 一次性填充。
但 `resolve_module` **只经 `vm/assembly.rs::build` → `resolve_tokens` 对 entry module 跑一次**——而
interp/JIT 模式下依赖是**纯惰性加载**（[loader/program.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/loader/program.rs)
`is_eager = matches!(mode, Aot)`，非 AOT 全 false）：除用户 artifact 外，
**所有依赖 zpkg**（自编译时即 z42c.core / z42c.syntax / z42c.semantics /
z42c.emission / z42c.pipeline 全部）经 `LazyLoader::load_zpkg_file` 进函数注册表，其
`Function.resolved` **永不被 set**。

若不做首执解析，后果是：**整个自编译工作负载（跑在惰性加载的 z42c.* 里）dispatch 时所有 per-site
缓存全失效**——`resolved == None` → `site_idx` 恒 `UNRESOLVED` → VCall 无 PIC、
Field 无 IC、Builtin/Static 走名字查、每个 Call 都对 entry module 的
`func_index` 做一次 String hash+`memcmp` 且 miss、再 `try_lookup_function`。
profile 里 `get_inner`+`memcmp`+`try_lookup_*` 的大头即源于此。

Core 在 `lower_function_for_interp` 为基线引擎生成共享 IR 时检查函数的解析缓存。若尚未填充，
则调用 `resolve_function_tokens` 解析该函数的站点。后续执行复用已缓存的结果。

**模块身份不变式（关键正确性约束）**：填充用的 `module` 必须是该函数**运行期实际
dispatch 所对的 Module**——始终是 entry module（惰性 callee 由调用方的 `module`
一路透传，根在 entry）。`method_tokens` 按 `module` 解读（见上一节），`obj_new` 的 ctor 载荷同样是
`FnId`、只对入口模块预填和使用；对**别的** module 解析会铸出错目标。尚未加载的包里的目标
在此解析为 `UNRESOLVED`，首次调用时绑定（见上一节）。**`field_ic`（运行期首派填充，载荷是类内字段下标）、
`builtin_tokens`（全局闭集）、`static_field_tokens`（全局 `ctx.resolve_static_field_id`，
锁保护幂等）** 与 module 下标无关；**`vcall_ic`** 的载荷是被调函数的 `FnId`（与 `method_tokens`
同一套解读：入口函数 = `module.functions` 下标，惰性函数是其后的 id），它在运行期首派时才按实际
dispatch 的 `module` 填写，同样满足上面的身份不变式 → 这几条是首执解析的主要收益来源。

- **只填被执行的函数**：比"加载时对整个惰性 module 跑 `resolve_module`"更省
  （加载但从不调用的函数零解析开销），且天然拿到正确的 entry-module 身份。
- **并发安全**：worker 线程可并发首执同一函数；两者各自构建等价 `ResolvedTokens`
  （静态字段 id 按名幂等、同值），`OnceLock::set` 取胜者，落败者丢弃无副作用。
- **实测**：自编译前端 typecheck **1.26× faster**，`dump bound` 输出逐字节一致，
  无格式/wire/语义变更。

### JIT cross-zpkg 调用解析

JIT 按函数**惰性**编译（首次或达调用阈值才编，机制见 [jit.md](jit.md)），槽位按 JIT id（= `FnId`）索引，
入口模块与依赖包的函数使用同一张表。CLI 的解释器与 JIT 按需加载路径候选，嵌入入口在装配前通过文件回调读取声明的依赖闭包。跨包 callee 在其所属包内定义，也有 `FnId`。
普通跨包调用以 `jit_call` 为例，按以下顺序处理。

1. **取 id**：烘焙的 `method_id` → 站点 `method_tokens` 单元 → 都没有时按名绑定：解码名字、调 interp 的
   `bind_callee`（`func_index` → `try_lookup_function`（可能加载包）→ 签名判定 → 写回 token），找不到抛
   `MissingSymbolException`。之后这个站点再不碰名字。
2. **取入口**：`resolve_fn_by_id_tiered(id)`。已编译 → 包初始化 / cctor 屏障（用被调函数自己的名字，门关着时
   不读）→ 原生调用。
3. **interp 兜底**：取不到入口（未达阈值 / 不可翻译 / 编译失败）时按 id 取 `&Function`，过歧义判定、
   包初始化与 cctor 屏障，直接从调用方寄存器填帧在**解释器**上执行，结果回填 JIT caller 帧。
   各路顺序都是「解析 → 签名判定 → 包初始化 → cctor → 执行」，与 interp `exec_call::call` 同序。

### 单函数 interp 降级：不可 JIT 翻译的 opcode

Core 在为优化引擎准备 IR 时用 `jit_unsupported_reason` 检查函数。只要其中一条指令需要解释执行，
整个函数就回落到基线引擎。例如，取局部变量地址和固定指针都需要这条路径。
具体限制由 `unsupported_reason` 定义，泛型调用本身不会导致函数被拒绝。

降级以函数为单位。调用方仍可运行原生代码，被调函数的入口不可用时由解释器执行。
两条路径都要遵守包初始化和类型初始化屏障。

> 净效果：JIT 尽量编原生码，含 interp-only opcode 的函数在解释器上跑（它调用的已编译函数仍经混合模式
> 分流回原生码），全程对外行为与 `--mode interp` 一致。回归测试：`src/tests/refs/{out_var,
> in_param,ref_local,ref_nested}` 在 interp + jit 双模式皆过。

### 依赖传递（着色算法）

```
load_zpkg_file(file_name):
  if file_name in loaded_zpkgs → return    # 已加载/正在加载（防 re-entry）
  loaded_zpkgs.insert(file_name)           # ★ 着色：先标记后加载

  artifact = decode_program_file(file_path)
  登记字符串池与函数的 str_base + 并入函数注册表 / type_registry（first-wins）

  # 递归展开该 zpkg 自己的 ZpkgDep 进 declared 集合
  for dep in artifact.dependencies:
    if dep.file not in loaded_zpkgs and not in declared_zpkgs:
      declared_zpkgs[dep.file] = ZpkgCandidate::build_in_dirs(search_dirs, dep.file)
```

**为什么先着色后加载**：若 A 依赖 B、B 又依赖 A（或自依赖），加载 B 时
`load_zpkg_file("a.zpkg")` 立刻返回（因 A 已在 loaded 集合），避免无限递归。

### 函数 / 类型冲突（first-wins）

并入函数注册表 / type_registry 时若遇同名 entry：保留先加载者 +
`tracing::warn`。预期同名冲突不应发生（编译期类型检查捕获）；若发生，稳定
的行为（不随加载顺序变化）比"最后加载者覆盖"更安全，和 C# CLR 一致。

### ConstStr 索引重映射

入口模块的字符串池占用 VM 字符串表的前 `n` 个槽位。注册依赖包时，`StrTable` 返回该包的首个字符串 id，加载器把它记在每个链接函数的 `str_base` 中。共享 IR 仍使用包内索引。

直接加载 packed 包时，`append_packed` 接管懒解码器的只读 `STRS`，跳过可编辑副本的构造和逐项比较。
注册已解码模块时，`append_module` 处理调用者可能修改过的字面量。独占模块的字面量表
若仍与懒解码器的 `STRS` 逐项相同，字符串表直接引用这份只读文本，无需保留函数体。
若字面量已修改或没有懒解码数据，字符串表接管模块的字面量表。多个使用方共享模块镜像时，
字符串表继续持有镜像的 `ModuleData`，各 VM 独立驻留 GC 字符串。

例如，某包的首个 id 为 100，函数中的 `ConstStr(3)` 在 IR 降低时经 `Function::resolve_str_id`
得到 103。这样注册依赖时无需解码或改写函数体。执行与驻留过程见
[每 VM 的字符串表](vm-architecture.md#conststr每-vm-的字符串表)。

### 按路径或字节加载的去重规则

`ModuleLoader.Load` 和内存加载都按 `.zpkg` 清单中的包名去重。多个包可以共享首个命名空间，
因此每个包都要独立注册函数和类型。例如，同一 VM 内的两个测试包都可以在
`Std.Json.Tests` 中声明测试。重复加载同一个包时保留首次注册的符号。
裸 `.zbc` 没有包名，仍按模块名去重。

### `z42.core` 永不经过懒加载

`z42.core.zpkg` 在 `loader::prepare_startup` 阶段由文件回调或显式目录读取，并在 VM 装配时登记。已加载文件名写入 `initially_loaded_zpkgs`，惰性加载器复用这份记录。

### 两阶段类型加载：cross-zpkg subclass 字段继承

**问题**：`build_type_registry` 在每个 module 加载时**单独运行**，只能
基于本 module 的 `type_registry` 解析 base 类。当 z42.io 中的 `class
Sub : Std.Exception { ... }` 加载时，`Std.Exception`（在 z42.core）尚
不在 z42.io 的本地 registry —— `registry.get("Std.Exception")` 返回
`None`，继承的字段 / vtable 槽位丢失。`Sub.fields` 只含自己声明的字段，
`field.set @Message` 触不到正确的 slot，`Message` 永远是 null。

**解决方案**：两阶段（skeleton + fixup）类型加载。

**阶段 1 — skeleton**（`build_type_registry`）：
- 计算 **own_fields / own_methods**（本类自己声明的字段 / 方法），保存
  到 TypeDesc。这部分不依赖外部信息，是稳定的。
- 用 `merge_with_base` 计算**初始** `fields / field_index / vtable /
  vtable_index`。本 module 内 base 可解析 → 完整继承；跨 zpkg base 不
  可解析 → 仅含 own 部分（后续 fixup 补齐）。
- `merge_fields` 同步构建字段表和名称索引。子类复制基类的字段和索引，
  按声明顺序追加索引中尚未出现的名字。基类的槽号、类型和可见性优先，
  同一类内的重名声明保留第一次出现的字段。

**阶段 2 — 跨包继承补全**
- 新包的描述符进入 `type_registry` 后，[`LazyLoader::fixup_and_publish`](https://github.com/z42-lang/z42/blob/main/src/runtime/src/loader/lazy/registry.rs)
  调用 `metadata/types/inheritance.rs` 中的 `try_fixup_inheritance_after_publication`。
- 扫描整个 `type_registry`，对每个 base 链 *新近可解析* 的 TypeDesc
  （`needs_fixup` 检测），用 `merge_with_base` 用全局 registry 重算
  layout，然后 `Arc::make_mut` mutate 该 TypeDesc。
- `fields_need_fixup` 用基类索引排除继承来的名字，依次核对本类新增的槽。
  遇到重复声明时，通过子类索引确认该槽已经核对过，无需另建去重集合。
- 基类晚到且与子类字段重名时，字段总数可能不变。带有 `base_unmerged`
  标志的类型还要核对继承部分的字段顺序、类型和可见性。
  每轮读取同一份快照，`A → B → C` 中的 C 要到下一轮才能看到 B 的新布局。
  加载器在本轮没有布局更新时，统一清除整条基类链均已解析的标志。
  没有字段和实例方法的标记基类也能在这一轮完成补全。
- 若祖先尚未加载，仍可合并已知的基类部分。若沿基链遍历超过注册表中的类型数，
  则该链存在循环，保持未解析状态并跳过重建，让其他继承链正常完成补全。

**`Arc::make_mut`（clone-on-write）**：常态下 lazy_loader 是当前 TypeDesc 的
**唯一**强引用持有者（type 还没被实例化；`build_type_registry` 之后立刻
`module.type_registry_vec.clear()` 释放 by-id Vec 的 Arc 副本），此时
`make_mut` = in-place mutate。**例外**：seeded 的 eager 类型若本身 own-only（见下），
strong_count ≥ 2 且 `needs_fixup` 为真 —— 若用 `get_mut` 会失败而**跳过 +
每轮 WARN**（对一个从不派发、base 无字段的死类刷屏假警报）。故 `make_mut` 用
clone-on-write：给 lazy registry 一份私有、已 merge 的副本（lazy-lookup 路径
拿到完整 vtable/fields、收敛不再 warn），eager 源 module 保留其 own-only 副本
（不受影响）。

**Eager-loaded 类型的可见性**：merge 后的 main module（含 z42.core）
的 TypeDesc 通过 `VmContext::seed_lazy_loader_types(&final_module.type_registry, &func_names)`
克隆到 LazyLoader 的 `type_registry`。这些 Arc strong_count = 2（main
+ lazy_loader）—— **通常**不需要 mutate，因为 `build_type_registry` 已正
确解析了它们的 base（base 在同一 merged module 内）。**唯一例外**：base 位于
*仅惰性加载* 的 zpkg（如 `class ProjectHooks : BuildHooks`，app 未静态链
`z42.build`），则该 eager 类型 own-only 且 `needs_fixup` 为真 —— 由上面的
`make_mut` CoW 兜底。

**`needs_fixup` 计算**：
```text
expected_field_count  = base.fields.len() + len(unique own_fields not in base)
expected_vtable_count = base.vtable.len() + len(distinct simple_names of
                        own_methods not already in base.vtable_index)
needs_fixup = td.fields.len() != expected || td.vtable.len() != expected_v
```

**幂等性**：fixup 运行两次产生相同结果。已正确的 TypeDesc（`needs_fixup`
返回 false）跳过；`make_mut` CoW 后该副本 `needs_fixup` 即为 false → 下一轮
不再重算 → 收敛到 fixed point。

**延后未解析**：base 一直不可解析时 → 不报错，TypeDesc 保持 own-only
状态。下次新 zpkg 加载触发的 fixup 会重试。VM 退出时若仍有 own-only
的子类，相关字段访问会写入越界 slot（潜在 UB）—— 当前依赖 build 系统
保证依赖完整性；未来可在 try_lookup_type 路径加 "all-deps-loaded" 断言。

---

## resolve_namespace / resolve_dependency 的分工

位置 `src/runtime/src/loader/locate/namespace.rs`

| 函数 | 签名 | 语义 | 调用方 |
|------|------|------|--------|
| `resolve_namespace(fs, ns, libs_paths)` | `-> Result<Vec<PathBuf>>` | 返回所有声明该 namespace 的 zpkg 路径 | 编译工具与诊断的单次查询 |
| `resolve_dependency(zpkg_file, libs_paths)` | `-> Result<Option<PathBuf>>` | 在本地文件系统按 zpkg 文件名直接查找 | 按文件名定位的调用方 |

**设计权衡**：`resolve_namespace` 保留（返回所有声明者而非 bail），而非彻底删除。
理由：编译器 / 诊断工具仍可能问"哪些 zpkg 提供某 namespace"，保留此 API
更通用。
