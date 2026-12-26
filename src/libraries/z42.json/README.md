# z42.json

## 职责
JSON RFC 8259 reader / writer + **对象 ↔ JSON serde**（`JsonSerializer`）。DOM 层覆盖 7 个 value 类型（null / bool / number / string / array / object），含完整 string escape 集合（\b \f \n \r \t \" \\ \/ \uXXXX BMP + \uXXXX\uXXXX surrogate pair），compact + pretty 两种 stringify 模式。serde 层经反射把用户对象与 JSON 互转。

## 功能索引
| 功能 | 入口 / 文件 |
|------|-----------|
| DOM Parse / Stringify | `JsonValue.z42` 的 `Parse` / `Stringify` / `StringifyPretty` |
| 严格 UTF-8 流式读 | `JsonTokenReader.z42` 的 `Read` / `SkipValue` |
| 顶层数组逐项绑定 | `JsonSerializer.DeserializeArray<T>(source, consume, maxTokenChars)` |
| 紧凑 UTF-8 流式写 | `JsonTokenWriter.z42` 的 `WriteStartArray` / `WriteString` / `WriteEndArray` / `Finish` |
| DOM 构造 / 谓词 / 访问 | `JsonValue.z42` 的 `Of*` / `Is*` / `As*` / `Get`/`Set`/`At`/`Add` |
| JSONPath 选择 | `JsonPath.z42` 的 `Select(root, "$.a.b[0]")` |
| **对象 → JSON** | `JsonSerializer.z42` 的 `Serialize` / `SerializePretty` / `SerializeTo` / `SerializeToPretty` |
| **JSON → 对象** | `JsonSerializer.z42` 的 `Deserialize<T>` / `Deserialize(Type, json)` |
| **成员改名 / 忽略** | `[JsonProperty("k")]` / `[JsonIgnore]`（字段 + 属性均生效，含计算属性） |

## 核心文件
| 文件 | 职责 |
|------|------|
| `src/JsonValue.z42` | 值类型 + 公开入口（`Parse` / `Stringify` / `StringifyPretty` / `Of*` 工厂 / `Is*` / `As*` / 容器操作） |
| `src/JsonException.z42` | `JsonException : Std.Exception`，带 1-based line / column |
| `src/JsonParser.z42` | 内部 recursive-descent parser + tokenizer，含 surrogate-pair 处理 |
| `src/JsonTokenReader.z42` | 单向读取时复用 UTF-8 缓冲和严格解析器。跳过容器时仍校验内部字符串和键，省去对应的字符串结果与值对象 |
| `src/JsonTokenWriter.z42` | 单文档词元写入，校验属性和值顺序，固定窗口输出 |
| `src/JsonWriter.z42` | 可复用 writer 与单次调用的内部缓冲（compact + pretty 两模式） |
| `src/JsonPath.z42` | `static class JsonPath` — `Select(root, "$.api.users[0].name")` 嵌套访问；支持 `.name` / `[N]` / `["key"]` |
| `src/JsonSerializer.z42` | 公开 serde API（`Serialize` / `SerializePretty` / `Deserialize<T>` / `Deserialize(Type,...)`）+ 序列化核 `_toJson` |
| `src/JsonBinder.z42` | 反序列化反射核 `_fromJson`（按目标 Type 递归）+ 构造绑定（无参 ctor / 带参 ctor）|
| `src/JsonMember.z42` | 字段 + 属性统一成员抽象 + 键名/忽略解析（`JsonMembers.For`）|
| `src/JsonReflect.z42` | 集合反射绑定（按完整参数签名查找、遍历内复用 MethodInfo 与调用参数；零 extern）|
| `src/JsonPropertyAttribute.z42` / `src/JsonIgnoreAttribute.z42` | `[JsonProperty("name")]` / `[JsonIgnore]` |

