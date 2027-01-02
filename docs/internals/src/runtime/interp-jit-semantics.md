# 解释器 / JIT 标量语义的单一真相源

> 代码：`src/runtime/crates/z42-rs/src/engine/scalar.rs`（标量真相源）+ `src/runtime/src/exec/ops/convert.rs`、`src/runtime/src/exec/ops/object/`（对象操作真相源）、`src/runtime/crates/z42-interp/src/exec/instr/`
> （interp 消费）、`src/runtime/crates/z42-rs/src/engine/native/helpers/arith.rs` +
> `helpers/object.rs`（JIT / AOT helper 消费）、`src/runtime/crates/z42-jit/src/translate/emit_int.rs` +
> `emit_fc.rs`（Cranelift 内联镜像）。

## 问题：同一语义三处实现

z42 的算术 / 比较 / 数值转换语义，运行时有**三条执行路径**各自表述同一套标量规则：

1. **interp 执行循环** —— 按 `Value` 类型 match，走寄存器级包装（`ops.rs`）。
2. **JIT runtime helper** —— `extern "C"` 函数，再做一遍类型判断。
3. **JIT 内联 Cranelift** —— 当 `reg_types` 静态证明操作数同型（全 I64 / 全 F64）时，
   JIT **绕过 helper**，直接发 Cranelift 原语（`iadd`/`fcmp`/`fcvt_to_sint_sat`…）。

改一处语义（wrapping 策略、除零行为、新数值类型）需记得同步三处；漏改即 interp 与 JIT
行为分歧。对「编译器全自举 byte-identical」目标，这是致命隐患（整数除零、char 比较都出现过漂移）。

## 机制：能共享的共享，不能的锚定 + 差分

### 路径 1 + 2：真共享（运行期同一 Rust 函数）

解释器与 JIT 共享 `z42_rs::engine::scalar` 中的值级标量规则。运算使用 `AbiValue` 和寄存器类型信息，
无需跨越组件边界。字符串拼接、装箱值拆箱等需要访问堆的情况返回 `FallbackToRuntime`，
由调用方交给 Core 的对象服务处理。

整数加减乘按位回绕，只有混合浮点加宽时才需要区分符号。动态 JIT 路径从当前执行函数的寄存器类型取得 U64 提示，
即使另一侧没有类型提示，也能将 `ulong` 最大值加宽到约 1.8447 × 10¹⁹。
整数除法和取余对符号敏感，动态路径同样需要读取类型。只有两个操作数都是整数且除数为零时，才抛出
`Std.DivideByZeroException`。混合整数和浮点数先加宽到浮点域，因此 `-2.5 / 0` 得负无穷，`2.5 % 0` 得 NaN。

右移只看左操作数的类型。左侧为 U64 时零填充，移位量仍取低六位。字符串加法只看非字符串操作数的类型，
所以 `ulong` 最大值放在字符串左侧或右侧都显示为 `18446744073709551615`。
另一侧缺少类型提示时，JIT 动态路径从当前函数读取已知的寄存器类型。整数本身没有 U64 提示时按有符号解释。

> ⚠️ **相等比较必须同样走 `scalar::*`。**
> `Value: PartialEq` 按变体配对、**没有混合数值臂**；若 `jit_eq` / `jit_ne`（或 interp 侧
> `eval_cmp` 的 `Eq`/`Ne`）直接用它，`int == double` / `char == int` 会在**三路全部**恒假，
> 而同样操作数的 `<` `<=` `>` `>=` 仍会按数值加宽后比较。
>
> 两条要点：
>
> 1. **混合操作数要同时验证动态分派和内联路径。** 静态 U64 与浮点数比较时，JIT 检查双方标签，
>    再将无符号整数加宽为 f64。相等性和排序采用相同的加宽规则，整数之间仍按位判等。
>    见 `src/tests/operators/mixed_numeric_equality.z42` 和 `arith_guard_tests.rs`。
> 2. **新增 / 改动任何比较 helper 前，先确认它调的是 `scalar::*`**，而不是自己就地写一个
>    看起来等价的 `==`。「等价」在同类操作数上成立、在混合操作数上不成立，正是漏网的形状。

