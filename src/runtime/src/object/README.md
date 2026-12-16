# object/

## 职责

定义值与托管对象的内存表示、布局计算和存储原语。包内静态声明由 z42-zpkg 描述，类型注册、身份分配和派发缓存由 VM 链接状态持有。

## 功能索引

- `value/`：Value、`payloads.rs` 中的引用/pin/闭包载荷、原子单元、引用字、型参单元、struct blob、纯值种类名称，以及 context-free 格式化和盒装值哈希。
- `types/`：TypeDesc 形状、字段、对象/struct 布局、元素类型及泛型实参句柄。
- `protocol.rs`：GetType、默认文本和 Type 构造的只读能力契约；上下文和错误域由调用者指定，不依赖执行层实现。
- `heap_access.rs`：显式接收 Heap 的字段、数组和 struct 写入及插入屏障，不接收 VmContext 或执行错误。
- `struct_access.rs`：接收已解析类型的 struct 装箱（`fill_boxed_struct` 整段写入；普通布局可由调用方在锁内用 `write_plain_blob` 直接写）、盒与数组元素快照，不解析类型或访问帧。`types/layout.rs` 另持有 `StructTypeCell`：`StructAlloc` 站点第一次执行时发布一次的描述符。
- `header/`：区块头、标记位、强/弱句柄与 generation 快照。
- `storage.rs` / `fields.rs` / `owned_object.rs`：对象及堆外对象存储、字段访问与引用遍历；`monitor.rs`、`reflected_type.rs` 与 `continuation.rs` 分别定义同步状态（Monitor 的所有权转换）、反射类型载荷与异步挂起帧托管对象（`$Continuation`）。
- `array/`：数组描述符、元素、视图及排序/检索原语。
- `string/`：不可变字符串句柄、字符索引与 ASCII 集合字节扫描（长串 SSE2 / 标量回落）。

## 基础用法

对象能力契约通过 `object::ObjectProtocol` 消费；`protocol.rs` 为私有实现，调用方不引用其文件路径。

跨模块使用值、类型、数组和托管句柄时，从 `crate::object::{Value, TypeDesc, ScriptObject, ArrayObject, Str, ObjRef, ArrRef}` 等根入口导入。GC 读取区块布局、标志位和载荷指针时使用 crate 内部入口 `crate::object::header`。区块头和句柄的实现文件由该入口管理。
字符串的字符长度、字符查询和字符区间到字节区间的换算由 `object::string::{char_len, char_at, byte_range}` 提供。64 位 JIT 从 `object::string::jit_layout` 读取字符串块的布局常量。
格式化与哈希的 crate 内部实现位于 `value/format.rs` 与 `value/boxed_hash.rs`，由执行层和 builtin 共同消费。对象和数组引用的身份哈希由堆块句柄计算，供 `Std.Object` 和 struct 引用字段共用。
GC 仍负责 chunk 分配、回收、代数及弱句柄的 chunk epoch 校验；需要堆或运行期服务的既有调用由分层基线持续约束。
协议实现由 corelib 提供并在 VM 装配时注入 Core；worker 共享所属 Core 的表。托管 ToString 调用、异常处理和默认文本的 GC 物化仍归 exec，具体机制见 [VM 总体架构](../../../../docs/internals/src/runtime/vm-architecture.md)。

## 如何测试验证

在仓库根运行 `./xtask test runtime`。单跑对象用例可用：

```bash
(cd src/runtime && cargo test object:: -- --test-threads=1)
```

命名 struct 字段的布局查询通过 `object::named_struct_layout` 调用，按类型描述重建字段偏移并核对已交付的布局。

## 关联文档

内存契约见 [对象与值的表示 ABI](../../../../docs/internals/src/runtime/object-abi.md)，分配与句柄存活协议见 [GC 子系统](../../../../docs/internals/src/runtime/gc.md)。

## 核心文件

`tests.rs` 验证整个 object 的默认值、布局、引用追踪与表示契约，不以 types 命名覆盖其它子模块的用例。

对象存储实现模块保持私有，消费者从 object 根导入，不引用 storage、fields、heap_access 或 struct_access 等物理文件路径。
`store_field_access/store_field_slot`、`store_array_element/try_store_array_element` 和 struct 叶子写入接口完成存储与插入屏障；批量拷贝使用 `barrier_array_range`。typed 与 untyped 数组写入保持不同的校验契约。
`box_struct` 接收 Heap 和已解析的 TypeDesc；`snapshot_struct_box/snapshot_struct_element` 返回独立快照。字段缓存、类型加载、初始化与托管异常仍由执行层处理，不向对象接口传入整个 VM。

`object/mod.rs` 按名称列出跨模块接口。移动实现时，只需在所属子目录的 `mod.rs` 更新同名导出。新增公开项时，在预期暴露它的入口显式列名。`object::value::Value` 与 `object::Value` 指向同一类型，`object::array::ArrayObject` 与 `object::ArrayObject` 同理。ABI 布局、对象访问、引用字、数组及字符串测试与实现同目录。