## 入口点
公开 API 的完整签名见 [reference 包页](https://z42-lang.github.io/z42/reference/stdlib/json.html)（由源码 doc 注释生成）。

`JsonWriter.Write` 每次返回独立文档。重复调用及失败后的重试由 `tests/writer_reuse.z42` 覆盖。

## 用法

```z42
using Std.Json;
using Std;

var v = JsonValue.Parse("{\"name\":\"foo\",\"a\":[1,2,3]}");
v.Get("name").AsString();      // "foo"
v.Get("a").Length();           // 3
v.Get("a").At(1).AsLong();     // 2

var root = JsonValue.OfObject();
root.Set("users", JsonValue.OfArray());
root.Get("users").Add(JsonValue.OfString("alice"));
JsonValue.Stringify(root);              // compact: {"users":["alice"]}
JsonValue.StringifyPretty(root);        // 2-space indented
```

### serde（对象 ↔ JSON）

```z42
class User {
    [JsonProperty("user_name")] public string Name { get; set; }
    public int Age { get; set; }
    [JsonIgnore] public string Password { get; set; }
    public int[] Scores;
}

User u = ...;
string json = JsonSerializer.Serialize(u);          // {"user_name":...,"Age":...,"Scores":[...]}（Password 被忽略）
User back = JsonSerializer.Deserialize<User>(json);  // 反射构造 + 按名回填（user_name → Name）
```

类型覆盖：基元（int/long/double/bool/string）+ 嵌套对象 + 定长数组 `T[]` + **`List<T>`（↔ JSON array）
+ `Dictionary<string,V>`（↔ JSON object，字符串键）**（反射-only）。构造：有无参
ctor → `Activator` + 按名 `SetValue`；否则按参数名映射 JSON 键 `ConstructorInfo.Invoke`（record / 只读
auto-prop）。不支持：Dict 非字符串键 / Set / enum / nullable。

用 `JsonSerializer.DeserializeArray<User>(source, user => Console.WriteLine(user.Name))`
从 UTF-8 流读取顶层数组。每次只为一个元素构建值树，单个词元默认上限为 1,048,576 个字符。
引用类型可接收 null，值类型遇到 null 会报错。绑定失败带数组下标和成员路径，如 `$[1].Age`。
回调抛出的异常原样传播。数组结束后还会检查尾部，失败前交付的结果保留。流可能预读，由调用方关闭。
需要整批成功才生效时，请在调用成功后再提交处理结果。

`JsonValue.WriteTo` 和 `WriteToPretty` 完成文档遍历后，将片段拼接为独立的 UTF-8 字节数组。
`JsonSerializer.SerializeTo` 和 `SerializeToPretty` 以同样方式写出对象的 UTF-8 JSON。
文档准备成功后调用一次 Write 和一次 Flush。底层流由调用方管理。

字符串键和值先在 UTF-8 存储中检查转义字符。无需转义的字符串直接作为输出片段，
含转义字符的字符串从首个命中处按原有规则逐标量处理。

### 逐个写入词元

```z42
var writer = new JsonTokenWriter(destination, 4096);
writer.WriteStartArray();
foreach (string name in names) { writer.WriteString(name); }
writer.WriteEndArray();
writer.Finish();
```

`JsonTokenWriter` 使用固定输出窗口、1024 字节扫描区和最多 256 层的值栈，根值计一层。
调用方提供的字符串和目标流的存储另计。保留重复键，拒绝非有限浮点值。
窗口满后可提前输出，`Flush` 可在词元之间主动刷新。`Finish` 检查文档完整并刷新一次，
不关闭目标流。结束或出错后不能继续使用，已输出的部分文档不会回滚。

## 如何测试验证

```bash
xtask test stdlib z42.json    # 本库全部 [Test]（DOM / JsonPath / serde / stream）
xtask bench stdlib z42.json -k json_stream_write_bench
xtask bench stdlib z42.json -k json_escape_scan_bench
```

## 关联文档

- 用法与规则（参考手册）：[z42.json](https://z42-lang.github.io/z42/reference/stdlib/json.html)
- 设计 / 机制（实现内幕）：[标准库三层架构](../../../docs/internals/src/stdlib/architecture.md) · [包划分与 interop 归属](../../../docs/internals/src/stdlib/organization.md) · [JSON serde 的反射底座](../../../docs/internals/src/stdlib/json-serde.md)

## 依赖关系
依赖 `z42.core` + `z42.text`（解析字符串转义时的 StringBuilder）+ `z42.io`（`ParseStream` / `WriteTo` 的 Stream 重载）。

