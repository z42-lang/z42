# zbc 字节码格式

> **页型**: 参考页｜ **代码**: `src/compiler/z42.package/src/Zbc/`（`ZbcFormat.z42` / `ZbcWriter.z42` / `ZbcInstructionWriter.z42` / `ZbcInstructionReader.z42`）
> **相关**: [源代码编译流程](../compiler/source-compile.md) · [zpkg 包格式](zpkg.md)

## 概述

`.zbc` 是 z42c 为单个模块产出的平台无关字节码：寄存器式指令流 + 元数据 section。它是编译流程写出阶段的产物，也是虚拟机的输入。当前版本号以写端常量为准（坐标见[格式 bump 清单](../devinfra/format-bump.md)）。

本页是 wire format 参考——文件如何逐字节编码；指令的执行语义见运行时部分。

## 约定

- **字节序**：所有多字节整数一律**小端（little-endian）**。
- **原语**：

| 记法 | 编码 |
|------|------|
| `u8` / `u16` / `u32` | 定宽无符号整数（LE） |
| `i64` | 定宽有符号整数（LE） |
| `varint` | 无符号 LEB128（每字节低 7 位 + 续位；u32 最多 5 字节，u64 最多 10 字节） |
| `svarint32` / `svarint64` | ZigZag + 无符号 LEB128（`0→0, -1→1, 1→2, -2→3, …`） |
| `str` | `u16 字节长` + UTF-8 字节 |
| `utf8` | 裸 UTF-8 字节，无长度前缀（用于 magic、section tag） |
| `pool idx` | STRS 字符串池中的零基索引，宽度由所在字段规定。TYPE 的字符串索引通常用 `u32`，SIGS、DBUG 和指令操作数中的索引通常用 `varint` |
| `reg_id` / `blk_id` | 函数 `flags` `bit0`（`wide_regs`）/ `bit1`（`wide_blocks`）置位时为 `u16`，否则为 `u8` |

- **寄存器**：每函数前 `param_count` 个为入参；类型存于 `REGT` 段。
- TYPE 的基类索引使用 `0xFFFFFFFF` 表示无基类。

## 文件布局

### 文件头（16 字节）

```
偏移  字段            宽度   值
0     magic           3 B    ASCII "ZBC"
3     (补零)          u8     0x00
4     version_major   u16    见版本常量
6     version_minor   u16    见版本常量
8     flags           u16    见下
10    section_count   u16
12    reserved        u32    0
```

普通 zbc 写端在包含 DBUG 时设置 `bit1 (0x02)`，表示 `HasDebug`。读端另识别 `bit2 (0x04)`，表示 `SymOnly`，仅供调试符号入口读取。

### Section 目录

紧跟文件头，每条 12 字节；数据区紧跟目录，首段偏移 `= 16 + section_count × 12`。

```
tag      4 B    ASCII section 标签
offset   u32    从文件头起的绝对字节偏移
size     u32    该段字节数
```

### Section 顺序

固定写出 6 段：`NSPC` → `STRS` → `TYPE` → `SIGS` → `FUNC` → `REGT`；其后按需追加 `DBUG`（任一函数有行号/局部变量名）。

## Sections

### NSPC — 模块名

`str`（模块全限定名）。

### STRS — 字符串池（segment-dict）

按 ASCII `.` 把每个池串切成段、去重存段字典，串本身表示为段索引序列，reader 以 `.` 拼回。消除全限定名的公共前缀重复。

```
u32           seg_count
seg_count ×   { varint seg_len; utf8 seg_bytes }        段字典（first-seen 去重）
u32           str_count
str_count ×   { varint seg_n; seg_n × varint seg_idx }  每串 = 段索引序列
```

池索引按 intern 顺序稳定；其余 section 一律用 `pool idx` 引用这里。

### TYPE — 类型描述符

`u32 class_count`，随后每类：

```
name            pool idx
base            pool idx（无基类 = 0xFFFFFFFF）
field_count     u16
每字段 ×        { name pool idx; type_tag u8; type_name pool idx;
                  attr_count u16; attr×{type_name u32, factory u32}; visibility u8 }
tp_count        u8（泛型形参数）
每 tp ×         { tp_name pool idx; constraint_flags u8（见下）;
                  [base_class pool idx 当 bit2]; [tp_ref_count u8; tp_ref × pool idx 当 bit3];
                  iface_count u8; iface × pool idx; [assoc 块 当 bit7] }
attr_count      u16（类级 attribute）
attr ×          { type_name u32; factory u32 }
flags           u8（类形状，见下）
visibility      u8
flags2          u16（第二个类标志字，见下）
static_field_count  u16
静态字段 ×      （布局同实例字段）
interface_count u16
interface ×     pool idx
[enum 块]       仅 flags bit5 置位：member_count u16 + 每成员{name u32, value i64}
[接口方法块 / struct 布局块 / struct 逐字段表 / 内联布局块 / 对象全字段块]（各自 gated，略）
assoc_count     u16；assoc × {name u32, type u32}
[接口槽表]      仅 flags2 bit1 置位：slot_count u16 + 每项{key pool idx, impl pool idx}
[union 布局]    仅 flags2 bit2 置位：node_count u32 + 节点序列，最后一个节点为根
```