**对象级判定同款**：标量之外，两条对象路径也已收敛到运行期同一 Rust 函数——

| 判定 | 单一实现 | 缓存 | interp 调用侧 | JIT 调用侧 |
|------|---------|------|--------------|-----------|
| 虚调用目标（`VCall`） | `exec/ops/vcall.rs::resolve_vcall` | 站点 PIC（`VCallIc`）；槽键是模板的站点按（接收者类型，绑定后的实参）记住被调方 | `exec_vcall.rs` | `helpers/vcall.rs` |
| 类型判定（`is` / `as` / 带类型 `catch`） | `exec/ops/cast.rs::isa_td` | `metadata/dispatch/isa_cache.rs`（id 键直接映射）→ `subclass_memo`（同键 memo）→ 基链/接口遍历 | `exec_object.rs`、`find_handler` | `helpers/object.rs`、`helpers/control.rs` |

派发事实与缓存归 `metadata/dispatch`：接收者分类、函数身份/arity、PIC/构造站点、ISA 名称谓词与 IsaCache 都不拿 VmContext。
`exec/ops/{vcall,obj_new,cast}` 保存需要加载、初始化或异常物化的逐步解析，两个后端仅适配各自帧与异常通道。ToString 的协议和格式化由 `exec/ops/stringify.rs` 持有，实际调用经 VM 已注册的 Engine。

#### 类型判定的缓存键

`IsaCache` 与 `subclass_memo` 的键都是 `(接收者 TypeId, 目标键)` 这一对 u32，**不用任何地址**：

- **接收者**：`TypeDesc.id`。进程级发号、永不复用（见 [vm-architecture.md](vm-architecture.md)「TypeId 的作用域」），
  描述符被释放、地址被别的类型复用（可回收的 load context、REPL 轮次）也不会让键误命中。同一类型的几个描述符版本
  （主模块里只含自身字段的那份、加载器 fixup 出的合并副本）同 id、同名、同基类链，判定相同。
  入口模块的回落类型只有 `TypeId` 槽位，没有名字绑定。类型判断从该槽位的当前完整描述符开始，
  防止后加载的同名类型改变旧对象的继承关系。基类尚未合并时仍由加载器修补。
  没有 id 的描述符（非入口模块的临时回落描述符、corelib 原生句柄单例）照常走遍历作答，**不进缓存**。
- **目标键**：`metadata::Function` 侧表里的 `TypeKeyCell`（`type_key(block, instr)` / `catch_key(entry)`；
  `is_exception_subclass` 用一个 `static`）。首次判定时由 `exec::ops::cast::target_key` 按名解析一次：名字是已登记类型
  （主模块注册表，再查惰性加载器——只查不加载）→ 取它的 `TypeId`；否则（擦除名 `Demo.GBox`、arity 形 `GBox$1`、
  所在包尚未加载的接口）→ `TypeTable::name_key` 为这个**名字**保留一个 id（同一发号器，不会分给描述符）。
  两种键都进程唯一、各自只代表一个目标名，而判定只取决于「接收者类型的名字链 + 目标名」，VM 仍为每台实例保留独立的站点单元，
  不把解析结果写入共享映像；目标类型后来才加载、键仍是先前保留的那个，判定照旧正确。
  反射等只有名字的调用方（`is_subclass_or_eq_td`）每次按名求键，走同一份 memo。

目标键可以复用，但基类或中间接口尚未加载时，当前的否定答案只对本次查询有效。
普通类型缓存、泛型实例共享表和线程本地缓存都跳过该答案。发布缺失的声明后，同一站点会重新判定。
只要一条路径已证明匹配，就可以缓存肯定答案。完整遍历后得到的否定答案也可以缓存。

