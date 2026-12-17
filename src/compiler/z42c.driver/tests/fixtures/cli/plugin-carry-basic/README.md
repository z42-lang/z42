# [plugins.export] 携带链

lib 用 `[plugins.export]` 声明「依赖我的工程自动获得这些插件」——app 只写 `[dependencies]`，
不写任何 `[plugins]`，generator 照样生效（③ 输出 82，来自 lib 的 40 加上生成的 42）。携带在 lib 构建时写进 zpkg 的 PLGS 段
（名 + 精确版本），消费方沿**真闭包**（声明序 BFS）读到并入；按名在插件目录（`Z42_PLUGINS`）解析。

- ④ 是版本对齐的判别力断言：同一份源码在 `oldgen/` 编成 0.1.0，只将 app 的 `Z42_PLUGINS` 指向旧版。
  lib 仍从 `gen/` 读取 0.2.0，随 app 重建也不会改变 PLGS 中的版本。构建必须失败并点名携带方与两个版本。
- ⑤ 是关闭语义的判别力断言：`"e2e.cgen" = false` 后 generator 不跑，`E2eOut` 符号不存在——
  构建必须红在「符号未定义」上，而不是静默跳过 generator 后编出旧结果。