**第二个类标志字（`flags2` u16）**：`bit0` has-struct-field-table（struct 逐字段布局表在场）、
`bit1` has-iface-slots（接口槽表在场）、`bit2` has-union-layout（内联 union 的布局图在场）。其余位保留。

**union 布局图**：每个节点依次记录 `size:u32`、`align:u8`、`tag_bytes:u8`、`case_count:u32`。其后按标签顺序记录分支，
每个分支有 `region_count:u16`，以及按载荷顺序排列的 `offset:u32, child:u32` 条目。
`offset` 相对于当前节点起点。 `child = 0xFFFFFFFF` 表示一个 8 字节引用字，其余索引指向前面的节点。
各区域在分支内互不重叠，且满足尺寸和对齐。帧内引用槽从每个分支的第一个条目起顺序分配，嵌套节点按其最大引用槽数占位。
TYPE 同时带值布局，其根尺寸和帧内引用槽数必须与布局图一致。

**公开联合分支签名**。非泛型公开联合用声明的限定名登记 TYPE，类级 attribute 的 `type_name` 为 `$UnionCases`。其 `factory` 字符串以换行分隔分支，行顺序即 tag。每行以分支名开头，后续是制表符分隔的载荷名和限定类型名对。位置载荷的名字为空。定义包的 `$union.<FQN>` 记录保存实际值布局。直接内联该联合的实例字段引用相同的存储名，带有此字段的包也携带该存储记录，以便加载时校验字段布局。

消费包按值嵌入含联合引用的外部结构体时，用私有 `$embedded.<FQN>` 结构体 TYPE 记录携带其字节大小、引用偏移和逐字段布局。嵌套的外包结构体和联合布局按需递归登记。字段类型仍用原限定名。加载器只在推导当前包的引用区域时把该记录与原限定名关联，不在类型注册表中创建第二个名义类型。若记录缺少带引用的分支布局、与本地类型重名或字段大小不匹配，加载失败。

公开或受保护的类字段使用 `$union.<FQN>` 或 `$union.<FQN>[]` 作为 TYPE 字段类型。字段属性 `$UnionReadonlyField` 标记声明为只读的字段，`factory` 为空。

支持联合签名的自由函数、方法、构造器和类属性访问器在 SIGS 使用 `$UnionSignatureTypes` 标出参返需要的联合。接口方法和属性访问器在 TYPE 的属性中使用 `$UnionSignatureTypes:<方法序号>`，序号从零开始。两种属性的 `factory` 字符串均以换行分隔联合的限定名。