每个上下文的子类判定、具体泛型实例判定、数组元素替换、类型参数元素解析和数组元素模式解析各保留两批查询结果，
每批最多 8192 条。新批写满后，只有新键才触发轮换。同一键的并发解析结果留在原批，不能提前淘汰其他键。
轮换、替换和重载均在解锁后释放旧表或被替换的所有者字符串。
命中不调整顺序。超过两批的工作集可能需要重新解析，退出报告中的条目数和容量分别合计两批。
类型和函数的名称绑定不参与轮换。安装、卸载或显式重载时，加载器在命名空间写锁内摘下各上下文的名称绑定和两批查询结果，
使前置缓存失效，并阻止旧查询回填。退出上下文注册表和命名空间的临界区后，加载线程再同步释放旧表。
泛型实例判定在计算期间可能重入加载器。若回填时发现代际已变化，外层查询只向调用方返回本次结果，
跳过共享表和线程本地槽的写入，保留重入查询已写入的新代结果。
读者可以先使用新表，加载调用返回前旧表已释放。重载失败也遵循这一顺序。

导入的泛型实例可能共用定义的 `TypeId`。当闭合目标依赖接口或基类的实参时，运行时使用当前实例的实参，
沿基类链逐级绑定 `$ReflectionBase` 并把每一级的实参交给其型别描述符。类型测试、反射和数组检查共用这个判定。
这类结果进不了以定义 `TypeId` 为键的两级缓存，改记在 `TypeQueries`：键是
`(定义 TypeId, 类型实参条目编号, 目标键)`——实参是进程级驻留条目（`object::TypeArgs`），条目编号同内容同号，
键里没有地址也没有字符串。线程本地缓存发生冲突时回查上下文共享表，未命中时才遍历。只记**实参全是具体类型**的实例：实参里还有型参标记
或未绑定的形参（`new List<T>()` 记下的 `"T"`）时，答案取决于随后登记了哪些类型，每次照旧作答。
继承成员读取类级形参时也用同一套逐级绑定。缺少基类模板的描述符沿用已记录的基类名。

数组元素和擦除泛型实例的类型实参按层比较。每层先去掉引用类型的可空标注 `?`，再判断数组、泛型和未绑定形参。
各层只按尖括号外的逗号切分，借用原名中的字符串片段。前四个实参可内联存放，超出后使用堆存储。
比较两组实参时先核对数量，避免在数量不符时触发类型查找和包加载。
例如 `string?` 与 `string` 具有相同的运行时身份。`Array.CopyRange` 向 `string?[]` 复制时允许字符串和空值，
不能把 `string?` 当成未绑定形参而跳过元素检查。

在 `Array.SetValue` 和 `Array.CopyRange` 中，未绑定形参只放宽对应位置的检查。
元素类型为 `T` 时可以接收任意值，`T[]` 仍要求数组，`Pair<int,T>` 仍要求匹配泛型定义和第一个实参。
向这些带开放形参的复合类型复制时，除同类型直接复制外，引用元素先在快照中全部校验，失败时保留目标数组原值。

`new T[n]` 的元素类型走同一套记忆：`class_type_param_array_args`（型参对应的打包元素）与
`array_elem_for_activation`（元素名里的类级标记）都按 `(接收者 TypeId, 接收者实参条目编号, …)` 记住答案，
后者多一个元素类型，前者多一个所有者（记下原串，命中时比对）。方法级标记读的是激活里的实参列表，
没有稳定身份，每次替换。元素名以标记开头且后缀不含 `$` 时（如 `$mta:0[]`），只解析一次标记，
按实参和后缀的长度拼接。未绑定时直接借用原名查驻留表。
三张表与前两级缓存在显式模块 (re)load 时一同清空。

`IsaCache` 每槽是**一个** `AtomicU64`：`recv << 32 | verdict << 31 | target`（两个 id 都在 `IMPORT_BASE = 1<<31`
以下，第 31 位空出来放判定），一次 store 安装、一次 load 读出，三者不可能撕裂；空槽是 `u64::MAX`（接收者
`UNRESOLVED`，永不匹配）。命中 = 一次 relaxed load + 一次比较，无锁无哈希；直接映射、冲突覆盖，未命中回 memo
（`Mutex<FxHashMap<u64, bool>>`，键同一个打包值）再回填。两者在显式模块 (re)load（REPL 重定义）时一起清空。
JIT 侧不自带子类遍历：`jit_is_instance` / `jit_as_cast_checked` / `jit_match_catch_type` 多收一个烘焙的 `TypeKeyCell`
指针（VM 函数侧表里的单元，与该 VM 的代码同寿），同样调 `isa_td`。

