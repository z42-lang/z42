# 方法派发、JIT 桥接与内建调用

> 代码：`src/runtime/src/exec/`、`src/runtime/src/metadata/dispatch/`、`src/runtime/crates/z42-jit/`
> 相关：[VM 总体架构](vm-architecture.md) · [JIT 惰性逐函数编译](jit.md) · [对象协议的派发](object-protocol-dispatch.md) · [内联缓存（PIC）](inline-cache-publication.md)

## VCall 分发与 TypeDesc

### ObjNew dispatch（与 VCall 对称）

解释器的 `ObjectService::obj_new_interp` 从接口版本 5 起显式接收调用方模块句柄。
可卸载模块中的[共享实例构造](load-context.md#在插件中构造共享程序集的实例)单独处理。
Core 按清单绑定定位依赖，复制实参并固定引用，在依赖中执行类型初始化和构造器。
即使调用点带有栈分配提示，跨程序集对象也在共享堆上分配。成功时写入 `dst` 并返回 `0`，
异常时返回 `1`，不会把外部构造器交给调用方的解释器计划。

以下为宿主模块的分配流程。

`Instruction::ObjNew { dst, class_name, ctor_name, args }`。类与构造器的解析是 interp 与 JIT 共用的一份
（[obj_new.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/exec/ops/obj_new.rs)），
两侧只决定怎么跑 ctor：

```
1. 类：站点缓存 class 命中 → 直接用（每次仍做歧义判定）
       否则 module.type_registry[class_name] | ctx.try_lookup_type(class_name)
            | 判定缺失（MissingSymbolException） | make_fallback_type_desc(...)
       → base_unmerged 时换惰性加载器修好的那份 → 歧义判定 → 基类缺失判定
       → 完整描述符写入站点缓存（回落描述符、基类未合并的不写）
2. 包初始化屏障 → 类型初始化（cctor）屏障            # 站点 init_ready 记着当前屏障纪元时跳过
3. ctor：站点缓存 ctor（FnId）命中 → fn_by_id 无锁取函数
         ctorless 标记仍有效 → 无 ctor
         否则 module.func_index[ctor_name] | ctx.try_lookup_function(ctor_name)
            → 签名判定（不符则抛、不缓存）→ 写回 FnId
            | 都没有：判定缺失则抛，否则记 ctorless 标记
4. 分配对象：Heap::alloc_instance 取一个清零的对象块（TypeDesc::object_bytes_len() 定尺），写对象头，
   泛型实例按实参改写型参字段（generic_field_zero_overrides），建完才发布（栈分支：OwnedObject::new_instance）
5. if ctor: 解释器 → obj_new_interp 交回 (ctor, obj)，在自己的执行循环里跑 ctor（见下）
            JIT → obj_new_frame 在 Core 里跑：已编译 → 原生（按 FnId 计数升层），否则 interp
   else:    skip ctor call（默认无参 ctor 语义；TypeChecker 已确保有显式 ctor 时 ctor_name 命中）
6. frame[dst] = obj
```

ctor 在分配**之前**绑定：绑定可能加载包、跑包初始化器，而刚分配的对象只在 Rust 局部变量里时不是 GC 根。

**解释器的 ctor 交接**：解释器调 `ObjectService::obj_new_interp`，Core 做完步骤 1–4 后按情况收尾：
无 ctor → 写 `dst` 返回 `0`；优化层装着且该 ctor 已编译、或 ctor 只由本次惰性绑定持有（没有模块
`FnId`，返回后即释放）→ Core 照 `obj_new_frame` 跑完并写 `dst`；其余返回 `3`，把 ctor 的
`FuncHandle` 与新对象交给解释器，解释器取计划后直接在本线程的执行循环里起 ctor 帧，
不再经 `BaselineTier::invoke` 重入。交接期间新对象不在任何调用方寄存器里，它靠两点保活：

- 从 Core 返回到 ctor 帧入栈之间没有 safepoint（取计划不分配 GC 对象，入口的 ref 形参拷入只读）；
- ctor 帧在所有 IR 寄存器与实参之后多留一个槽存新对象（`exec_ctor_from_regs`），ctor 体即使复用
  寄存器 0，整个调用期间对象也一直被栈扫描看到。

`dst` 在 ctor 正常返回后才写：`dst` 可能就是某个实参寄存器，ctor 抛异常时 `dst` 保持原值。
ctor 挂起与 Core 路径一样按「构造器中不可挂起」报错。

**解释器的字节码 `BcOp::ObjNew` 站点缓存**：非调试、无优化层（纯解释器模式）下，字节码计划为
非泛型、非栈分配的 `ObjNew` 站点维护 `ObjNewFastSlot`（`plan`、`ready_ptr`、`epoch_ptr`）。
首次走完 `obj_new_interp` 后，无构造器的 0 参站点写入 `OBJ_NEW_CTORLESS_SENTINEL`（后续直接走
3 参 `obj_new_ctorless_fast`），有构造器的站点经 `obj_new_direct_probe` 记下站点屏障指针并缓存
构造器的 `PreparedPlan` 指针；热路径只需校验 `init_ready == barrier_epoch` 后调 3 参
`obj_new_plain_alloc_fast`，再直接走 `try_receiver_stores`（仅字段赋值 ctor 跳过帧推入）或
`exec_ctor_from_regs`，省去 `exec_abs_ir_cold`、15 参 `obj_new_interp` 与每次 `plan_of` / `prepare_function`。

**Core 跑 ctor 时的保活**：`obj_new_frame` 与 `obj_new_interp` 的 Core 收尾分支用
`ThreadExecState::scoped_root` 把新对象压进本线程的作用域根栈，ctor 返回、分支结束时守卫弹出。
根栈只由本线程读写，GC 暂停时随异常交接一起扫描（`visit_exception_roots`），不经堆的分片持久根表，
每次构造省去一次哈希插入与删除。守卫按 LIFO 嵌套，释放时截断到自身深度。

**JIT 的内联直接 ctor 派发**：对于非泛型、非栈分配、显式实参不超过 7 个的热点 `ObjNew` 站点，
JIT 生成代码复用 `JitDirectCallIc`（`translate/object.rs` `emit_obj_new_direct_ic`）。
冷路径 `jit_obj_new_direct` 调完 `obj_new_frame` 后经 `ObjectService::obj_new_direct_probe`
取出已缓存的 ctor `FnId` 与站点屏障指针（`&site.init_ready`、`barrier_epoch_ptr`），若 ctor
已编译且实参数匹配，则把原生入口装入 IC，并把 `frame_len` 多留 1 个尾部槽。热路径在校验
`init_ready == barrier_epoch`、栈帧与 `RegSlab` 余量后，调 3 参的 `ObjectService::obj_new_plain_alloc_fast`
直接把新对象分配进 `callee_regs[0]`，同时复制到尾部槽 `callee_regs[frame_len - 1]` 保活，
不经 `obj_new_frame` / `invoke_from_jit` / `try_invoke_tiered` 直接 `call_indirect` 调入已编译 ctor；
正常返回且 arena 干净时直接弹出帧并把新对象写进 `dst`，否则进 `jit_direct_call_post_cold`。
0 参站点在 IC 未装入 ctor 时仍先试 `obj_new_ctorless_fast`，无 ctor 类不受影响。

**站点缓存**（`ResolvedTokens.obj_new[site]: ObjNewSite`，[resolver/ic.rs](https://github.com/z42-lang/z42/blob/main/src/runtime/src/metadata/dispatch/ic.rs)）：

| 字段 | 内容 | 何时写 |
|---|---|---|
| `class: OnceLock<Arc<TypeDesc>>` | 类描述符 | 解析期从 `module.type_registry` 预填（基类未合并的除外）；否则首次分配成功后 |
| `ctor: AtomicU32` | ctor 的 `FnId`（与 `method_tokens` 同一套：入口函数 = 下标，惰性函数其后） | 解析期 `FuncTable::id_of` + 签名判定预填；否则首次绑定成功后 |
| `ctorless: AtomicUsize` | 「该类无 ctor」已证明时的函数登记计数 | 解析不到且不是定案缺失时；登记计数一变即失效 |
| `init_ready: AtomicU32` | 初始化屏障已放行时的屏障纪元 | 慢路跑完屏障后，若无待跑的包初始化器、且该类没有 cctor 或 cctor 已在当前代际跑完；纪元一变即失效 |

- **只对入口模块用**：`module` 是 FuncTable 的入口模块（`FuncTable::is_entry`，生产路径恒成立）时才读写缓存；
  单测里裸 `VmContext::new()` 配的模块每次按名解析、什么都不缓存（惰性 ctor 的 `FnId` 可能与模块下标同号）。
- **命中路径**：不哈希类名 / ctor 名、不拿锁（`OnceLock::get` 是一次 Acquire load，ctor id 读 `Relaxed`，惰性
  ctor 只经 `FuncTable::get` 解引用，发布顺序同 VCall PIC，见下文「Polymorphic IC」）。JIT 的 `jit_obj_new` 拿
  烘焙进代码的站点指针（`translate/ic.rs` `obj_new_site_ptr_at`），命中时也不校验名字的 UTF-8。
- **为什么类描述符只缓存完整的**：基类未合并（`base_unmerged`）的描述符还会被加载器的继承修补原地改
  （`Arc::get_mut`）或换成修好的副本，攥着克隆会挡住修补；回落描述符每次现建，与之前一致。
- **仍按名字**：回落描述符的类（编译器合成、不在注册表里的本地类）每次分配都重建描述符。

**与 VCall 对齐的核心**：编译期完整 overload resolution，VM 直查 `ctor_name`，
不做 `${class}.${simple}` 名字推断。
`ctor_name` 含 `$N` arity suffix（重载场景）；单 ctor 时无 suffix。

**字段默认值**：步骤 2 不逐字段填值。对象按加载期组合好的字节布局分配：基元字段落在清零的
字节区（⇒ `0` / `false` / `'\0'` / `0.0`），引用字段为 `Null`（对象块整块清零，`TypeDesc::object_bytes_len()` 定尺，
`object/types/type_desc.rs`）。布局按**声明**算，`T` 型参字段因此被归为引用槽、零值是 `Null`；
泛型实例由 `object/types/field.rs::generic_field_zero_overrides` 按实参把基元型参字段改写成该类型的零值。
interp（堆 / 栈两支）与 JIT (`jit_obj_new`) 共用步骤 4。字段分类依赖 `FieldSlot` 携带的
`type_tag: Box<str>`（从 zbc `FieldDesc.type_tag` 透传），见下文 TypeDesc 结构；
完整的零初始化不变式见 [object-abi.md](object-abi.md)「槽位零初始化」。

ctor 入口由编译器侧 IrGen 注入字段 init（base ctor call 之后、用户 body
之前）；无显式 ctor 但本类或本地祖先链有字段 init 的类，编译器合成无参
隐式 ctor 内联整条链的 init 表达式。详见
`docs/reference/src/language/README.md` §6.3。

### TypeDesc 结构

```rust
struct TypeDesc {
    name: String,                          // FQ 类名，e.g. "Std.Collections.Stack"
    id: TypeId,                            // 进程内全局唯一（见下「TypeId 的作用域」）
    base_name: Option<String>,             // 父类 FQ 名
    fields: Vec<FieldSlot>,                // 布局顺序，基类字段在前
    //   FieldSlot { name: Box<str>, type_tag: Box<str>, … }
    //   type_tag 用于 ObjNew 选默认值
    field_index: NameIndex,                // 字段名 → slot（linear scan，见下）
    vtable: Vec<(String, String)>,         // 方法名 → FQ func name
    vtable_index: NameIndex,               // method → vtable slot（同上）；另含接口槽键 → 实现所在槽的别名
    class_flags: u8,
    visibility: u8,
    cold: Option<Box<TypeDescCold>>,       // own_fields / own_methods / type_params / type_args /
                                           // type_param_constraints / custom_attributes …（非热路径）
}
```

TypeDesc 由 `build_type_registry`（`metadata/types/registry.rs`）在模块加载完成后按 topo
sort 预计算一次，避免运行时重复构建。

#### NameIndex：linear-scan 替代 HashMap

`field_index` / `vtable_index` 用 `NameIndex`（`Vec<(Box<str>, usize)>`）
存储，hot path 是 linear scan。**不是 HashMap**。

**为什么**：
- z42 stdlib + 用户代码典型 class 字段
  / 方法数 ≤ 16。linear scan ≤16 项的 `Box<str>` ≡ `&str` 比
  `HashMap<String, usize>` 探测 + 字符串 compare **快**：cache locality 友好，
  无 hash 函数计算开销，分支预测对小循环友好。
- IC + PIC 已拦截大部分 hot path 命中。
  NameIndex 替换的是 **IC miss 时的 fallback 路径**，把"miss = hash + compare"
  改为"miss = linear scan + str compare"。命中 IC 时完全不走这里。
- 内存：`Box<str>` 比 `String` 省 8 B / entry（无 capacity 字段）。

**何时该退化为 HashMap**：N ≥ 64 entries 时 linear scan 开始亏。当前 z42 没
有这种 class；若未来出现，把 `NameIndex` 内部实现改为 hybrid（N ≤ K linear，
N > K HashMap），调用方零改动 —— `NameIndex` 的 public API 故意按
`HashMap<String, usize>` 子集设计。

**API**：`get(&str) -> Option<&usize>` / `insert(String, usize) -> Option<usize>` /
`iter()` / `FromIterator<(String, usize)>` / `Clone`。位于
[`src/runtime/crates/z42-zpkg/src/index/name.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/crates/z42-zpkg/src/index/name.rs)。

### VCall 指令执行

位置：`src/runtime/crates/z42-interp/src/interp/ops/exec_vcall.rs::vcall`（PIC 命中直调；miss 时调 `exec/ops/vcall.rs::resolve_vcall`）

对象 receiver 的解析（`resolve_vcall` 阶梯第 4 档，伪代码）：

```rust
let type_desc = obj.type_desc_arc().clone();

// 4a. 优先走预计算 vtable（按重载名映射到编译器绑定的 override 槽）
if let Some(&slot) = type_desc.vtable_index.get(method) {
    func_name = type_desc.vtable[slot].1   // → module.func_index，未命中再 try_lookup_function
}
// 4b. module 类层级：resolve_virtual(module, &type_desc.name, method)
// 4c. 沿基类链逐层试 "{cur}.{method}"（及擦除名），
//     基类取自 module.classes，再取自全局 type_registry（cross-zpkg 基类）
// 全部 miss → bail!("VCall: function `{}.{}` not found")
```

解析到的函数（本模块的或惰性加载的）有 `FnId`、且实参个数匹配时，把 `(type_id, FnId)` 写回该站点的
`VCallIc`（见下「Method token system」）。命中时 `exec_call::fn_by_id` 按 id 无锁取回函数（入口函数直接
下标，惰性函数经 `FuncTable::get`），整条命中路径不碰名字。

**关键不变量**：`type_desc.name` 必须是 FQ 名（否则 4b/4c 生成的候选名是 bare 名 → miss）。
`build_type_registry` 从 `Module.classes[].name`
构建 TypeDesc.name，而 ClassDesc.name 由编译器写入 —— 编译期 `QualifyClassName`
是最终决定者。

**泛型实例化的 vtable 含擦除定义的成员**：实例化（`Demo.G<int>`）有自己的 TypeDesc，但编译器只把
**布局特化**过的成员以实例化名发射，其余成员只在擦除定义名下（`Demo.G.Who`；与同名非泛型类共存时是
`Demo.G$1.Who`，即名字里第一个 `<` 之前的部分，`TypeDesc::erased_definition_name`）。`build_type_registry`
收 own methods 时两个前缀都收（同键的特化体优先），合并后的 vtable 才带得上 override。只收实例化名前缀的
话，有基类的 `G<T>` 的 vtable 只剩基类的槽 ⇒ 4a 命中基类实现，永远到不了 4c 的擦除名回落（无显式基的泛型类经
`Std.Object` 同样中招：`ToString` override 被无视）。

> 注：派发目标的**决议**集中在
> `src/runtime/src/exec/ops/vcall.rs`，interp 与 JIT 共用同一条阶梯（boxed primitive →
> boxed struct → primitive/array receiver → object vtable / 继承链），各自只决定「怎么调」。

### 接口调用：接口槽

类的同名重载按「声明序首个 → 裸键、其余 → 全签名键」注册（`Get` / `Get$1$string`），裸键上坐的是哪个
重载只取决于声明顺序，与某个接口要的签名无关；同一泛型接口实现两次（`X : IFoo<int>, IFoo<string>`）时，
一个名字更不可能同时指两个实现。所以接口调用**不按方法名派发**，而按接口槽：

- **键**：`<接口 FQN>[<实参键,…>]#<接口方法名>`（z42c `IfaceSlotKeys`）。精确键带接口实参
  （`Demo.IFoo<string>#Get`），只在实参全部闭合（不含型参）时有；擦除键不带（`Demo.IFoo#Get`），总有。
  `#` 不出现在任何类型名或方法键里，运行期按最后一个 `#` 切分。
- **映射在编译期按签名定案**：接口满足性校验本来就在为每个接口方法找实现（接口实参与 `Self` 代换后比
  签名，沿基类链找），找到时把「精确键 / 擦除键 → 实现方法」登记到类上；类描述符发射时取实现的 RegKey，
  写进 TYPE 记录尾部的接口槽表（`class_flags2` bit1，见 [zbc.md](../formats/zbc.md)）。同一擦除键被两个
  实例化各要一次时声明序首个胜出。
- **运行期一次建好**：`merge_with_base` 在合并完自有方法之后，把每个键作为 `vtable_index` 的**别名**指向
  实现方法所在的槽（不新增 vtable 项）。别名指的是槽而不是函数，所以子类 override 该方法时继承来的别名
  自动跟过去；子类重新声明接口时自己的别名覆盖继承的。实现方法继承自尚未合并的跨包基类时别名先跳过，
  `try_fixup_inheritance` 重算布局时补上。
- **调用点**：VCall 使用接口槽键；`resolve_vcall` 先找到实现键，再走[虚调用的解析阶梯](object-protocol-dispatch.md)。
  闭合调用继续按接收类型使用内联缓存。
- **共享泛型调用**：类型实参可带激活占位符，例如 `Demo.IRoute<@$mta:0[],string>#Pick`。
  解释器和 JIT 共用代换逻辑：读取当前帧的实参或声明类的实参，按名义全名及基元关键字归一整个实参列表，
  再查限定的精确槽。未绑定的形参或找不到限定槽时沿用擦除查找。同一接收类型可以随调用帧的实参选择不同实现，
  所以这类调用点的站点单元（`VCallIc`，解析器用 `for_template_site` 建）里按接收类型索引的条目和字段读取器
  始终为空；它记住的是每一对（接收者类型，绑定后的实参文本）解析到的被调方（`template_hit` /
  `template_install`，每站点最多 8 对）。同一对再次出现时不再拼槽键、不再查槽表，只按 `FnId` 取回函数。

- **带源槽的接口引用**：`__project_interface` 将原接收者、源槽及转换目标保存在不可变的托管数组中。
  寄存器只持有一个句柄，引用单元使用已有的装箱编码。调用同一接口定义的成员时优先查源精确槽。
  仅提供普通槽的实现继续沿用源接口直接调用时的查找。派发以原接收者作 `this`，并跳过按接收类型索引的缓存。
  连续转换保留最初的源槽及已经成立的目标。类型测试和 `as` 在这些目标上保留投影，转回具体类时取回原接收者。

类层面同一个问题的另一半在编译器：派生类**新增**的同名重载若也拿裸键，会在 `merge_with_base` 里按键覆盖
基类那个签名不同的方法的槽（`B b = new D(); b.Get("s")` 跑进 `D.Get(int)`）。`InheritanceResolver`
在 override 键对齐之后再跑一趟：派生类非 override 的实例方法拿了裸键、而祖先链最顶层持有该裸键的方法
签名不同（按基类实参代换后比）时改用全签名键。协议名（`ToString` / `Equals` / `GetHashCode` /
`GetType` / `get_Item` / `set_Item`）不在此列。

### 非 Object receiver 的派发：`primitive_class_name`

`Value` 不是 `Object` 时没有 `TypeDesc` 可查，VM 改用
`primitive_class_name`（`src/runtime/crates/z42-interp/src/interp/ops/exec_vcall.rs`）把 `Value` 变体映射成
stdlib 类的 FQ 名，再构造 `{class}.{method}` 直查 `func_index`：

```
I64 → Std.Int32   F64 → Std.Double   Bool → Std.Boolean
Char → Std.Char   Str → Std.String   Array → Std.Array
```

`Value::Array` 走的正是这一条：`T[]` 不携带 TypeDesc
引用，`arr.Clone()` / `GetType()` / `ToString()` / `Equals()` / `GetHashCode()` 先试
`Std.Array.<method>`，未命中再沿基类回落 `Std.Object.<method>`——与 `Std.Int32` / `Std.String`
完全同款。`is_instance` / `as_cast` 侧则硬编码识别 `Array` / `Object` / `Std.Array` /
`Std.Object` 的子类型关系。

### 接口 `static abstract` 成员的派发（值驱动，复用 VCall）

`interface INumber { static abstract Self op_Add(Self a, Self b); }` 这类**接口静态抽象成员**，
在泛型代码 `T Add<T>(T a, T b) where T : INumber { return a + b; }` 里编译期无法确定 `T`。

**没有引入新 IR 指令**（不需要 `StaticCallViaIface` / `InterfaceStaticCall` 之类）：binder（`ExprTyper._bindBinary`）见左操作数是型参，就去该型参的 `where` 约束接口里
找 `static abstract op_X`，发一条**接收者驱动的普通 `VCall`**（`vcall a.op_Add(b)`）。运行期由
`a` 的具体类决定跑哪个实现——`Value::Object` 走 TypeDesc / vtable，基元与数组走上一节的
`primitive_class_name`，两条路都是既有阶梯（`exec/ops/vcall.rs`），**零新增派发机制**。

代价就是一次普通函数调用：`Std.Int32.op_Add` 的 body 是 `return a + b` → 一条 `add` 指令，
所以泛型 `a + b` ≈ 「1 次调用 + 原生加法」。

**值驱动的固有边界**：派发靠 `args[0]` 的运行期值，因此**无参的类型级静态成员**
（`T.Zero` / `T.Parse(s)`）这条路走不通——那需要把 `T` 的 TypeDesc 传到泛型 callsite，未实现。

面向用户的规则（含实现方必须写 `static override`、结果类型恒为 `T`）见
[泛型约束 · 运算符如何在型参上派发](https://z42-lang.github.io/z42/reference/language/generic-constraints.html)。

---

## 闭包 dispatch（Closure / FuncRef）

`Value` 两种 callable variant（`FuncRef(FnId)` / `Closure(VarGcRef)`）的 CallIndirect 路径：

```
match callee_value {
  FuncRef(id)        → call id；无 env
  Closure(VarGcRef)  → ClosureData { env, fn_id }（在 GC var region）；env 作 implicit first arg → call fn_id
  Null               → Std.NullReferenceException（可 catch）
}
```

**目标在创建时绑定（P1-2 PR 8）**：`LoadFn` / `MkClos` 把指令里的函数名解析成 `FnId`，一次，在值被创建时
（`interp::ops::exec_call::fn_ref_id` / `bind_fn_ref`，两个后端共用）：站点 token（`ResolvedTokens::fn_ref_tokens`）
已绑定就只读它；否则本模块 `func_index` → 惰性加载器（会加载目标所在的包），结果写回 token。resolver 加载期按
`FuncTable::id_of` 预填已登记的目标。id 空间与 `Call` token 相同（`fn_by_id` 读回；生产运行里就是 `FuncTable`
的 id，裸 `VmContext::new()` 的测试里只有该模块自己的下标——那里惰性目标没有 id，创建时抛）。

- **派发**：interp `call_indirect` 用 `fn_by_id`，并像 `Call` 一样经 `resolve_fn_by_id_tiered` 计数、把已编译的
  目标转去原生码；JIT `jit_call_indirect` 直接按 id 查槽位表，冷目标回落解释器。没有名字解码、没有哈希。
- **JIT 的 `LoadFn`**：编译时站点 token 已绑定（绝大多数情况，resolver 预填）就直接内联一次寄存器写
  （tag 9 + id），不调 helper；`MkClos` 把已绑定的 id 烘焙成 helper 参数。未绑定的站点由 helper 首执绑定。
- **错误时机**：目标名解析不到，`LoadFn` / `MkClos` 当场抛 `Std.MissingSymbolException`（`undefined function `…``），
  而不是等第一次调用；目标所在的包在创建时加载。
- **身份与反射**：`FuncRef` 相等 = id 相等；闭包相等 = `fn_id` 相等且 env 是同一数组。`__delegate_fn_name`、显示
  （`<fn 名字>` / `<closure 名字>`，`exec::ops::stringify::tostring_result`）从 id 指向的 `Function` 取名字；没有 ctx 的
  `value_to_str` 只能打印 `<fn #id>`。`__make_closure` 把传入的名字走同一条 `fn_ref_id` 绑定。
- **值不再是堆引用**：`FuncRef` 的载荷是 4 B 的 id，`ClosureData` 里也没有名字串——GC 不追踪、写屏障不触发，
  PR 7 的每线程函数名驻留表（`fn_name_cache`）随之删除。`Value` 仍是 16 B。线程 `spawn` 把 id 原样交给 worker
  （同一个 `FuncTable`）。

解释器和 JIT 经 `make_closure_from_regs` 校验全部捕获寄存器，再按索引顺序直接填充冻结的环境数组。
重复索引保留各自的槽位。构造成功后才写目标寄存器，因此目标与捕获源重叠时读到的是原值。

`MkClos` 恒堆分配：env 是 GC 数组，`ClosureData` 在 GC var region。callee 直接拿到已有的 env `ArrRef`
（不拷贝）。没有栈闭包变体，帧里也没有闭包 env arena——见[逃逸分析](escape-analysis.md)末节「闭包：一律堆分配」。

## interp vs JIT 分发

位置：`exec/call/entry.rs`、`exec/engine/` 与独立的 `z42-interp` / `z42-jit` 后端。

- **interp**：`exec_function` → `exec_instr` match 分发到近 70 个 IR 指令
  实现。`Value` 是 `Copy` 的 16B tagged enum（见 [object-abi.md](object-abi.md)）。
  `exec_instr` 内联进执行循环 `exec_function_body`，内联进来的 helper 和分发循环共用一份寄存器分配与栈帧，
  所以大而少见的分支都是 `#[inline(never)]` 的 helper（对象 / 数组分配、`is` / `as`、静态字段、取地址、
  反射、值 struct、原生互操作、`Add` 的字符串分支），分支里只留操作数解码和一次直接调用；循环自己的慢路
  （`ref` 参数 copy-in、异常回卷、内部错误定位、按标签跳转）在 `interp/run/exec_body_cold.rs`。留在内联里的
  是算术 / 比较 / 拷贝、`Call` / `VCall` / `Builtin` 和字段 / 元素读写——字段与元素读写移出去实测更慢
  （每次访问多一次调用，写密集循环的代价大于循环变紧的收益）。`func.resolved` 每次激活读一次，不是每条指令一次
- **JIT**：Cranelift 后端把 `Function` **惰性逐函数**编译成 native code（见 [jit.md](jit.md)）；
  加载程序的执行模式由 `LoadOptions.mode` 指定。
  **z42vm CLI 默认 = jit**（built `--features jit`
  时；jit-less 构建如 wasm 回落 interp）。`--mode interp|jit` 显式覆盖。
  `z42_host_invoke` 与 `z42_host_run_app` 都使用会话配置选定的模式。CLI 通过 `LoadOptions.mode` 交付解析后的执行模式。
- **AOT**：程序准备阶段会预加载依赖。执行请求仍报告 AOT 后端不可用。

两种后端共享：
- `Module` / `Function` / `Instruction` 数据结构
- `TypeDesc` / `FieldSlot` / vtable
- corelib builtin 调度表（`corelib/builtins.rs`）
- LazyLoader（interp 与 JIT 都经它按需加载依赖 zpkg）

---

## JIT↔VM 元数据契约

位置：[`src/runtime/crates/z42-jit/src/jit/compile/vm_interface.rs`](https://github.com/z42-lang/z42/blob/main/src/runtime/crates/z42-jit/src/jit/compile/vm_interface.rs)

`pub trait JitVm` 是 JIT 后端对 metadata 模块的**只读契约** ——
codifies "JIT 编译期需要从 module 拿到什么"，与 helper 运行期通过
`*const Module` raw pointer 拿到的具体字段访问分离。surface 是 4
个方法：

```rust
pub trait JitVm {
    fn functions(&self) -> &[Function];
    fn string_pool(&self) -> &[String];
    fn module_name(&self) -> &str;
    fn type_lookup(&self, class_name: &str) -> Option<&Arc<TypeDesc>>;
}
impl JitVm for Module { ... }   // 默认实现
```

### 为什么只是契约 codification

"translate 只 take `&dyn JitVm`，不
import metadata 内部类型；helpers/* 同样走 trait"这一**完整愿景**受两点结构性约束：

1. **translate 必须看见 `Instruction` enum**：近 70 个 arm 的模式匹配是 JIT 的
   输入语言形态。把 IR 藏在 trait 后等于丢弃 visitor pattern 的编译期穷举性
2. **helpers 通过 `*const Module` raw pointer 访问 Module**（extern "C" ABI
   约束）：raw pointer 必须指向具体 sized 类型。`*const dyn JitVm` 是 fat
   pointer，会破坏 Cranelift 生成代码对 helpers 的 ABI 调用

现状：
- **define + impl on Module**：codify "JIT compile-time 需要哪些 module 读"
- **`jit::run` 走 trait method**：`module.functions()` /
  `module.module_name()` 等替代直接字段访问
- **helper 暂无 trait 消费者**：`jit_obj_new` 的类 / 构造器解析与 interp 共用
  `exec::ops::obj_new`，不经 `type_lookup`；raw pointer 不变
- **签名保持具体类型**：`jit::compile::state::install(vm, &Module)`；`JitRuntime.module:
  *const Module` 是具体类型

### 待办

- 把余下 9 个 helper 全迁到 trait method
- 探索 `install<M: JitVm + ?Sized>(vm, module: &M)` generic 化（前提：解决
  helper 端的 raw pointer ABI 问题，可能需要 type-erased dispatch table）
- 远期 AOT 后端通过另一个 `JitVm` impl 接入相同 contract

### Mockability

具体 ROI：单元测试可以构造一个 minimal `MockMetadata` struct
（只实现 trait 关心的 4 个方法）而不必拼装整个 `Module`。
`vm_interface_tests.rs` 包含一个 `MockMetadata` 示例，覆盖
`&dyn JitVm` dyn-dispatch 调用。

---

## JIT/EE helper 边界

位置：`src/runtime/crates/z42-jit/src/jit/helpers/`

**问题**: JIT-compiled native code 需要回调 VM 完成所有非纯算术操作（构造对象、字符串、调度虚方法、读静态字段、抛/捕异常等）。这些回调被称为 "helper"，每个是一个 `#[no_mangle] pub unsafe extern "C" fn jit_xxx(...)`。Cranelift 通过 symbol-by-name 解析（`JITBuilder::symbol(name, ptr)`）让生成的 native code 调到 helper。

**要求**: 单一改动点。加新 helper 不能让人在 3 个文件里同步签名（容易漂移）。

**结构**: 三个职责文件 + 按 `Instruction` 类别拆的 helper 子文件:

```
jit/helpers/
├── mod.rs        — 共享工具（vm_ctx_ref / jit_rt / jit_module / set_exception / 数值 helper）+
│                   VM_JIT_INTERFACE_VERSION
├── registry.rs   — 中央注册表（单一真相源）
│                   ├── HelperIds {fields...}     ← 一字段一 FuncId
│                   ├── register_symbols(builder) ← 给 JITBuilder 绑名→指针
│                   └── declare_imports(jit) -> HelperIds
│                                                 ← 给 JITModule 声明签名
├── value.rs      — Const* / Copy / 字符串 / get_bool
├── arith.rs      — 算术 / 比较 / 逻辑 / 一元 / 位运算
├── control.rs    — throw / install_catch / match_catch_type
├── call.rs       — jit_call / jit_builtin
├── array.rs      — Array*
├── object.rs     — ObjNew / IsInstance / AsCast / Static* / default_of
├── object_field.rs — FieldGet / FieldSet
├── struct_ops.rs — struct 值类型指令（桥接共享 struct_arena）
├── vcall.rs      — 虚调用调用侧（PIC 命中 → 编译入口；miss → 共享 resolve_vcall → 编译入口或 interp 回退）
└── closure.rs    — load_fn / mk_clos / call_indirect
```

**与 `interp/ops/exec_*.rs` 命名对称**: 加新 IR 指令时，interp 与 JIT 改的文件名一一对应（`exec_value.rs` ↔ `helpers/value.rs`），认知负担最小。

**消费者**:
- `jit/compile/mod.rs::LazyCompiler::setup` 调 `helpers::register_symbols(&mut jit_builder)` 与 `helpers::declare_imports(&mut jit)` 各一次
- `jit/translate/mod.rs` 通过 `pub use super::helpers::HelperIds;` 重导，逐函数翻译时消费 `HelperIds`

**新增 helper 改 2 处**:
1. `helpers/<category>.rs` 添加 `pub unsafe extern "C" fn jit_xxx(...)` 函数体
2. `helpers/registry.rs` 添加:
   - `HelperIds.xxx: FuncId` 字段
   - `register_symbols` 中 `reg!("jit_xxx", category::jit_xxx);` 行
   - `declare_imports` 返回的 `HelperIds {...}` 中 `xxx: decl!("jit_xxx", [params...], [returns...]);` 行

`mod.rs` 与 `translate/` 都不需要知道 helper 列表。

**`VM_JIT_INTERFACE_VERSION: u32 = 1` 作为 hook**: 当前没有运行时校验消费者——单一 JITModule 实现，bump 这个常量当 helper 集合或签名变化时即可。未来若引入第二个 JIT 后端（LLVM / wasm）或多版本 tier-up，启动时校验该值与编译期版本是否兼容，避免 cross-version helper 错配。属于"边界形式化"目标，**不引入校验代码避免过度设计**，留 hook 即可。

**为什么不引入 trait**: trait object dispatch 会带来间接调用开销，违背 zero-cost helper 设计；且 helper 已经走 cranelift symbol 解析机制（按名解析），用 trait 反而绕路。保留 `extern "C"` 直调零开销，仅在边界**形态**上做形式化（HelperIds + registry），不动**调用机制**。

**与 CoreCLR `ICorJitInfo` 对照**: CoreCLR 的 JIT/EE 边界是 callback-based vtable（`ICorJitInfo` 含 ~100 callback），versioned via GUID。z42 当前 ~70 helper、单实现、symbol-by-name 解析——比 ICorJitInfo 简洁但同方向（"单一边界 + 版本号"）。等需要支持多 JIT 后端时再考虑升级到 vtable 形态。

---

## JIT type specialization

位置：`src/runtime/crates/z42-jit/src/jit/translate/`（`emit_int.rs` / `emit_fc.rs` / `predicates.rs`）的 `emit_i64_binop` / `emit_i64_cmp` /
`emit_bool_binop` / `emit_bool_not` / `emit_const_*` + `is_*_typed` 谓词。
依赖：`Function.reg_types: Box<[IrType]>`（来自 zbc REGT section）+
`Value` enum 锁布局（`#[repr(C, u8)]`，16 B，tag@0、payload@8，pinned by
`object::tests::value_*_payload_at_offset_8` 与 `size_of::<Value>() == 16` 编译期断言）。

**问题**: JIT-compiled 代码每条算术 / 比较 / 逻辑 op 都 call 一个
`extern "C"` helper（`jit_add` / `jit_eq` / ...）。helper 内部走
`match (Value::I64(x), Value::I64(y)) => ...` 模式匹配 + 回退 clone
+ 类型错误异常。在已知静态类型的热路径上这层 dispatch 是纯开销。

**策略**: zbc 携带每寄存器的静态 `IrType`（REGT section）。translate.rs 在 emit 每条 op 前查
`reg_types[dst]`、`reg_types[a]`、`reg_types[b]`；当三者都是 I64
（算术）/ I64（比较输入）/ Bool（逻辑）时，直接 emit 原生 Cranelift
指令 + 对 `frame.regs[idx]` 的原始 load/store，跳过 helper call ABI
+ variant match + clone。其它情况落回原有 helper。

**Decision tree**（每条 op 重复一次该判断）：

```
                 ┌──────────────────────────────────────────────┐
                 │ Instruction::<arith/cmp/logical>              │
                 └──────────────┬───────────────────────────────┘
                                ▼
                  ┌─────────────────────────────┐
                  │ is_X_typed(z42_func, regs)? │
                  └────────┬────────────────────┘
                  ┌────────┴────────┐
              YES │                 │ NO（含 Unknown / Str / mixed）
                  ▼                 ▼
        ┌──────────────────┐  ┌────────────────────┐
        │ raw load i64/i8  │  │ call hr_<op>       │
        │ from regs_base + │  │ (existing slow     │
        │   idx * 16 + 8   │  │  path; helper does │
        │ native op        │  │  match + clone +   │
        │ raw store TAG +  │  │  exception)        │
        │   payload        │  │                    │
        └──────────────────┘  └────────────────────┘
```

**Raw memory access invariants**:

- `JitFrame` 寄存器文件按 `max_reg + 1` 定长初始化且存活期间不扩容（release 下小型帧栈内联，大型帧回落到每线程 `JIT_REG_POOL` 的 `Vec`），
  首字段 `regs_ptr`（偏移 `JIT_FRAME_REGS_PTR_OFFSET` = 0）在原地执行期间稳定指向该缓冲区；
  函数序言按偏移 0 load 一次，缓存为 SSA `regs_base`，不调 helper。
- Slot 地址 `= regs_base + idx * 16`（`VALUE_STRIDE = size_of::<Value>()`，`jit/translate/reg_access.rs`；
  pinned by `value_size_observed` test）。
- 写时只写 1 B discriminant + 8 B payload；不调 `drop` 因为前任 slot
  值在 `reg_types[dst]` 静态类型下必是 Null（首次写）或同类型 primitive
  （`Value` 为 `Copy`，无 Drop）。
- 读时取 payload @ offset 8（VPALUE/I64/F64/Bool 用同一 offset；u8
  discriminant 不参与计算）。

**为什么不全程 inline**: helper 仍负责（且会持续负责）：
1. Div / Rem — i64 /0 必须抛 catchable z42 exception，原生 sdiv 触
   SIGFPE 不行；
2. Str concat — 需要 `Arc::clone` + alloc，非 inline-able；
3. Mixed / Unknown 类型 — `Value::Str + i64`、`Value::Object.ToString` 等
   user-visible coercion 路径；
4. Object / Array / Closure 路径 — heap allocation / vcall dispatch /
   IC slot 管理，complexity 远超 inline 阈值。

**性能验证**: `src/benches/scenarios/04_c2_p1_arith_loop.z42` 跑 10M-iter
SumSquares loop（每 iter 一次 mul + 两次 add + 一次 lt + 一次 brif），
M-series macOS 5-run 平均：

| 阶段 | 时间 | 相对 baseline |
|------|------|--------------|
| 全 helper | ~456 ms | 1.00× |
| arith + cmp 内联 | ~392 ms | 1.16× |
| + BrCond i8 load | ~302 ms | **1.51×** |

**与 CoreCLR / Java JIT 对照**: 这是 monomorphic specialization 的
基础形态——所有跨类型 op 都退到 helper，所有静态已知类型 op 都 inline。
CoreCLR 在此之上还有：tier-1 type-feedback 收集 + tier-2 多型/单型
IC + 内联 String.Concat + escape analysis 删 box——都是 z42 当前规模
不需要的。我们的 reg_types 已经是"全局 monomorphic"，覆盖率约 80-
90%（per spot-check on stdlib zbc），剩余在 generic / `default(T)` /
变量重命名等场景。

**Out of band**: `Value::I64` 内联 fast path 仍保留在 `jit_add` 等
helper 内——因为 helper 仍被 ~10%
mixed-type sites 调用，删除会让那些 sites 慢一档。

---

## Method token system

位置：`src/runtime/src/object/tokens.rs` + `metadata/resolve.rs`（+ `dispatch/ic.rs`）+ `metadata/statics/fields.rs` 的 `resolve` + 各 `interp/ops/exec_*.rs` 热路径

**问题**: z42 IR 所有跨引用 dispatch 用 `String` + `HashMap.get()` 做身份。每次虚调用一次 hash + 字符串等价比较；IR 内存表示膨胀；反射 R-series 设计无 token 锚点。

**设计**: 加载期解析所有可解析的 string 引用为 newtype token (`MethodId(u32)` / `TypeId(u32)` / `BuiltinId(u32)` / `FieldId(u32)` / `StaticFieldId(u32)` / `VTableSlot(u32)`)，存到外置 `Function.resolved: OnceLock<ResolvedTokens>`，热路径直接 Vec/Array 索引。无需改 IR `Instruction` struct 字段类型（zbc 格式不动；compiler 端不变）。

### 数据结构

```rust
// object/tokens.rs — 7 个 newtype + UNRESOLVED sentinel
pub const UNRESOLVED: u32 = u32::MAX;
pub struct MethodId(pub u32);     // → Module.functions[id]
pub struct FnId(pub u32);         // → VmCore.funcs（FuncTable）；入口函数 = Module.functions 下标
pub struct TypeId(pub u32);       // → 进程内全局唯一（见下「TypeId 的作用域」）
pub struct BuiltinId(pub u32);    // → BUILTINS[id] 全局静态表
pub struct FieldId(pub u32);      // → TypeDesc.fields[id]
pub struct StaticFieldId(pub u32);// → VmCore.runtime.statics 的单元 id
pub struct VTableSlot(pub u32);   // → TypeDesc.vtable[id]

// metadata/resolve.rs — Function.resolved 内容
pub struct ResolvedTokens {
    pub method_tokens:        Vec<AtomicU32>,   // Call 站点：被调函数的 FnId（未加载的包留 UNRESOLVED；JIT 共用）
    pub builtin_tokens:       Vec<u32>,         // Builtin 站点（100% 命中）
    pub obj_new:              Vec<ObjNewSite>,  // ObjNew 站点：类描述符 + ctor 的 FnId + 「该类无 ctor」标记
    pub vcall_ic:             Vec<VCallIc>,     // VCall 多态 IC（4 槽）
    pub field_ic:             Vec<FieldIc>,     // FieldGet/Set 多态 IC（4 槽，载荷 FieldLoc）
    pub static_field_tokens:  Vec<AtomicU32>,   // StaticGet/Set 站点
    pub block_offsets:        Box<[u32]>,       // block_idx → site_index 起始偏移
    pub site_index:           Box<[u32]>,       // 扁平化 (block, instr) → per-kind site_idx（通过 site_at 查询）
}
```

### 解析时序

1. **`metadata::types::build_type_registry`**: 在 topo order 中给每个 `TypeDesc.id` 分配 —— 号从 **进程级全局发号器** `tokens::alloc_type_id_block(n)` 批量取（每模块一次 `fetch_add`，模块内连续），**不是每模块从 0 重开**（见下）
2. **`host::LoadedProgram::run_entry`** → `program_builder::resolve_tokens` 调 `resolver::resolve_module(&module, ctx)`：
   - 走每个 Function 的每个 (block, instr) 元组
   - 对每个 token-bearing instruction 分配 per-kind site_idx
   - 解析能解析的 token：
     - `Call.func` → `FuncTable::id_of`（入口模块、再已登记的惰性函数）命中且签名容得下 → `FnId`，否则 `UNRESOLVED`
     - `Builtin.name` → 当前 VM 的 `BuiltinCatalog::id_of` 命中 → `BuiltinId`，否则 `UNRESOLVED`
     - `ObjNew` → 入口模块时预填站点缓存：`module.type_registry` 的描述符（基类未合并的除外）+ ctor 经 `FuncTable::id_of` 命中且签名容得下的 `FnId`
     - `StaticGet/Set.field` → `ctx.resolve_static_field_id(name)` 懒分配
     - `VCall` / `FieldGet/Set` → 留 IC UNRESOLVED（receiver-type-dependent）
   - `function.resolved.set(...)` (OnceLock idempotent)

### 热路径行为

每条 token-bearing 指令在 lowering / 入口处通过 `resolved.site_at(block_idx, instr_idx) → site_idx` 查对应站点下标，传给对应 helper：

- **Call**: 命中 → 入口函数 `module.functions[t]` / 惰性函数 `funcs.get(t)`；UNRESOLVED → 按名绑定 + 写回（见上文「Call 站点 token：FnId」）
- **Builtin**: 命中 → `exec::call::builtins::invoke_builtin`（当前 VM 的 callable 表，实参原地从寄存器读）；`UNRESOLVED` → 同一目录按名解析，仍缺失则抛 `MissingSymbolException`
- **ObjNew**: 站点缓存命中 → 缓存的 `Arc<TypeDesc>` + ctor 按 `FnId` 无锁取回；未命中 → 按名解析 + 回填（见上文「ObjNew dispatch」）
- **StaticGet/Set**: 命中 → `statics` 的第 `id` 个单元（无锁）；UNRESOLVED → name lookup + 回填
- **VCall**: PIC 命中（4-slot 线性扫描；receiver 的 type id 匹配任一槽位的 `type_id`）→ 按载荷 `FnId` 直调（`fn_by_id`：入口函数 = `module.functions` 下标，惰性函数经 `FuncTable::get`）；miss → 走 `exec/ops/vcall` 的完整派发阶梯，目标有 `FnId`（本模块与惰性包的函数都有；唯一例外是非入口模块单测里的惰性目标）且实参个数匹配时通过 `vcall_ic_install` 填入第一个空槽（或 round-robin 牺牲一个槽）
- **FieldGet/Set**: PIC 命中（4-slot 线性扫描）→ 载荷 `FieldLoc` 直接给出单元的字节偏移、宽度与种类（基元 / 引用字 / struct 根；型参单元记字段下标，回布局取负载字偏移），一次单元读写；miss → `field_index` + `field_access[slot]` 解析，通过 `field_ic_install` 填槽。JIT 生成码对 entry 0 做内联守卫（见 [jit.md](jit.md)「字段访问：原生单态字段 IC」）

> **Polymorphic IC**：IC 是 4-slot polymorphic IC（每槽 `(type_id, 载荷)`）。线性扫描使用 `UNRESOLVED` sentinel 提前退出（mono 站点首槽命中即返回，0 额外开销）。超过 4 个 receiver type 的站点用 round-robin counter 牺牲槽位（`ic.round_robin.fetch_add(1, Relaxed) % 4`）。每个槽是**一个** `AtomicU64`（高 32 位 `type_id`、低 32 位载荷：VCall 是 `FnId`，Field 是 `FieldLoc` = `offset:16 | width:8 | kind:8`），安装写一次、查找读一次，`(type_id, 载荷)` 永远成对，撕裂在结构上不可能，所以 `Relaxed` 足够。惰性函数的 `FnId` 只经 `FuncTable::get` 解引用，那里对段长度和槽指针的 Acquire 与登记时的 Release 配对，槽内容的发布顺序由它保证；先看到 id、后看到登记的读者只会拿到 `None` 走慢路径。发布协议的细节见 [inline-cache-publication.md](inline-cache-publication.md)。Helpers `field_ic_lookup` / `field_ic_install` / `vcall_ic_lookup` / `vcall_ic_install` 在 `metadata::resolve` 公开，供 interp + JIT helpers 共用。
>
#### TypeId 的作用域：为什么必须进程内全局唯一

六个 token 里，`MethodId` / `FieldId` / `VTableSlot` / `StaticFieldId` 都是**某个模块或某个
类内部的下标**，出了那个范围没有意义；`BuiltinId` 索引全局静态表。**`TypeId` 是唯一一个
「在一个作用域里发号、却要在跨作用域的比较中当身份用」的 token** —— 上面两条 PIC 都靠
`recv.type_desc.id == entry.type_id` 这一个 u32 相等来判定「是不是同一个 receiver 类型」。

这就要求发号范围 ⊇ 比较范围。若 `TypeId` 每个 `Module` 从 0 重开（per module），而跨 zpkg 的 `TypeDesc` 由
`VmContext::try_lookup_type` **原样返回**、保留外来模块的号，则不同 zpkg 的两个类会共号，任何**跨 zpkg 多态**的站点都会把
后到的 receiver 误命中先到者的缓存条目：

- `VCallIc` 撞键 → **调用另一个类的方法**，`this` 却是本类对象 ⇒ 按错误的字段布局解释内存
- `FieldIc` 撞键 → **读写错误的字段槽**，不崩不报错，**静默数据损坏**

历史案例：旧编译器 `ParallelFor.Run` 的 `body.Run(i)`（`IParallelTask` 接口调用）同时
接 `CompileCuTask`（z42c.emission）与 `SrcReadHashTask`（z42c.driver）。两者共号 139 时，
`CompileCuTask` 的 receiver 跑进 `SrcReadHashTask.Run`，其首行 `File.ReadAllText(this._srcs[i])`
读到槽 0 上的 `CompilationUnit[] _cus` ⇒ 自举链崩在
`__file_read_text: arg 0 expected string, got CompilationUnit`。触发条件只是两边的号碰巧对齐。

**做法**：`alloc_type_id_block` 从进程级 `AtomicU32` 批量发号，号段限定在
`[0, IMPORT_BASE)`，越界即 panic（回绕会引入撞号）。debug 构建下两条 PIC
的命中点各有一道常驻断言（`exec::ops::vcall::assert_pic_target` /
`resolver::assert_field_ic_slot`），任何再次违反该不变量的改动会**在误派发当场 panic**，
而不是变成一个远在天边的崩溃或错数据；release 构建下这两道断言被编译掉，热路径不变。

id 永不复用，所以它也是比地址更稳的缓存键：描述符释放后地址可能被别的类型复用（可回收的 load context、REPL 轮次），id 不会。`isa_cache` 因此按 `(接收者 TypeId, 目标键)` 做键（见 [interp-jit-semantics.md](interp-jit-semantics.md)「类型判定的缓存键」）。同一类型可能有多个描述符版本（急切主模块里只含自身字段的那份、惰性加载器 fixup 出的合并副本），它们同 id、同名、同基类链——按 id 做键的缓存对它们给出同一判定；`TypeTable` 的槽位指向最新版本。

> **无锁读 type_id**。PIC 读接收者的 `type_id` 时，`ObjRef::type_desc()` 经 `borrow()` 直接访问发布前写定的对象头。[GC 堆布局与对象访问](gc-heap.md)

### 跨 zpkg 时序

- **Intra-module**：`build_type_registry` + `resolve_module` 都在同一 module 加载完成后跑，所有 intra-module ID 立即可用。
- **Cross-zpkg lazy load**：lazy_loader 触发的 zpkg 加载后，对方模块的函数 / 类型才登记。调用方解析时对方包已登记的 `Call` 直接填 `FnId`；还没登记的初始为 `UNRESOLVED`，首次 dispatch 通过 string lookup 命中后**写回 cache**，单点回填。
- **StaticFieldId 全局 lazy 增量**：`VmContext::resolve_static_field_id(name)` idempotent — 任何模块在加载期或 dispatch 期遇到新的 static field name，立即分配新 id 并 resize Vec。已分配的 id 不变（resolver-populated cache 跨 module reload 仍有效）。

### JIT 与 wire 形态

- **JIT**：JIT helper 走 token / IC 形态，但 dispatch 仍走 helper-call 一次（helper carries IC）。IC hit 时直接通过
  被缓存目标的 JIT 槽位（`JitRuntime` 的 `slots[id]`）跳到目标 native 代码，无 HashMap 哈希、无 vtable 解析，
  hot path 与 interp 行为对齐。
- **文件编码**。IR 中的名字在序列化时编码为本地索引或跨包字符串索引。解码和运行时缓存使用不同的编号空间。[zbc Token 编码](../formats/zbc.md#token-编码)
- **待办**：JIT 机器码 inline IC check（跳过 helper 调用本身，需要 cranelift 端的复杂 control-flow）；
  compiler 端 token-aware emit perf。

---

## builtin 查询与调用

位置：纯目录在 `metadata/builtins.rs`，调用在 `exec/call/builtins.rs`，provider 装配在 `corelib/builtins.rs`，实现由 corelib 与 interop 提供。

`Builtin` IR 指令在 interp / JIT 都经 `BuiltinId`（加载期由当前 VM 的 `BuiltinCatalog::id_of` 解析）索引 host 经 interop 注册各提供方后生成的执行表分发（`invoke_builtin`，实参原地从寄存器读；只握着实参切片的调用方用按名入口 `exec_builtin(name, args)`）。ABI 与错误模型见 [native ABI §6](native-abi.md)。
builtin 按功能分 submodule：`string.rs` / `io.rs` / `math.rs` / `fs.rs` 等，详见 `src/runtime/src/corelib/README.md`。

**新增 builtin 三处同改（强制规则）**：
1. `corelib/<module>.rs` — 实现
2. `corelib/builtins.rs` — 新 provider 模块在 TYPED 登记 DESCS；目录从同一表派生，ID 为本次运行的数组下标
3. stdlib 中对应的 `[Native("__name")]` 声明 — 类型签名（`native_decl_tests.rs` 对账）

