# struct 值语义（内联字节 blob）

> 本页讲**多字段 struct 的真值语义**如何在编译器 + 运行时实现。

## 目标

z42 的 `struct` 是 **C# 真值类型**：赋值 / 传参 / 存容器 = **字段级复制**，不是共享堆对象引用。

```z42
struct Point { public int x; public int y; public Point(int x,int y){this.x=x;this.y=y;} }
var a = new Point(1, 2);
var b = a;      // 值复制
b.x = 99;       // 只改 b
// a 仍是 (1,2)  —— 引用语义下 a.x 会跟着变成 99
```

若 `struct` 与 class 同为 `Value::Object(ObjRef)`，`b=a` 克隆句柄会串味。故
**多字段复合 struct** 用内联字节 blob 值语义。

## 布局：字节精确

编译器 `StructLayout`（`z42c.symbols`）为每个 struct 类型算**字节扁平布局**：每个直接字段的
`(byte_offset, size, kind)`、类型总 `size/align`，以及**带种类的引用叶子表**（引用位图）。

- 基元字节精确：`i8/u8/bool=1`、`i16/u16=2`、`i32/u32/f32/char=4`、`i64/u64/f64=8`（`char`=4B
  Unicode 标量）。
- 引用叶子（`string` / object / array 字段）= 16B 托管句柄，进**引用位图**（种类 ArcString / 堆句柄）。
- `Point{x:int,y:int}` → `size=8, {x:@0, y:@4}`，引用位图空。

## 运行时：per-context 字节 arena + 侧表引用叶子

只有零宽成员的 struct 保留零字节布局和对象返回约定。类型描述符仍记录成员，
读取时按成员类型物化零值。默认值、参数和返回值沿用现有对象表示。
泛型 blob 的特化也可得到零字节布局。该实例仍交付自己的类型描述符，沿用 arena 句柄和调用方返回槽。
擦除读取、反射数组读取和堆字段读取交付可拆箱的零宽盒。声明即无载荷的成员按其对象表示读取。

未装箱 struct 值存储在 `ThreadExecState` 的私有字节 arena。寄存器持 `Value::StructRef{idx, frame_id}`，
执行层访问时校验槽与创建帧号，退栈时截断该帧的槽。槽的原始字节不超过 16 B 时直接留在槽里，更大的才另开堆块，
所以构造、拷出和拆箱一个常见大小的 struct 都不为此分配。GC 通过执行层访问存活 struct 的引用叶子：arena 另记着
哪些槽带引用叶子（升序下标，随截断一并收回），根扫描只访问这些槽，一个只分配过纯基元 struct 的帧不给回收增加成本。
值复制校验源和目标后在同一把锁内完成。装箱和数组元素转为帧内值时，从快照初始化目标槽后发布长度。

一个 blob（`StructSlot`）= **两部分**：

| 部分 | 存什么 | 为什么分开 |
|------|--------|-----------|
| `bytes: Box<[u8]>` | 基元叶子，**字节打包**在布局偏移处 | γ 密度：逼近 C# 内存密度 |
| `refs: Box<[Value]>` | 引用叶子（`string`/object/array），作**真 `Value`** | Rust 内存安全：`Arc<str>`/堆句柄的裸字节写进 `[u8]` 会漏引用计数（泄漏/double-free）、moving GC 也无法改写；侧表由 `Value` 的 clone/drop 正确托管 |

`refs` 按引用位图（`ref_offsets`）排序；字段访问按 byte offset 映射到 `refs` 槽。

### 含引用的帧内 union

闭合泛型 union 在编译期代换各分支的类型实参，并以完整的实例化名缓存布局。单字布局使用寄存器，宽布局使用帧槽和调用方返回槽。TYPE 持有具体实例的尺寸与分支布局，数组据此选择元素步长与引用扫描。

同包内部泛型自由函数可在闭合调用时特化依赖型参的联合局部值。特化工作项保留类型符号，按代换后的大小和引用分布分配帧槽。模式从联合中取出结构体并绑定为普通型参值时，沿用泛型结构体的装箱协议，使该值能在当前帧退出后继续使用。

内部泛型自由函数的联合参数和返回类型采用同一份闭合代换。调用方按源码顺序复制联合实参。宽值使用帧槽，返回时写入调用方传入的末尾返回槽。联合数组签名使用具体元素身份并只传数组引用。

顶层非分部、非泛型宿主的内部静态泛型方法按方法声明登记需要特化的成员体。直接调用复用泛型自由函数的类型符号和帧槽发射，普通静态成员按宿主定位。

union 复用字节 arena。帧槽有精确尺寸的字节区和按最大分支预留的引用槽，嵌套字段使用分支里的连续引用槽。编译器处理载荷布局和字段编号。
`__union_store` 从调用方寄存器读取完整字节区和活动引用，在帧 arena 的锁内替换值，并把未用的引用槽清为 null。
GC 扫描遍历该 union 槽中的非空引用，包括活动嵌套分支。按值复制复用 `StructCopy`，已清空的引用槽也随值覆盖目标。

### 堆内联 union

数组按 union 的实际大小排列元素，实例字段按该布局的对齐排入对象。对齐的无引用单字值用同宽原子访问，其他值按物理地址使用共享分片锁，保持标签与载荷一致。
TYPE 的分支布局图将帧内引用槽映射到活动分支中的 8 字节引用字。GC 按标签遍历活动引用，覆盖和清零通过 SATB 记录旧引用，新引用通过所属数组元素或对象字段的写屏障进入记忆集。
消费包将导入的联合直接内嵌到实例字段时，写入同一限定名的存储描述符，供加载时校验字段并建立 GC 扫描计划。惰性注册比较完整的存储形状和分支布局，同一联合的等价记录共用一个运行时身份，布局有差异时走现有的同名冲突诊断。
数组重叠拷贝按元素移动，宽值读取直接写入编译器预留的帧槽。
在泛型自由函数和闭合泛型宿主的特化体内，依赖型参的联合数组按代换后的元素类型发射。数组创建和字面量登记同一个具体存储名。下标与遍历沿用整值读取，宽值复制到帧槽后可独立于数组元素使用。

`U[]` 字段占一个普通数组引用槽。字段的类型描述使用数组创建时的具体元素身份，加载器按数组引用布局访问字段。活动分支的引用仍随数组元素扫描。

泛型宿主的实例字段也可以使用声明处已经确定的 union 形状。预计算宿主布局前登记该字段的闭合联合实例。宿主的定义与实例化描述符都引用同一联合存储名。共享泛型体与按宿主布局特化的成员复用相同的联合布局和活动引用扫描计划。

当字段类型依赖宿主型参时，布局阶段从闭合宿主的类型符号代换字段类型，在计算宿主尺寸前登记具体联合。联合数组登记其代换后的元素，数组成员仍占一个数组引用槽。闭合结构体通过同一入口准备内联的子结构体布局。自动属性的访问器在闭合宿主上发射，宽联合返回槽由代换后的尺寸决定。

绑定阶段标记需要宿主型参才能确定联合布局的类型。实例化工作项保留闭合宿主的类型符号，成员发射复用该映射代换联合局部值和成员访问。依赖开放基类的构造器随派生宿主特化，以调用闭合基类的构造器。静态初始化器使用同一个映射，各闭合宿主的描述符只引用自己的初始化入口。

### 静态 union 字段

无引用且最多占一个机器字的 union 走标量静态字段读写，首次读取用零位模式取得默认分支。
宽值首次访问时在每 VM 的静态表中登记。静态表持有字段的对齐载荷，读取将整值复制到帧槽。
合成初始化器、显式静态构造器和普通赋值共享静态写入路径。读写都经过字段的类型初始化屏障。
宽值复用堆内联 union 的整值并发访问机制，活动引用由静态表作为 GC 根访问，覆盖及重跑入口清零时都记录旧活动引用。

泛型类和结构体的每个闭合实例声明自己的静态槽和初始化器。字段指令、属性访问器与构造器写入按同一闭合宿主名定位。初始化器在其他源文件时，使用声明文件的语义模型为闭合实例登记初始化器。

依赖型参的静态字段和自动属性后备字段在生成闭合宿主的 TYPE 描述符时代换类型。静态联合值使用闭合联合的存储名，静态数组槽保留具体联合元素的身份，通过数组本身跟踪活动引用。

### 结构体中的 union 字段

结构体的内嵌 union 区域按偏移排序。加载器确认区域都在结构体内且互不重叠后，再检查固定引用槽。对于每个 8 字节的引用槽，只需检查起点早于槽末端的最后一个区域是否延伸到槽内。固定引用按偏移排列时，加载器沿区域表向前扫描。固定引用乱序时，加载器逐槽二分查找，保留原有的槽号和顺序。

对象字段内的嵌套区域以字段偏移为基址。只有一个区域时，加载器直接检查对齐和固定引用重叠。有多个区域时，加载器复用结构体的有序区域检查。对象字段的声明顺序可能与存储顺序不同，因此每个字段都从头检查，不跨字段复用扫描位置。

加载器校验结构体和对象的内嵌 union 字段时，会检查每个字段的末端偏移是否溢出或越界。只有一个字段含引用 union 时，扫描过程中直接检查它与其他非空字段有无重叠。有多个这样的字段时，加载器记录已扫描字段的最小起点和最大终点。只要每个新字段都完全落在此前范围之外，一次扫描即可确认所有字段互不重叠。否则，加载器将每个含引用 union 的字段与其他非空字段逐一比较。自动布局可以改变字段顺序，普通字段之间的重叠也不会单独触发这项检查。

union 按自身尺寸和对齐内嵌在结构体中，后续字段按自己的对齐排布。运行时用结构体字段表校验范围，沿同一条字段序号路径访问帧内值和堆中的结构体。单字段读写传递完整标签和载荷。适合单个对齐机器字的字段直接使用基元字段指令，其他堆内单字段访问复用内联 union 的分片锁。

加载器沿内联字段表解析结构体内每个含引用 union 的字节偏移及分支布局。帧槽的固定引用之后，为每个嵌入的 union 预留该 union 各分支需要的最大引用槽数。替换整个 union 时携带活动分支的引用并清空未用槽。堆对象、装箱的结构体和结构体数组按当前标签扫描各内嵌 union 的引用，整结构体复制和局部字段复制都保留这些引用。

具体 union 类型的自动属性使用相同的后备字段布局。闭合泛型成员在包含类型的布局预计算前登记具体实例，TYPE 字段和布局共用它的完整类型键。宽值类 getter 将返回值写入调用方预留的帧槽。union 数组类型的自动属性使用普通引用槽。

### 四条 IR 指令（zbc opcode 0xC0–0xC3）

| 指令 | 语义 |
|------|------|
| `StructAlloc dst, type_name, size` | 在 arena 分配零初始化 blob，`dst` = StructRef 句柄 |
| `StructCopy dst, src, size` | 复制 blob：字节 memcpy + 逐引用叶子 `Value::clone`（值语义） |
| `StructFieldGetPrim dst, base, (root_type, path), kind` | 读叶子：基元走字节 codec、引用走 `refs` 侧表 |
| `StructFieldSetPrim base, (root_type, path), kind, val` | 原地写叶子（3a lvalue），同上分流 |

`kind` 是运行期 `TypeTag`（`TAG_I32`/`TAG_STR`/…），给字节宽 + 解码 / 或标识引用叶子。

字段 `byte_off` **不**由编译期烘焙为立即数（zbc 1.46 起），见下一节。

⚠️ **两条指令的 `size` 也不是权威**（并非「offset / size … 运行时无需查表」）：

| 指令 | `size` 的地位 | 谁说了算 |
|---|---|---|
| `StructAlloc` | **纯兜底** | 按类型名取 `TypeDesc.struct_layout()`：指令站点（`StructTypeCell`）第一次执行时解析一次并留在站点上，之后不再查找；只有**拿不到布局时**才用 `size` 造一个 size-only 布局 |
| `StructCopy` | **debug 校验** | 复制范围由两个槽的布局决定，debug 另外核对指令编码的大小 |

两个 blob 都是 arena 槽、各自带 `layout`，所以 `StructCopy` 从来不需要在指令里带类型名。
⇒ `StructCopy` 无需 `TypeName`、`StructAlloc.Size` 只是兜底，均不需要格式 bump；
只有 `byte_off` → 字段序号才动编码。

### 符号化的叶子寻址（zbc 1.46）

两条叶子指令携带的不再是**烘焙好的字节偏移**，而是 **`root_type`（池 idx）+ 字段序号路径**
（`depth:u8 + idx:u16 × depth`，`depth >= 1`；扁平 `a.x` 就是 depth 1）。

#### 🔴 动机不是性能

实测：符号化**是中性的**。struct 字段访问在 JIT 里**恒是 helper 调用**
（`jit/translate/structs.rs`），烘焙偏移只是传给 helper 的一个 `iconst` **实参**、不是内联位移
⇒ 符号化的边际代价 = 那次**本来就要付的调用**里多一次查表。
（真正的性能余量在 **helper vs 内联**，那是一条正交的优化，见提案。）

#### ⭐ 真正的回报：消掉一处编号空间歧义

偏移活在**两个互不相容的编号空间**里：

| 空间 | 基准 | 运行期 base kind |
|---|---|---|
| struct 布局相对 | blob 起始 | `StructRef` · `BoxedStruct` · `StructRefHeap` |
| composed 对象布局相对 | 对象起始 | `Object` · `StackObject` |

而**指令里一个字都没记是哪个** —— 正确性靠编译器（`AccessEmitter._isInlineStructFieldRoot`）
与运行时（按 `Value` 变体分派）**各自独立地同意**。那是「判据复制」在 struct
路径上的实例。

⭐ **`root_type` 本身就是判别器**：名字解析成 class ⇒ 第一级索引
`composed_object_layout().field_offsets`；解析成 struct ⇒ 索引 zbc 1.45 那张 `struct_field_table`。
**不需要额外标志位，也不需要新增 zbc 块** —— 路径下一跳的类型名由 `TypeDesc.fields[i].type_tag`
平行承载（1.45 刻意「名/类型名不重复承载」正为此；那条平行性载入期有 `debug_assert` 守着）。

