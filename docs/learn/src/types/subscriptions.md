# 回调与多播订阅

当数值发生变化时，记录日志和刷新显示可以由不同的代码负责。调用方把要执行的代码作为
**回调**交给发布者。本章从一个按钮入手，演示怎样接收回调、通知多个订阅者，以及怎样退订。

## 一个回调还是多个订阅者

委托字段保存一个回调。需要多个回调时，创建多播对象，用 `+=` 或 `Subscribe` 注册处理器。
两种写法都能拿到退订凭据。

```z42
// examples/types/subscriptions/events/events.z42
{{#include ../../../../examples/types/subscriptions/events/events.z42:decl}}
```

| 字段类型 | 能挂几个 | 触发 |
|---|---|---|
| `MulticastAction<..>`（0–4 参）/ `MulticastFunc<..>` / `MulticastPredicate<..>`（1–4 参） | 任意多个 | `X.Invoke(args)`，没人挂就什么都不做 |
| `Action<T>` / `Func<..>` / `Predicate<T>` | 至多一个 | 先取到局部变量再查空 |

多播对象在字段声明中初始化。调用 `Invoke` 时会按订阅顺序调用处理器。

```z42
// examples/types/subscriptions/events/events.z42
{{#include ../../../../examples/types/subscriptions/events/events.z42:multi}}
```

```console
{{#include ../../../../examples/types/subscriptions/events/run.console:multi}}
```

单播字段默认是 `null`。调用前先把它读到局部变量并查空，用赋值安装回调，用 `null` 清除。

```z42
// examples/types/subscriptions/events/events.z42
{{#include ../../../../examples/types/subscriptions/events/events.z42:uni}}
```

```console
{{#include ../../../../examples/types/subscriptions/events/run.console:uni}}
```

## 管理多播订阅

### 显式退订

`Subscribe` 返回一个 `IDisposable` 退订凭据。保存它，想退订时调用 `Dispose()`。

```z42
// examples/types/subscriptions/multicast/multicast.z42
{{#include ../../../../examples/types/subscriptions/multicast/multicast.z42:token}}
```

```console
{{#include ../../../../examples/types/subscriptions/multicast/run.console:token}}
```

### 离开作用域时退订

把订阅凭据交给[异常处理里讲的 `using`](exceptions.md#离开作用域时释放资源)，退出作用域时就会自动退订。

```z42
// examples/types/subscriptions/multicast/multicast.z42
{{#include ../../../../examples/types/subscriptions/multicast/multicast.z42:scoped}}
```

```console
{{#include ../../../../examples/types/subscriptions/multicast/run.console:scoped}}
```

### 处理订阅者抛出的异常

默认是**首抛即停**（原异常直接抛出来）。传 `continueOnException: true` 则全部跑完，
最后用一个 `MulticastException` 把账报清楚：

```z42
// examples/types/subscriptions/multicast/multicast.z42
{{#include ../../../../examples/types/subscriptions/multicast/multicast.z42:continue}}
```

```console
{{#include ../../../../examples/types/subscriptions/multicast/run.console:continue}}
```

`Failures` 与 `FailureIndices` 是两条**平行数组**：用同一个下标去两边取，就知道第几号
处理器抛了什么。`MulticastFunc` / `MulticastPredicate` 抛的是带值的版本，`Results` 里
失败的位置放的是默认值。

### 单次订阅与弱引用订阅

订阅时可以包一层**策略**，走 `SubscribeAdvanced`：

```z42
// examples/types/subscriptions/multicast/multicast.z42
{{#include ../../../../examples/types/subscriptions/multicast/multicast.z42:once}}
```

```console
{{#include ../../../../examples/types/subscriptions/multicast/run.console:once}}
```

`OnceRef` 是**这一个订阅**响一次就失活，别的订阅不受影响。另外还有 `WeakRef`（处理器的
宿主对象被回收后自动失活，用来避免「忘了退订导致对象一直活着」）和 `CompositeRef`
（把两种叠加）。这三种都能链着写：`bus.SubscribeAdvanced(handler.AsOnce())` /
`.AsWeak()` / `.AsOnceWeak()`——不用手写 `new`。

> 注意 `Count` 是**方法** `Count()` 不是属性；包装策略走的是 `SubscribeAdvanced` 而不是
> `Subscribe` 的重载。完整 API 见
> [委托与事件](https://z42-lang.github.io/z42/reference/language/delegates-events.html)。

## 小结

- 一个回调用 `Action`、`Func` 或 `Predicate` 字段保存，调用前先查空。
- 多个订阅者用多播对象管理。注册得到的凭据可以显式释放，也可以交给 `using` 自动释放。
- 需要继续通知其余订阅者时，用 `continueOnException` 收集异常。单次和弱引用策略在注册时指定。

接下来学习[组织代码](organization.md)，把声明和调用分到不同文件里。
