# 工具链

你会敲的命令与会写的配置：`z42` 命令面、工程清单 `z42.toml` 字段、运行时设置旋钮、发布与部署。

> 仓库开发者用的 `xtask` 与编译器调试命令 `z42c dump *` 不在这里——
> 它们面向改 z42 本身的人，不属本书范围。

## 各页

- [`z42` 命令参考](cli-z42.md)
  - [打包、检查和解包](cli-z42.md#z42-package-packinspectunpack)
  - [下载、缓存和依赖树](cli-z42.md#z42-package-addlistverifytreeextractsourceremoveprune)
  - [恢复依赖和部署资源](cli-z42.md#z42-package-restore)
- [`z42c` / `z42b` / `z42d` 命令参考](cli-z42c-z42b.md)
- [工程清单 z42.toml](z42-toml.md)
  - [工程依赖与部署](project-dependencies.md)
  - [测试、基准与示例目标](test-targets.md)
  - [插件、诊断与编译开关](project-extensions.md)
  - [工作区清单](workspace-manifest.md)
  - [平台配置与原生库](platform-manifest.md)
- [插件（Analyzer / Generator / Hook）](compile-time-extensions.md)
- [运行时设置（旋钮清单）](runtime-settings.md)