⭐ **A 白送一条对账**：`root_type` 解析出的 kind 必须与运行期 `base` 的
`Value` 变体一致，不一致即报错。

#### 为什么用序号而不是字段名

**序号实例化不变、偏移才变**（`Pair<A,B>` 的 First/Second 永远 0/1）⇒ 索引本身是
**O(1) 下标**，无哈希、无字符串。

⚠️ **不能以「索引是 O(1)」为由说不需要 IC**：拿到布局**之前**要先
`try_lookup_type`（注册表哈希 + 读锁），**每一级一次** ⇒ 成本**由类型查找主导**，
不由索引主导。序号仍是对的选择，但理由是**编号空间歧义**（上一节），不是这条。

嵌套链（`line.a.x`）保留为路径（而非被编译器求和展平成一个立即数）。
实测分布（全 e2e 语料 800 次链式发射）：**深度 1 占 85.1%**、≥2 占 14.9%、**最大 4**。

#### 🔴 别再给这条路做提速 —— 动态权重已实测

上面那个 85.1% 是**静态发射**占比，**推不出**「85.1% 的开销是深度 1」。挂 debug 计数器
跑全 e2e 语料（361 个程序）实测**动态**分布：深度 1 = **80.6%**、2 = 17.4%、3 = 1.8%、
4 = 0.2% —— 方向与静态一致。

**但决定性的是总量：全语料一共只有 2303 次解析。** 按逐深度实测
（深度 1 = 37.3ns / 深度 2 = 144ns），361 个程序的符号化成本**合计 ≈ 85 微秒**。
而**真实编译负载是 0 次** —— debug VM 跑 z42c 编一个文件（12 秒），计数器一次没动。
这与「stdlib 一条 `StructFieldGetPrim` 都不发」是同一件事：**z42c 自己也一条都不执行**。

⇒ 两项候选优化据此撤销：**深度 1 快路**（用 arena 槽自带的 `layout` 省掉
`try_lookup_type`）与**把它扩到深度 ≥2**。快路还额外有害：它在 release 下绕开
`check_base_space`，而那条对账正是符号化的**全部**回报（性能本来就是中性的）。

⚠️ 限定：仓里**没有 struct 密集的基准**（stdlib 的 bench 全不走这条路）⇒ 绝对量只对
树内负载成立。真实 struct 密集用户代码会完全不同，但我们手上没有那样的负载。

#### 解析只有一个实现

`exec_struct::resolve_for_access`（**先对账、后解析**），**interp 与 JIT helper 共用**。
顺序是刻意的：错的编号空间下算出的偏移是个**看起来合法的数**，先解析再对账等于把最有
信息量的诊断让给一个更晚、更远的失败。

#### 🚧 载入期的两道门：平行性 + 覆盖

字段表的两条不变式都在 `loader/type_registry.rs` 落成会响的断言
（政策 **debug 响 / release 放行** —— 只有编译器/写端能违反，不是用户的错）：

| 门 | 要求 | 不设它会怎样 |
|---|---|---|
| **平行性** | 表在场时，长度必须等于 `fields` | 路径沿着错的类型继续解析，产出一个**看起来合法的错偏移** |
| **覆盖**（`check_struct_field_table_coverage`） | blob struct 只要有实例字段，就必须有**非空 struct 块**且**非空字段表** | 每次访问都报 `field index N out of range …（0 field(s)）`，而现场离写端很远 |

⭐⭐⭐ 覆盖门堵的是一个**验证缺口**，不是假想形态。编译器有两条发描述符的路径
（**声明** / **实例化**），若只给声明那条填表，则漏了的那条没有任何东西会响，
而「每条程序都加载了**某个**带表的 struct」这类对照仍会全绿。
覆盖门问的才是「**每个需要的**类型都有表吗」。

判据取**并集**（`class_flags` bit2 **或** 交付了 struct 块）：声明路径按 `Kind == "struct"`
置旗、实例化路径硬写 `Flags = 4`，而 struct 块本身还额外受 `Layouts.IsStructType` 门控 ——
只认一侧就会把门做成恒不响的摆设。前提是**格式严格钉死**（reader 只接受自己写的那个 minor），
所以不存在「产物合法地没带表」这一档。

#### ⚠️ 连带：字段访问依赖类型元数据

`resolve_layout` 的 size-only 兜底（类型没带布局时）之下**无法解析路径**。
实测 289 条 e2e 语料只有 **1** 条走到兜底（`Std.GCHandle`，`TYPE-NOT-LOADED`），
而它**每个成员都是 `[Native]`**、`_slot` 无任何 z42 代码触碰 ⇒ 不受影响。
若将来真发生，给的是「type `X` is not loaded」的**精确报错**而非错偏移。

#### ⭐ 没有 `-1` 哨兵

若 `FieldByteOffset` 查不到返回 `-1`，而站点把多个偏移**求和** ⇒ `-1` 可能被加成正数、
哨兵消失、烘出一个看起来合法的错偏移。符号化后 **序号不参与求和**，
`AccessEmitter._pathAppend` 在 `idx < 0` 时直接抛；编译器侧不再有累加偏移的 walker。

🔒 **`StructCopy` 的「两个 blob 同类型」是不变式，现在有门**
：`copy_into` 先过
`check_copy_invariant`，比对 ① 两侧 `bytes`/`refs` 长度是否相等、② 编译器编码的 `size`
是否等于运行期布局的大小。**debug `bail!` / release 放行**（照 `__box_prim` /
`prim_value_mismatch` 的政策 —— 用户写不出能走到布局偏斜的 z42，只有编译器或加载器 bug 能）。

> 为什么值得设这道门：`min` 保证内存安全，但同时保证**不变式被破坏时没人知道** ——
> 结果是静默截断的半个 struct，腐坏在离现场很远处现形。而编译器编码的 `size` 本来是
> 一个**免费的独立见证**（「编译器与运行期对这个 struct 的大小是否一致」）。布局偏斜
> 若不设门，只会在恰好有一次写跑出尾端时以 `struct field write out of blob bounds` 崩出来。
>
> ⚠️ 验它必须用 **debug VM**：`cfg(debug_assertions)` 的门在 release VM 里不存在，
> `xtask test`（release）对它一个字都没说。

> ⚠️ **`StructCopy` 是「值语义的复制点」，它的成本被所有赋值/传参/返回摊到**——
> `StructArena::copy_slots` 用 `split_at_mut` 取两个不相交借用就地复制（src 与 dst 是同一个 `Vec` 的
> 两个下标；若为绕借用检查而 `(s.bytes.to_vec(), s.refs.to_vec())`，就是**每次复制两次无条件堆分配**，
> 且与 struct 大小无关）。
>
> 实测（**两个二进制**交替 A/B，对比有分配的版本）：struct 复制密集的 micro **interp −6.0% / jit −9.8%**；
> 而**真实编译负载（编一个 30 文件的 stdlib 包）量不出差异**（+0.26%，stdev 1.7%）——
> 因为 **z42c 自己热路径上几乎不用多字段值 struct**。**别把这条引用成「编译器提速」**：
> 它提速的是用了值类型的**用户代码**。

### GC：arena 是根，无写屏障

字节 arena 每次采集都作 **GC 根**整体重扫（`scan_roots` 遍历每个 blob 的 `refs`，与 `stack_alloc`
arena 同）→ blob 内引用叶子恒被重标记。因此**写引用进 arena blob 不需写屏障**——写屏障只对「引用写进
**堆对象**」必需（堆对象不作根重扫），即 struct 内联进对象/数组（见下），而非局部 struct。

## codegen 翻转

`z42c` 的 `ExprEmitter`/`FunctionEmitter` 对 **blob 值 struct**（`StructLayout.IsBlobStruct`：至少一个字段且布局
`Size>0`，字段可为嵌套 struct）发射上述指令：

- `new P(...)` → `StructAlloc` 句柄 + `call ctor(句柄, args)`；ctor body 的 `this.f = a` 因所属类是
  blob struct 翻转为 `StructFieldSetPrim(句柄, offset, tag, a)`，**原地**填 blob（句柄携创建帧
  `frame_id`，跨 ctor 子帧仍解同一 arena 槽）。
- `P b = a`（非 `new`）→ `StructAlloc b` + `StructCopy(b, a)`；`P b = new P(...)` 直接别名 fresh 句柄。
- `b.x = v` → `StructFieldSetPrim`；`a.x` 读 → `StructFieldGetPrim`。
- `this.x` / 裸字段（struct 方法/ctor 内）→ 同上（`this`=reg0 句柄）。
- **属性 getter 读（`x.Prop`，`Prop` 是 `T Prop { get {...} }`）→ 静态 Call `<Struct>.get_Prop`（传 blob
  句柄，sret-aware），不是 `StructFieldGetPrim`**。判据：成员有 `get_Prop`
  方法即属性（`MemberCollector` 把属性名也登记进 `Fields` 供类型检查，但计算属性无 byte-layout 存储、
  auto-property 存储在 `__prop_Prop` 而非源名——故不能按源名查字段偏移）。**镜像 class 属性 getter 的
  `AccessEmitter._emitMember` 判据（只查 `Methods` 有无 `get_X`，不查 `Fields`），只是 struct 无虚方法 → 走
  静态 Call 传 handle 而非 `VCall`**（VCall on `StructRef` receiver 会崩「expected object, got StructRef」，
  同 struct 实例方法调用）。若把 struct 成员一律当字段发 `StructFieldGetPrim`，属性名查布局落空得
  offset `-1` → 运行期 `struct ref leaf at byte offset 4294967295`。

**优化器完整性**：4 条指令的 def/use 必须录入 `IrOptInfo`（`DstId`/`AddReads`/`ReplaceReads`/`SetDst`）
+ 逃逸分析汇点表——漏 `StructFieldSetPrim` 的 `Val` 读 → DCE 误删喂值的 `const`（实测踩坑）。struct
方法暂不入 inline 允许集（`_isInlinable`），保守不内联。

## 嵌套 struct 字段

`struct Line { P a; P b; }`——字段本身是 struct。布局早已递归展平（嵌套 P 的叶子按偏移平移并入 Line
的字节区间 + 引用位图），故 `line.a.x` 的叶子寻址是 `root_type=Line` + 字段序号路径 `[a, x]`，运行期沿路径解出累积 offset `off(Line,a)+off(P,x)`。

**准入**：`IsBlobStruct` 接受含嵌套 struct 字段的 struct（要求 `FieldCount>=1` 且
`Size>0`——后者兜住自引用 struct 的空布局，见下）。

**叶子读写（3a 原地）**：`line.a.x` / `line.a.x = 3` 沿成员链**累积字段序号路径**，对根 blob 句柄发射
**单条**现有 `StructFieldGetPrim` / `StructFieldSetPrim`。`AccessEmitter._structPath` 一次解析根句柄、
根布局名和序号路径。递归到根时只求值一次，按深度分配序号数组，返回时从根到叶填入序号。
`_emitBlobField` 从同一布局条目取叶子的序号、存储种类和类型，裸名和显式成员共用读写规则。

**链节必须真内联**：沿路径内联解析的前提是「这一节的字节就在
容器 blob 里」。`AccessEmitter._inlineStructIndex` 要求容器是 blob struct，且
`StructLayoutInfo.InlineStructIndexOf` 能找到存储种类为 `Struct` 的条目。泛型 struct 的布局按**定义**算，字段声明类型是 `T`，
擦除成一个**引用叶子**（存另一块 blob 的句柄）；实例化后这一节的静态类型虽是 struct
（`ValueTuple2<int,string>`），存储却不在容器里：

```text
((int,string),int) t            ValueTuple2 布局（按定义 T1,T2）
                                ┌────────────┬────────────┐
                                │ Item1 : T1 │ Item2 : T2 │   两个引用叶子
                                └─────┬──────┴────────────┘
                                      └──► 另一块 blob (int,string)

t.Item1.Item2  错：路径 [Item1, Item2] 按内联解成 off(VT2,Item1)+off(VT2,Item2) 在 t 的 blob 上读 ⇒ 读到 t.Item2（静默错值）
               对：Item1 非内联 ⇒ 断链：先取 t.Item1 的句柄为根，再在它上面读 Item2（偏移从 0 起）
```

若不断链，症状是：`t.Item1.Item2` 读出外层 `Item2`、`t.Item1.Item1` 读出整块内层句柄后装箱崩、
`pp.First.Y = 5` 写进外层别的字段。**先读进局部**（`var x = t.Item1; x.Item2`）总是对的——
单节读正好走「非内联字段 = 取句柄」路径。属性 getter 出现在链中间（无布局存储）也按同一判据断链。
裸名计算属性也要先调用 getter，从其返回槽开始新的路径。见
`src/tests/types/generic_struct_chain.z42` 和 `src/tests/structs/property_paths.z42`（interp + jit）。

> 命中闸门的实例化拿到自己的布局，
> 型参字段是**真内联字节**而非句柄，故 `pp.First.Y = 5` 写的就是 `pp` 独占的那段字节。
> 闸门外（跨包实例化 / 布局与定义相同者）仍是擦除句柄表示——见下方该条目的「仍未覆盖」。

**整字段复制**：`P p = line.a`（读出）/ `line.a = q`（写入）= 对子 struct 的叶子**逐叶子分解复制**
（递归到真叶子；基元走字节 codec、引用叶子走侧表 `get_ref`/`set_ref`），复用现有 Get/SetPrim，
不引入区间复制指令。值语义：`p` 得独立副本，改 `p.x` 不动 `line.a.x`。

**自引用兜底**：`struct Node { Node next; }` = 无限大小（C# `CS0523`）。`LayoutOf` 的 `_inProgress`
环检测置 `ErrorType` 并返回空布局（`Size==0`）→ `IsBlobStruct` 的 `Size==0` 门拒之 → 退化引用语义
（与今日一致、不崩）。显式 `E0438` 诊断留 follow-up。

