# 反射 Type 身份：构造类型、Type 对象自身的 GetType、数组类型名

> 反射的 `Std.Type` 是运行时类型描述符。构造泛型（`Box<int>`）在运行期只有**一个**身份，`GetType`、
> `typeof`、`==`、`IsAssignableFrom`、反射构造与 `is` 全按它比；程序对 Type 对象的
> `GetType()` 与数组类型的名字都要对齐 C#。后两处的坑一个在**编译器/运行期方法派发**（static 与
> instance 同名撞车）、一个在**运行期 Type 名合成**（数组元素名擦除）。值类型（struct/enum）的 Object
> 方法派发见 [struct 值语义 §编译器派发](struct-value-semantics.md)。

## 类型身份、当前描述符与弱缓存

Type 表示稳定身份，描述符是该身份当前发布的元数据。root 声明的 native 句柄保存 TypeId 与所属
TypeTable 的弱引用，每次反射查询从该表读取当前 Arc 描述符；继承修复在同一 TypeId 下发布新版本时，
脚本已持有的 Type 随后也能读到新字段、方法、基类及标志，不需要重新获取 Type。

collectible context 和原生独立声明不纳入 root 类型发布表，句柄保留其实际声明，不能按全限定名
绑定到 root 同名类型。句柄与构造形状的比较使用完整身份，泛型实参和数组元素保存在可追踪的托管字段中。
独立上下文的执行能力边界见 [加载上下文](load-context.md)。

VM 按完整反射身份弱缓存 Type。无关模块加载、函数登记和类型初始化都不清空此缓存。初始化仍通过普通
VM 初始化屏障执行，命中缓存也不能跳过。弱句柄升级使用堆的代数、chunk epoch 和增量 GC 复活检查，
目标被回收后下次获取重新创建。缓存不以强引用保活 Type、VM 类型表或 collectible context。

每次活 attribute 查询从当前描述符取工厂，在各工厂执行期间保活已构造的结果。修改托管数组或
attribute 实例只影响该次查询的结果。

