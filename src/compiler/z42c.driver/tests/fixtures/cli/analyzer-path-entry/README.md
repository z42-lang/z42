# `[plugins]` 的 path 条目

用户自己的 generator 工程按路径挂上去：z42c 定位它、校验它确是插件工程、**代建**、把产物喂给 generator 引擎，
不需要手工把 zpkg 拷进 SDK `libs/`。

- ② 仍打印 42 = handler 指纹没接上 path 条目：「改了扩展却编出旧结果」的静默错值。
- ③ 插件永不链入产物，写进 `[dependencies]` 就是让运行期代码引用一个不会到场的包。
- ④ 普通库挂进 `[plugins]` 的失败模式是「加载成功、发现 0 个 handler、什么都不做」的静默空转。断言的是**那一句**诊断
  （`不是 "analyzer"`），不是「含 analyzer 字样即可」：kind 校验若被删，kind=lib 的工程会在代建阶段因解析不到契约包而失败，
  那条报错也含 analyzer 字样 —— 宽断言会把「校验没了」判成绿。
- ③ 排在 ④ 前面：④ 把 `pathgen` 改成了 lib，之后它就能合法地当运行期依赖了。
- ⑤ 被引工程在自己的清单里挂自己（`[plugins] "e2e.pathgen" = { path = "." }`）：定位到的清单就是消费方自己的清单，
  代建它等于再跑一遍同一个构建——无限递归。定位之后先比清单路径，命中即报错、不进入代建。判据与 z42b 入口同一份
  （`Z42.Pipeline.PluginResolution`；z42b 侧的用例在 `src/toolchain/builder/tests/fixtures/z42b/manifest-checks`）。