## struct 值相等（`==` / `!=`）

blob 值 struct 的 `==` / `!=` 是**字段级值相等**，而非句柄身份。若不脱糖，两操作数持
`Value::StructRef{idx, frame_id}` 句柄，VM 的 `Eq` 比 arena 下标 → 字段完全相同的两个 struct 恒判不等。

**脱糖（纯前端、无新指令、无格式 bump）**：`OperatorEmitter._emitBinary` 检测 `==`/`!=` 两操作数均
`IsBlobStruct` 时，分流到 `_emitStructEquality`——操作数**各求值一次**（`a`/`c` 为 blob 句柄，避免
`f()==g()` 重复求值），`_emitLeafEqChecks` 递归展平叶子（镜像 `_copyRegion`：嵌套 struct 字段递归累积
offset），每个真叶子发射两条现有 `StructFieldGetPrim` + 一条现有 `Eq` + `BrCond` 短路——任一叶子不等
即跳共享 `seq_ne` 失败块。结果 `result` 寄存器在「全等」与「fail」两分支各写 `ConstBool`，end 块读汇合
（镜像三目 `_emitConditional`）。`!=` 只是翻转两分支的 `ConstBool`（全等→false / fail→true）。

**叶子比较语义完全复用现有 `Eq`**——基元→值相等（**float NaN → false**，符合 `==` 运算符语义）；
`string` 叶子→**内容相等**（`Arc<str>` deref 比较）；`object`/`array` 叶子→**引用相等**（符合 z42 对象
`==` 默认 + C# `ValueType.Equals` 对引用字段的行为），不递归深比较堆对象。

```
p1 == p2   ⟹   逐叶子: la=field_get(p1,off,tag); lc=field_get(p2,off,tag); cmp=eq(la,lc)
                        br.cond cmp → 下一叶子块 / seq_ne(失败)
               全叶子相等 → result=const true;  seq_ne → result=const false
```

> 仅拦截 `==`/`!=` 且两侧均 blob struct；`<`/`<=`/`>`/`>=` 对 struct 无序（类型检查器不允许），非 blob
> 操作数（基元/引用类型/单叶子 wrapper）走原 `_emitCompare` 不变。**衔接**：`_emitLeafEqChecks` 确立的
> 逐叶子值相等，就是未来 struct 合成 `Equals`（C# `ValueType.Equals`）/ boxed struct 相等要复用的语义
> （struct→object 装箱见下节）。

## struct→object 装箱 + 身份

装箱把帧作用域的 struct blob 拷到堆上，可赋给 `object`、`Std.ValueType` 和已实现的接口。
`TypeDesc::nominal_base_name` 从 TYPE 的 struct / enum 形状位投影直接基类。反射 `BaseType` 和
解释器、JIT 共享的类型测试走同一条基链。字段和 vtable 的继承合并使用 TYPE 的物理基类字段。
`float` 装箱到 `ValueType` 时携带 `Std.Single` 描述符，保留与 `double` 区分所需的类型身份。

**为什么必须装箱**：`object o = someStruct` 类型合法（`TypeFactsTc._isAssignable` 的「任何类型可赋给 object」
规则），但若无装箱就**裸拷帧作用域 `Value::StructRef` 句柄进 object 槽**——创建帧一退出（arena LIFO
truncate）即 use-after-free。

**堆表示**：`Value::BoxedStruct` 载荷是 `ObjRef`（共享堆句柄，struct blob 就是对象的字段区；
引用叶子是 blob 里的 8 B 引用字，GC 扫描）→ 对齐 C# 引用身份，与普通对象同为变长区的对象块，
见下「装箱引用身份」节。对象容器持有具体 struct 的类型描述符。

**装箱**（`__box_struct` builtin，复用 `Builtin` opcode → 无格式 bump，同 `__box_prim`）：`TypeChecker.BoxIfNeeded`
对 blob 值 struct 擦除到 `object`/接口插 `BoundBox`；`TypeOpEmitter._emitBox` 发 `__box_struct(structHandle)`；
VM 用 arena 槽位记住的类型描述符（`StructAlloc` 时解析的那份）分配堆 `BoxedStruct`，普通布局把槽位的
`bytes`、`refs` 在 arena 锁下直接写进新盒子（不分配；联合体区域或引用叶子装不进引用字时先快照）——值快照，脱离帧。

**拆箱**（`(P)o`）：C 风格强转 `(T)x` 绑 `BoundConvert`；`_emitConvert` 见「目标 blob struct ∧ 源非
struct（object/boxed）」→ 发 `AsCast`（复用现有 opcode）。VM `as_cast` 对 `BoxedStruct` 精确类型匹配 →
`unbox_struct`：布局取自盒子自己的描述符，在**当前帧** arena 分配槽位并把 bytes/refs 直接读进去 →
返回值 struct `StructRef`（独立副本）；联合体布局或没有 struct 布局的盒子（装箱基元）走快照与按名解析。

**身份**：`is_instance` / `as_cast` / `builtin_obj_get_type`（interp + JIT helper 对称）加 `BoxedStruct`
分支——`is P`/`is object` true、`GetType()` → 精确 struct `Type`（type_name 驱动）、`as P` 拆箱 /
`as object`·base·接口 保持 boxed / 不匹配 Null。`o.GetType()` 经 VCall 的 `BoxedStruct` 分支特判到
`builtin_obj_get_type`（保留精确类型，不拆箱 this）。

> **JIT**（见下「JIT 值路径」节）：`jit_as_cast_checked` 对 boxed struct 精确匹配**拆箱**到当前帧
> arena `StructRef`（`frame_id` 惰性分配）；`as object`·base·接口保持 boxed。`jit_is_instance`/
> `jit_vcall`(GetType) 的 `BoxedStruct` 身份分支（无 alloc）与 interp 对称。

## struct 合成对象协议方法

落地 `z42.core/Object.z42` 契约「compiler synthesises value-semantic Equals/GetHashCode/ToString」——boxed
struct 的完整对象协议。unboxed struct 仍无 vtable（这些方法经装箱后的对象协议 / 名字派发，非 vtable）。

- **`Equals(object)`**：**编译器合成** IR 函数 `{FQ}.Equals$1`（`IrGen` 类成员循环末尾注入，与合成 ctor
  同位；用户显式声明则不合成；`build_func_index` 按名注册）。body（`FunctionEmitter.EmitSynthStructEquals`
  → `ExprEmitter.EmitSynthEqualsResult`）= `(other is P) ? leafEq((P)this,(P)other) : false`——**this/other
  均按 boxed 处理、内部 `AsCast` 拆箱到 callee 帧 arena StructRef**（避开 JIT 帧无 frame_id），再复用
  `_emitStructEquality` 逐叶子比较（NaN 精确、嵌套递归、string 内容 / object 引用）。
- **`GetHashCode()`** 通过 `Std.ValueType` 的原生方法 `__struct_hash_code` 对 struct 的字节计算
  FNV-1a，并混入引用叶子哈希（string 内容；object/array 叶子走地址身份哈希 `identity_hash`（GC 不移动
  对象 ⇒ 稳定；add-value-hash-ref-leaves——此前贡献常量 0，引用叶子互异的 struct 全落同一桶）；null/委托
  叶子保持常量贡献，Equals 按身份比较的语义下 collisions 合法）。接口投影保留派发槽信息；
  默认值比较和引用叶子哈希使用投影的底层接收者，同一对象经不同接口视图进入 struct 仍有相同哈希。
  装箱载荷不超过 64 字节且没有引用叶子时，通过原子读取复制到栈缓冲，再规范化浮点负零并计算哈希。
  `& 0x7fffffff` 保证结果非负。每种布局按需缓存按偏移排序的浮点叶子范围。帧内 struct 直接借用
  字段数据计算哈希，遇到负零时把符号字节按零混入。装箱和数组元素在快照中归一负零。
  反射和浮点范围收集逐层校验字段表。每个字段的偏移加宽度必须落在直接所属结构体内，
  内嵌结构体的大小须与字段宽度一致。越界时报错，避免将相邻字段的字节缓存为浮点范围。
  三种表示按相同顺序混入原始字节和引用叶子，使默认相等的值得到相同哈希。
- **`ToString()`**：VM boxed-vcall 臂直接返回**短类型名**（C# `ValueType.ToString` 默认；字段 dump 留后续）。
- **`GetType()`**：`builtin_obj_get_type`（PR2a）。

### 静态类型位点的零装箱快路（add-struct-value-eq-fastpath）

上面这套装箱协议只服务**动态位点**（receiver 静态类型是 `object`/接口，如字典探测的
`_keys[i].Equals(key)`）。receiver 静态类型就是 struct 本身时，编译器**不再装箱走 vcall**
（`CallEmitter` 在 `_isBoxedObjectMethod` 拦截内先走快路，语义与合成 `Equals$1` / FNV 哈希逐位相同）：

- **`a == b` / `a != b`**（两操作数均 blob struct 且布局**无浮点叶子**，递归含嵌套——
  `EmitContext.LayoutHasFloatLeaf`）：单条 `__struct_eq(a, b)` builtin——运行期同名判定 +
  基元字节 + 引用叶子 `Value` 相等（与 `Value::eq` 装箱臂同式）。`!=` 追加 `Not`。非浮点叶
  按位相等 ⇔ `Eq`，故该等价只对 float-free 布局成立；浮点叶（±0.0/NaN 语义）保持逐叶 IR。 两个操作数都在帧
  arena 时，一次加锁即可借用两份字段数据直接比较，两个句柄均校验创建帧 id。
- **`a.Equals(x)`**（未自声明 `Equals`）：x 静态同型（binder 已包 `BoundBox`）→ 剥壳拿裸
  StructRef 直比（float-free → `__struct_eq`；含浮点 → 逐叶）；x 静态为其他值类型/null →
  保留实参和接收者的求值，再发射 `ConstBool(false)`；x 为 object/接口/型参 → `__struct_eq`（builtin 内
  运行期同名判定，非 struct 侧答 false；含浮点布局内联 `is`+`AsCast`+逐叶）。
- **`a.GetHashCode()`**（未自声明）：`__struct_hash_code` 直呼——builtin 已扩为收**任意表示**
  （`StructRef` / `StructRefHeap` / `BoxedStruct`），由 `struct_value_hash` 按表示读取字段，
  再使用 `boxed_hash` 中共用的 FNV-1a 字节与引用叶子混合逻辑。
  直接对 `arr[i]` 调用默认哈希时，编译器把 `ArrayGet` 的 `StructRefHeap` 直接交给 builtin，
  省掉逐字段复制到帧的 IR。`ArrayGet` 检查边界，索引只求值一次。普通元素读和用户覆写仍按值复制。

`__struct_eq` 由编译器直接发射。`__struct_hash_code` 同时服务具体类型调用和 `Std.ValueType.GetHashCode()`。

### 值类型自动满足 IEquatable + 装箱 vcall Equals 快路（add-value-auto-iequatable）

对齐 C#「所有值类型隐式实现 `IEquatable<T>`」：`where T : IEquatable` 的判定里任何值类型
（blob struct / 基元 / enum）自动满足（编译期 `ConstraintChecker._satisfiesInterface` 与运行期
reflection `generics.rs::constraint_satisfied_by` 同款臂，两边不分歧）——裸 struct 零样板即可作
`Dictionary`/`HashSet` 键。这条只动**约束满足**；`is`/`as`/接口转换语义不变。

字典探测（`_keys[i].Equals(key)`，receiver 静态 object）走装箱 vcall 协议，其 `Equals` 臂的快路：
**float-free 布局**的合成体改用保留名 `Equals$1$synth`（用户方法名经 `Name$arity` 单段 mangle
不可能产生双 `$` 段——名字即「合成体且可按位比较」的判据）；vcall 装箱臂单点探测该名，命中 →
`VCallTarget::StructValueEq` → invoke 侧（interp `exec_vcall` + JIT `jit_vcall` 对称臂）用
`struct_leaf::struct_value_eq`（与 `__struct_eq` builtin 同一实现）原生比较——不 unbox、不进 IR。
含浮点布局的合成体仍名 `Equals$1`（按位比较与浮点 Eq 语义不等价），用户 `Equals` 照常解析到用户
方法——两者行为与本变更前逐位相同。`GetHashCode` 装箱臂本就原生（FNV），不受影响。

**VM 派发**（`exec_vcall.rs` + `jit/helpers/vcall.rs` BoxedStruct 臂，interp+JIT 对称）：`GetType`/`GetHashCode`/
`ToString`（arity 0）→ native 特判；否则 prepend `{type_name}.{method}$arity` 候选命中合成/用户方法（this=boxed
值，合成 body 内拆箱），fallback `Std.Object.{method}`。

泛型 struct 共享实例方法中的类级型参由接收者绑定。帧内 struct 和 struct 数组元素视图从类型名
读取闭合实参，装箱值从类型描述符读取。`typeof(T)`、`default(T)` 和 `is T` 共用这条解析路径。
装箱泛型 struct 先查实例的成员，再查定义上的共享成员，最后回落到 `ValueType`。

### 泛型（实例化）值 struct 的值相等边界

合成 `Equals(object)` 的 body 首指令是 `other is P`（`is_instance`）——**只有 `other` 是 `BoxedStruct` 时**
runtime 才认（`is_instance` 无裸 `StructRef` 臂）。因此调用点**必须把 struct 实参装箱到 `object`**，否则
类型测试失败 → 直接走 else 返 `false`（值明明相等）。泛型 record struct（`GRec<int,int>` / `ValueTuple2<int,int>`）
要避开两个独立缺口：

