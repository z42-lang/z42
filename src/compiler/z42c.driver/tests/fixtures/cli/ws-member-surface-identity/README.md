# ws-member-surface-identity

workspace 成员之间的依赖按**上游的导入面**（TYPE / SIGS / 命名空间 / 依赖名单）识别，不按上游产物的字节：

- `wms.up` 是上游 lib；`wms.down`（lib）和 `wms.tool`（exe）各 8 个源文件，过导入面身份的文件数门槛。
- **上游只改函数体**：下游两个成员的文件 IR 全命中。lib 的产物只经导入面依赖上游 ⇒ 原样沿用；
  exe 的 dist 里带着上游的部署副本，副本跟的是上游的完整身份 ⇒ 重新装配并刷新，跑出来是新值。
- **上游新增声明**（`Thrice`，下游谁都没调用）：导入面变了 ⇒ 下游全部重编。导入面取上游的完整签名，
  不按「上次实际调用了谁」缩小。

判「哪个成员命中」用的是 `cached: N/M files`（stderr）和 `no changes; preserved` 的个数（stdout）。
非 workspace 的同族用例（路径依赖 + preserved exe）是 `dep-identity-cache-key`。
