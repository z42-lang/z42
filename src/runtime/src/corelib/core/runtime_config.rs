//! `Std.Runtime.RuntimeConfig` 的 builtin —— z42 脚本**只读**查询运行时设置。
//!
//! # 为什么只读
//!
//! 1. 装配时固定当前 VM 的设置，热路径直接使用各子系统已捕获的输入。
//! 2. 多数旋钮**只在 boot 期被消费一次**（`Z42_LIBS` 定位、`Z42_SAMPLE_HZ` 决定
//!    是否起采样线程、`Z42_GC_MODE` 决定建哪种堆）。运行中改它们要么无效、要么
//!    要重建子系统；"能设但不生效"比"不能设"更坏——.NET 的 `AppContext.SetSwitch`
//!    正是这个坑（组件早把值缓存了）。
//! 3. 真正需要运行期可调的能力（触发 GC、调堆上限）有专门 API（`Std.GC`）。
//!
//! # 为什么返回扁平 `string[]`
//!
//! z42 当前没有稳定的 `Map<string,string>` marshal 通路；`Environment
//! .GetEnvironmentVariables()` 已经确立了"扁平数组 + 调用方切分"的约定，这里沿用。
//!
//! complete-runtime-settings P4。

use crate::config::{is_available, knob_by_key, BuildCtx, KNOWN_KNOBS};
use crate::object::Value;
use crate::vm::{app_state::runtime_config, VmContext};

/// 旋钮的对外 key：普通旋钮是 `toml_key`，元旋钮没有 key 形式，用 env 名。
fn public_key(spec: &crate::config::KnobSpec) -> &'static str {
    if spec.toml_key.is_empty() { spec.name } else { spec.toml_key }
}

fn find(key: &str) -> Option<&'static crate::config::KnobSpec> {
    knob_by_key(key).or_else(|| KNOWN_KNOBS.iter().find(|k| k.name == key))
}

/// `__cfg_get(string key) -> string?` —— 分层解析后的生效值；取默认时返回 null。
pub(crate) fn cfg_get(ctx: &VmContext, key: &str) -> Option<String> {
    let spec = find(key)?;
    runtime_config(ctx)
        .resolved
        .iter()
        .find(|r| r.name == spec.name)
        .and_then(|r| r.raw.clone())
}

/// `__cfg_source(string key) -> string` —— `"cli"|"env"|"user-config"|"app-config"|"default"`。
/// 未知 key 返回 `"unknown"`。
pub(crate) fn cfg_source(ctx: &VmContext, key: &str) -> &'static str {
    let Some(spec) = find(key) else { return "unknown" };
    runtime_config(ctx)
        .resolved
        .iter()
        .find(|r| r.name == spec.name)
        .map_or("default", |r| r.source.label())
}

/// `__search_dirs() -> string[]`: snapshot this VM's current package search order.
/// Worker contexts share their Core's loader; bare contexts return an empty array.
pub(crate) fn search_dirs(ctx: &VmContext) -> Value {
    let paths = ctx.loader().search_dirs_snapshot();
    let dirs = paths.iter().map(|p| Value::Str(p.display().to_string().into())).collect();
    ctx.heap().alloc_array(dirs)
}

/// `__cfg_names() -> string[]` —— 全部旋钮的对外 key。
pub(crate) fn cfg_names(ctx: &VmContext) -> Value {
    let names: Vec<Value> = KNOWN_KNOBS
        .iter()
        .map(|k| Value::Str(public_key(k).to_string().into()))
        .collect();
    ctx.heap().alloc_array(names)
}

/// `__cfg_dump() -> string[]` —— `"key=value|source"` 扁平条目。value 为空表示取默认。
/// 调用方按**第一个** `=` 与**最后一个** `|` 切分。
pub(crate) fn cfg_dump(ctx: &VmContext) -> Value {
    let cfg = runtime_config(ctx);
    let entries: Vec<Value> = KNOWN_KNOBS
        .iter()
        .map(|k| {
            let r = cfg.resolved.iter().find(|r| r.name == k.name);
            let value = r.and_then(|r| r.raw.as_deref()).unwrap_or("");
            let source = r.map_or("default", |r| r.source.label());
            Value::Str(format!("{}={value}|{source}", public_key(k)).into())
        })
        .collect();
    ctx.heap().alloc_array(entries)
}

/// `__cfg_describe(string key) -> string?` —— 一行说明；未知 key 返回 null。
pub(crate) fn cfg_describe(key: &str) -> Option<String> {
    find(key).map(|s| s.description.to_string())
}

/// `__cfg_available(string key) -> bool` —— 该旋钮在**本 build / 本平台**是否存在。
/// 未知 key 返回 false。
pub(crate) fn cfg_available(key: &str) -> bool {
    let ctx = BuildCtx::current();
    find(key).is_some_and(|s| is_available(s, &ctx))
}

/// 运行时配置面迁 builtin ABI v2(P1-8 批次 12):全查询 PURE;数组实现内直构。
#[z42_macros::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__cfg_get", pure)]
    pub(crate) fn get(ctx: &VmContext, key: &str) -> Option<String> { cfg_get(ctx, key) }

    #[builtin(name = "__cfg_source", pure)]
    pub(crate) fn source(ctx: &VmContext, key: &str) -> &'static str { cfg_source(ctx, key) }

    #[builtin(name = "__search_dirs")]
    pub(crate) fn dirs(ctx: &VmContext) -> Value { search_dirs(ctx) }

    #[builtin(name = "__program_content_identity")]
    pub(crate) fn program_content_identity(ctx: &VmContext) -> Option<String> {
        ctx.loader().program_content_identity()
    }

    #[builtin(name = "__cfg_names")]
    pub(crate) fn names(ctx: &VmContext) -> Value { cfg_names(ctx) }

    #[builtin(name = "__cfg_dump")]
    pub(crate) fn dump(ctx: &VmContext) -> Value { cfg_dump(ctx) }

    #[builtin(name = "__cfg_describe", pure)]
    pub(crate) fn describe(key: &str) -> Option<String> { cfg_describe(key) }

    #[builtin(name = "__cfg_available", pure)]
    pub(crate) fn available(key: &str) -> bool { cfg_available(key) }
}

#[cfg(test)]
#[path = "runtime_config_tests.rs"]
mod tests;
