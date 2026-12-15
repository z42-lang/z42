# 泛型接口的方差

方差决定能否把一个闭合接口的值赋给同一接口的另一种实例化。假设 `Dog` 继承 `Animal`，可以按下表判断方向。

| 类型参数的用途 | 方向 | 可以赋值的例子 |
|---|---|---|
| 只返回 `T` | 协变 | `ISource<Dog>` → `ISource<Animal>` |
| 只按值接收 `T` | 逆变 | `ISink<Animal>` → `ISink<Dog>` |
| 既读又写 `T` | 不变 | `IStore<Dog>` 只能保持 `Dog` |

只读来源返回的每只狗都可以当作动物使用。接受任何动物的接收器也能接受狗。若允许把可读写的狗集合当作动物集合，就可能写入一只猫，所以这两种方向不能同时放宽。

## 推断规则

编译器根据成员签名推断接口形参的方向。仅作返回值时支持协变，仅作按值参数时支持逆变。
同一泛型接口的闭合实例可以逐位转换。相同实参保持原类型，不变形参要求实参相同。
改变的实参须为具名引用类型，并满足该形参的方向。闭合泛型引用类也可沿名义继承关系
转换到非泛型或闭合泛型基类，例如 `ISource<Box<Cat>>` 到 `ISource<Animal>`，前提是 `Box<Cat>` 继承 `Animal`。
泛型基类的实参必须与继承声明逐层代换的结果完全一致；泛型类自身仍不变。
没有 `where` 约束的泛型方法也按签名分析接口形参；方法自己的形参与被遮蔽的同名接口形参分别处理。
有方法级约束的接口继续按不变处理。
父接口的类型完全固定时（例如 `ITag` 或 `ILabel<int>`），继承不影响推断。
如果父接口使用了子接口的某个类型形参，该形参保持不变；其他形参仍按成员签名推断。
例如 `IChild<C,T> : IBase<C>` 的 `C` 不变，`T` 可以协变或逆变。

## 示例

```z42
class Animal {}
class Dog : Animal {}
interface ISource<T> { T Read(); }
interface ISink<T> { void Write(T value); }
interface IMap<TIn,TOut> { TOut Apply(TIn value); }

void Use(ISource<Dog> dogs, ISink<Animal> animals, IMap<Animal,Dog> map) {
    ISource<Animal> source = dogs;  // 协变
    ISink<Dog> sink = animals;      // 逆变
    IMap<Dog,Animal> both = map;     // 在两位上分别应用逆变与协变
}
```

## 适用位置

声明初始化、赋值、返回和目标签名已确定的按值传参可以使用这类转换。传参包括命名实参、
省略可选参数的调用和构造器调用。调用通过转换得到的接口时，
仍使用源接口选中的实现。同一规则适用于从依赖包导入的接口。值类型实参只能原样保留。
普通静态方法和自由函数可以按值参数采用的不同闭合接口实例重载。精确匹配优先，按值的方差转换也可参与候选选择。
`ref` 传参要求左值类型与代换后的形参类型相同，因为被调用方可以写回调用方的变量。
例如 `IWriter<int>.Write(ref int)` 不接受 `ref string`。

参见[泛型类型](generic-types.md)、[接口继承](interfaces.md)与[重载决议](overload-resolution.md)。