设计参考 [.NET RuntimeType](https://github.com/dotnet/runtime/blob/main/src/coreclr/System.Private.CoreLib/src/System/RuntimeType.CoreCLR.cs)
中稳定的 `m_handle` 与独立的 RuntimeTypeCache；z42 使用现有 TypeTable 发布协议，不引入 .NET 热更新接口。

## 构造类型的名称与比较键

### 实例的两种表示

| 谁构造 | 实例的描述符 | 实参在哪 |
|---|---|---|
| 泛型定义所在的包（`Demo.Box<T>` 在本包，`new Box<int>()`） | 编译器为每个具体实例化发的**实例化描述符** `Demo.Box<int>`（基类 / 接口 / 字段类型已代换） | 描述符名里（`type_args` 从名字解析） |
| 别的包（`new List<int>()`、主包 `new Lib.GBox<int>()`） | 泛型**定义**的描述符 `Std.Collections.List` | 实例自己的 `type_args`（`ObjNew` 写入） |

同一个类型两种表示都会出现：库里构造的 `GBox<int>` 挂库的实例化描述符，主包构造的挂定义 + 实参。
两者必须是**同一个类型**。

### 由宿主泛型持有插件类型

用 `MakeGenericType` 将插件类型传给宿主泛型时，`Activator.CreateInstance` 和投影构造器把完整的
`ReflectedTypeKey` 写入实例的附加信息。实例保留声明编号，重建 `GetType()` 和类自身的 `typeof(T)`
时按编号找到声明。同名的私有类型可以属于不同上下文。对同一泛型定义的闭合类型做 `is` 或 `as` 检查时，
只要实例或类实参涉及私有声明，就按完整身份比较，避免复用仅按名称缓存的结果。共享类方法中的 `new G<T>()` 传递接收者的实参身份，
包含此类实参的对象分配在 GC 可见的堆上。数组作为类型实参时递归保存元素身份。

`Type.Assembly` 返回定义程序集，`Type.IsCollectible` 会考虑所有实参。已有的 `TypeArgs` 名称驻留表
继续提供布局和名称信息，条目不持有插件元数据。独立上下文中的类型定义仍只供反射，不能直接通过
`Activator` 执行其构造器。回收规则见[加载上下文](load-context.md)。

### 规范名（`metadata/type_names.rs`）

布局注册、按名派发和实例类型测试共用以下规范名：

- 类按全名（例如 Demo.Box），实参递归；无空白；
- 顶层的内建类型写全名（`Std.Int32`、`Std.Object` —— 描述符的注册键）；
- **类型实参与数组元素**里的内建类型写关键字：`Std.Collections.List<int>`、`Demo.Box<object>`、`int[]`；
- 函数类型作实参写成委托名：`Std.Func<int,int>` / `Std.Action<string>`。

`Type.FullName` 是它的**展示形**（`type_names::display`：内建类型处处写全名，
`Std.Collections.List<Std.Int32>`）。反射 Type 的比较另用创建时确定的键。

**谁产出规范名**：编译器发射时就按它写（`LayoutKey` 是唯一的拼写出口：实例化描述符名、`ObjNew` 的实参、
`is_instance` 目标、特化函数名）；运行期**从 `Type` 对象取名**的地方——`MakeGenericType`、
`Activator.CreateInstance`、`ConstructorInfo.Invoke`、`MakeGenericMethod` 绑定的方法实参——经
`type_value_name` / `type_value_arg_name`（`canonical(FullName)`）回到同一拼写。

为什么在**发射期**规范化、而不是在运行期比较时归一：

- 类型测试在热路径上（`is` / `as` / `catch`，isa 缓存按 `(描述符 id, 目标键)`）；两边已是同一拼写，
  比较就是一次字符串相等，不分配、不解析；
- 编译器的拼写同时是**描述符与布局的注册键**（`Demo.Box<int>` 既是实例化描述符名也是 struct 布局名），
  运行期无法单方面改名而不动布局解析；
- 运行期的 `canonical` 只负责把**展示词汇**（`Std.Int32`、旧拼写里的空格）映射回去，不猜类名——
  它认的只有内建类型的几种拼写（`type_names::BUILTIN_TYPES`：关键字 ↔ `Std` 全名，与编译器
  `PrimModel` 的关键字是同一组名字）。

### 构造类型的 `Type`

名字入口 `make_type_from_name` 解析 `<…>` 中的实参。`MakeGenericType` 已持有实参 Type，校验通过后
直接使用接收者的定义句柄，将这些对象放入新实参数组。两条路径共用对象分配与比较键构造，`__typeArgs` 保存 Type 引用，`GetGenericArguments()`
据此保留实参的程序集归属。结果句柄用于泛型定义，FullName 用于名称显示及按名派发。

- **`GetType()`**：实例化描述符 → 以其名字构造（不再把实参拼两遍）；定义 + 实例实参 →
  `type_names::constructed`（定义名 + 实参）再构造。两种表示因此得到相等的 Type，也等于 `typeof`。
- **`BaseType`**：优先从开放基类表达式 `$ReflectionBase` 投影实际实参。布局和派发继续使用注册键。
  基类模板按派生类型的定义程序集解析。代入已有的 Type 实参时保留原始身份，避免被插件内的同名声明替换。
  字段与属性的泛型投影也按声明程序集解析外层定义及未代换的同级参数，保留已代换实参的类型身份。
  无法投影时沿实例化描述符、定义描述符的顺序查找。
- **`GetInterfaces()`**：先查按规范名注册的实例化描述符，再退回定义。
- **`GetFields()` / `GetProperties()` / `GetMethods()` / `GetConstructors()`**：类声明的成员按定义型参
  投影实际的 Type，包括嵌套数组和泛型。继承成员沿基类链查找声明类的实参。方法自己的型参保留其作用域，
  缺少基类表达式的产物仍可使用已有实例化描述符。
- **`IsAssignableFrom`**：根程序集的普通类型按规范名走 `is_subclass_or_eq_td`；名字没有描述符（导入泛型的实例化）时
  按「定义 + 这些实参」回答，与 `isa_object` 对这种实例的回答一致。

### 反射 Type 的不可变比较键

普通声明用运行时 TypeId。构造泛型组合定义和有序实参键，数组组合创建时的元素键。无句柄的符号类型
用其规范名称，同名的真实声明另有 TypeId。比较和哈希只读取保存的键。泛型和数组的 native backing
保存 Rust 结构，实参及元素投影走已有 GC 字段。`GetGenericArguments()` 返回数组快照，写入该数组
与键、后续投影及成员代换互相隔离。`Type` 实现
`IEquatable`，因此可直接用作 `Dictionary` 和 `HashSet` 的键。

### MemberInfo 的运行时 handle

VM 向 `MemberInfo` 的单个 `long` 字段写入 handle。反射子类复用 `MemberInfo` 的
`==`、`!=`、`Equals(object)` 和 `GetHashCode()`。`Type.Equals(Type)` 将
`IEquatable` 的强类型比较转到同一套 handle 比较逻辑。handle 在 VM 内有效。
普通已链接方法从 `FnId` 取得 handle。
其他成员的结构键保存在 VM 的反射索引（`ReflectionMembers`）中，托管包装被回收后重新物化会拿到原编号。
负句柄按注册顺序严格递减。新成员追加到连续槽区，查询时从编号减去基址即可定位。
卸载使槽表稀疏时，索引按原顺序压紧存活项。原位成员仍按编号直接访问，
其余不在连续尾段中的成员在有序编号表中二分查找。
新成员继续追加，无需为已经失效的历史编号补齐空槽。压紧只改变存储位置，既不更改存活句柄，也不复用失效句柄。

### 零拷贝 `mmap` `RMET` 元数据直映

`MemberInfo`（12 B `ZpkgMemberHeader`）、`Type`（40 B `ZpkgTypeDef`）、`FieldInfo`（32 B `ZpkgFieldDef`）与 `MethodBase` / `MethodInfo`（32 B `ZpkgMethodDef`）本身就是映射 `.zpkg` 只读 `mmap` `RMET` 表的双平面类（无额外影子结构体）。

- VM 分配反射对象时通过 `RuntimeLoader::find_{type,field,method}_meta_ptr` 解析对应 `RMET` 行首地址，写入 `$native_ptr` 与快速布尔标记 `_hasNativeMeta`。
- 绑定态下，`Type` 的 `IsAbstract` / `IsSealed` / `IsValueType` / `IsRecord` / `IsInterface` / `IsEnum` / `IsDelegate` / `IsClass` / `IsGenericType` / `IsGenericTypeDefinition` / `Visibility`（含 6 个 C# 派生可见性属性），以及 `FieldInfo` / `MethodBase` / `MethodInfo` 的静态性、可见性与修饰符属性全部直接读取 `mmap` `extern` 字段，热路径 **0 次 FFI**；数组/合成/接口抽象方法等未绑定对象平滑回退到托管槽或私有 `[Native]` 后备。
- 可回收 ALC 中的反射对象已通过 `NativeData::{TypeHandle,TypeShape,MemberAssembly,MemberProjection}` 在 `ContextLiveness::retained_context` 中保活所属 `ContextId`，因此只要脚本仍持有反射对象，其 `Module` 与 `MmapZpkgMeta` 不会被卸载回收，卸载后随 `Module` 释放自动 `munmap`。

枚举字段、方法、属性时，加载器按程序集建立 `ReflectionScope`，用于查找普通基类、基接口、
声明类型和访问器函数。根程序集先查入口模块，再按需加载包。其他程序集只查自己的模块，
即使声明缺失或程序集已回收，也不会绑定到根程序集里的同名声明。签名中的泛型实参代换另行处理。

对可回收程序集，`Type.BaseType` 的普通基类和 `GetInterfaces()` 的继承链按签名所属程序集
优先解析。私有声明返回的类型对象保留程序集编号，模块外的共享类型仍可由根加载器解析。
根加载器按名称索引的跨包 `impl` 只补充根声明，避免给插件里的同名类型附加接口。
私有类型的 `IsAssignableFrom` 沿反射基类和接口比较身份键。接口模板使用声明类持有的
实际 Type 对象替换参数。例如插件也声明了 `Demo.Arg` 时，传入的外部 `Demo.Arg`
在 `IBox<Demo.Arg>` 中仍保留原程序集身份。接口列表也按替换后的身份键去重。

闭合泛型按泛型定义所在程序集查找特化描述符。私有程序集未提供特化时，字段、基类和
接口查询沿用该程序集的定义元数据，不能借用根程序集里全名相同的特化。
作用域在注册表锁内取得模块引用，退出锁后遍历成员。一次查询结束后释放引用，后续查询重新取得模块。

字段键使用声明类型和字段行号，属性键使用声明类型和访问器声明，参数键使用宿主 handle 和位置。
接口、构造器和程序集中的函数使用各自的声明身份。继承查询按声明类型投影，闭合声明和方法实参进入键。
`MakeGenericMethod` 复制并保留方法实参数组。闭合声明类型保存在成员键中，查询按各组成类型的
TypeId 恢复 Type。成员包装持有可回收类型实参的程序集依赖，GC 卸载时沿这些依赖保留对应上下文。
collectible context 回收时移除依赖其程序集或 TypeId 的索引项，对应编号永久退休。
成员索引在锁内首次发现直接依赖项时才分配位图，按槽位标记所有直接依赖项。
参数通过宿主句柄查找原槽位，随已标记的宿主一起移除。删除期间标记保持不变，最后再按需压紧槽位。

`MemberInfo.GetAttributes()` 通过统一的 native 入口按 handle 定位声明，再构造本次查询所需的活实例。
索引引用当前解析后的 zpkg 元数据行，包格式保持兼容。

### 反射构造得到与 `new` 相同的表示

`construction_target(规范名)`：有实例化描述符就分配它（实参取自描述符），否则分配定义 + 规范实参。
`Activator.CreateInstance`（实参 `typeof(Box<int>)`）与 `new T()`（T = `List<int>`）造出的对象因此 `is Box<int>` /
`is List<int>`、`GetType()` 等于 `typeof`。`ConstructorInfo.Invoke` 按 handle 查找声明，
按闭合的声明 Type 分配实例；有布局特化构造器时使用该实现。

> 尚未覆盖：导入的**泛型 struct** 装箱后不带实参（`object o = new Lib.SBox<int>(4)` 的 `GetType()` 是
> Lib.SBox）。消费方按定义布局分配它，而定义方给自己的实例化另算了一份布局，两边布局对不上之前，
> 消费方不能用实例化名指代它。

## Type 对象的 `GetType()`：static 与 instance 同名在 vtable 撞车

`typeof(X).GetType()` 应返回 `typeof(Std.Type)`（Type 对象的运行期类型就是 `Std.Type`）。若 vtable 被污染则
返回 `null`，链式 `.FullName` 直接 `FieldGet on Null` 崩。

**坑不在编译器重载决议**（它正确选中 arity-0 的 `GetType`），而在**运行期 vtable 构建**
（`metadata/types/inheritance.rs::merge_with_base`）：

- `Std.Type` 声明了一个**静态** `GetType(string fqn)`（`Type.z42`，`[Native("__type_get_type")]`，
  按 FQ 名查类型）。它的限定函数名 `Std.Type.GetType$1$string` 进 `own_methods`。
- `merge_with_base` 从 `own_methods` 建 instance vtable 时，用 `derive_simple_method_name` **剥掉
  `$1$string` mangle** 得简单名 `GetType`——与从基类（`MemberInfo`→`Object`）继承来的 instance
  `Object.GetType`（arity-0）**同名撞车**，于是**静态方法覆盖了 instance 槽**：`vtable["GetType"]` 指向
  静态 extern。
- 运行期 `t.GetType()` 走 VCall → vtable 命中静态 extern `__type_get_type` → 把 receiver（Type 对象）
  当 `fqn` 字符串 → 查不到 → `null`。

> 为什么这不是 struct 独有：任何类只要有一个 static 方法，其简单名撞上某个继承来的 instance 方法，
> 就会污染 instance vtable 槽。`Std.Type` 只是第一个真实触发者（它的 static `GetType(string)` 撞
> `Object.GetType()`）。

**根治：static 方法不进 instance vtable。** `TypeDescCold` 增 `own_static_flags`（与 `own_methods`
index 对齐，构建时从 `Function.is_static` 采）。`merge_with_base` 跳过 static 项——它们只经**直呼**
（mangled FQ 名 `Call`）派发，从不虚派发，占 instance 槽本就是错的。反射 `GetMethods()` 仍从**完整**
`own_methods` 枚举 static 方法，不受影响。

> **收敛器同步（易漏）**：`needs_fixup` 的 `expected_vtable_count` 投影也要跳过 static，否则实际
> vtable（跳了 static）永远比投影少 → `needs_fixup` 恒真 → 跨-zpkg 继承 fixup **永不收敛**（loader
> 776 轮报错）。构建与投影两处的「跳 static」判据必须一致。

## 数组类型名：全路径元素名（非元素-擦除的 `Std.Array`）

`typeof(int[]).FullName` 是 `Std.Int32[]`（不是丢掉元素类型的 `Std.Array`），与 C# 一致（元素 FQN + `[]`）。

**机制**（`corelib::reflection::make_type_from_name` 的 `[]` 臂）：数组名以 `[]` 结尾时，
**递归解析元素 Type**（`make_type_from_name(elem)`），读其 `Name` / `__fullName`，拼成
`{elemName}[]` / `{elemFullName}[]`：

- `int[]` → 元素 `int` 解析到 `Std.Int32` 真句柄（含 `int→Std.Int32`）→ `Int32[]` /
  `Std.Int32[]`。
- `int[][]` → 元素 `int[]` 再递归 → `Int32[][]` / `Std.Int32[][]`（任意深度）。
- 用户类 `Box[]` → `Test.Box[]`。
- **空元素标签**（少数无元素信息的数组）保留合成名 `Std.Array`。
- 数组 Type 的内部引用槽保留生成名称所用的元素 Type。`GetElementType()` 在脚本层读取该槽。
  `FullName` 同样直接读取投影的名称字段。

`typeof(T[])` 与运行期 `arr.GetType()` 走**同一** `make_type_from_name`（后者经
`builtin_obj_get_type` 用数组值的 `element_type`）→ 两路名字一致。

### 数组 receiver 的 `GetType()` 返回类型（编译器）

`MemberResolver._bindInstanceMemberCall` 对 `Z42ArrayType` 收者委托给 `BindArrayInstanceCall`（`MemberResolver.Prim.z42`）：数组继承 Object 四方法，查 `Object` 取**真实返回类型**（`GetType`→`Std.Type`），镜像
`Z42GenericParamType` 分支；`Std.Array` 的实例方法（`Clone` / `GetValue` / `SetValue`）照旧松绑定；两处都没有的名字报 `E0401`。若落到松绑定，返回类型是 `Z42UnknownType` → 链式 `xs.GetType().FullName` 退化成 `FieldGet "FullName"` → `null`。运行期数组值上的 VCall 仍走 `builtin_obj_get_type` 数组特化，OwnerClass
与兜底同名、不改派发——只把 receiver 结果的静态类型定为 `Std.Type`，让链式属性正确绑定。


## 短类型名的反射查找

直接查找未命中时，反射从入口模块与惰性加载器的已加载全名中查找唯一短名。两个来源里的相同全名只算一次，多个不同全名匹配时保留原有歧义处理。扫描直接借用类型表中的名称，普通名称按切片比较，只在需要时按既有规则解析构造类型名。