目标本身带型参标记的站点（共享泛型体里的 `o is T`、`catch (Err<T>)`）不走这份键：目标每次从激活替换出来，配一个临时键。
站点属于哪一种也记在同一个 `TypeKeyCell` 里（`is_dynamic`）：首次执行读一次目标拼写，之后一次原子读，
不带标记的站点不再扫描目标名。替换出来的目标尽量不复制（`TypeParamEnv::substituted`）：整个名字就是一个标记时，
取的就是实参本身的拼写——类级实参借用 `object::TypeArgs` 的驻留条目，方法级实参借用帧的实参列表。复合名字在首次成功替换时才分配输出缓冲区。
未绑定的标记原样保留，没有发生替换时直接借用原名。泛型 `Call` / `VCall` 站点的 `method_type_args` 在 IR 降级时同样驻留进 `object::TypeArgs`
（`as_arc_slice` 与预解析的转发形态）：`$mta:0..k` 直接借用调用方帧的实参切片，同属主的连续 `$cta` 直接借用接收者驻留的
`Arc<str>` 切片，复合模板替换后驻留并返回 `'static` 切片，`bind_forwarded_mta` 与 `vcall_mta_frame` 全程不分配逐次调用的堆句柄。
预解析的转发计划和未驻留的调用点共用实参驻留逻辑。单个实参直接求值，2 至 4 个用栈上数组，更多实参使用临时向量。
线程缓存未命中时只检查一次标记，无标记的实参列表直接借用原切片。
`ObjNew` 在类型实参已闭合或可直接复用接收者实参时返回原驻留句柄。其余情况与调用转发共用驻留时预解析的标记和实参缓冲逻辑，
保留可借用的名字，只为需要拼接的复合类型生成临时字符串。

#### 缓存键必须是**全局**类型身份

`IsaCache` 与两条 PIC（`VCallIc` / `FieldIc`）都以 `TypeDesc.id` 这个裸 `u32` 做键（命中 = relaxed load + 比较）。

于是它们的正确性完全押在**「`TypeId` 在比较发生的范围内唯一」**上。若 `TypeId` 每个 `Module` 从 0 重开（per module），跨 zpkg 的 `TypeDesc`
由惰性加载器**原样返回**、保留外来模块的号，任何**跨 zpkg 多态**的站点就会把后到的
receiver 误命中先到者的条目：

```
site: body.Run(i)            // IParallelTask 接口调用，旧编译器的 ParallelFor
  第一次: receiver = SrcReadHashTask (z42c.driver,   TypeId 139) → 装 PIC
  第二次: receiver = CompileCuTask   (z42c.emission, TypeId 139) → 误命中
      ⇒ 跑 SrcReadHashTask.Run，其 this._srcs[i] 读到 CompileCuTask 槽 0 的 _cus[i]
      ⇒ File.ReadAllText(<CompilationUnit>)，自举链当场崩
```

`FieldIc` 撞键更隐蔽：拿到**错误的字段槽**，不崩不报错，直接静默读写错数据。

**不变量**：`TypeId` 由进程级发号器 `tokens::alloc_type_id_block` 批量分配、**全进程
唯一**，号段限定 `[0, IMPORT_BASE)`，越界 panic（回绕等于引入撞号）。debug 构建在两条
PIC 的命中点各设一道常驻断言（`exec::ops::vcall::assert_pic_target` 校验 callee 归属；
`resolver::assert_field_ic_slot` 校验槽位），违反即**在误派发当场** panic；release 编译掉，
热路径不变。