**接口槽表**：类实现的每个接口方法一项——键是接口槽键（`Demo.IFoo<string>#Get` 带实参的精确键，
或 `Demo.IFoo#Get` 擦除键），值是实现该方法的 vtable 键（`Get$1$string`）。编译器按签名定案；运行期
建 vtable 时作为别名指向实现所在的槽，接口调用点的 `VCall.Method` 就是这个键（见
[dispatch-and-jit-bridge.md「接口调用：接口槽」](../runtime/dispatch-and-jit-bridge.md#接口调用接口槽)）。

**约束 flags（`constraint_flags` u8）**：`bit0` requires-class（`where T : class`）、
`bit1` requires-struct、`bit2` has-base-class（载荷为完整基类类型的 pool idx）、
`bit3` has-type-param（载荷为 `u8` 计数及各形参名的 `u32` pool idx）、`bit4` requires-constructor（`new()`）、
`bit5` requires-enum、`bit6` has-func-sig（形参数 `u8`、每个形参类型的 `u32` 串池索引、返回类型的 `u32` 串池索引）、
`bit7` has-assoc-binding（`where T : IEnum<Item=int>` 的绑定；载荷在 iface 列表**之后**）。

> **这个 u8 也满了（8/8）。** 载荷顺序是 `base → tp_ref_count + names → iface_count + names → [bit6 func] → [bit7 assoc]`，
> 三方 reader（z42 `TsigReconcile` / z42 `ZbcReader` / Rust `read_constraint_bundle`）必须同序读。
> 三处都用裸数字，无常量副本；Rust 侧见 `reader/type_reader.rs`。

**类形状 flags（u8）**：`bit0` abstract、`bit1` sealed、`bit2` struct、`bit3` record、`bit4` interface、
`bit5` enum、`bit6` delegate、`bit7` has-inline-struct（gated 合成内联布局块）。

> 🔴 **这个 u8 已经满了（8/8）**——再加一个类形状位必须扩宽字段或另开一字节，不能「找个空位」。
> 权威副本在 `src/runtime/crates/z42-zpkg/src/ir/class.rs`（`CLASS_FLAG_ABSTRACT` …
> `CLASS_FLAG_HAS_INLINE_STRUCT`，`1 << 0` … `1 << 7`）；z42 侧是裸数字，无常量。
> ⚠️ 正文表必须与实际位同步：**表落后 = 下一个分配位的人
> 以为 bit7 空着**。加位的同一个 PR 里必须改这一行。

`visibility`：`0` public / `1` private / `2` protected。

接口泛型方法的形参和约束保存在 TYPE 记录已有的类型属性块中。每个形参按声明顺序写入一条
`$IfaceMethodGeneric` 属性，负载用换行分隔，依次为方法下标、形参名、四位约束标记（`csne`
对应 `class`、`struct`、`new()`、`enum`，缺席用 `-`）、基类约束、依赖形参列表、接口列表和
关联类型绑定列表。列表内部用制表符分隔，绑定列表交替记录名称和类型。
带函数类型约束的形参另写一条 `$IfaceMethodFuncConstraint` 属性。负载依次记录方法下标、
形参名、函数的返回类型和每个参数类型，各项用换行分隔。前两项对应同一条 `$IfaceMethodGeneric` 记录。

### SIGS — 函数签名

`u32 fn_count`，随后每函数：

```
sig_flags     u8（bit0=is_static / bits1..2=visibility / bit3=has_method_flags /
                  bit4=has_opt_or_params / bit5=has_type_params / bit6=has_attrs / bit7=has_exec_mode）
name          varint（pool idx）
param_count   varint
ret_name      varint（pool idx）
[exec_mode]   仅 bit7 置位：u8（0 Interp / 1 Jit / 2 Aot；缺省为 0）
[method_flags] 仅 bit3 置位：u8（bit0 virtual / bit1 abstract / bit2 sealed / bit3 sret / bit4 no-inlining / bit5 no-optimization）
[opt/params]  仅 bit4 置位：min_arg varint + params_from u8（0xFF = 无）
每参 ×        { param_type varint; param_name varint; [当 bit4: default_kind u8 + default payload] }
[type_params] 仅 bit5 置位：tp_count u8 + 每 tp { tp_name pool idx; 约束 bundle，与 TYPE 段同布局 }
[attrs]       仅 bit6 置位：attr_count varint + attr × { type_name varint, factory varint }
                           + 每参 { attr_count varint; attr × { type_name varint, factory varint } }
```

`default_kind` 载荷：`2` = i64(8B)、`3` = f64 bits 以 i64 存(8B)、`4` = bool(u8)、`5` = str(u32 pool idx)；其余无载荷。

### FUNC — 函数体

`u32 fn_count`，随后每函数：

```
flags         u8（bit0=wide_regs / bit1=wide_blocks / bit2=has_exc）
block_count   varint
instr_len     varint（指令字节区总长）
[异常表]      仅 bit2 置位：exc_count varint + 每项 { try_start blk_id; try_end blk_id; catch_label blk_id;
                catch_type varint（0=catch-all，否则 pool_idx+1）; catch_reg reg_id }
block_lens    varint × block_count（各块指令字节长度，累加即块偏移）
instr_bytes   instr_len 字节（各块指令 + 终结符）
```

### REGT — 每寄存器类型

`u32 fn_count`，每函数 `varint reg_count` + `ceil(reg_count / 2)` 字节，每字节用低 4 位存偶槽、高 4 位存奇槽，最后一字节的高 4 位在缺少奇槽时填零。编译器从该段恢复寄存器槽数和类型，JIT 据类型选指令。

### DBUG — 调试信息（可选）

`u32 fn_count`，每函数依序编码：

```text
line_count  varint
每行       { block_delta; instr_delta; line_delta; column_delta; file_changed u8; [file_ref varint] }
var_count   varint
每变量     { name pool idx; reg varint }
```

四个坐标差分各用 `svarint32`。每个函数的坐标从零开始，文件初始为空。只有 `file_changed = 1` 时才写 `file_ref`，其中 0 代表无文件，其余值是字符串池下标加一。同一文件的后续行复用文件引用。坐标允许回退，以保留优化重排后的行号、列号与指令位置。

工程内源码的 `file` 字符串使用 `<包名>:/<包相对路径>`，路径分隔符统一为 `/`。调试宿主用这一身份区分不同包和目录中的同名文件。异常栈和符号化输出显示文件名。独立源码片段的行表可记录文件名。

## 外部文件依赖

单独的 ZBC 用于编译器输出、字节码验证和 indexed ZPKG 的散装模块。部署所需的文件依赖由
ZPKG 包内的 [DEPS 段](zpkg.md)记录，packed 和 indexed 包使用同一套依赖描述。

## 指令编码

指令头不含冗余 `type_tag`；寄存器类型统一由 `REGT` 提供（仅 `Convert` 在 `dst` 后显式带 `to_tag: u8`）。无目标寄存器的指令/终结符（`Ret`、`Br`、`FieldSet`、`StaticSet`、`ArraySet`、`StructFieldSetPrim`、`UnpinPtr`）不写占位 `dst`：

```
带 dst 指令：  op:u8  dst:reg_id  ...操作数
无 dst 指令：  op:u8              ...操作数
```

调用类指令的实参列表编码为 `u8 arg_count + reg_id × arg_count`（`wide_regs` 置位时 `u16`，否则 `u8`）。

### 泛型静态接口 Witness

`LoadMethodWitness`（`0xB6`）紧随 `varint` 槽编号。
`CallGeneric` 的类型实参载荷可以在普通类型实参之后附加 `$witness:<函数限定名>`，
共享泛型体按槽读取该函数引用。已有 `$mta:N` 转发可以引用 Witness 槽。

`MethodStructAlloc`（`0xB7`）紧随 `varint` 方法类型形参索引。
VM 根据本次激活的具体结构体描述符，在当前帧清零分配一个结构体槽。描述符的布局提供 GC 引用位图。
类型实参缺失、无法解析或缺少结构体布局时抛出 `MissingSymbolException`。

`StructCopyDynamic`（`0xC4`）把已有的目标槽寄存器放在指令头中，后跟 `reg_id` 源槽寄存器。
它按两个槽共有的结构体布局复制字节和引用叶子，允许把结果写进仍存活的调用方帧。
句柄失效、类型或布局不一致时，在写入前抛出 `InvalidOperationException`。

## 操作码表

头之后的字节列在"操作数"（`tok` = 紧凑 varint token，`pidx` = varint STRS 池索引）。

| 值 | 名 | 操作数 |
|----|----|--------|
| 0x00 | ConstI | `svarint32`（i32） |
| 0x01 | ConstF | `i64`（IEEE754 bits） |
| 0x02 | ConstBool | `u8` |
| 0x03 | ConstStr | `pidx` |
| 0x04 | ConstNull | — |
| 0x05 | Copy | `reg_id src` |
| 0x06 | ConstI64 | `svarint64`（i64） |
| 0x08 | ConstChar | `varint` |
| 0x10–0x14 | Add / Sub / Mul / Div / Rem | `reg_id a, reg_id b` |
| 0x15 | Neg | `reg_id src` |
| 0x18 | Not | `reg_id src` |
| 0x19–0x1B | BitAnd / BitOr / BitXor | `reg_id a, reg_id b` |
| 0x1C | BitNot | `reg_id src` |
| 0x1D–0x1E | Shl / Shr | `reg_id a, reg_id b` |
| 0x1F | ToStr | `reg_id src` |
| 0x30–0x35 | Eq / Ne / Lt / Le / Gt / Ge | `reg_id a, reg_id b`（结果 bool） |
| 0x40 | Br | （无 dst）`blk_id target_block` |
| 0x41 | BrCond | （头 dst = cond）`blk_id true_block, blk_id false_block` |
| 0x42 | Ret | （无 dst）— |
| 0x43 | RetVal | （头 dst = 返回值）— |
| 0x44 | Throw | （头 dst = 异常）— |
| 0x50 | Call | `tok method` + args |
| 0x51 | Builtin | `pidx name` + args |
| 0x52 | VCall | `pidx method, reg_id obj` + args |
| 0x53 | CallNative | `pidx module, pidx type, pidx symbol` + args |
| 0x55 | LoadFn | `tok method` |
| 0x56 | CallIndirect | `reg_id callee` + args |
| 0x57 | MkClos | `tok method` + args（捕获）。闭包一律堆分配 |
| 0x60 | FieldGet | `reg_id obj, pidx field` |
| 0x61 | FieldSet | （无 dst）`reg_id obj, pidx field, reg_id val` |
| 0x62 | StaticGet | `pidx field` |
| 0x63 | StaticSet | （无 dst）`pidx field, reg_id val` |
| 0x70 | ObjNew | `tok class, tok ctor` + args + `u8 tp_count, pidx × tp` + `u8 flags`（`bit0=stack_alloc, bit1=ctor_known`） |
| 0x71 | IsInstance | `reg_id obj, tok class` |
| 0x72 | AsCast | `reg_id obj, tok class` |
| 0x73 | Typeof | `pidx type_name, u8 tp_count, pidx × tp` |
| 0x80 | ArrayNew | `reg_id size, u8 elem_tag, pidx elem_name, u8 flags`（`bit0=stack_alloc, bits1..2=tp_kind`）+ `[tp_kind!=0: varint tp_idx]` |
| 0x81 | ArrayNewLit | args（元素）+ `pidx elem_name` |
| 0x82 | ArrayGet | `reg_id arr, reg_id idx` |
| 0x83 | ArraySet | （无 dst）`reg_id arr, reg_id idx, reg_id val` |
| 0x84 | ArrayLen | `reg_id arr` |
| 0x85 | StrConcat | `reg_id a, reg_id b` |
| 0xA0 | LoadLocalAddr | `reg_id slot`（ref 参数取址） |
| 0xA1 | LoadElemAddr | `reg_id arr, reg_id idx` — `ref arr[i]` 取址 |
| 0xA2 | LoadFieldAddr | `reg_id obj, pidx field` — `ref obj.f` 取址 |
| 0xB0 | DefaultOf | `u8 param_index`（`default(T)`） |
| 0xB1 | Convert | `u8 to_tag, reg_id src`（数值转换） |

## 类型标签

`Convert` 的 `to_tag` 及 `ArrayNew` 的 `elem_tag`（u8）：

```
0x00 Unknown(兼 void)   0x0A F32
0x01 Bool               0x0B F64
0x02 I8   0x03 I16      0x0C Char
0x04 I32  0x05 I64      0x0D Str
0x06 U8   0x07 U16      0x20 Object
0x08 U32  0x09 U64      0x21 Array
```

标签只占 1 字节、不内联类信息；对象的类名、数组的元素类型以独立操作数字段承载（如 `ObjNew` 的 class token、`ArrayNew` 的 elem_name）。

## 版本

**Strict-pin**：reader 仅接受 `major` 与 `minor` 与 writer 完全一致；不为旧 minor 提供兼容。每次 minor bump 后所有既存 `.zbc` 必须重新生成。

触发 **minor** bump：新增 opcode、新增 section、已有 section 字段/语义变化、flag 位语义变化。触发 **major** bump（迄今未发生）：改 magic、改 16B 头字段、改 section 目录条目格式。

bump 的同步清单见[格式 bump：清单与本地验证](../devinfra/format-bump.md)。

## Token 编码

Tokenizable IR 字段（`Call.func` / `LoadFn.func` /
`MkClos.fn_name` / `ObjNew.{class_name, ctor_name}` / `IsInstance.class_name` /
`AsCast.class_name`）以紧凑无符号 LEB128 varint 写入，按奇偶区分本地与跨包引用：

```
0                 UNRESOLVED（占位 / 错误状态）
(local << 1) | 1  intra-module：local = Functions / Classes 插入序索引
(import << 1) + 2 cross-zpkg：import = STRS 池索引
```

Decoder（z42c `ZbcReader` / Rust `z42_zpkg::reader::IdMap`）按值分发：
`0` → `<unresolved>`；奇数 `v` → `local[(v - 1) >> 1]`；非零偶数 `v` → `pool[(v - 2) >> 1]`。

跨包 token 直接引用本模块 STRS 中保存的符号名。包级依赖索引的编码见 [zpkg DEPS](zpkg.md#deps--依赖表)。

**不 tokenize** 的字段：`BuiltinInstr.Name`（closed set runtime 解析）、
`VCallInstr.Method`（receiver-type-dependent，IC 路径）、
`FieldGet/Set.FieldName` / `LoadFieldAddr.FieldName`（同上）、
`StaticGet/Set.Field`（runtime lazy 全局编号）、
`CallNative*.{Module,TypeName,Symbol}`（native interop separate concern）。
这些字段继续以 STRS 池 `varint` idx 编码。