1. **实参装箱须覆盖 `Z42InstantiatedType`**（`TypeChecker.BoxIfNeeded`）：**泛型实例化** struct 的静态类型是
   `Z42InstantiatedType`，若装箱判据只认 `Z42ClassType` → 漏装箱 → 实参裸 `StructRef` 传入 `Equals(object)`。
   做法：unwrap `Z42InstantiatedType.Def` 再判 `IsStruct`，装箱名用 `.Def.Name()`（擦除基名，与合成 `{FQ}.Equals$1`
   注册名 + runtime `type_desc` 一致）。**本地**用户泛型 record struct 由此成立。

2. **跨包同签名歧义**（`OverloadBinder._collectOverloads`）：**imported** record struct（如 stdlib `ValueTuple2`）
   的合成 `Equals$1(object)`（RegKey `Equals$1`）跨包可见，与继承的 `Object.Equals(object)`（RegKey `Equals`）
   **签名相同**。若**按 RegKey** 去重则二者并存 → 同签名两候选 → 重载决议歧义（伴随伪 E0425）→ 解析失败
   → `.Equals` 松绑 `Unknown` **不经 `BoxArgs` 装箱** → 运行期同 ① 症状。故 `_collectOverloads` **按有效签名**
   （简单名 + 形参规范类型，`_overloadSigKey`）跨基链去重——派生类型自己声明/合成的方法**隐藏**基类同签名方法
   （C# method hiding，基链自派生向基遍历、首见者胜）。合成 `Equals$1` 隐藏 `Object.Equals` → 唯一候选 → 正常
   装箱决议。type-based 重载（形参类型不同 → 签名各异）与 `override`（同 RegKey 同签名）行为不变。

   > **本地泛型 struct 不踩 ②**：本地 struct 的合成 `Equals$1` 在类型检查**之后**注入 `IrGen`，类型检查期不可见
   > → `_collectOverloads` 只见继承的 `Object.Equals` → 单候选、无歧义。歧义只在合成方法已随 zpkg 导出、对
   > consumer 可见的**跨包**场景出现。

### 编译器派发：值类型 receiver 的 Object 方法

上面是**运行期**协议；**编译器**须把值类型实例的 Object 方法调用路由到它——若 `a.GetType()`/`a.ToString()`
一律发**静态 `Call {Struct}.{method}`**（blob-struct 分支），Object 方法在 struct 上无函数体 → 运行期
`undefined function`；`E.Red.GetType()` 因 enum 值是裸 i64 → `primitive_class_name(I64)` 会得到错误的 `Std.Int32`。
故 `CallEmitter._emitCall` 的 instance 分支按方法分两路（覆盖 struct + enum，含空/单字段 struct 与 scalar
之外的值类型）：

