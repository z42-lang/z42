# 核心语法索引（EBNF）

以下 EBNF 描述常用语法子集，供查阅结构。引号表示字面记号，方括号表示可选项，花括号表示重复，竖线表示选择。`type`、`expression`、`statement` 等引用下方对应章节，未在此完整展开。

```text
unit         = [ "namespace", qualified, ";" ], { import }, { declaration } ;
qualified    = identifier, { ".", identifier } ;
import       = "using", qualified, ";" ;
typeArgs     = "<", type, { ",", type }, ">" ;
parameters   = "(", [ parameter, { ",", parameter } ], ")" ;
parameter    = [ "ref" | "params" ], type, identifier, [ "=", expression ] ;
function     = type, identifier, parameters, ( block | "=>", expression, ";" ) ;
block        = "{", { statement }, "}" ;
local        = ( type | "var" ), identifier, [ "=", expression ], ";" ;
refLocal     = "ref", ( type | "var" ), identifier, "=", "ref", target, "[", expression, "]", ";" ;
loopPattern  = "var", tuplePattern | identifier, "(", pattern, { ",", pattern }, ")" ;
tuplePattern = "(", pattern, ",", pattern, { ",", pattern }, ")" ;
foreach      = "foreach", "(", ( [ "ref" ], ( type | "var" ), identifier | loopPattern ), "in", expression, ")", statement ;
range        = expression, ( ".." | "..=" ), expression ;
bound        = [ "^" ], expression ;
slice        = target, "[", [ bound ], ( "..", [ bound ] | "..=", bound ), "]" ;
fromEnd      = target, "[", "^", expression, "]" ;
tupleLiteral = "(", tupleElement, ",", tupleElement, { ",", tupleElement }, ")" ;
tupleElement = [ identifier, ":" ], expression ;
tupleType    = "(", type, [ identifier ], ",", type, [ identifier ], { ",", type, [ identifier ] }, ")" ;
hole         = "{", expression, [ ",", [ "-" ], width ], [ ":", format ], "}" ;
invocation   = target, [ typeArgs ], "(", [ argument, { ",", argument } ], ")" ;
argument     = [ identifier, ":" ], [ "ref" ], expression ;
```

| 非终结符 | 细节 |
|---|---|
| `identifier`、`qualified`、`import` | [词法](lexical.md)、[命名空间和导入](namespaces.md)，包括别名和全局导入 |
| `declaration`、`function` | [顶层结构](syntax.md)、[函数](functions.md)、[泛型方法](generic-methods.md) |
| `type`、`typeArgs` | [基本类型](types.md)、[泛型类型](generic-types.md)、[元组](tuples.md)、[数组](arrays.md) |
| `refLocal` | [数组元素的局部引用](parameter-modifiers.md#数组元素的局部引用) |
| `statement`、`local` | [控制流](control-flow.md)、[作用域](scope.md)、[异常](exceptions.md) |
| `hole`、`width`、`format` | [插值串](strings.md) |
| `pattern`、`foreach`、`loopPattern`、`tuplePattern` | [模式匹配](pattern-matching.md)、[循环解构](iteration.md) |
| `range`、`bound`、`slice`、`fromEnd`、`tupleLiteral`、`tupleElement`、`tupleType` | [控制流](control-flow.md)、[数组](arrays.md)、[元组](tuples.md) |
| `expression`、`target`、`argument` | [优先级](operators.md)、[方法调用](dispatch.md)、[命名实参](named-arguments.md) |

语法可组合不代表类型检查一定通过。例如 `params` 必须位于末尾，且不能带默认值。