> **可迁移的判据**：任何「在作用域 S 内发号、却拿到 S 之外做相等比较」的 id 都是这个形状的
> bug。要么把发号范围提升到比较范围（本系统的选择），要么改用天然全局的身份。指针看似天然全局，
> 但对象释放后地址会被复用，只在「元数据永不释放」的前提下成立——可回收 load context 正好打破它。

### 异常处理区间

解释器查询处理器、JIT 生成异常表和挂起活跃性分析都通过 `metadata::protected_range`
解析左闭右开的 `[try_start, try_end)`。标签优先查函数索引，缺项时按基本块名称查找，
因此手工构造的无索引 IR 也能匹配处理器。任一端点无法解析时只跳过当前条目。
后续条目保留源码次序和原始异常表下标，泛型捕获仍使用该下标对应的 `catch_key`。

### 引用位置读写

`exec/ops/references.rs` 统一读取和写入 RefKind 指向的栈、数组及字段位置。解释器的参数 copy-in/copy-out 与 builtin ABI 的 RefArg 使用这份实现；栈引用仍要求目标帧存活，数组和字段访问委托 objops，保持类型检查与写屏障。JIT 的指令支持范围不因共享这些操作而改变。

### 对象操作：objops

字段、数组、静态字段、值 struct 叶子的**读写语义**收在 `src/runtime/src/exec/ops/object/`，两个引擎都只做适配：

```
interp exec_*            ┐                       ┌ Ok(v)  → 写 dst 寄存器
                         ├─ objops::<op>(&Value) ┤
JIT helpers/* (extern C) ┘                       └ Err(OpError) → 引擎的异常通道
```

| 指令 | objops 入口 | interp 适配 | JIT 适配 |
|------|------------|------------|---------|
| `FieldGet` / `FieldSet` | `field::field_get` / `field_set` | `exec_object.rs` | `helpers/object_field.rs` |
| `ArrayGet` / `ArraySet` / `ArrayLen` / `ArrayNew` / `ArrayNewLit` | `array::*` | `exec_array.rs` | `helpers/array.rs` |
| `StaticGet` / `StaticSet` | `statics::static_get` / `static_set` | `exec_object.rs` | `helpers/object.rs` |
| `StructFieldGetPrim` / `SetPrim` | `struct_leaf::struct_field_{get,set}_val` | `exec_struct.rs` | `helpers/struct_ops.rs` |
| `LoadElemAddr` / `LoadFieldAddr` 与经 `ref` 读写 | `array::check_elem_addr` / `elem_{load,store}`、`field::check_field_addr` / `{load,store}_named` | `exec_address.rs`、`frame.rs` | （JIT 不翻译，见 `unsupported_reason`） |

在 64 位 JIT 中，`ArrayLen` 和 `FieldGet` 的数组 `Length` / `Count` 共用定宽堆数组长度读取。机器码验证接收者 tag 和句柄代数，再按存储模式把头部的载荷字节数转换为元素数。接收者在帧寄存器中保活，读取区间没有 safepoint。结构体数组、栈数组和错误输入由对应指令的 helper 处理，普通对象继续使用字段缓存。

不能提升形状的定宽 `ArrayGet` 复用头部检查，并核对实际存储模式和目标寄存器类型。匹配时直接从数组头计算元素地址和长度，再检查下标。每次访问使用当次接收者，因而字段替换数组后会读取新数组。其它存储模式与异常输入由 `jit_array_get` 处理。

反射和 `FieldGet` 通过 `objops::struct_leaf` 读取装箱 struct 的命名字段。字段布局由
`object/types/named_struct_layout.rs` 根据类型描述计算，执行侧解析类型后，嵌套 struct 的装箱交给 `object::box_struct`；盒与数组元素快照由 object 提供。

**错误通道只有一个**：`objops::OpError`。