- **`GetType()`（0 参）→ 折叠 `typeof(静态类型)`**（`_emitValueTypeGetType`）。值类型 **sealed**（无多态）→
  编译期静态类型 == 运行期类型，GetType 结果编译期已知；发 `TypeofInstr(FQN)`（复用 typeof codegen，真句柄），
  **无装箱开销**。判据 `_isStructOrEnumStatic`：`Z42ClassType.IsStruct && !IsScalarValue`（用户 struct；scalar
  基元的 `IsStruct` 亦 true，但 `5.GetType()` 已由运行期正确处理，故排除以免自举字节漂移）或名在 `EnumTypes`
  表（enum 变量 receiver，其 `Z42ClassType.IsStruct=false`）。**enum 成员引用 `E.Red`** 的载体仍是
  `BoundLitInt`（codegen 照发整数字面量），绑定时打的 `EnumTypeName` **origin 标记**让 `CallEmitter`
  折叠回 `typeof(E)`。
  > `E.Red` 的静态类型是 `E`（不是 `long`）；`E.Red == 0` 与「传 int 参」都不成立（双向都要显式 cast）。
  > **载体是 `BoundLitInt`、运行期表示是 i64**，但**身份**是 `E`：擦除到 `object` 时装箱成挂 enum 自己
  > `TypeDesc` 的盒，`GetType()` 因此与这里的编译期折叠答案一致。
  > enum 的完整语义 SoT 见 [`language/enums.md`](https://z42-lang.github.io/z42/reference/language/enums.html)。
- **`ToString`/`Equals`/`GetHashCode`（struct 未自声明时）→ `__box_struct(recv)` 装箱 + VCall**
  （`_emitBoxedStructObjectCall`），命中上面的 runtime 装箱-struct 协议。**自声明**（record 合成 / 用户覆写，
  `EmitContext.ChainHasMethod` 命中）仍走各自静态 `Call`——保 record 的 `ToString`（`R { A = 1, B = 2 }`）/
  值 `Equals` 与用户 `ToString` 不被装箱短名拦截。

> **struct 导出方法表仍不注入 Object 四方法**（`ClassExtractor`）——保 zbc TYPE 段元数据 /
> 自举字节不变。这只决定 `typeof(struct).GetMethods()` **是否列出** Object 四方法（反射枚举完备性维度，收益边际、
> blast-radius 大，留后续），**不影响调用**——调用由上面的 `CallEmitter` 路由解决。（C# struct 经 `ValueType:Object`
> 有这些方法，并非 ExcludeFromImplicitObject。）

**定案**：`==`/`!=` on `object`-typed boxed struct = **值相等**（`Value::BoxedStruct` `PartialEq`：
type_name∧bytes∧refs），延续对 struct `==` 的值语义（`PartialEq` 先 `ptr_eq`（同盒短路，避免
双 borrow 死锁），否则经共享对象比 `struct_bytes`/`struct_refs`——值相等语义不变）；`.Equals()` = 合成叶子方法
（float `Eq` → NaN≠NaN 精确）。**边角**：float NaN
`==` 按位判等 vs `.Equals` 浮点== → 极少含 NaN 的 struct 二者微差（pre-1.0 标注，要完全一致须让 `==` 也走
vcall Equals，代价不值）。

**待办**：
- ToString 字段 dump；`IEquatable.Equals(P)` typed 重载；反射 GetMethods 报告合成方法（SIGS 元数据，
  可选、动 SIGS 有自举字节稳定性风险，留后续）。

## struct 泛型容器装箱

`Dictionary<P,V>` / `List<P>` / `HashSet<P>` 存 struct 键/值/元素——**泛型边界装箱**（非字节内联；密度内联见下节）。格式中立：复用 `__box_struct`（存）+ `AsCast`（取）+ `as_cast` 的 StructRef 恒等臂，容器 backing
（`TKey[]/T[]`，运行期擦除）与 ABI 不变。

**问题**：泛型路径把 struct 实参当**未装箱 `Z42GenericParamType`（K/T）** 传入——`BoxIfNeeded` 只对
`object`/接口目标装箱，type-param 不装箱 → 裸 `StructRef`（帧作用域 arena 句柄）流入容器：`Dictionary.Set`
的 `key.GetHashCode()` = 对 StructRef 的 VCall → 崩；`keys[slot]=key` 存进堆数组 → 帧退出 use-after-free。

**装箱（存入）**：`TypeChecker.BoxIfNeeded` 的 `erasesS` 谓词加 `|| (target is Z42GenericParamType)`——
覆盖所有走 `BoxArgs` 的方法实参（`List.Add`/`Dictionary.Set`/`Contains`…）。`d[key]=v` 的 indexer-set
（`AssignTyper._bindAssign` 手搭、**绕过 BoxArgs**）与 `d[key]` 读的 get_Item 索引实参（`ExprTyper._bindIndex`）单独按
`set_Item`/`get_Item` 的 `ParamTypes` 装箱。→ 容器存 `Value::BoxedStruct`（堆稳定），`GetHashCode`/`Equals`
走上面的 boxed-vcall 臂。

**拆箱（取出）**：取回到具体 struct 类型需拆回值 struct。`TypeChecker.StructUnboxTarget` 判「泛型返回
（方法、属性或索引器返回 T）代换后是否为 struct，包含 `Entry<int>` 这样的闭合泛型值类型。调用方用
`BoundConvert(→P)` 触发 `AsCast` 拆箱，或在成员已特化时按 `InstRetType` 预留 sret 槽。
`foreach (P p in list)` 在 `FunctionEmitter` 对元素发 `AsCast`。

**泛型默认值**：泛型方法的 `MethodDefault` 和泛型类的 `__class_default` 按激活中的实参解析 `default(T)`。
实参为有字节布局的 struct 时，运行时按具体类型分配全零 `BoxedStruct`，跳过静态和实例构造器。
调用方沿用泛型返回值的拆箱路径，得到当前帧中的独立副本。空 struct 使用与普通构造相同的对象表示，
保留具体泛型实参并跳过构造器。未赋值的静态字段也使用这一零值规则。枚举返回 `I64(0)`，引用类型返回 `Null`。

**结构体的受检转换**：泛型容器迭代和取值统一发出 `AsCast`。解释器和 JIT 先按当前调用的
实际类型实参判型。匹配时，`BoxedStruct` 拆箱，已有的 `StructRef` 保留原槽，
`StructRefHeap` 数组元素或内联字段视图复制到当前帧的独立槽，修改副本不影响容器。
类型不匹配时返回 `null`，不分配副本。过期的槽或视图句柄仍按内部错误处理。

泛型容器里是 boxed 堆对象，非内联字节；真**字节内联**进堆对象字段 / `struct[]` backing（密度 + FFI）+ 写屏障见下节。

## struct 内联进堆对象字段 + struct[] backing

泛型容器靠**装箱**（每元素一个堆 `BoxedStruct`，无密度）；而 struct 值也可**字节内联**进
**堆对象字段**（`class C { Point pt; }`）与 **`Point[]`**——真密度（基元字节精确打包，逼近 C# 布局）+
FFI 零 marshaling + 零 per-field 堆分配。这是 struct 值语义功能面的闭合项。

### 堆上的布局：与独立 blob 逐字节相同

堆上的值 struct —— 对象里内联的 struct 字段、装箱 struct（`BoxedStruct` 的整个 payload）、`struct[]` 的每个元素 ——
都按编译器的 struct 布局存：**基元叶子**按字节精确打包，**引用叶子**是编译器为它留的 8 B 槽里的
**自描述引用字**（`ref_word`：低 3 位种类、其余位是句柄，整字 0 = `null`；装不进 8 B 的值走种类 7 盒子）。
所以内联 struct 与独立 blob 逐字节同布局，偏移只有一套（[object-abi.md](object-abi.md)「字段存储布局」）。

帧 arena 是寄存器侧：`StructSlot` 的引用叶子是 `refs` 里的 16 B `Value`（arena 是 GC 根，无屏障）。
两种形态之间的转换只在 `object/value/struct_blob.rs`：`read`（读出时引用槽清零，arena 字节里从不带句柄位）、
`write`（基元字节段拷入，每个引用叶子经引用字写原语：SATB 记旧字、落下的引用交给调用方的写屏障）。

### 对象内联表示与访问（路线 α）

`TypeDescCold.composed_object_layout` 里，内联字段的引用叶子与直接引用字段一样列在 `ref_cells`（对象相对偏移）。
alloc 时整块零初始化（= struct 默认值，引用叶子 `null`）。

访问复用现有 `StructFieldGetPrim/SetPrim`（0xC0–0xC3，**无新 opcode**）——`base` 从「仅 arena StructRef」扩到
「也可为堆 `Value::Object`」：叶子的对象相对复合 offset `off_field + off_leaf` 由 `root_type`（类）+ 字段序号路径解出；
基元叶子按宽度原子读写，引用叶子经 `ScriptObject::struct_ref_leaf` / `set_struct_ref_leaf`（先校验该偏移确是引用单元）。

### GC：扫描 + 写屏障

内联 struct 的引用叶子在堆对象字节区内，**不是独立 GC 根**：
- **扫描**：`ScriptObject::visit_refs` 遍历 `ref_cells` 时一并解码这些引用字（装箱 struct 按其 struct 布局的 `ref_offsets`）；
- **写屏障**：写引用叶子返回 `FieldWrite`，调用方把落下的引用（或盒子）交给 `write_barrier_field`；
  被覆盖的旧字由引用字写原语交给 SATB。

### 格式 wire：内联字段表（zbc 1.32 / zpkg 0.37）

类描述符尾部加**合成内联布局块**（`CLASS_FLAG_HAS_INLINE_STRUCT` bit7=0x80 gated，紧随 struct 块）：
`size:u32 + ref_count:u16 + (byte_off:u32, kind:u8)×n`——同 struct 块 shape（reader 复用 `StructLayoutDesc`）。
writer 侧 `ClassDescBuilder` 用 `StructLayout.InlineLayoutOf`（`BuildFromSymbols` 为每个非-struct class 预计算，
**writer 与 codegen 同源取对象相对 offset → 一致**）。叶子访问指令携带 `root_type` + 字段序号路径，运行期解出 byte offset，不入块。

### codegen（对象字段）

`AccessEmitter._inlineObjectIndex` 与 `_ownerObjectIndex` 分别处理显式成员和类方法内的裸名。
`ObjectFieldIndexOf` 确认字段内联后返回它在对象**全部字段**中的序号。
`_structPath` 以对象句柄或 reg0 为根，叶子 `c.pt.x`/`pt.x` 复用嵌套链发 `StructFieldGetPrim/SetPrim`。整字段读
（`Point p = c.pt`）→ `StructAlloc` + `_copyRegion` 拷出（值副本）；整字段写（`c.pt = q`）→ `_copyRegion` 拷入。

### `struct[]`：STRUCT 数组

STRUCT 模式的数组（C# inline `struct[]`）：一个块里先是元素布局字（计数的 `Arc<StructTypeLayout>`），再是 `len` 个元素
blob 紧凑排列，每个元素就是独立 blob 的布局，引用叶子是元素内的引用字（数组块的形状见 [object-abi.md](object-abi.md)「数组元素」）。`arr[i]` 元素 offset 运行期定 → 需**堆 base 句柄**
`Value::StructRefHeap{idx, frame_id}`（指向 `VmContext.exec.transient_arena` 里的 `StructArrayElem{arr, index}`；arena `StructRef` 热路径不动；仅数组需句柄）。GC：
`ArrayObject::visit_refs` 逐元素解码引用叶子供扫描；元素引用叶子写触发 `write_barrier_array_elem`，
整元素写与批量写之后按 `elem_ref_slots` 对每个引用叶子发屏障。

- **创建**：`array_new` 和 `array_new_lit` 通过 `elem_mode` 为有布局的普通值 struct 创建 STRUCT 数组。
  字面量经 `pack_struct_elem` 把 `StructRef` 或 `BoxedStruct` 的字节和引用叶子拷进元素槽。
  空 struct 每个槽保留一个填充字节，以便从块长度恢复元素个数。空槽没有字段或引用叶子。
  - **泛型值 struct 数组的类型查找按擦除裸名**：`array_new` 携带的元素类型名
    是**非擦除全名**（`Kv<string, int>`，供 `arr.GetType().GetElementType()` 反射），但泛型是**类型擦除**——
    一个泛型定义只注册**裸名** `Kv` 的单一 `TypeDesc`。故 `elem_mode` 查类型前须 `element_type.split('<')`
    剥泛型实参、用裸名 `try_lookup_type`，否则用全名查会 miss → 数组退化成**引用背衬**（元素 `Null`）→
    `StructFieldSetPrim` 崩 `expected StructRef, got Null`（`KeyValuePair<K,V>[]` = `Dictionary.Entries()` 的返回，
    正是此路径）。全名仍进数组的描述符以保元素反射。该处理覆盖 interp/jit/数组字面量三条创建路径。
- **取值**：`array_get` 对非空布局的 STRUCT 数组产 `StructRefHeap` 元素句柄。空 struct 的元素按类型物化一个独立的零值，
  索引读取和反射读取均跳过构造器；向该类型的槽写入同型值时无需复制字段。
- **清零**：含内嵌 union 的结构体在整个区间复用基元间隙，固定引用槽通过 SATB 记录旧值。
  每个 union 在自己的分片锁内记录旧分支的活动引用，并将标签和载荷清零。
  泛型默认值以擦除后的空值写回结构体数组时，复用 `Array.Clear` 的结构体清零路径。
- **codegen（AccessEmitter）**：`_emitArrayElemHandle`（ArrayGet 直发句柄不拷贝）；`_emitIndex` 对 struct[] 出
  `StructAlloc`+`_copyRegion` 拷出（standalone `arr[i]` 值副本）。`_structPath` 对 BoundIndex struct[] 根取句柄
  （`arr[i].x` 原地叶子读写复用嵌套链发 `StructFieldGetPrim/SetPrim`）；`arr[i] = p` 走句柄+`_copyRegion` 拷入。**无新 opcode、格式中立。**

### 覆盖范围

- **直接构造结构体返回值**：普通函数在异常处理区域外直接返回同布局的 `new P(...)` 时，可在调用方已清零的返回槽中执行构造器。直接返回同布局的普通函数或静态方法调用结果时，也可将该槽继续传给被调函数。返回已有变量仍须复制，详见 [IR 降低](../compiler/ir-lowering.md#结构体的直接返回)。
- **lambda 与间接调用返回 struct**：调用方为已知 blob 返回类型分配返回槽，并作为末尾隐藏实参传入。
  lifted lambda 的表达式体和块内 return 均将值复制进该槽，使用与普通函数相同的 SRET 标志。
  返回值存储由调用方帧拥有，回调退出不会使结果悬垂；方法组复用其原有函数返回协议。
- **擦除的委托消费方**：泛型体只知道返回型参时，间接调用按目标的 SRET 标记与逻辑参数数
  在调用方 arena 补返回槽，正常返回后装箱交给擦除消费者；已显式传槽的调用不重复适配。
  结构体参数使用独立值副本；按 `object` 声明的参数保留装箱引用身份。两个后端共用此适配，
  lambda 的结构体参数和返回类型携带精确布局名。委托参数副本及同步等待回写时的解箱副本在本次调用结束时回收。
  直接返回临时副本时先装箱，回写前先校验目标槽，避免失效的目标与新分配的副本重合。
- **擦除布局的泛型构造器**：已知 struct 实参传入裸型参位时先装箱，避免泛型槽保留创建帧的
  struct 句柄；采用特化内联布局的构造器继续接收原有 struct 实参，保持两种布局的协议一致。
- **空 struct 字段**保留零字节内联布局。普通字段、`ref` 与反射读取按字段类型物化零值，跳过构造器。
  特化泛型类根据代换后的字段类型读取，栈对象在释放 arena 锁后分配零值。普通字段读取沿用同一次单元种类分派。
- **对象内联 struct 字段**（`class C { Point pt; }`）：默认零初始化 / `c.pt.x` 叶子读写 / 整字段拷入拷出值语义
  独立 / 方法内裸字段 / string 引用叶子内联 / 多对象独立——golden `struct_heap_inline.z42` 端到端验证。
- **`struct[]` 值类型数组**（`Point[]`）：默认零初始化 / `arr[i].x` 叶子读写 / 整元素拷出拷入值语义独立 /
  元素独立 / `new Point[]{}` 字面量 / string 引用叶子内联——golden `struct_array.z42` 端到端验证。格式中立。
- **class 实例方法返回 struct**（`Point GetPt(){ return pt; }`）：`_emitCall` instance 分支返回 blob struct 时
  三派发路径（devirt 直 Call / DepIndex Call / VCall fallback）均追加返回 blob 句柄作**末尾隐藏 sret 实参** + void
  dst；object VCall 按 vtable slot(方法名) 派发 arity 不入解析键 → 不破派发。golden `struct_heap_inline.z42`（GetPt）验，格式中立。
- **foreach over struct[]**（`foreach(P p in arr)`）：foreach 数组路径对值 struct 循环变量发的 AsCast，runtime
  `as_cast` 加 `StructRefHeap` 臂 → `copy_array_elem_out` 把元素拷出到当前帧 arena StructRef（值副本，循环变量非
  别名进数组）。runtime-only、格式中立，golden `struct_array.z42` foreach 段验（含 `foreach{e.x=999}` 不动数组）。
- **反射和委托的结构体返回**：调用方只提供逻辑实参时，运行时按调用模块的声明解析返回布局，分配临时返回槽。同步返回时先装箱再回收槽。挂起时由续体保存活动值，恢复时完成装箱。显式传入的调用方返回槽仍归调用方所有。反射读写装箱字段时，布局解析也包含入口模块声明。
- **装箱引用身份 + struct 字段反射**：`BoxedStruct` 改共享 `ScriptObject`
  + `FieldInfo.GetValue/SetValue` 反射装箱 struct 字段（见下「装箱引用身份 + struct 字段反射」节）。
- **对象内联 struct 字段反射**：反射 `GetValue/SetValue` 读写
  `class C { Point pt; }` 的内联 struct 字段（复刻类级内联布局，见下同名节）。
- **`Std.Array` 的无类型 / 批量原生**（`exec/ops/object/array_bulk.rs`）：`get_boxed` / `set_boxed` 没有堆、对
  STRUCT 数组只有断言，所以这几个原生按两侧的模式选路——同一 struct 的两个数组之间 `CopyRange` 逐元素拷 blob
  （引用叶子经引用字写原语，同数组按 memmove 方向）；struct[] → 引用数组逐元素 `box_struct_blob`；引用数组 → struct[] 先整段校验是该
  struct 的装箱再逐元素拷入；`GetValue` 装箱元素快照；`SetValue` 只收该 struct 的装箱；`CreateInstance` 走
  `elem_mode`。类型不符照 C#：数组类型不兼容 `ArrayTypeMismatchException`、元素转不过去
  `InvalidCastException`，目的数组不动。写入后对区间里每个引用叶子发 `write_barrier_array_elem`
  （`barrier_after_range_store`）。golden `types/struct_array_natives.z42`。

## 基元装箱统一到 `BoxedStruct`

**为什么统一**：struct 装箱与基元装箱若是两套不对称模型（struct = `Value::BoxedStruct(ObjRef)`，
GC 管理 + 引用身份；基元 = 轻量 `Box`、无引用身份、非 GC 管理），则 `is`/`as`/`GetType`/`value_to_str`/GC visit/equality/
反射/vcall 等 ~20 处 helper 要双写；且 `object o=5; object p=5; ReferenceEquals(o,p)` 在 C# 是 `false`（两个不同盒），
无引用身份就是语义偏差。

**唯一装箱模型**：`__box_prim`（`corelib/core/convert.rs`）产堆 `ScriptObject` + `Value::BoxedStruct`，
与 struct 装箱同一路径 → 每次装箱 alloc 新盒（C# 引用身份），复用对象块的全套 GC。无 `Value::Boxed`
变体（判别号 13 留空，`#[repr(C,u8)]` 显式判别 14-18，JIT 原始布局不受影响）。

**标量存储（与 struct 装箱完全同构，零格式 bump）**：`__box_prim` 只装**整数**（bool/char/double/
string 各留自己的 `Value` variant，不经此路）。整数标量的 **LE 字节存进盒的 `struct_bytes`**
（宽度按 wrapper 名查 `well_known_names::int_wrapper_scalar_spec` → `Std.Int32`→4 / `Std.Byte`→1 /
`Std.Int64`→8…），`slots`/`struct_refs` 空。**关键**：基元 wrapper（`Std.Int32` 等）是 phantom struct
（零字段 / layout size 0），故装箱走**专用 alloc** `Heap::alloc_boxed_prim`（调用方按标量宽度定 `struct_bytes`
尺寸），**不**走 `type_desc.inline_regions()`（那会给零字段 wrapper 空 `struct_bytes`）→ wrapper 的 emitted
struct_layout / zbc TYPE section 完全不动，**无格式 bump**。

**拆箱**：`ScriptObject::boxed_prim_i64()`（`object/storage.rs`）按 `type_desc.name` 的
`(width, signed)` 从 `struct_bytes` 前 `width` 字节还原 i64——signed narrow 符号扩展、unsigned 零扩展；
非整数盒（多字段 struct 装箱 / 名不在整数 wrapper 表）返 `None`。**这个 `Some`/`None` 是「基元盒 vs struct 盒」
的分流判据**：所有原 `Value::Boxed` 消费点收敛成单一 `BoxedStruct` 臂，需要区分时用 `boxed_prim_i64()`：

| 消费点 | 基元盒（`boxed_prim_i64()==Some(n)`） | struct 盒（`None`） |
|--------|-------------------------------------|---------------------|
| `is`/`as`（`exec_object` + `jit/helpers/object`） | 精确 wrapper 命中 → 拆回裸标量 `I64(n)` | 精确 struct 命中 → 拷 blob 回 arena `StructRef` |
| `(T)o` 数值转换（`convert_value`） | 拆回 `I64(n)` 再 convert | 不拦截（struct 不走数值转换） |
| VCall（`exec_vcall` + `jit/helpers/vcall`） | `this = I64(n)` 交基元 struct 方法体 | `this = 盒` 交合成对象协议方法 |
| `value_to_str` | 标量字符串（`WriteLine(object)` 打印 `5` 非 `Std.Int32{...}`） | `类型名{...}` 占位 |
| `GetType` | `type_desc.name` = 精确 wrapper（`Int64` 不丢宽度） | `type_desc.name` = struct 类型 |
| equality（`Value::eq`） | 装箱整数 vs 裸整数透明拆箱比较；盒 vs 盒按 `struct_bytes` | 盒 vs 盒按类型名 + `struct_bytes` + `struct_refs` |

**格式中立**：`__box_prim` 发射点 / 装箱路由不依赖盒的运行期表示 → zbc/zpkg 格式不变。golden `types/boxed_primitive_is_as.z42`（Int64/Byte/Int32 跨宽度
is/as/GetType）+ `types/box_unbox.z42`（`(int)o` 拆箱 + `WriteLine` 装箱打印）验端到端。

### 为什么装箱必须带精确类型标记

`Value` 的内联 payload 只有 8 字节，塞不下「宽度 tag + i64」；而强类型的 `is` / `as` / `GetType`
要求装箱值**保留精确的基元类型**——`object x = 5; x is long` 必须为 **false**，`object l = 9L;
l is long` 必须为 **true**。裸 `Value::I64` 两者无从区分（未过 object 边界的裸整数走
`prim_isa` 松匹配，那是另一条路）。所以装箱一定要落到一个带 `type_desc` 的堆对象上，而不是
「codegen no-op / 直接把裸值塞进 object 槽」。

代价被限制在装箱点：算术与方法体永远拿拆箱后的标量，热路径零影响。收益是基元 wrapper 本身就是
真 struct（`struct Int32 : IComparable<int>`），带 type_desc 的盒经对象路径**免费获得**
is-a / `GetType` / vcall。

### 编译期：谁装箱、在哪装箱

装箱由 `TypeChecker.BoxIfNeeded(value, target)`（`TypeChecker.z42`）在每个协变点判定，命中则
包 `BoundBox`，codegen 由 `TypeOpEmitter._emitBox` 降成
`const.str "Std.Int64"; builtin __box_prim %dst,%val,%cls`（`_emitBoxPrim`）。
**复用既有 Builtin opcode，不新增 IR 指令 ⇒ 不 bump 格式。** 拆箱复用 `AsCast`：`BoxedStruct` →
基元时 is-a 校验后返还标量。

**哪些源类型真的装箱**（`BoxIfNeeded` 的分支序即判据）：

| 源静态类型 | 目标是 `object` / 接口时 | 说明 |
|---|---|---|
| **整数族**（`int`/`long`/`byte`/`short`/`uint`/… ）| ✅ `__box_prim`，`class` = 精确 wrapper | 标量 LE 字节进盒的 `struct_bytes` |
| **`enum`** | ✅ `__box_prim`，`class` = **enum 自身**（非 `Std.Int32`）| enum 装箱带自己的 `TypeDesc` |
| `bool` / `char` / `float` / `double` | ❌ 不装箱 | 各有自己的 `Value` 变体，自带身份 |
| `string` | ❌ 不装箱 | 引用类型 |
| **值 struct**（含泛型实例化 struct）| ✅ `__box_struct`，目标还包括**泛型形参** | 非 blob（零字段 / 自引用空布局 / scalar wrapper）struct 的 `BoundBox` 在 codegen 退化为透传 |
| class / record / 数组 / 接口 | ❌ 恒等上转 | 本就是带 TypeDesc 的堆句柄 |

> ⚠️ 「基元装箱」在 z42 里**只覆盖整数与 enum**。非整数标量不进盒这件事决定了：
> `((object)1.5).GetType()` 答 `Double` 不是靠盒，而是靠 `exec/ops/vcall.rs` 阶梯第 3 级的
> `primitive_class_name`（见[对象协议派发](object-protocol-dispatch.md)）；
> 而 `ReferenceEquals` 式的盒身份只对整数 / enum / struct 成立。

**插入点**（协变点逐处插，缺一处就是一次静默丢类型）：

| 插入点 | 位置 |
|---|---|
| var-decl（`object o = 5L;`）| `StmtBinder.z42` |
| **再赋值**（`o = 5L;`，非声明）| `AssignTyper.z42` |
| return（返回类型 object/接口）| `StmtBinder.z42` |
| 数组字面量 `object[]` 的元素 | `ExprTyper._bindArrayInit`、集合字面量 `CollectionTyper.z42` |
| call-arg（形参 object/接口）| `TypeChecker.BoxArgs`，由 `OverloadBinder._withDefaults` 单点汇聚 |
| `params object[]` 尾包元素 | `OverloadBinder._withParamsExpansion`逐元素按**元素类型**装箱 |
| 索引器 set（`d[k] = v`）| `AssignTyper.z42` —— 手搭 `BoundCall`，**绕过 `BoxArgs`**，就地补装 |
| 泛型方法实参 | `ExprTyper.z42` —— 同上，手搭调用绕过 `BoxArgs`，逐位补装 |
| record 合成 `GetHashCode` 的字段 | `Lowering/RecordSynth.z42` 直接发 `__box_prim` |

> 最后三行是同一个教训：**任何手搭 `BoundCall` 而不经 `_withDefaults` 的路径都会漏装箱**；
> 普通再赋值也需要自己的装箱点（`AssignTyper.z42`）。漏装箱的症状是安静的：裸标量流进
> `object` 槽，`is` / `GetType` 答错，或者裸 `StructRef` 句柄逃出创建帧后 use-after-free。

**拆箱消歧**：`(int)x` 有两义——① `x` 是 object / 接口 → 拆箱（`AsCast`）；② `x` 是数值 → 数值窄化
（`Convert`）。按 `x.Type()` 分派，绝大多数既有 cast 属 ②，不受影响。分类器口径见
reference 的[类型转换](https://z42-lang.github.io/z42/reference/language/conversions.html)。

**call-arg 与基元 native 的交互**：call-arg 装箱会把整数实参装成 object（`Assert.Equal(object,object)`
这类），而基元 struct 的 native 方法按裸 long 读参 —— `arg_i64`（`corelib/core/convert.rs` 取参助手）
**透明拆箱**基元盒，一处修覆盖全部整数 native。

## JIT 值路径

JIT 遇 struct 值指令（`StructAlloc`/`StructCopy`/`StructFieldGetPrim`/`StructFieldSetPrim`）若 `bail!`→**整函数回退 interp**，
用到 struct 的函数就拿不到任何 JIT 收益（连周边算术/循环/调用一起退回）。故用 **helper 桥接**接通 JIT 值路径。

### 机制：helper 桥接（非原生内联）

每条 struct 指令 emit 成对一个 Rust helper 的 `call`（`jit_struct_alloc`/`_copy`/`_field_get_prim`/
`_field_set_prim`，`jit/helpers/struct_ops.rs`），helper 操作与 interp **同一个** per-context
`struct_arena`。**关键复用**：helper 只是薄封装读写 `JitFrame.regs`，真正的 arena 操作 + 字节编解码 +
base 三态分派（arena `StructRef` / 堆 `Object` 内联字段 / `StructRefHeap` 数组元素）全部调 interp
`exec_struct` 抽出的 frame 无关 `*_val` 核心（`struct_alloc_val`/`struct_copy_val`/`struct_field_get_val`/
`struct_field_set_val`）——interp 与 JIT **逐字节等价**，无逻辑分裂。

收益：**struct 指令本身 ≈interp 速度**（一次 native→Rust call + arena 锁），但**周边算术/控制流/调用为
native**——含 struct 的函数不再整体退回 interp。这是该方案的主要价值。**原生内联字节访问**（FieldGet/Set
直接 emit cranelift load/store 到 arena 字节，跳过 helper call）边际提速有限却引入裸指针 × 移动 GC ×
realloc 健全性风险，**待办**：待 benchmark 证明某热路径卡在 helper 边界再做。

### frame_id：惰性分配 + OSR 继承

`StructRef{idx, frame_id}` 的 `frame_id` 供共享 arena 的悬垂 guard（LIFO base 已由现有
`push_frame`/`pop_frame` stamp `struct_base` 管理）。`NativeFrame` 保存 `frame_id: u32`（默认 `0`），采用
**纯惰性**——只在**分配型** helper（`jit_struct_alloc` / `jit_as_cast_checked` 拆箱 / `copy_array_elem_out`）里，
若 `frame_id==0` 则从 `next_frame_id()`（与 interp 帧共用的 id 来源；interp 帧同样惰性取号）取真值。deref（`FieldGet`/
`Copy`）用的是句柄里**内嵌**的 frame_id（非当前帧），故只有 alloc 路径需要——一处惰性覆盖入口 + 所有嵌套
callee。**OSR 例外**：交接后仍是同一次函数调用，必须保留解释器帧的 `frame_id`，
否则切换前已分配的局部结构体句柄会被误判为悬垂引用。

### 补齐：struct[] 数组 + 装箱拆箱

- **`jit_array_new`/`jit_array_new_lit`** 对 value-struct 元素造 STRUCT 数组（复用
  `objops::array` 的 `elem_mode`/`pack_struct_elem`），**`jit_array_get`** 对非空布局的 STRUCT 数组产
  `StructRefHeap` 句柄（非 `get_boxed` BoxedStruct 快照）——接通 JIT 下 `new Point[]` + `arr[i].x` +
  `foreach(P p in arr)`（元素拷出走 `copy_array_elem_out`）。
- **`jit_as_cast_checked`** 对 `BoxedStruct` 精确匹配**拆箱**到当前帧 arena `StructRef`（`(Point)o`），镜像 interp
  `unbox_struct`；`as object`·base·接口保持 boxed。

### 验证

golden `struct_jit.z42`（本地值语义 / 传参 sret / 嵌套 / string 叶子 / struct[] index+foreach / 装箱拆箱）
在 `--mode jit` EXIT=0，且与 interp 模式输出一致；既有 `struct*.z42` golden 在 `--mode jit` 全过（真走 JIT struct 路径）。**格式中立。**

## 跨包 struct 值语义

包 B `import` 包 A 定义的 struct 后按值语义工作（构造/字段/方法/传参 copy-in/返回/嵌套/值独立），与本地
struct 一致。

### 机制：跨包分类 imported struct（单点，复用既有 `HasBase` 编码，无格式 bump）

**wire 层面什么都不缺**：zpkg TYPE 段已携带 struct 标志（`Flags` bit2）+ 字段名/类型 + 完整字节布局
（`StructSize` + 引用位图），消费方 `ZbcReader` 也已解码进 `IrClassDesc`。要做的只是**编译器内部把「这是
struct」传过跨包这一跳**——`ImportedSymbolLoader` 造 imported `Z42ClassType` 时若不设 `IsStruct`（默认
false）→ imported struct 会被当引用类型。

**做法（单行）**：`nct.IsStruct = !cl.HasBase`。生产方 `ExportedTypeExtractor` 与消费方重建
`TsigReconcile._rebuildClass` 均把 struct-ness 编码进 `ExportedClass.HasBase`（`hasBase = !isStruct`——
非-struct class 恒 `HasBase=true`、struct 恒 `false`），故 `!cl.HasBase` **精确等价** isStruct（读同一份已
编码的权威 struct-ness，非启发式）。

**为何不加显式 `IsStruct` 字段**（bootstrap 约束）：`ExportedClass` 在 z42.package（stdlib 库），
z42c.semantics 依赖它作跨包 API。给它加新 `IsStruct` 字段并在 z42c 源立即用 → 上一 nightly 种子的 z42.package 无
此字段 → `xtask test compiler bootstrap` 编当前 z42c 源报 `E0401: no field IsStruct`（stdlib API 面越界）。
复用既有 `HasBase` 零越界；若未来去 `HasBase` 重载，需两-nightly 迁移到显式 `IsStruct`。

分类正确后 `StructLayout.BuildFromSymbols` 从字段名/类型**重算**布局（`_compute` 确定性，与生产方持久化的
`StructSize`/引用位图**逐字节一致**）→ 发 `StructAlloc`/`StructFieldGetPrim/SetPrim`（正确字节 offset）。

**「逐字节一致」的第二个前提：字段类型拼写同口径**。
布局表以 `LayoutKey`（全名）为键，`_kindOf` 按它判「字段是不是 struct」；字段类型取**字段符号的已解析类型**
（`LayoutKey.Of(fsym.FieldType)`），本地与导入走同一出口，不读源拼写 `OwnFieldSpellings`（那份只供 TSIG 导出）。
解析失败才回落源拼写（短名在符号表里唯一时换成它的全名）。拼写一旦两侧不同口径，嵌套 struct 字段就会被判成
8B 引用叶子 → 消费方布局与生产方错位，读写静默错值。`Point{int,int}` 恰为 8B = 引用叶子
大小，偏移碰巧重合，所以 `struct_cross_pkg` 守不住这条；golden `cross-zpkg/struct_nested_layout_cross_pkg` 用 12B `Point3` + transitive
`Frame` 守住（阴性对照：撤掉处理后 `Error: struct ref leaf at byte offset 8 not in type layout`）。

### 不分类的后果

若 `ImportedSymbolLoader` 不设 `IsStruct` → imported struct 当**引用类型**（消费方不发 struct 指令、构造为
0 长 blob 的引用对象），而生产方 A 的构造函数按 struct 编译（发 `StructFieldSetPrim off=0`）→ 两包对「值
类型否」不一致 → 运行期 `struct field write out of blob bounds (off=0, w=4, len=0)`。golden
`cross-zpkg/struct_cross_pkg` 守住（interp+jit 输出一致）。

## 装箱引用身份 + struct 字段反射

两件相扣的事：**给装箱 struct 引用身份**（对齐 C#）+ **反射按字段名读写 struct 字段**。

### 装箱引用身份（路 B2：装箱进 `ScriptObject`）

若 `Value::BoxedStruct` 载荷是**值**（`Box` 独占，`.cloned()` 深拷贝）→ `object b = a`
是两份独立盒、反射 `SetValue` 改盒调用方看不见，与 C#（box 是共享堆引用）不一致。故载荷是
**`ObjRef`**（共享堆句柄）：

- 装箱 = 分配一个 **struct 类型的 `ScriptObject`**（`type_desc.is_struct()`，struct blob 存进对象已有的
  `struct_bytes`/`struct_refs`，`slots` 空）。`inline_region_sizes()` 对 `is_struct()` 类型改读该类型自己的
  `struct_layout`（size + ref_count），使 `alloc_object` 为盒分配正确大小的 blob 区。装箱经
  `corelib::core::convert::box_struct_blob`（`__box_struct` 复用它），拆箱 `unbox_struct` 读对象 blob → 当前帧 arena。
- **复用对象块 + 全部 GC 机制，零 GC 核心改动**：GC 的 mark / gen-age / trace / scan_object_refs /
  size / 跨代写屏障（`maybe_remember_owner` 的 owner+new 两侧）的 `BoxedStruct` 臂与 `Value::Object` **同路**
  （底层同为 `ObjRef`）。`is/as/GetType/vcall/Equals` 保持 boxed 值类型特判，只改「读盒」经对象
  `type_desc.name`/`struct_bytes`/`struct_refs`。
- **收益**：`object b = a` 别名同盒、传参改盒可见、反射 `SetValue` 写穿——达成 C# 引用身份。
- 装箱容器使用具体 struct 的 TypeDesc，值的字段布局沿用 struct 布局表。

### struct 字段反射（`FieldInfo.GetValue/SetValue`）

反射写入空 struct 字段时会校验值的完整类型，包含擦除描述符上的泛型实参。零宽字段没有载荷，
校验通过后即可返回，邻接字段与引用位图不受影响。

反射按**字段名**读值需 per-field 字节 offset + tag，但 runtime `StructTypeLayout` 只有 size + 无名引用位图。
解 = **Rust 复刻编译器 `StructLayout._compute`**（`object/types/named_struct_layout.rs`，方案 B——格式中立、warm 本地可验，
非格式 bump 写偏移表）：

- 用 `TypeDesc.fields` 的 `(name, type_tag)` 逐字段自然对齐累积 offset，映射 `字段名 → (byte_off, tag, is_ref,
  is_struct, type_name)`。`canon`/`size_of`/`align_of`/`leaf_kind` 镜像 `Z42Type.Canon`/`_sizeOf`/`_alignOf`/
  `_kindOf`；`tag_from_name` 忠实镜像 `Tag.FromName`（decode signedness 与 codegen encode 一致）。嵌套 struct
  字段的类型名先原样解析（编译器写全名），解析不到再按声明类型的命名空间补全（`resolve_named`，只看顶层的 `.`）再递归。
- **三层校验**（`validate_against`，抓复刻漂移，不符即可 catch 的 `bail!`）：① `computed.size == 交付 size`；
  ② 计算的引用叶子 offset 集（含嵌套展平）逐一等交付 `ref_offsets`；③ 逐叶子 ref/prim 分类与交付位图交叉核对。
- **GetValue**：基元 → `decode_prim(struct_bytes)`；引用叶子 → `struct_refs[ref_index]`；嵌套 struct → boxed 快照
  （值语义，改返回盒不动父）。**SetValue**：共享盒**就地写穿**（引用身份→调用方可见）+ 引用叶子写屏障；基元实参
  透明拆箱（`object` 参数装箱的基元先 unbox 再 `encode_prim`）。
- 端到端 golden `reflection/struct_field`（GetValue 基元/string/嵌套 + SetValue 写穿+别名可见 + 值语义独立，
  interp+jit 双模式匹配 expected）+ `struct_reflect` 单元测试（布局/校验/tag signedness 护栏）。

### `field_get` 接受装箱 struct

值 struct 经**擦除的返回位**流出泛型函数时（`T id<T>(T a)` 的 `id(v)`），运行期的值就是上面那个
装箱 `ScriptObject`。`field_get` 必须认它，否则同一个接收者上
`id(v).Sum()` 正常、`id(v).X` 会抛 `FieldGet: expected object, got BoxedStruct(…整屏堆转储…)`。

- **为什么落到通用 `field_get`**：调用点的静态类型是裸 `T`（`dump bound` 实测
  `(call id … :T)`、成员 `:<unknown>`）⇒ `AccessEmitter._emitMember` 的
  `_isBlobStruct(m.Target.Type())` 判假 ⇒ 不走 `struct_fget_prim`（那条本就认盒）。
- **做法 = 复用反射那条已验证的按名取叶子路径**（`accessors::boxed_struct_field_get`，
  含 `validate_against` 布局对账），interp（`exec_object.rs`）+ JIT（`jit_field_get`）**两条臂对称**
  —— 只做一侧的话小用例全绿而热代码崩。
- **`field_set` 刻意不跟着加**：写进「从擦除返回位流出的临时盒」必然被丢弃，正解是编译期拒绝
  （C# 同）⇒ 待办：编译期拒绝对擦除调用结果赋值。
- 端到端 golden `generics/erased_return_blob_field.z42`（四种叶子 + 显式/推断型参 + 静态方法承载
  + 200k 次热循环逼出 OSR 走 JIT 臂）。⭐ **两条臂各自有阴性对照**：撤 interp 臂 → interp
  措辞红；撤 JIT 臂 → **JIT 措辞红**（证明热循环真的进了 `jit_field_get`，而不是全程解释执行）。
- ⚠️ 验这类改动必须 `xtask build runtime` **再** `package dev-sdk`：`package dev-sdk` 只装配、**不重编 Rust**，
  只跑后者会拿到上一轮的 `z42vm`，得到一字未变的假阴性。
- **布局缓存**：经 `validate_against` 校验通过后的 `ComputedLayout` 缓存在 `TypeDescCold::named_struct_layout`（`OnceLock`，瞬时失败不写入以免污染状态），装箱字段读取、值相等比较与反射读写共用同一份只读布局。

### 对象内联 struct 字段反射（`class C { Point pt; }`）

**堆对象上的内联 struct 字段**（`class C { Point pt; }`）若走普通 slot 反射，`GetValue(fi_pt, c)` 读的是
**dead slot → `Null`**。故读写路径**复用同一套字节解码基础设施**：

- **类级内联布局复刻**（`struct_reflect::compute_class_inline`，镜像编译器 `StructLayout._computeInlineLayout`）：
  与 struct `_compute` 不同——类**只把 struct 字段**按声明序打包进对象 `struct_bytes`（自然对齐、引用叶子展平进
  `struct_refs`），**非 struct 字段仍在 slots**。产出「struct 字段名 → 对象相对 (byte_off, size, 引用叶子)」+
  对象相对引用位图，用 `validate_against` 对交付的 `TypeDesc.inline_layout`（已 wire 的合成布局）做同款三层
  校验抓漂移。
- **GetValue**：`struct_field_fq` 判定字段是否内联 struct——是则从 `struct_bytes`+`struct_refs` 物化 **boxed 快照**
  （值语义，改快照不动对象）；否则回落普通 slot 读。嵌套 struct 叶子（`Frame{Line edge}`）递归展平。读取逻辑与
  装箱 struct 的嵌套字段共用 `snapshot_struct_leaf`。
- **SetValue**：内联 struct 字段把传入的 boxed struct 字节+引用叶子**就地写穿对象共享字节区**（对象是堆节点 →
  引用身份可见，别名/后续读都见新值）+ 引用叶子写屏障。写入逻辑与装箱 struct 的嵌套字段共用 `write_struct_leaf`
  （该 helper 含嵌套引用叶子的写屏障，装箱路径亦受益）。
- golden `reflection/struct_field` 扩：普通 slot 字段仍走 slot（`id`/`label`）+ 内联 struct 字段 GetValue 快照 +
  SetValue 写穿（对象直读验证）+ 快照值语义独立 + 嵌套内联（`Frame{Line edge}` 展平引用叶子）；`struct_reflect`
  有类级布局单测。**纯 runtime、格式中立。**

> **待办**：反射 invoke boxed struct 合成方法（Equals/GetHashCode/ToString）、static struct 字段反射。

## 与逃逸分析 / packed 数组的关系

- struct 恒内联，**不走** `ObjNew`→堆/`StackObject` arena；逃逸 arena 是**引用类型**的
  分配优化，struct 内联是**值类型**的语言语义——两套机制。
- 字节 blob 地基与 packed 基元数组收敛：都是数组块里紧排的字节（`struct[]` 是 STRUCT 模式）。

## 泛型实例化与 struct 布局

### 泛型擦除槽的值复制

**按实例化算布局 + 部分具体化**。若 struct 值存进声明类型为 `T` 的字段（泛型 struct **与泛型 class** 都是）时按句柄存、**不复制**，
复制外层也只浅拷句柄 ⇒ 与源变量/副本共享同一块 blob。三形态都会错，其中泛型 class 那条还是
**use-after-free**（栈帧作用域的 arena `StructRef` 存进 GC 堆对象字段槽，ctor 帧一弹 arena 截断 ⇒ 悬垂）。

**根因不是「存入时忘了复制」，是那个槽物理上放不下字节**：`_kindOf("A")`（型参名）落
`StructLeafKind.GcRef` 8 字节句柄，因为布局**按定义**算。故正解是让实例化拿到**自己的布局**
（型参字段变真内联字节），并**按该布局特化其成员**——布局特化了，把偏移烘焙进指令的代码就必须跟着特化。

**闸门** = `InstDiffersFromDef`（实例化布局确实不同于定义布局）。相同则共享定义那份体，
特化是 no-op ⇒ 产出逐字节不变。**零格式 bump**（TYPE 段只是追加描述符条目）。

**两个正交概念**（别混）：**身份名**管描述符 / `StructAlloc` / 数组元素名；**特化名**管布局查询 /
成员派发。布局相同的实例化有独立身份但共享定义的成员体——共享体按定义偏移烘焙，布局既相同则对得上。
本包闭合泛型 struct 的 `new` 和 `default` 都用实例化身份分配值，字节数从实际布局取得。
读取类内联字段时，裸字段引用和显式接收者都保留字段副本的闭合类型身份。共享泛型方法读取
声明为零载荷的字段时用默认值的对象表示，并在运行时从接收者解析字段类型的实参。

> ⚠️ **「实例化是独立类型」的两个硬后果**：① 合成 `Equals` 的 `other is <类型>` 必须用实例化名，
> 否则装箱值类型对不上 ⇒ **值相等静默误返 false**；② **VCall 按运行期类型名派发**，身份一变
> `MyList<int>.Add` 就找不到 ⇒ 必须配**擦除名回落**（miss 后剥实参重试，只在 miss 路径跑）。

**待办（仍未覆盖）**：① **普通泛型 class 不取独立身份**——给它独立身份要合成完整类描述符
（基类链/接口/静态字段；**vtable 不需要** —— 运行期从 `own_methods` + 基链 merge）；
② **跨包实例化不特化**（消费方编译只读依赖签名，拿不到生产方方法体无法重发）⇒
**`Std.ValueTuple` 在 z42.core，用户写 `(P2,int)` 是跨包，尚未覆盖**；
③ 容器 backing 仍靠泛型装箱（`List<T>` 内部 `new T[n]` 只编一份、元素名是字面 `"T"`）。

### 🔴 单调化必须是**闭包**

只特化实例化**类型**、不特化**操作它的泛型代码**是不够的。泛型体只编一份、按
**擦除布局**烘焙字节偏移，而调用方按实例化布局造值 ⇒ 同一批字节两种理解 ⇒ **静默错值**。

```z42
int ReadSecond<T>(Loc<T,int> p) { return p.Item2; }   // 体内：读 Item2，按擦除布局解成 @8
Loc<P2,int> t = new Loc<P2,int>(a, 7);                // 实例化布局里 Item2 在 @16，@8 是 P2.Y
t.Item2           → 7   ✅
ReadSecond<P2>(t) → 2   ❌   （若只特化类型：虚派发形态读出 102 而非 107）
```

> **不变式**：凡是碰到 `G<A,B>` 的值的代码，都必须对它的布局达成一致。
> 部分单调化**按构造**违反它——这不是覆盖率问题，是正确性问题。

**根因一句话**：z42 的 IR 把**字节偏移烘焙进指令**，而泛型体只编一份。「一份体」与「多种布局」
必然对不上，除非每种布局各编一份体。

特化覆盖：泛型自由函数 / 静态泛型方法 / 实例泛型方法（含虚与 override），与实例化类型的
特化**共用同一个不动点**——特化一个体会发现新实例化，特化一个实例化的成员又会调用新的泛型体。

两条只有实测才会知道的约束：

- **特化名不沿基类链继承**（`exec/ops/vcall.rs`）。一份特化按**某一个声明**所在类型的布局烘焙了偏移；
  虚派发从接收者的**运行期**类型起走链，落到基类的特化体就是**静默调错实现**。
- **有错误时不进代码生成**（自然也不做特化）。递归泛型（`Rec<T>` 调 `Rec<G<T>>`）让类型实参逐层加深 ⇒
  工作项无限增长 ⇒ **编译器不返回**；良型却展不完的情形由工作表上限报 E0503。

**跨编译单元**：泛型声明与实例化在不同文件时，`SemanticModel` 由
`TypeChecker.Infer(cu, …)` **按 CU** 建，用当前 CU 的 `HasBody` 恒假 ⇒ 静默不发 ⇒
`MissingSymbolException: undefined function Demo.Loc<P2,int>.Loc`。故包级登记表
`GenericBodies` / `GenericTypeDecls` 里带上**声明所属 CU 的 model**（`GenericBodySrc.Model`）。

**待办（仍未覆盖）**：**跨包**实例化——消费方编译只读依赖的签名，拿不到生产方的方法体。

### 🔴 特化改变调用约定：sret 必须两侧同时翻

泛型 **class** 的方法返回**类级型参**、而该型参被实例化成 blob 值 struct 时：

```
fn @Demo.G<P2>.Get(1) -> T {
  %1 = struct_alloc Demo.P2 [16B]   ← 在**自己帧**的 arena 里造
  …逐字段拷贝…
  ret %1                            ← 帧一弹即悬垂
}
```

⇒ `struct-value handle used after its creating frame exited — value-struct lifetime unsound`。

根因是**两侧都在看未代换的返回类型 `T`**：callee 的 `FunctionEmitter._blobStructNameT(T)` 判否
（`T` 既非 ClassType 也非 InstantiatedType），caller 的 `_isBlobStruct(c.Type())` 也判否
（装箱模型下 `c.Type()` 是 `Unknown`，外层包 `BoundConvert` 拆箱）。两边都判否 ⇒ **表面自洽**，
代价是返回一个已死帧的句柄。

> 🔬 **只修一侧＝换个地方错**：原型中只让 callee 走 sret，症状立刻变成
> `takes 2 physical argument(s), the call passes 1`。「lifetime unsound」与「签名对不上」
> 是同一条 bug 的两副面孔，取决于哪一侧先判出具体类型。

**做法（两侧 + 一道共同闸门）：**

| 侧 | 谁提供信息 | 做什么 |
|---|---|---|
| callee | `IrGenTypeEmitter.EmitInstantiation` 铺**类级** `SpecTypeArgs`（`T→P2`） | `_blobStructNameT` 认出代换后的 blob ⇒ 置 `METHOD_FLAG_SRET` |
| caller | typer 在 `MemberResolver` GS6 分支写 `BoundCall.InstRetType`（代换后的返回类型） | `CallEmitter._specSretName` 判定后预留返回槽、作末尾隐藏实参传入 |

⭐ **闸门必须是同一个**（判据单一出口）：`_instLayoutName(receiver) != ""` ——
即「该实例化的成员**确实被重发过**」。它同时决定**成员派发名**与**调用约定**，不可能漂移成两把尺子。

⚠️ **调用约定是两侧协议，一侧单方面改就是 ABI 撕裂**：callee 侧的代换被
`SpecInstName != ""` 限定在**类实例化通道**。若去掉这道闸门，泛型**自由函数**的特化体
（`T makeValue<T>() where T : struct`）也跟着走 sret，而它的调用侧无从得知 ⇒
`Demo.makeValue:Pair … takes 1 physical argument(s), the call passes 0`（实测）。
泛型体那一侧两边都不代换 ⇒ 自洽（装箱模型），要改得连调用约定一起改。

> 为什么 caller 不自己算代换后的返回类型：那要**重做一遍重载决议**才能拿到被调方的声明返回
> 类型，查错就是错发 —— 同 `BoundCall.RetIsNullable` 的理由。typer 手里已有解析好的签名，
> 代换一次记下来即可；发射端只做它自己独有的那半判断（布局知识只在发射端）。

用例：`src/tests/generics/generic_class_returns_blob.z42`（六形态，含两条阴性对照）。

### 🔴 实例化是运行期真正的类型

实例化有**布局**、操作它的代码跟着**特化**之后，**声明形状**也不能是擦除的：
若普通泛型 class 的实例化不发描述符（闸门要求「有内联 struct 字段」），则

| 形态 | 擦除时 | 应为 |
|---|---|---|
| `class DInt : GBox<int> {}` 的继承字段 | `null` | `0` |
| `o as GBox<string>`（o 是 `GBox<int>`） | 放行 → `VCall: expected object, got I64` | `null` |

两者**互相咬死**，不能只做一格：只给身份不改 `is`/`as`，`x is GBox<int>` 会从 true **静默**变 false。

**编译期（四处，共用一个出口）**

- `_instIdentityName` 无闸门 ⇒ 每个具体的**本包**实例化都有身份。
- `_instClassDesc` 发**完整**描述符：基类链 / 接口按实参代换，字段类型名代换。
  ⭐ **字段的集合与顺序必须从定义那条描述符 `_classDesc` 派生**，不能从 `StructLayout` 另起一份
  ——后者不含属性后备字段（`__prop_X`）等合成条目，两份对不上就是运行期字段槽错位，
  实测 `MulticastException<bool>.Results` 读出 `Null`。
- 剥名只对**开放**泛型基保留（`class Sub<T> : Bag<T>` 不是具体实例化，
  永远不会有描述符，原理由对它依然成立）；**闭合**基写实例化名并登记它。
- `is`/`as` 的目标名走 `_instIdentityName`（`BoundIsExpr.TargetType` / `BoundCast.Type()`），
  而不是丢实参的 `NamedType.Name`。

⚠️ **实例化名的基名必须 arity-mangled**（`Pair$2<int,string>`）。泛型类与同名非泛型类共存时
，不 mangle 的话擦除前缀是 `Demo.Pair` —— 那是**非泛型**的那个类，
运行期擦除回落会调到它身上（实测 `p2.Describe()` 返回 "non-generic Pair"，**静默**错值）。

⚠️ 描述符投送必须**走到不动点**：造一条描述符会发现新的实例化（基表上的 `Bag<int>` 只有在造
`Sub<int>` 的描述符时才被登记）。快照一次 `Keys()` 就漏，实测
`base type Demo…Bag<int> of Demo…SubBag<int> could not be resolved`。

**运行期（三处，全是「擦除名是回落、不是身份」的贯彻）**

- `exec/ops/vcall.rs`：擦除名回落要在基链的**每一层**做，不只接收者自己那层 ——
  `class DInt : GBox<int> {}` 的基是实例化，而成员体只以擦除名存在
  （实测 `VCall: function Demo.DInt.Tag not found`）。顺序：接收者自己的擦除定义
  先于**基类**的同名方法。
- `is_subclass_or_eq_td`：`x is GBox`（不带实参，C# 写不出来）意为「任何 GBox 的实例化」，
  故每层都比一次擦除前缀。两种拼写都要认：裸名 `Demo.GBox`，以及 arity-mangled 的
  `Demo.GBox$1`（**导入**泛型在元数据里的拼写，`StmtEmitter` 的 catch_type 就是它）——
  漏掉后者时 `catch (MulticastException<bool>)` 抓不住 `Std.MulticastException<bool>`。
- `build_type_registry`：**实例化的名字就是它的类型实参**，在这里解析成 `type_args`。
  编译期的 `ObjNew` 一旦用身份名就不再另发一份实参列表（发两份会渲染成 `Demo.Box<int><int>`），
  反射 `Type.GetGenericArguments()` 与泛型字段零初始化都读 `type_args` ⇒ 名字成为唯一真相。
  interp 与 JIT 的 `ObjNew` 必须**同时**回落到它（这一对若一边倒，就会出现
  `GBox<int>().V == 0` 两个引擎答案不一致）。

用例：`src/tests/generics/generic_class_identity.z42`（B/D 两格 + **五条阴性对照**：
擦除名 `is GBox`、接口代换、派生类两个方向、开放泛型基、反射仍视其为构造泛型类型）。

### 🔴 类型测试的目标名只能有一个出口

`is` / `as` / cast / **模式匹配** 问的是同一个问题：「这个值是不是那个类型」。
它们的目标名若有**两份**实现（`TypeOpEmitter` 与 `PatternEmitter` 各写一遍
「`QualifyTypeName` + Array/Object 归一」），只改一份就会出现：

```z42
object o = new Box<int>(1);
o is Box<string>                      // → false   ✅
switch (o) { case Box<string> b: … }  // → **匹配上**，b 拿到装着 int 的 Box<string>
```

**同一个问题两个答案**，而且后者是静默的、还把错类型漏给下游。三种模式形态
（类型模式 / 位置模式 / is-结构化模式）与属性模式实测全中。

> ⚠️ 两侧都用擦除名是「都错但一致」；只改一侧 ⇒ **引入不一致** ——
> 不一致比一致的错误更难查，这是「同一判据散在多处」最贵的一种形态。

唯一出口是 `ExprEmitter._typeTestName(resolved, astName)`：
优先 `_instIdentityName`（与描述符 / `ObjNew` / 数组元素名同源），算不出来才回落 AST 名
（那条回落是给内建类 / 跨包泛型 / 开放泛型的，`ResolveType` 对它们得 Unknown）。
模式节点本就带着 binder 解析好的类型（`BoundTypePattern.BoundType` /
`BoundPositionalPattern.Type` / `BoundPropertyPattern.Type` / `BoundAtPattern.Type`），
**不需要新字段**。

⚠️ 用例 `pattern_generic.z42` 只测「正确实例化能匹配」，判别力全在**阴性**那半。
`pattern_generic_identity.z42` 六格全是阴性形态，且撤回处理会变红。

### 🔴 静态成员按闭合类型各一份

C# 里 `GBox<int>.Count` 与 `GBox<string>.Count` 是**两个槽**。若两侧都按擦除名拼键，
自洽但语义错：各构造 2 / 3 次，两边都读出 5。

**三件事必须同时成立，缺一格就是另一种错：**

| | 做什么 | 缺了会怎样 |
|---|---|---|
| ① 键 | `AccessEmitter._staticKey` 是**唯一出口**（读 / 写 / 属性后备三条路都调它） | 同一个槽因走哪条路而拼出两个名字 |
| ② 体 | 成员按实例化各发一份 | **一份共享的体只能写一个键** —— 键改了也没用 |
| ③ 初始化 | 类型初始化器也各一份，描述符挂各自的 `$Cctor` | `static int Seed = 7;` 恒读出 0（定义那份 cctor 写擦除键、读方查实例化键） |

⭐ **②的闸门是 `IrGen.InstNeedsOwnBody`，发射侧与派发侧必须共用它**：

```
InstNeedsOwnBody(inst) = Layouts.InstDiffersFromDef(inst)      // ① 布局不同
                       || DefHasStaticState(基名)               // ② 定义有静态状态
```

两边错开的后果是确定的：只放宽**发射** ⇒ 特化体发出来但没人调（死代码，行为一字不变）；
只放宽**派发** ⇒ 调用点指向一个没发射的名字（运行期 MissingSymbol）。

⚠️ **`EmitStaticInit` 自己拼键、不经 `_staticKey`**，所以要在那里也认一次 `SpecInstName` ——
漏掉时 `Demo.GBox<int>.$cctor` 的体里写的还是 `Demo.GBox.Seed`（实测，症状就是 ③）。
这又是「同一判据散在多处」，只不过这次是**同一个键的两个拼法**。

**解析器**：`GBox<int>.Count` 须可解析（否则 `E0202`）。`<类型列表>` 后紧跟 `.` ⇒ 左边是**类型引用**，
无歧义（二元 `<` 的 `>` 之后不可能紧跟 `.`，那样缺操作数）。实参挂到左边的 `IdentExpr`
（`IdentExpr.TypeArgs`）而**不新造 AST 节点** —— 每加一个节点类型，语法树的每个 visitor 都要补一个
`Visit` 方法（编译器会逼着补齐，但改动面是全量摊派的）。

用例：`src/tests/generics/generic_static_per_instantiation.z42`（三格 + **三条阴性对照**：
非泛型静态字段、`a < b` 仍是比较、实例字段仍每对象一份）。

数组元素作为 blob struct 普通实例方法的接收者时，传入 `StructRefHeap`。字段写入直接更新数组，
沿用数组的引用写屏障。方法中的按值复制和返回从元素视图复制载荷到帧内槽。数组字面量以
该接收者为元素时也复制载荷。对象协议的用户重载仍通过常规读值取得独立副本。

共享泛型类方法的符号路径可能从定义名开始，例如 `Host<T>.Field` 的字段类型拼写是
`Counter<T>`。路径无法解析时，运行时可用同一泛型定义下实际接收者的闭合描述符继续定位
内联字段。编译器随闭合宿主发出其内联字段需要的布局描述符，包括嵌套字段。读取整个字段值时，
分配独立副本，排布按字段存储布局，类型身份按表达式的闭合类型。

本包内可写的类内联字段按符号字段路径建立帧作用域视图。视图携带持有者、投影偏移和
精确类型描述符。叶子写入经持有者的存储路径和写屏障，装箱与按值返回复制投影范围。GC 扫描
视图时标记堆持有者，栈持有者仍由栈 arena 扫描。导入字段的签名缺少 readonly 元数据。本包泛型字段通过实际接收者的闭合描述符定位。依赖包的泛型字段继续使用常规读值。

## 只读 struct 形参自动传别名、`[InlineArray(N)]` 与 JIT 直接标量快路径

- **只读 `struct` 形参自动传别名（`IrStructParamAlias` + `$ReadOnlyParam`）**：`z42c.optimization` 在模块内对所有静态不挂起的具体函数求单调不动点，证明未执行 `StructFieldSetPrim`、`StructCopy` 覆写、`LoadLocalAddr` 取址或传给可变调用位的 `struct` 形参为只读（跨包经 `IrFunction.ParamAttrs` 的 `$ReadOnlyParam` 导出，零格式 bump）。调用点当实参来自同一块内紧邻的 `StructAlloc` + `StructCopy` 单读临时副本且源槽在本次调用中无 `ref` 别名冲突时，直接消除该次 `StructAlloc` + `StructCopy`，将源 `StructRef` 传入被调函数；同步支持 `readonly struct` 与 `struct` 实例成员 `readonly` 修饰符的编译期 `E0415` 校验与非 `readonly` 方法调用防御性复制。
- **`[InlineArray(N)]` 内联定长布局与打包基元数组栈分配扩容**：标注 `[InlineArray(N)]` 的单实例字段 `struct` 在 `StructLayout` 中按元素步长展开为 `N` 个连续槽位，支持常量与运行期 `int` 下标读写及 `foreach`。逃逸分析标为 `StackAlloc` 的非逃逸打包基元数组（1–8 B/元素）在运行期放宽栈分配上限至 4 KiB 载荷，消除中小型局部缓冲（如 `new byte[256]`、`new int[256]`）的 GC 堆分配。
- **`ref T` 返回值与 `TransientArena` 跨帧提升**：按引用返回的函数与 `ref T this[...]` 索引器在方法属性携带 `$RefReturn`，编译期禁止返回当前帧局部栈引用（`E0470`）；运行时在 `pop_frame` 截断被调帧 `TransientArena` 前校验返回的 `Value::Ref` 不指向即将弹出的栈帧，并将 `RefKind` 重新登记至调用方帧的 `TransientArena` 区间，保持 `Value: Copy` 与 GC 根扫描不变。
- **Cranelift JIT `StructFieldGetPrim` / `StructFieldSetPrim` 直接标量快路径与 `Std.Array` 值 `struct[]` 闭合**：JIT 对已提升至 CPU 寄存器的标量字段读写直接经标量帧辅助入口传递原生 `i64`/`f64`，省去 `frame.regs` 溢出与重装；`Std.Array` 的 `Sort`、`Resize`、`FindAll`、`Fill`、`Reverse` 统一基于源数组描述符（`GrowCopy` / `Snapshot` / 原生区间交换与填充）保留值 `struct[]` 内联存储身份。

## 待办

**单标量叶子 struct 塌缩**（`GCHandle`）、**反射合成方法可见**、**static struct 字段反射**、**ToString 字段 dump**、**E0438 自引用诊断**（现 `Size==0` 兜底防崩）、**`(P)o` 拆箱失败报错**（对 blob struct 目标发 `AsCast`，类型不符 / `o` 为 null 时得 `Null`，不抛 `InvalidCastException` / `NullReferenceException`；基元拆箱已抛，见 [object-abi](object-abi.md)）尚未实施。


## 依赖包泛型 struct 的闭合装箱

导入 struct 装箱时使用定义包的存储布局，并在对象上记录闭合实参。共享泛型方法或
类的成员可从当前调用帧或接收者绑定实参，再创建盒。反射、类型测试、受检拆箱和装箱
值相等性使用这些实参。跨包物理布局特化仍沿用定义包的布局约定。

导入泛型 struct 的拆箱先用闭合类型身份做检查，再转换到消费包发射的存储布局。
定义包的盒可能使用紧凑布局。转换按声明字段复制标量与引用，并将消费包以擦除引用槽
保存的内联 struct 字段装箱。目标布局相同时直接使用拆箱得到的独立帧内值。
显式强转和会读取或绑定值的模式共用布局转换。

默认 `Equals` 先比较闭合类型身份。两侧存储布局不同时，按泛型定义的共享布局比较字段。
默认 `GetHashCode` 也使用共享布局，擦除引用槽里的标量按值参与哈希。浮点正负零使用相同的哈希。
同布局的合成相等性继续使用原有快路径，用户覆写仍由具体类型派发。

直接调用导入泛型 struct 的合成 `Equals` 时也保留接收者的闭合实参，复用装箱相等性派发。
对于可按位比较的合成方法，接收者为局部变量且两侧静态类型为同一闭合类型时，直接比较载荷，省去两次装箱。
共享布局含浮点字段时，签名上的合成标记让装箱调用选用 `ValueType` 的逐字段比较。
它按闭合类型检查身份，再从定义包的布局读取字段。
