# 对象协议的运行期派发（ToString / Equals / GetHashCode / GetType）

> 代码：`exec/ops/stringify.rs`（`with_obj_str` / `obj_to_gc_str`）、`exec/ops/vcall.rs`
> （统一接收者阶梯）、`corelib/core/convert.rs`（`value_to_str` / `with_value_str`）、`corelib/core/object.rs`（`__obj_*` builtin）

`Std.Object` 的四个协议方法在**每一种 `Value` 变体**上都必须有答案——对象、裸基元、数组、装箱盒、
栈句柄。本页写这套「一个方法名 → N 种接收者表示」的派发是怎么落地的，以及为什么有
**两条**入口（`ToStr` 指令与 `VCall` 指令）而不是一条。

用户面的契约（哪四个方法、覆写 `Equals` 必须同时覆写 `GetHashCode`、struct 经 `ValueType` 接入对象协议）见
reference 的[类](https://z42-lang.github.io/z42/reference/language/classes.html)一页，本页不复述。

## 两条入口

| IR 指令 | 发射处 | 走哪条 |
|---|---|---|
| `ToStr dst, src` | 字符串插值 `$"..."` 的每个洞（ExprEmitter.z42（`VisitArrayLit`）） | interp `exec_value::to_str` → `exec/ops/stringify.rs::obj_to_gc_str`；JIT `jit_to_str`（**认 vtable**）|
| `Add dst, a, b`（操作数之一是 `Str`） | `+` 字符串拼接（OperatorEmitter.z42（`_emitBinary`），**不**发 `ToStr`）| interp `exec_value::add` → `with_obj_str`；JIT `jit_add` → `with_stringify_dispatch`（**认 vtable**）|
| `VCall dst, recv, method, args` | 每一处 `obj.ToString()` / `.Equals(..)` / `.GetHashCode()` / `.GetType()` | `exec/ops/vcall.rs::resolve_vcall` 阶梯 |

插值、拼接、`Console.WriteLine(obj)`（`stringify_dispatch`）共用同一个 `ToString` 协议
（`exec/ops/stringify.rs::tostring_result`），四条字符串化路对同一个值给同一个答案。

**不落地中间串**：协议的结果以 `&str` 视图交给调用方（`with_obj_str(ctx, module, val, f)`）——
用户 `ToString` 返回的 GC 串原样借用，标量（`I64`/`F64`/`Bool`/`Char`/`Null`）由
`convert::with_value_str` 格式化进 64 B 栈缓冲（`FmtBuf`，超长才溢出到堆）。于是：

- `"k" + i`（`Add` 混合臂，interp + JIT）= 一次 `alloc_str_concat2(另一侧, 视图)`，零 malloc、零中间 GC 串；
  JIT `jit_add` 的 `Str + Str` 臂同样走融合分配。
- `$"{x}"` 的 `ToStr`：标量直接格式化进**一个**新 GC 块；用户 `ToString` 返回的串**原样**作为结果
  （不再拷贝；interp 与 JIT 原生路径一致）。插值的每个洞仍各产出一个 `ToStr` 结果串，再由
  `StrConcat` 链拼起来——洞里的标量串是一次性的中间串（把 `ToStr` + `StrConcat` 融合成一步需要
  编译器 / 加载期配合，尚未做）。

## `ToString` 协议：`tostring_result` 的分支

`exec/ops/stringify.rs::tostring_result(ctx, module, val)`：

**`Value::Object`** —— vtable 优先，builtin 兜底：

1. 从对象的 `type_desc` 取 `vtable_index["ToString"]` （O(1) 哈希）。
2. 命中后，`callback_id` 按 `vtable[slot].1` 的限定名优先查当前模块。仅入口模块可继续查 VM 已登记的延迟函数或触发包加载。两端调用解析出的函数并处理 `ExecOutcome`。
   - `Returned(Some(Value::Str(s)))` → `s`
   - `Returned(Some(other))` → 退回 `value_to_str(&other)`（防御；返回类型已是 `string`，不该发生）
   - `Returned(None)` → 空串（同上，防御）
   - `Thrown(v)` 通过 `BuiltinError::Thrown` 携带原对象。解释器与 JIT 通过
     `exec::ops::stringify::thrown` 提取同一异常，控制台 builtin 通过类型化错误出口传播。
     拼接、插值与 `WriteLine(obj)` 都是可抛点，见 `exceptions/tostring_throws`。
3. 未命中 vtable（类没覆写 `ToString`，继承 `Std.Object` 的那个）→ 调 `__obj_to_str` builtin，
   返回不含命名空间的短类名。

**`Value::BoxedStruct`** 走 `resolve_vcall(.., "ToString", ..)`。枚举优先返回成员名，基元按标量
派发，普通 struct 先查具体类型再查 `Std.ValueType` 的默认实现。

**`Value::FuncRef` / `Value::Closure`**（P1-2 PR 8）→ `<fn 函数名>` / `<closure 函数名>`：值里存的是目标
`FnId`。插值、拼接与控制台输出按所属模块从 `fn_by_id` 取函数名。没有模块或 ID 无法解析时，保留带编号的显示格式。

**其余全部变体** → `value_to_str` 规则（标量经 `with_value_str` 在栈上格式化，文本逐字节相同）。

## `value_to_str`：不可失败的 Display

convert.rs（`tr_convert`）。它**没有 `ctx`**，这是它的形状的根本约束：凡是需要解 arena 或跑
z42 函数才能渲染的变体，它只能给占位符。

| `Value` 变体 | 输出 |
|---|---|
| `I64` / `F64` / `Bool` / `Char` | Rust `to_string()` |
| `Str` | 自身 |
| `Null` | `null` |
| `Array` | `[e0, e1, …]`（对元素递归）|
| `Object` | `类型名{...}`（**不查 vtable**——需要派发的路径走上面的 `ToString` 协议）|
| `FuncRef(id)` | `<fn #id>`（值里只有 `FnId`，无 `ctx` 解不出名字）|
| `Closure(c)` | `<closure #id>`（同上）|
| `BoxedStruct` | ① `boxed_enum_name()` 命中 → **enum 成员名**；② 否则 `boxed_prim_i64()` 命中 → 裸标量；③ 否则 `类型名{...}` |
| `PinnedView` / `Ref` / `StackObject` / `StackArray` / `StructRef` / `StructRefHeap` | `<pinned view>` / `<ref>` / `<stack object>` / `<stack array>` / `<struct value>` —— 都是 arena 句柄，**无 `ctx` 可解** |

占位符臂不是死代码：栈句柄理论上到不了这里（`ToStr` 是逃逸汇点 ⇒ 被它读到的对象一定堆分配，
见 [逃逸分析](escape-analysis.md)），留着是为了逃逸分析误判时能在输出里一眼认出来，而不是
静默答错。

`BoxedStruct` 的三级判定顺序不能调换：enum 盒同时满足 `boxed_prim_i64()`（它的标量就是底层
i64），先查 enum 名才能让 `Console.WriteLine(Color.Blue)` 与 `((object)Color.Blue).ToString()`
说同一句话。两次查询共用一次 `borrow()`——entry 的 `Mutex` 不可重入，在第一个 guard 下再借会死锁。

## `VCall`：统一的接收者阶梯

**「调谁」只在 `exec/ops/vcall.rs::resolve_vcall` 决定一次**（接收者阶梯、候选名生成、PIC 安装规则不在两引擎各抄一份），两个引擎各自
只决定「怎么调」（interp 帧 vs 原生 `FnEntry`，以及各自的冷路径 / 跨 zpkg 兜底）。

阶梯顺序即语义，先命中者胜：

| # | 接收者 | 处理 |
|---|---|---|
| 1 | **基元盒**（`BoxedStruct` 且 `boxed_prim_i64()==Some`）| 无参 `GetType` 原生作答（盒保留精确 wrapper 类）；其余把 `this` 拆回标量，再解析 `{wrapper}.{m}` / `Std.Object.{m}` |
| 2 | **struct 盒** | `GetType` 原生作答。float-free 合成 `Equals` 使用原生字段比较。其余查找具体类型、`Std.ValueType`、`Std.Object`，`this` = 盒 |
| 3 | **裸基元 / 数组**（`primitive_class_name`）| 解析 `{Std.Int32\|Std.String\|Std.Array…}.{m}` / `Std.Object.{m}`，`this` = 值本身；全落空则落到第 4 级由它报「非对象接收者」 |
| 4 | **对象** | `vtable_index` → `dispatch::resolve_virtual`（模块内类链）→ 经 `ctx.loader().resolve_module_type` 补全的惰性基类链（跨 zpkg 基类）|

对象方法键含 `:` 时，运行时在查询虚表前单独解析布局特化方法。先查接收者的精确类型名，
再查它的擦除定义名。两者都未命中时，按普通方法虚表槽指向的声明拼接特化后缀。
三处都跳过同名静态函数，即使参数个数碰巧匹配，也不能把它当作实例方法写入调用站点缓存。
这样可沿用未被覆写的方法，并在覆写缺少对应特化体时报告方法缺失。

普通方法的模块内查找最多沿每个本地类声明走一步，最后仍检查没有本地类声明的外部基类名下的方法。
惰性查找可跨包，因此按已访问的类型名检测继承环。再次遇到同一类型时停止查找，沿用方法缺失的错误路径，不写入 PIC。

解析结果包括 `VCallTarget::Immediate(Value)`（原生拦截）、`StructValueEq`（原生字段比较）、
`Local { func, id }`（本模块与惰性加载的函数同一形态：`func` 是函数本身，`id` 是它在 `module` 下的
`FnId`——只有非入口模块的单测里惰性目标没有 id）、`Thrown(Value)`（按站点键找到了定义
但其签名吃不下这次调用的实参，携带 `MissingSymbolException`，**绝不进 PIC**）。
每个候选名都经 `target_by_name` 绑定：先本模块 `func_index`，再惰性加载器（`try_lookup_function`，
可能加载定义包），惰性函数从 `FuncTable` 借出，不持有 `Arc`。

**接口槽键先翻译**：方法名形如 `Demo.IFoo<string>#Get` 时（接口调用点发的接口槽键，见
[dispatch-and-jit-bridge.md「接口调用：接口槽」](dispatch-and-jit-bridge.md#接口调用接口槽)），进阶梯之前先在接收者类型
（对象 / 盒的 `TypeDesc`，裸基元按 `primitive_class_name` 查到的 `TypeDesc`；实例化再试其擦除定义）的
`vtable_index` 里查这个键、再查擦除键（`Demo.IFoo#Get`），命中就换成该槽实现方法的键（`Get$1$string`），
之后整条阶梯照常；都不命中（接收者类型不带接口槽表）退回 `#` 后的裸名。空接收者报错时用的也是裸名。

第 4 级里 `vtable_index` 必须排在 `resolve_virtual` **前面**：
vtable 把「可能重载的方法名」映射到编译器为该站点绑定的那个覆写槽，而 `resolve_virtual` 的
`Class.method` 字符串走法会撞上先遇到的同名函数。

### overload-suffix 重试

候选名由 `resolve_by_candidates`（exec/ops/vcall.rs（`resolve_vcall_unchecked`））生成，每个类压三种拼法：
`{c}.{m}${arity}`、`{c}.{m}`，以及当操作数本身已是完整键（`Name$arity$types`）时的裸规范槽；
然后对 `Std.Object` 再压同样三种。

`arity_first` 参数控制前两者的先后——基元路径（第 3 级）是「先裸名后 mangle」，盒路径
（第 1/2 级）是反的，这个不对称是为保字节不动点，不是语义需要。

为什么必须重试：**IR 里的方法名未必带 mangle**。接收者静态类型是 `object` 时（`Std.Assert.Equal(object, object)`
里的 `expected.Equals(actual)`）IR 带的是裸名 `Equals`，而编译器在**声明处**总是给重载加后缀
（`Std.String` 上 `Equals(object?)` 与 `Equals(string)` 两份 ⇒ 注册名带 `$1$…`）。两边拼法对不上，
只能在派发端把两种都试一遍。

### PIC 安装

当解析到的目标有 `FnId` 且签名与实参匹配时，可将接收者键与 `FnId` 写进站点的 `VCallIc`。
解释器与 JIT 命中时直接按 id 调用，无需重新查名字或访问加载器。普通对象使用 `TypeDesc.id`，
裸基元使用保留的合成 id，普通 struct 盒使用带装箱标记的类型 id。标记区间与普通对象、基元合成 id
及空槽哨兵互斥，同一类型描述符的两种接收者表示也不会共用缓存结果。

普通 struct 盒的已解析方法接收原盒，可直接通过缓存调用。基元盒在派发时会还原标量 `this`，
继续走自己的解析路径。`GetType` 的原生返回值和合成 `Equals` 的字段比较仍按调用计算。
擦除名回退也保留原有解析规则。

细节见 [inline cache 发布](inline-cache-publication.md)与 [interp / JIT 语义一致性](interp-jit-semantics.md)。

## 值类型的对象方法

装箱 struct 的虚调用先找具体类型的规范签名，再查 `Std.ValueType` 和 `Std.Object`。
编译器为 `Equals(object?)`、`GetHashCode()` 和 `ToString()` 保留裸键，其它 struct 重载
使用完整签名键。默认哈希和短类型名由基类外部方法提供。编译器可以为具体布局发出逐字段比较，
也可以在静态收者上直接使用值比较或字段哈希。

- **基元的 `Equals` / `GetHashCode` 没有 builtin**（没有 `__int32_equals` / `__double_hash_code` /
  `__char_equals` 之类），
  它们是 `Std.Int32` 等 wrapper 里的纯脚本方法（`Equals` → `this == other`，`GetHashCode` → `(int)this`）。
  `Std.String.ToString` 同理，是 String.z42（`ToString`） 的 `return this;`——一个只原样返回自身的
  builtin 不值得占一个 `BuiltinId`。
- **`GetType`** 在阶梯的第 1/2 级是原生拦截（盒自己带精确 type_desc），在第 3/4 级经
  `Std.Object.GetType` → `__obj_get_type` builtin（`corelib/core/object.rs`）合成 `Std.Type` 对象。
  `Std.Type` 自己的 `GetType()` 有一个独立的 vtable 撞车坑，见
  [反射 Type 身份](reflection-type-identity.md)。
- **装箱值的四方法**由「基元盒 / struct 盒」分流决定，判据是 `ScriptObject::boxed_scalar()` 的
  `Some`/`None`。那张逐消费点的分流表在 [struct 值语义](struct-value-semantics.md)，本页不复述。

## 为什么是两条入口而不是一条

`ToStr` 与 `VCall` 分开，不是历史遗留，而是两种不同的契约：

1. **`ToStr` 必须不可失败**。它长在插值和拼接这类「本身就在渲染诊断信息」的位置，抛出去就会
   让报错路径自己炸。所以它吞异常、对未知表示给占位符、对没覆写 `ToString` 的类走 builtin
   短名——**永远有一个字符串**。
2. **`VCall` 必须忠实**。`obj.ToString()` 是一次普通的虚调用，异常要照常传播，重载要照常按
   arity / 签名解析，PIC 要照常安装。
3. 两者的接收者面也不同：`ToStr` 只需要覆盖「能出现在插值洞里的值」，`VCall` 要覆盖全部七种
   可调用接收者形态（含栈句柄与两类盒）。

真正该收敛的不是这两条入口，而是上面那条 `+` 的裂缝——它现在走的是 `value_to_str`，既不是
`ToStr` 的语义也不是 `VCall` 的语义。

## 关联文档

- [VM 架构](vm-architecture.md) —— `Value` 变体全表与解释器主循环
- [struct 值语义](struct-value-semantics.md) —— 装箱模型（基元盒 / struct 盒）的 SoT
- [反射 Type 身份](reflection-type-identity.md) —— `Type` 对象自身的 `GetType`、数组类型名
- [interp / JIT 语义一致性](interp-jit-semantics.md) —— 同一语义两处实现的总纲
- [inline cache 发布](inline-cache-publication.md) —— PIC 安装与失效
