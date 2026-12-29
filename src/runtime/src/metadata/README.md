# metadata — 运行期元数据

## 职责

保存每台 VM 的链接定义、身份表、类型组装结果与解析缓存。静态定义来自 z42-zpkg 的 PackageImage，对象形状和布局由 object 提供。

## 功能索引

| 入口 | 职责 |
|---|---|
| `statics/` | 静态字段存储、初始化事实、代际与屏障纪元；执行与等待归 exec/init |
| `builtin_catalog.rs` | 纯名称、BuiltinId 与 frameless 查询；默认不可变目录跨 VM 共享，不接收执行回调 |
| `state.rs` | `MetadataState`：入口 module、身份表与静态初始化事实，每 VM 创建、跨 worker 共享；`ThreadMetadataState` 将名称绑定与 TypeQueries 分开，后者保存 ISA 查询结果，显式模块重载经 `invalidate_all` 一同失效 |
| `Module` / `Function` | 静态定义的链接投影、写时复制和 VM 站点状态 |
| `ids/` | token、FnId / TypeId、函数/类型/字符串表与只追加分段表 |
| `types/registry.rs` | 按基类优先顺序构建包内类型描述符，校验值类型布局 |
| `types/declared_methods.rs` | 分离构造器，同步收集方法全名与静态标记，补齐泛型共享方法 |
| `types/inheritance.rs` | 初次链接与跨包补全共用的字段和虚表合并、接口槽及泛型继承 |
| `types/embedded_unions.rs` | 验证内联 union 的布局，在初次链接与继承补全时组合引用区域 |
| `types/constraints.rs` | 泛型类型约束验证 |
| `reflection.rs` | 每 VM 的反射 Type 弱缓存和方法投影身份 |
| `resolve.rs` | 每函数预链接与 ResolvedTokens 侧表 |
| `suspend_liveness.rs` | 基于 IR CFG 与 `ExceptionEntry` 的惰性挂起点存活寄存器反向分析缓存 |
| `dispatch/` | VCall / Field IC、IsaCache、接收者与函数身份/arity、构造/ISA 的纯事实查询及原子发布 |

## 基础用法

身份表从 `z42::metadata::ids` 导入；运行期 token 位于其 `tokens` 模块。
加载编排调用 types 模块的 `build_type_registry` 和 `verify_constraints`，执行准备调用 `resolve::resolve_module`（经 `ResolveServices` 最小视图：身份查询在此、加载结算归 vm 组合层）；加载时序由调用方保持。派发查询传入显式表、描述符或缓存引用；不接受 VmContext，不执行代码、物化异常、加载包或等待初始化。

包登记将模块字符串池交给 VM 的字符串表。有字符串常量的函数按表内偏移更新操作数，其余函数继续共享包映像中的定义。

## 如何测试验证

仓库根运行 `./xtask test runtime`。单独验证本模块：

```bash
(cd src/runtime && cargo test --workspace metadata:: -- --test-threads=1)
```

## 关联文档

身份的作用域与链接流程见 [VM 总体架构](../../../../docs/internals/src/runtime/vm-architecture.md)，缓存发布协议见 [内联缓存](../../../../docs/internals/src/runtime/inline-cache-publication.md)。

## 核心文件

`mod.rs` 汇总链接对象；`function.rs`、`lowered_ir.rs`、`module.rs`、`sites.rs` 与 `suspend_liveness.rs` 保存 VM 侧定义与惰性降级 IR 缓存（`CachedIrFunction`），供 `z42-interp` 经 `DispatchService::prepare_function` 借用。子目录的实现及原有测试同目录组织。

包登记完成一次精确基类修正后，后续登记复用已发布的类型与基类描述符作为比较基线。更换任一描述符都会重新检查布局。泛型擦除回退单独解析其基类链。
