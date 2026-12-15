# 相等性与对象身份

要比较两个引用是否指向同一个对象，用 `Object.ReferenceEquals(a, b)`。要按类型定义的规则比较内容，用 `a.Equals(b)`，并先确认接收者非空。`a == b` 则按操作数类型选择内置规则或[运算符重载](operator-overloading.md)。

| 类型 | `Equals` 的默认行为 | `==` 的行为 |
|---|---|---|
| 未自定义比较的普通类 | 比较对象身份 | 比较对象身份 |
| `[Record] class` | 同类型且各字段相等 | 默认合成值比较 |
| 普通 `struct` | 默认按字段比较 | 需要单独考虑该类型支持的运算符，不能从 `Equals` 推出 |
| 数值 | 装箱后保留具体类型 | 不同数值类型可以先[提升](operators.md#二元数值提升)再比较 |

## 两个对象可以有相同的值

<!-- z42-check -->

```z42
using Std.IO;

class Item { public int Id; }
[Record]
class Key(int Id);

void Main() {
    Item a = new Item();
    Item b = new Item();
    Item alias = a;
    Console.WriteLine(a == b);
    Console.WriteLine(a.Equals(b));
    Console.WriteLine(Object.ReferenceEquals(a, alias));

    Key x = new Key(7);
    Key y = new Key(7);
    Console.WriteLine(x == y);
    Console.WriteLine(x.Equals(y));
    Console.WriteLine(Object.ReferenceEquals(x, y));
}
```

```text
false
false
true
true
true
false
```

前三行输出 `false`、`false`、`true`。`a` 与 `b` 的字段虽然都是零，却是分别创建的对象。`alias` 和 `a` 指向同一个对象。

后三行输出 `true`、`true`、`false`。两个 `Key` 的 `Id` 相同，记录的值比较成立，两个引用仍指向不同对象。

## 自定义比较

重写 `Equals` 时也要实现一致的 `GetHashCode`。相等的值必须有相同的哈希码，哈希码相同不能证明两个值相等。重写 `Equals` 不会自动声明 `operator ==`。自定义 `==` 和 `!=` 时，应使两者互为否定。

详见[类](classes.md)、[结构体](structs.md)、[记录](record-attribute.md)和[装箱与拆箱](conversions.md#装箱与拆箱)。
