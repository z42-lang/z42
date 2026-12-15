# 反射入门

假设程序运行时才知道要处理哪个类型。**反射**让你询问这个类型有哪些字段、方法和属性，
并据此读写字段、调用方法或创建实例。本章从一个账户类出发，先查它有什么，再调用它的方法。

反射的类型分两处：`Std.Type` 可直接使用，描述成员的 `FieldInfo`、`MethodInfo` 等在
`Std.Reflection`。完整成员列表见语言参考的 [`Type`](https://z42-lang.github.io/z42/reference/stdlib/core.Type.html)
和 [`MemberInfo`](https://z42-lang.github.io/z42/reference/stdlib/core.MemberInfo.html)。

## 拿到一个类型：`typeof` 与 `GetType()`

`typeof(T)` 用于编译期就知道的类型，`obj.GetType()` 用于手上只有一个对象的时候。
两者给的是同一个东西——`Std.Type`：

```z42
// examples/types/attributes-reflection/handles/handles.z42
{{#include ../../../../examples/types/attributes-reflection/handles/handles.z42:handle}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/handles/run.console:handle}}
```

`Name` 是简单名，`FullName` 带上命名空间。同一个类型无论从哪个入口拿到，**用 `==` 比是相等的**。

### 名字用的是包装类型的拼写

反射报的名字不是你写的关键字——`int` 的 `Name` 是 `Int32`：

```z42
// examples/types/attributes-reflection/handles/handles.z42
{{#include ../../../../examples/types/attributes-reflection/handles/handles.z42:names}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/handles/run.console:names}}
```

写断言前先记住这张对照，否则会白找半天：

| 你写的 | `Name` | `FullName` |
|---|---|---|
| `int` | `Int32` | `Std.Int32` |
| `string` | `String` | `Std.String` |
| `double` | `Double` | `Std.Double` |
| `bool` | `Boolean` | `Std.Boolean` |
| `object` | `Object` | `Std.Object` |
| `int[]` | `Int32[]` | `Std.Int32[]` |
| `List<int>` | `List` | `Std.Collections.List<Std.Int32>` |
| 自己的 `Shop.Product` | `Product` | `Shop.Product` |

`typeof(int)` 与 `(5).GetType()` 是同一个类型身份，所以上面最后一行是 `true`。

泛型也一样：`typeof(List<int>)` 与 `new List<int>().GetType()` 相等，不管对象是在哪个包里 `new` 出来的，
还是经 `Activator.CreateInstance` / `MakeGenericType` 反射造出来的。构造类型的 `BaseType`、
`GetInterfaces()`、字段与方法的类型都带着实参（`Box<int>` 的 `T V` 字段报 `Std.Int32`）。

### 问这个类型是什么形状

一组谓词回答「它是类还是值类型、是不是枚举、是不是数组」：

```z42
// examples/types/attributes-reflection/handles/handles.z42
{{#include ../../../../examples/types/attributes-reflection/handles/handles.z42:shape}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/handles/run.console:shape}}
```

常用的还有 `IsInterface` / `IsAbstract` / `IsSealed` / `IsRecord` / `IsGenericType`。

> ⚠️ `string` 的 `IsPrimitive` 是 `false`（和 C# 一致）——它是引用类型，不是基元。

### 按名字找类型

名字只有在运行时才知道（比如从配置文件读来）时，用 `Type.GetType`，找不到给 `null`：

```z42
// examples/types/attributes-reflection/handles/handles.z42
{{#include ../../../../examples/types/attributes-reflection/handles/handles.z42:byname}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/handles/run.console:byname}}
```

## 查一个类型有哪些成员

四个枚举方法，各自返回一个数组。下面这个类贯穿本节：

```z42
// examples/types/attributes-reflection/members/members.z42
{{#include ../../../../examples/types/attributes-reflection/members/members.z42:decl}}
```

`GetFields()` 给出实例字段与静态字段，**含私有字段**，继承来的排在前面：

```z42
// examples/types/attributes-reflection/members/members.z42
{{#include ../../../../examples/types/attributes-reflection/members/members.z42:fields}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/members/run.console:fields}}
```

注意 `Bank` 这个自动属性的后备字段**没有**出现——它是编译器合成的，反射把它藏起来了。

`GetMethods()` 给出方法，包括从 `Object` 继承来的四个，以及属性访问器 `get_X` / `set_X`：

```z42
// examples/types/attributes-reflection/members/members.z42
{{#include ../../../../examples/types/attributes-reflection/members/members.z42:methods}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/members/run.console:methods}}
```

`GetProperties()` 把那些访问器归并成属性视图——有 getter 就可读，有 setter 就可写。
索引器 `this[...]` 也是属性（名字固定 `Item`）：`GetIndexParameters()` 查索引形参，
`GetValue(obj, new object[]{ i })` / `SetValue(obj, new object[]{ i }, v)` 带索引实参读写：

```z42
// examples/types/attributes-reflection/members/members.z42
{{#include ../../../../examples/types/attributes-reflection/members/members.z42:props}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/members/run.console:props}}
```

`GetConstructors()` 单独一份，**构造器不在 `GetMethods()` 里**。每个形参的名字和类型都查得到：

```z42
// examples/types/attributes-reflection/members/members.z42
{{#include ../../../../examples/types/attributes-reflection/members/members.z42:ctors}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/members/run.console:ctors}}
```

## 读写字段、调用方法、造实例

拿到 `FieldInfo` / `MethodInfo` 之后就能动真格了。先是字段——`GetValue` / `SetValue`
直接读写那个槽，不经过属性访问器：

```z42
// examples/types/attributes-reflection/invoke/invoke.z42
{{#include ../../../../examples/types/attributes-reflection/invoke/invoke.z42:field}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/invoke/run.console:field}}
```

**写不进去的值会抛异常，而且字段保持原值**——不会悄悄写进去半个：

```z42
// examples/types/attributes-reflection/invoke/invoke.z42
{{#include ../../../../examples/types/attributes-reflection/invoke/invoke.z42:badwrite}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/invoke/run.console:badwrite}}
```

`int` / `bool` / `double` / `struct` 字段**永不接受 `null`**（和编译期同一条规则）；
引用类型字段写 `null` 则完全合法。

属性用同名的一对方法，走的是 getter / setter：

```z42
// examples/types/attributes-reflection/invoke/invoke.z42
{{#include ../../../../examples/types/attributes-reflection/invoke/invoke.z42:prop}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/invoke/run.console:prop}}
```

调用方法用 `Invoke(接收者, 实参数组)`。静态方法的接收者传 `null`；实参按声明顺序放进
`object[]`；`void` 方法返回 `null`：

```z42
// examples/types/attributes-reflection/invoke/invoke.z42
{{#include ../../../../examples/types/attributes-reflection/invoke/invoke.z42:call}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/invoke/run.console:call}}
```

造实例有两条路：无参构造用 `Activator.CreateInstance(t)`，带参构造用
`ConstructorInfo.Invoke(实参数组)`：

```z42
// examples/types/attributes-reflection/invoke/invoke.z42
{{#include ../../../../examples/types/attributes-reflection/invoke/invoke.z42:create}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/invoke/run.console:create}}
```

> 反射调用比直接写 `a.Deposit(50)` 慢得多，也绕过了编译器的检查（参数个数不对只能等到
> 运行时抛异常）。它的用处是**类型在编译期还不知道**的场合；知道类型就直接调。

## `methodof`：精确指代一个方法

`typeof(T)` 指代一个类型，`methodof` 指代一个**方法**，求值同样得到一个 `MethodInfo`。
括号里写参数类型列表，重载也能指得一清二楚：

```z42
// examples/types/attributes-reflection/methodof/methodof.z42
{{#include ../../../../examples/types/attributes-reflection/methodof/methodof.z42:decl}}
```

```z42
// examples/types/attributes-reflection/methodof/methodof.z42
{{#include ../../../../examples/types/attributes-reflection/methodof/methodof.z42:use}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/methodof/run.console:use}}
```

拿到的就是上一节那个 `MethodInfo`，形参能查、能 `Invoke`：

```z42
// examples/types/attributes-reflection/methodof/methodof.z42
{{#include ../../../../examples/types/attributes-reflection/methodof/methodof.z42:invoke}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/methodof/run.console:invoke}}
```

它的价值是**把运行期的静默失效变成编译期报错**：上一节那种「枚举 `GetMethods()` 再按
字符串名筛」的写法，方法改名、签名变了都只能等到运行期才发现；`methodof` 会在引用点当场报错。
没有重载时参数列表可以省，但**一旦有重载就必须写**，否则报错——它绝不替你猜一个。

必须写成 `类型.成员` 的形式，自由函数指不了：

```z42
// examples/types/attributes-reflection/methodof/free.z42
{{#include ../../../../examples/types/attributes-reflection/methodof/free.z42}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/methodof/run.console:free}}
```

## 成员的家谱：`MemberInfo` 与它的家族

前面拿到的 `FieldInfo` / `MethodInfo` / `PropertyInfo` / `ConstructorInfo` /
`ParameterInfo` 全都是同一个基类 **`MemberInfo`** 的子类（`Std.Type` 自己也是）。
基类上有一张所有成员共通的面孔：`Name`、`MemberType`（种类）、
`DeclaringContext`（声明上下文）、attribute 查询（`GetAttributes` /
`GetAttribute`，字段那节的用法对所有成员都成立）。

下面这个类贯穿本节：

```z42
// examples/types/attributes-reflection/family/family.z42
{{#include ../../../../examples/types/attributes-reflection/family/family.z42:decl}}
```

### 一口报种类：`MemberType`

`GetMembers()` 返回的总汇数组里混装着五种成员，不用写一串 `is` 判断，
`MemberType` 直接给种类（`MemberTypes` 枚举：`Field` / `Method` / `Property` /
`Constructor` / `Parameter` / `TypeInfo` / `NestedType`）：

```z42
// examples/types/attributes-reflection/family/family.z42
{{#include ../../../../examples/types/attributes-reflection/family/family.z42:kinds}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/family/run.console:kinds}}
```

注意 `Sides` 继承自 `Shape` 也照样出现在 `Square` 的总汇里——继承成员一并给出。

### 声明上下文：`DeclaringContext`

「这个成员是谁声明的？」——字段、方法报**声明它的类型**（继承成员指回基类声明者，
和 C# 的 `DeclaringType` 同语义）；**参数**报的是声明它的**方法**而不是类型；
`typeof` 拿到的 `Type` 自己报嵌套外围类型。参数还有个类型化捷径 `Method`，
直接拿到宿主的 `MethodBase`：

```z42
// examples/types/attributes-reflection/family/family.z42
{{#include ../../../../examples/types/attributes-reflection/family/family.z42:context}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/family/run.console:context}}
```

### 属性背后的访问器

属性那一节说过 `GetMethods()` 里能看到 `get_X` / `set_X`——
`GetGetMethod()` / `GetSetMethod()` 把它们作为真正的 `MethodInfo` 交给你
（只读属性没有 setter，返回 `null`）。例子里的 `.Expect("理由")` 是可空结果的
惯用解法：`GetGetMethod()` 的返回类型带 `?`，不检查就解引用会被 `E0478`
当场拦下——

```z42
// examples/types/attributes-reflection/family/family.z42
{{#include ../../../../examples/types/attributes-reflection/family/family.z42:accessors}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/family/run.console:accessors}}
```

`E0478` 拦的就是这种写法（下面这个文件故意编不过）：

```z42
// examples/types/attributes-reflection/family/null-deref.z42
{{#include ../../../../examples/types/attributes-reflection/family/null-deref.z42}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/family/run.console:null-deref}}
```

`.Expect("理由")` 带着理由做**真检查**：值非空原样通过，为 null 当场抛出、
理由进消息——等于一行完成「我确信它非空，错了你来找我」。

## 直接读写已知字段和属性

在 `main.z42` 里用 `fieldof` 取得字段描述，用 `propertyof` 取得属性描述。两次 `SetValue` 都传入同一个 `card`，所以可以从同一对象读回编号和姓名。

```z42
// examples/types/attributes-reflection/direct/main.z42
{{#include ../../../../examples/types/attributes-reflection/direct/main.z42}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/direct/run.console}}
```

字段和属性各用自己的关键字。成员改名时，编译器会检查这里的引用。

## 按签名查找方法

知道方法名和参数类型时，可以用 `GetMethod`。下面查找 `Holder` 的无参方法 `Helper`。如果方法带参数，在名字后面依次传入 `typeof(int)` 这样的类型。匹配失败会返回 `null`。要按自己的条件筛选多个候选时，仍可枚举 `GetMethods()`。

```z42
// examples/types/attributes-reflection/lookup/lookup.z42
{{#include ../../../../examples/types/attributes-reflection/lookup/lookup.z42:code}}
```

```console
{{#include ../../../../examples/types/attributes-reflection/lookup/run.console}}
```

要在代码里精确指代一个方法，优先用上面的 `methodof`——它是编译期检查的。

## 小结

- **反射**读的是类型自带的元数据：`typeof(T)` / `obj.GetType()` 拿 `Std.Type`，
  `Type.GetType("名字")` 按名字查（找不到给 `null`）。
- 反射报的名字是包装类型的拼写（`int` → `Int32`），写断言前先对一眼。
- 四个枚举方法：`GetFields()`（含私有与静态、藏起自动属性的后备字段）/ `GetMethods()`
  （含继承与访问器、**不含构造器**）/ `GetProperties()` / `GetConstructors()`；
  `GetMembers()` 是总汇（字段、方法、属性、构造器、嵌套类型，按这个顺序）。
- 所有 `*Info` 共享 `MemberInfo` 基类：`Name` / `MemberType` 报种类 /
  `DeclaringContext` 报声明者（继承成员指回基类，参数报宿主方法，`p.Method` 取宿主）；
  `GetGetMethod()` / `GetSetMethod()` 拿属性访问器的 `MethodInfo`。可空结果直接
  解引用会被 `E0478` 拦，惯用解法 `.Expect("理由")`。
- 能动真格：`FieldInfo.GetValue` / `SetValue`、`PropertyInfo` 同名的一对、
  `MethodInfo.Invoke(接收者, object[])`、`Activator.CreateInstance` 与
  `ConstructorInfo.Invoke`。写不进去的值会抛异常且**字段保持原值**。
- `methodof(类型.成员(参数类型))` 在编译期就把方法钉住，比按字符串名筛安全；自由函数指不了。

下一页用[自定义特性](attributes.md)给成员加上可查询的数据，并从这些数据生成一张命令表。