- `Throw { class, msg }`：用户可 `catch` 的异常。类与消息**只在 `exec/ops/object/error.rs` 里写**：

  | 情形 | 异常类 | 消息 |
  |------|-------|------|
  | 字段读 / 写的接收者为 null | `Std.NullReferenceException` | ``cannot read field `N` of a null reference`` / ``cannot write field …`` |
  | 方法调用 / 属性访问的接收者为 null（`null_call`） | `Std.NullReferenceException` | ``cannot call method `Speak` on a null reference`` / ``cannot read property `Length` of a null reference`` |
  | builtin 收到 null 字符串实参（`null_arg`） | `Std.NullReferenceException` | ``cannot pass null as argument 1 of `String.CompareTo` `` |
  | 数组读 / 写 / 取长的数组为 null | `Std.NullReferenceException` | `cannot read an element of a null array` 等 |
  | 下标越界（含负数） | `Std.IndexOutOfRangeException` | `index 3 is out of range for an array of length 3` |
  | 数组长度为负 | `Std.OverflowException` | `array size cannot be negative (got -2)` |
  | 基元字段写 null / 错类型 | `NullReferenceException` / `InvalidCastException` | ``cannot store null into primitive field `N` `` |
  | 严格 OOM 下分配失败 | `Std.OutOfMemoryException` | `cannot allocate array[n]: heap limit exceeded` |

  null 检查先于下标检查（`null[-1]` 抛 NRE）。`.Length` 经 `FieldGet` 到达，null 接收者报的是字段读。
- `Thrown(Value)`：已经构造好的异常（类型初始化失败、缺符号）。
- `Internal(anyhow)`：对象运算发现的 VM 内部错误，例如操作数与指令要求不符或栈句柄失效。

`OpError::into_exception(ctx, module)` 为 `Throw` 和 `Thrown` 提供托管异常，为 `Internal` 记录 VM 的致命标记和调用栈。
解释器把内部错误直接返回。JIT helper 写入错误文本并返回失败状态，编译代码检查致命标记后向上传递。
两边都跳过托管处理器，包括 `finally`。入口报告记录的失败原因和调用栈。
裸模块测试缺少标准库异常类时，托管异常物化仍以 `<类名>: <消息>` 文本报告失败。

**快路不自带语义**。JIT 的原生字段 IC 只读站点 `FieldIc` 已缓存的单元位置（守卫不过——null、非对象、别的类型或
单元种类——就调慢路 helper），数组的循环不变量提升（`jit_array_data_opt`）只向 object 要「存储地址」
（`object::packed_array_data`），**都从不抛**：拿不到快路就回落到慢路 helper，异常在真实访问点由 objops 给出。逐访问取
打包数组数据也用同一个不抛的 helper。FieldIc 的解析与安装在 objops 里（`field::resolve`），两引擎共用同一个站点 IC。

> **存储机制归 object，IL 编排归 exec。** 字段与数组写入通过 object 根接口统一完成存储和插入屏障，
> struct 装箱与快照只接收已解析类型和堆；对象层不访问帧、不解析类型或物化异常。
> 两个引擎通过 objops 共享 IL 校验、FieldIc、初始化和帧适配，不复制对象存储实现。新增操作先判断所属职责，
> 不因消费端是解释器/JIT 就把存储能力放进 exec。
>
> `Std.Array` 的无类型 / 批量原生（`CopyRange`、`GetValue`、`SetValue`）经 `objops::array_bulk`，corelib 只解析参数、
> 用 `corelib::raise_op` 把 `OpError` 以原异常类抛出。
>
> 尚未进入本层的：对象分配（`exec/ops/obj_new.rs`）、闭包环境数组、反射 builtin
> （`FieldInfo.GetValue` / `SetValue` 等）。

#### 调用的 null 接收者

同一个 `OpError::null_call(方法名)` 从三处出口发出，两个引擎拿到同一个异常类与同一条消息
（方法名去掉编译器附加的 `$arity$types` / `:特化` 后缀；`get_X` / `set_X` 报成属性读写）：

