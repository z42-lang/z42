# workspace-graph-default

显式图（`[workspace.build.graph]`）怎么执行，由两件事决定：

- **缺省**：没有成员声明编译器插件、命令行也没给 `--package-jobs` ⇒ 在本进程内按图逐包构建（成员共用一个 VM，
  省掉每个隔离 worker 的冷启动与重复 JIT），并打一行提示说明 `--package-jobs <n>` 可以回到隔离 worker。
- **`--package-jobs <n>`**（含 `1`）⇒ 隔离 worker，包级预算 `n`。显式给了预算就不缺省到进程内。
- 那行提示是进度行：`-q` 下不打。
- **成员声明了编译器插件** ⇒ 缺省仍是隔离 worker：进程内不支持插件，显式 `--workspace-in-process` 会被拒。

判「走的是哪条路」用那行只在缺省时出现的提示（`building in this VM`）。带预编译插件的图与包级并行的行为
由 `workspace-prebuilt` 和 `workspace-worker-plan` 守。
