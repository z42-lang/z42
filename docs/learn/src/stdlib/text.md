# 文本处理

本章把一组待办记录整理成一份多行摘要。先用 `StringBuilder` 逐行生成摘要，再用正则表达式从原始记录里提取编号和标题。示例用到[字符串](../basics/strings.md)和[数组](../basics/collections.md)。

## 用 StringBuilder 逐行生成文本

循环每处理一个标题，就向同一个 `StringBuilder` 追加一行。把下面的代码保存为 `build.z42`。

```z42
// examples/stdlib/text/build.z42
{{#include ../../../../examples/stdlib/text/build.z42}}
```

```console
{{#include ../../../../examples/stdlib/text/run.console:build}}
```

`Append` 只追加传入的内容，`AppendLine` 还会追加一个换行。两个方法都返回同一个构建器，所以可以连着调用。循环结束后，用 `ToString()` 取得完整的字符串，再交给 `Console.Write`。

需要在循环中累积很多片段时，可以用构建器集中追加，在末尾生成一次结果。拼接少量固定字段时，插值字符串就够用。

## 用 Regex 提取编号和标题

原始记录形如 `TASK-104: 修复拼写`。编号由大写字母、连字符和数字组成。用**正则表达式**描述这一行的格式，再用**命名捕获组**为要取出的片段命名。

下面的模式用 `^` 和 `$` 限定输入的起止位置。`[A-Z]+` 匹配一个或多个大写英文字母，`\d+` 匹配一个或多个数字，`.+` 匹配至少一个字符。`(?<id>…)` 与 `(?<title>…)` 标出编号和标题的位置。

把下面的代码保存为 `extract.z42`。这里用原始字符串传入正则，模式里的 `\d` 可以直接写。

```z42
// examples/stdlib/text/extract.z42
{{#include ../../../../examples/stdlib/text/extract.z42}}
```

```console
{{#include ../../../../examples/stdlib/text/run.console:extract}}
```

`Regex.Compile` 在循环前编译一次，得到的对象可以依次匹配每条记录。`Find` 找不到匹配时返回 `null`，程序会记下这次跳过。匹配成功时，用 `GroupByName` 读取编号和标题，然后用上一节的办法生成摘要。

只想知道有没有匹配时，可以调用 `IsMatch`。如果分隔符固定、字段也无须校验，可以直接用字符串的 `Split`。

试着给 `lines` 同时加上 `"TASK-105: 检查输出"` 和 `"task-106: 小写编号"`。再运行一次，看看哪条出现在摘要里，以及跳过的行数如何变化。

## 忽略大小写搜索多语言标题

有两条待办分别用了 `Straße` 和 `STRASSE`。输入 `strasse` 时，希望同时找到它们，并保留标题原本的拼写。把下面的代码保存为 `search.z42`。

```z42
// examples/stdlib/text/search.z42
{{#include ../../../../examples/stdlib/text/search.z42}}
```

```console
{{#include ../../../../examples/stdlib/text/run.console:search}}
```

`Unicode.CaseFold` 把两种拼写都折叠为 `strasse`。由于 `ß` 展开为两个字符，折叠后的下标可能与原文不同。这里用折叠结果判断是否匹配，输出时仍用原文。折叠不会自动合并组成方式不同的重音字符。

对自然语言文本使用 `Unicode.ToUpper`、`Unicode.ToLower` 和 `Unicode.IsLetter` 等方法。例如 `Unicode.IsLetter('中')` 返回 `true`。协议里只允许 ASCII 字母和数字时，可以继续用 `Char.IsLetterOrDigit`。

## 比较重音拼写，按字素簇截取预览

标题里的 `é` 可能是单个标量，也可能由 `e` 和组合锐音符 U+0301 组成。把下面的代码保存为 `graphemes.z42`。它用第二种拼写构造标题，匹配第一种拼写，再取前五个**扩展字素簇**作为预览。

```z42
// examples/stdlib/text/graphemes.z42
{{#include ../../../../examples/stdlib/text/graphemes.z42}}
```

```console
{{#include ../../../../examples/stdlib/text/run.console:graphemes}}
```

`Unicode.NormalizeNfc` 把这两种拼写都转成预组形式，便于比较。搜索词来自用户输入时，也要对搜索词做相同的规范化。`Unicode.NormalizeNfd` 会把 `é` 分解为两个标量，所以最后一行输出 `2`。

`Unicode.Graphemes` 每次返回原文中一个完整的字素簇。预览中的第五项 `👩🏽‍💻` 包含人物、肤色、零宽连接符和电脑四个标量。直接按标量截取前五位会丢掉后三个标量。字素簇的数量也不能直接当作终端显示宽度。

## 小结

- 用 `StringBuilder` 在循环里追加片段，最后用 `ToString()` 取出结果。更多用法见 [文本处理 API](https://z42-lang.github.io/z42/reference/stdlib/text.html)。
- 用 `Regex.Compile` 编译模式，用 `Find` 和 `GroupByName` 查找并提取字段。完整语法见 [正则表达式 API](https://z42-lang.github.io/z42/reference/stdlib/regex.html)。

接下来读[命令行程序](cli.md)，学习如何处理参数和输出。