| 调用形态（编译器发什么） | 判空落在哪 | 热路径代价 |
|------|-----------|-----------|
| `VCall`（虚 / 接口 / 本包非虚方法、属性访问器、`s.Length`） | `exec::ops::vcall::resolve_vcall` 开头，产出 `VCallTarget::Thrown`，两个引擎沿用既有的 `Thrown` 臂 | 零：PIC 键 `receiver_type_id(Null)` 本就是 `None`，null 只会走到未命中的慢路 |
| 直接 `Call` 到 `[Native]` 转发桩（`s.CharAt(i)`、`s.ToCharArray()`……） | builtin 的接收者取值：旧表 `corelib::core::convert::this_str(args, 成员名)`（非接收者实参走 `arg_str` → `null_arg`）；类型化 builtin 由 `#[builtin(this = "成员名")]` 生成同一条消息（非接收者实参为 null 报 `ArgumentNullException`） | 零：只在既有 tag match 的失配臂里构造 |
| `CallIndirect`（null 委托） | `scalar::null_invoke_msg`（不经 objops，见 [委托与事件](delegates-events.md)） | — |

corelib 的反射调用、attribute factory 和线程 action 通过每 VM 的 Engine 注册槽调用脚本；
泛型反射同时传递类型实参，沿用注册后端的帧、JIT backstop 与 `ExecOutcome`，不自行选择后端。

两个引擎通过 Core 的 `builtin_abi::raise` 处理 builtin 失败。类型化 builtin 的 `BuiltinError` 按种类构造异常类（ABI v2 的类型化
builtin 里接收者为 null 报 `NullReferenceException`，见 [native ABI §6.2](native-abi.md)）；旧表 builtin
返回 `anyhow::Result`，用户异常经 `OpError::into_builtin_error` 把 `objops::Throw` **原样装进**
`anyhow::Error`，`raise` 能 downcast 回 `Throw` 就按它的类构造，否则照旧包成 `Std.Exception`。
`Throw` 的 `Display` 与 `into_anyhow` 同为 `<类名>: <消息>`，被别的路径折成字符串时文本也一致。
`raise` 先查致命标志：致命错误展开期间两个引擎都不再把错误变成 z42 异常。

**已知边界：直接 `Call` 的实例方法不在调用点判空。** 编译器静态绑定的实例调用（其他包里的非虚方法、
sealed 类去虚化后的调用）发的是 `Call`，接收者只是第 0 个实参；在调用点判空要给每个 `Call` 加一次取 tag
比较，故不做。null 从被调方法**第一次用到 `this`** 的地方抛出，消息指向那一步（`s.Substring(1)` 的方法体先读
`this.Length`，报 ``cannot read property `Length` ``）；方法体完全不碰 `this` 时不抛。要对齐 C# `callvirt`
的调用点语义，可由编译器对这类调用改发 `VCall`（代价是每次经 PIC，且失去 `IrInline` 内联），尚未做。

端到端对照：`src/tests/exceptions/objops_errors.z42`（字段 / 数组）与 `null_receiver_call.z42`（调用的 null
接收者）在 interp 与 `--mode jit` 下各跑一遍，逐条断言异常类与 `Message`；每个出错的访问放在独立函数里，
保证 JIT 档的异常确实出自 JIT helper。

### 路径 3：注释锚定 + 差分测试（无法运行期调 Rust）

内联路径发的是机器码，不能在运行期 `call` 一个 Rust 标量函数（那正是它要绕开的开销）。
故它以 **`// SEMANTICS: scalar::<fn>` 锚注释**引用对应规则，并由**边界 golden 差分测试**
（`src/tests/operators/arith_semantics_edge.z42`，在 interp 与 `--mode jit` 下各跑一遍、
断言 byte-identical）把「注释担保」升级为「测试担保」。

以下七项边界行为需要在解释器、JIT helper 和内联机器码之间保持一致。

