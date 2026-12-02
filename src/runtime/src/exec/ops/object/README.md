# VM object operations — 引擎无关的对象操作

## 职责

字段、数组、静态字段、值 struct 叶子的读写语义只在这里实现一次；interp（`interp/ops/exec_*`）与 JIT（`jit/helpers/*`）
都是薄适配层：从寄存器取 `&Value`、调本模块、写回寄存器，再把 `OpError` 映射到各自的异常通道。
对象与数组单元格的存储表示（字节布局、8 B 引用字、型参字段的 16 B 单元、打包基元、写屏障）对引擎不可见；对象字段单元的读写本身在 `object/fields.rs`。堆写入与屏障、装箱与快照、数组地址查询由 object 根接口提供；本模块保留 IL 校验、类型解析和帧适配。
不管对象分配与构造器解析（`exec/ops/obj_new.rs`）、虚调用解析（`exec/ops/vcall.rs`）、类型判定（`exec/ops/stringify.rs::isa_td`）。

## 功能索引

| 功能 | 入口 |
|------|------|
| 托管异常物化与内部错误的致命标记 | `error.rs` 的 `OpError`、`OpError::into_exception` |
| 调用的 null 接收者（`VCall` 解析、string builtin 的接收者）、builtin 的 null 实参 | `error.rs` 的 `OpError::null_call` / `null_arg` |
| builtin（返回 `anyhow`）里抛用户异常：`Throw` 原样装进 `anyhow::Error` | `error.rs` 的 `OpError::into_builtin_error`（两引擎出口：`exec::call::builtin_abi::error::raise`；类型化 builtin 经 `From<OpError> for BuiltinError`） |
| `FieldGet` / `FieldSet`（FieldIC、栈对象、`Length` 伪字段、`PinnedView`、装箱 struct、写屏障） | `field.rs` 的 `field_get` / `field_set` |
| JIT 提升快路的字段槽解析（不抛） | `field.rs` 的 `inline_prim_slot` / `inline_ref_slot` |
| `ref obj.f` 的接收者检查与经 ref 读写 | `field.rs` 的 `check_field_addr` / `load_named` / `store_named` |
| VM 自己按槽位写已存在对象的字段（throw 点 `StackTrace`、反射 `SetValue`、反射 `Type`），带写屏障 | `object::store_field_slot` |
| `ArrayGet` / `ArraySet` / `ArrayLen`（堆 / 栈数组、struct 数组元素句柄、写屏障） | `array.rs` 的 `array_get` / `array_set` / `array_len` |
| `ArrayNew` / `ArrayNewLit`（数组模式判定、struct 数组、栈分配、OOM） | `array.rs` 的 `array_new` / `array_new_lit` / `elem_mode` |
| JIT 打包数组 / 引用读快路取数（不抛） | `object::packed_array_data` / `reference_array_data` |
| `Std.Array` 无类型 / 批量原生：`CopyRange`（任意 backing 间，含 struct[] 的装箱 / 拆箱 / 类型检查）、`GetValue` 的元素装箱、`SetValue` 的校验、批量写入后的逐引用槽写屏障 | `array_bulk.rs` 的 `copy_range` / `elem_get_boxed` / `check_untyped_store` / `object::barrier_array_range` |
| `ref arr[i]` 的检查与经 ref 读写 | `array.rs` 的 `check_elem_addr` / `elem_load` / `elem_store` |
| 元素写入后的写屏障（`ArraySet` / 经 ref 写 / `Std.Array.SetValue` 共用，按写原语返回的 `FieldWrite`；装箱 struct 拷进 `struct[]` 按叶子发） | `object::barrier_array_element` |
| `StaticGet` / `StaticSet`（初始化屏障、惰性零值、缺符号确证） | `statics.rs` 的 `static_get` / `static_set` |
| `StructFieldGetPrim` / `StructFieldSetPrim` 的核心与 struct 快照 | `struct_leaf.rs` 的叶子读写、装箱与按名读取；布局查询在 `object/types/named_struct_layout.rs` |

## 基础用法

```rust
// interp 适配（interp/ops/exec_object.rs）
match exec::ops::object::field::field_get(ctx, frame.get(obj)?, name, ic) {
    Ok(v) => { frame.set(dst, v); Ok(None) }
    Err(e) => super::ops::raise(ctx, module, e),   // Ok(Some(exc)) 或 Err(内部错误)
}
// JIT 适配（jit/helpers/object_field.rs）
match exec::ops::object::field::field_get(vm_ctx_ref(ctx), recv, name, ic) {
    Ok(v) => { (*frame).regs[dst as usize] = v; 0 }
    Err(e) => raise(ctx, e),                       // pending 结果 + 返回 1
}
```

新增一种对象 / 数组操作：在本模块写实现与单测，两个引擎各加一个适配；用户可见的异常类与消息只写在 `error.rs`。

内部错误复用执行层的致命标记与栈迹。解释器直接返回错误，JIT 通过 pending 槽传递错误文本。两边都跳过托管处理器。

## 如何测试验证

```bash
(cd src/runtime && cargo test --features z42-test-fixtures --lib exec::ops::object::)   # 本模块单测
./xtask test e2e --dir exceptions        # objops_errors.z42 / null_receiver_call.z42：interp 与 JIT 逐条对照异常类与消息
./xtask test runtime                     # 含两侧适配层的映射单测
```

## 关联文档

- 机制：[interp / JIT 语义单一真相源 · 对象操作：objops](../../../../../../docs/internals/src/runtime/interp-jit-semantics.md#对象操作objops)
- [对象 ABI 和存储布局](../../../../../../docs/internals/src/runtime/object-abi.md)

## 待办

- `obj_new`、闭包环境数组、反射的普通对象字段读取仍直接读槽；装箱 struct 读取和写屏障在本模块共享（`SetValue` 走 `object::store_field_slot` / `object::try_store_array_element`，批量拷贝走 `object::barrier_array_range`）。
- `Std.Array` 的脚本泛型算法（`Fill` / `Reverse` / `IndexOf` …）在 struct[] 上不可用：擦除体里 `ArrayGet` 给的是元素句柄
  （别名），见 internals `struct-value-semantics.md` 的「待办」。

## 核心文件

| 文件 | 职责 |
|------|------|
| `mod.rs` | 模块入口与再导出 |
| `error.rs` | `OpError` / `Throw` / `ArrayOp`、消息文本、物化 |
| `field.rs` | 实例字段 |
| `array.rs` | 数组 |
| `array_bulk.rs` | `Std.Array` 的无类型 / 批量原生 |
| `statics.rs` | 静态字段 |
| `struct_leaf.rs` | 值 struct 叶子与快照 |
| `object_ops_tests.rs` | 单测 |
| `array_bulk_tests.rs` | `array_bulk` 单测（含老 struct[] 收年轻叶子的 minor 存活对照） |
| `write_barrier_tests.rs` | VM 自己的写入点（throw 点 `StackTrace`、反射 `SetValue`、装箱 struct 拷进 `struct[]`）往老对象 / 老数组写年轻引用后记忆集不变量成立、年轻对象熬过 minor |
