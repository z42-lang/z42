# 重载决议

类或结构体中的同名方法可以用参数类型或 `ref` 传递方式区分，即使参数个数相同。

```z42
class Handler {
    public static void Handle(int n)    { Console.WriteLine($"int {n}"); }
    public static void Handle(string s) { Console.WriteLine($"string {s}"); }
}

class Vec {
    public int X;
    public Vec(int x) { X = x; }
    // 两个加法重载的第二个参数类型不同
    public static Vec operator +(Vec a, Vec b)      { return new Vec(a.X + b.X); }
    public static Vec operator +(Vec a, int scalar) { return new Vec(a.X + scalar); }
}
```

调用点按实参类型和传递方式选择重载。

1. **适用性**要求参数个数匹配、实参类型可转换为形参类型，且调用处的 `ref` 与形参一致。
2. **最具体优先**：精确匹配优于加宽 / 装箱匹配；候选 A 若在每个参数位上都不差于 B、
   且至少一处更精确，则 A 胜出。
3. 适用集为空 → 编译错误（找不到该方法）；无法分出唯一最优 → 歧义重载 `E0425`，
   需要显式转换或改用命名实参消歧。

命名实参与省略的默认实参都参与选重载，规则见[命名实参](named-arguments.md)。

`Handle(int)` 和 `Handle(ref int)` 可以同时声明。`Handle(n)` 选择值参数版本，
`Handle(ref n)` 选择引用参数版本。导入其它包的方法时使用相同的规则。

## 不算合法重载的两种写法

只在**可空性**或**类型别名**上不同的两个签名，归一后是同一个类型，按重复声明报 `E0408`：

```z42
class C {
    public int F(int a) { return a; }
    public int F(Int32 a) { return a; }   // E0408，Int32 与 int 表示同一类型
}
```

`F(string)` 与 `F(string?)` 同理。

## `virtual` / `override`

`override` 方法的形参类型和传递方式必须与被覆盖的虚方法一致。基类即使声明了其它参数个数相同的重载，
子类的 `override` 也会正确接管对应那一个重载的虚表槽位。

## 上溯匹配：子类 → 基类 / 接口

实参可以是形参类型的**派生类**或**实现类**，重载决议会沿继承链与接口表判定：

```z42
interface IMark { void Mark(); }
class A { }
class M : A { }
class D : M, IMark { public void Mark() { } }

class C {
    public static int F(A x)      { return 1; }
    public static int F(string s) { return 2; }

    public static int G(A x)      { return 1; }
    public static int G(M x)      { return 2; }

    public static int K(A x)      { return 1; }
    public static int K(object o) { return 2; }
}

C.F(new D());   // 1 —— 沿 D → M → A 上溯
C.G(new D());   // 2 —— 两个都适用时，**更派生**的形参胜
C.K(new D());   // 1 —— 具体基类优于 object
```

跨包同样成立（依赖包里定义的类层次，消费方一样能沿链判定）。

**两者都适用且无法比较**时是歧义，报 `E0425`：

```z42
class C2 {
    public static int F(A p)     { return 1; }
    public static int F(IMark p) { return 2; }
}

C2.F(new D());  // ✗ E0425: ambiguous call ... add an explicit cast to disambiguate
                //   （D 既是 A 的派生类、又实现了 IMark，两条路不可比）
```

显式转换即可消歧：`C2.F((A)new D())`。

## 调用点的实参个数诊断

| 情形 | 诊断 |
|---|---|
| 缺少无默认值的形参 | `E1005` |
| 实参个数多于形参（非 `params` 调用） | `E1006` |

```z42
class C { public static int F(int a, int b) { return a; } }
C.F(1);          // ✗ E1005: `C.F` is missing required argument `b` (no default value)
C.F(1, 2, 3);    // ✗ E1006: too many arguments to `C.F`: expects 2
```

## 关联规则

- [参数修饰符](parameter-modifiers.md)与[命名实参](named-arguments.md)决定参数如何对应。
- [泛型方法](generic-methods.md)说明类型实参如何推断及何时需要显式写出。
- [运算符重载](operator-overloading.md)说明如何确定查找候选方法的类型。