| 决策 | 规则 | 内联镜像 |
|------|------|---------|
| 整数 add/sub/mul 溢出 | 按结果类型绕回，`I32` 取低 32 位并符号扩展 | `emit_int_binop` 生成 `iadd`/`isub`/`imul` |
| 整数 div/rem 除零 | 抛 `Std.DivideByZeroException` | `emit_int_divrem`：冷路由 `b∈{0,-1}` |
| 整数 `MIN/-1`、`MIN%-1` | wrapping：得 `MIN`、`0`（`int_div` / `int_rem`） | `emit_int_divrem`：`b=-1` 冷路由到 helper |
| float→int | 饱和 + NaN→0；`U64` 按 signed i64 饱和 | `emit_f64_to_int`：`fcvt_to_sint_sat` |
| int→float | 全 f64 精度（F32 目标也走 f64） | `emit_int_to_f64`：`fcvt_from_sint` |
| 数值比较 | 有序比较遇 NaN 均为 false，`Ne` 为 true。任一侧为 U64 时按无符号域排序，混合浮点按 u64 加宽 | `emit_i64_cmp`/`emit_f64_cmp` |
| 整数移位量 | mask 到低 6 位（`& SHIFT_MASK`） | `emit_i64_binop`：`Shl`/`Shr` 前 `band 63` |

> **为何 `MIN/-1` 守卫只在内联路径**：native `idiv` 在 x86-64 对 `i64::MIN / -1` 会 SIGFPE-trap，
> 故内联用 `(b as u64).wrapping_add(1) <= 1` 判 `b∈{0,-1}` 冷路由到 helper；helper 与 interp
> 都调 `scalar::int_div` / `int_rem`（`wrapping_div` / `wrapping_rem`），得 `MIN` 与 `0`。
> Rust 的裸 `x / y` 在这里会 panic（debug 与 release 都会），所以三路都不能写裸运算符。
> `operators/int_overflow` 检查比较与拓宽前的符号位。解释器的融合指令和标量叶函数都按运算目标决定宽度。虚调用缓存将算术操作码 2–7 的窄结果形式编码为 10–15，保留 8、9 给恒等和相等操作。
>
> 边界 golden `arith_semantics_edge` 钉住 `MIN/-1`、`MIN%-1`，`exceptions/int_divide_by_zero` 钉住 `/0`、`%0`。

## 配套：JIT 不支持指令单表

「哪些 opcode JIT 不能翻译、原因是什么」在两处检查点使用（prescan `jit_unsupported_reason`
与 translate 的 `bail!` 臂）。由单个 `unsupported_reason(&Instruction) -> Option<&str>`
（`exec/ir_lower/unsupported.rs`）：prescan 循环调它；每个 `bail!` 臂的原因文案也源自它，两检查点
不会漂移。须收 `&Instruction`（非静态 opcode 集）——generic `Call`/`VCall` 是**条件**不支持。


共享调用结果定义在 `exec/call/outcome.rs`；Native 桩折叠和类型实参绑定分别在同目录的 `forward.rs` 与 `type_param_env.rs`。
struct 的帧无关分配、复制、拆箱和符号化字段检查位于 `exec/ops/structs.rs`，解释器保留寄存器取写的薄适配；JIT helper 直接调用同一实现。

## 相关

- JIT 内联快路径与 helper 边界：[JIT 惰性逐函数编译](jit.md)、
  `src/runtime/crates/z42-jit/README.md`。

## 反射类型物化

Typeof 与方法泛型实参的 Type 值经每个 VM 的对象协议构造。协议持有按名称、按类型名称与泛型实参构造 Type 的函数指针，门面登记核心库反射实现。解释器、JIT helper 和共享调用层使用同一组提供方，worker 共享不可变注册。

## Native 回调的活动上下文

启用 `native-interop` 时，VM 执行层的 `active_vm.rs` 持有线程局部活动上下文。底帧进入和宿主重入安装同一个 `VmGuard`，退出按嵌套顺序恢复之前的 VM；同一上下文的嵌套进入复用已有激活。interop 的 ABI 入口读取该状态，执行层直接使用自身的 guard。

## Native 调用提供方

解释器通过 `exec/native.rs` 定义的提供方调用注册的 native 类型，并申请或释放 owned pin。门面在 VM 创建前登记 interop 实现，worker 共享冻结注册。interop 消费寄存器与参数索引的借用视图，负责类型解析、marshal 和 libffi 调度；解释器继续在原调用帧写回结果，并将 InvalidMarshal 消息物化为可捕获异常。
