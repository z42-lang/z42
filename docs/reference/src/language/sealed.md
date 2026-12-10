# sealed 修饰符

`sealed` 封闭一个**类**（不可被继承）或一个**虚方法**（不可被再 override）。语义与 C# 一致——
`sealed` 是其它语言 `final`（Java / Kotlin / Swift / C++）的对应物；**z42 没有 `final` 关键字**。

## 语法

### sealed 类

```z42
public sealed class Cat : Animal {   // Cat 不可被继承
    public override string Name() => "Cat";
}

class Kitten : Cat {}   // ✗ E0427：cannot inherit from sealed class `Cat`
```

`sealed` 只禁止**类继承**，不禁止**实现接口**：

```z42
sealed class A : IFoo { public void F() {} }   // ✓ 合法
```

### sealed 方法

`sealed` 用在一个 override 上，封死后续 override：

```z42
class Base   { public virtual void M() {} }
class Mid    { public sealed override void M() {} }   // 到此为止
class Leaf : Mid { public override void M() {} }      // ✗ E0428：cannot override sealed method `M`
```

### 简写：方法上单写 `sealed`（z42 扩展）

z42 方法默认非虚，一个不 override 任何东西的方法本就不可被 override——对它 `sealed` 无意义。
因此**方法级 `sealed` 必然是 override**，`override` 可省：

```z42
class Dog : Animal {
    public sealed void Sound() => "Woof";   // 等价 `sealed override`，必须匹配基类 virtual
}
```

- 单写 `sealed` **等价** `sealed override`（绑定为对基类 virtual 的 override + 封死）。
- 仍接受显式 `sealed override`（C# 代码可原样粘贴）；`override` 视为允许的冗余。
- 这是 z42 相对 C# 的**单向超集**：C# 里裸 `sealed` 方法非法，z42 接受它作简写。

## 强制规则（语义检查）

| 情形 | 诊断 |
|------|------|
| 类继承一个 sealed 类 | **E0427** cannot inherit from sealed class |
| override 一个 sealed（override）方法 | **E0428** cannot override sealed method |
| 方法级 `sealed`（含简写）无匹配基类 virtual | **E0429** sealed method must override a base virtual method |

这些规则同样适用于从依赖包导入的类和方法。

## 反射

- `Type.IsSealed` 查询类是否为 sealed。
- `MethodInfo.IsSealed` 查询方法是否为 sealed。sealed override 也是虚方法。

## 去虚化

当接收者的类型或覆盖方法已经封闭，编译器可以将目标已知的虚调用转换为直接调用。调用的目标和可观察行为保持一致。
