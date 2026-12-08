//! `--info` / `--list-knobs` / `--show-config` 的**唯一**渲染器（text + json）。
//!
//! 输入统一是 `&[KnobSpec]`（schema）+ `&Resolution`（生效值与 provenance）。
//! 渲染器**不**自己去查 env——`--info` 从前正是那么做的，于是优先级链有两份
//! 实现、可以各自漂移。
//!
//! JSON 走手写序列化而非 serde derive：`KnobSpec` 里有 `&'static str` 与
//! 自定义枚举，为一个只出不入的输出面加一套 `Serialize` impl 不划算，字段名也
//! 更容易被稳定住（工具依赖它）。
//!
//! complete-runtime-settings P3。

use super::knobs::*;
use super::*;

/// `--list-knobs` 的过滤：默认只列 `Public`。
///
/// GC 的六个比例旋钮是给调优者的，普通用户看到只增噪音与误调风险；三个元旋钮是
/// 机制内部件；`Z42_STRESS_ITERS` 是测试脚手架；`Z42_TARGET` 是占位。CoreCLR 的
/// `INTERNAL_/UNSUPPORTED_` 前缀正是这个作用。
pub(super) fn visible_knobs(all: bool) -> impl Iterator<Item = &'static KnobSpec> {
    KNOWN_KNOBS.iter().filter(move |k| all || k.tier == Tier::Public)
}

fn availability_label(spec: &KnobSpec, ctx: &BuildCtx) -> String {
    if is_available(spec, ctx) {
        return "available".to_string();
    }
    let mut why: Vec<String> = Vec::new();
    if spec.build == BuildAvail::DebugOnly && !ctx.debug {
        why.push("debug builds only".to_string());
    }
    let missing: Vec<&str> = spec.requires.iter().copied().filter(|f| !ctx.features.contains(f)).collect();
    if !missing.is_empty() {
        why.push(format!("needs feature {}", missing.join("+")));
    }
    if !matches!(spec.platforms, PlatformAvail::All) && !is_available(spec, ctx) && why.is_empty() {
        why.push(format!("not on {}", ctx.os));
    }
    format!("UNAVAILABLE ({})", why.join("; "))
}

// ── --list-knobs ─────────────────────────────────────────────────────────────

/// Schema 转储（人类可读）。
pub(crate) fn list_knobs_text(all: bool, ctx: &BuildCtx) -> String {
    let mut out = String::new();
    let knobs: Vec<&KnobSpec> = visible_knobs(all).collect();
    out.push_str(&format!(
        "runtime knobs ({} of {}{})\n",
        knobs.len(),
        KNOWN_KNOBS.len(),
        if all { "" } else { "; pass --all for unsupported + internal knobs" }
    ));
    for k in knobs {
        let key = if k.toml_key.is_empty() { "(meta; env only)" } else { k.toml_key };
        out.push_str(&format!("\n{key}\n"));
        out.push_str(&format!("  env         {}\n", k.name));
        if !k.aliases.is_empty() {
            out.push_str(&format!("  aliases     {}\n", k.aliases.join(", ")));
        }
        out.push_str(&format!("  type        {}\n", k.value.label()));
        out.push_str(&format!("  set from    {}\n", k.sources.labels().join(", ")));
        out.push_str(&format!("  tier        {}\n", k.tier.label()));
        out.push_str(&format!("  status      {}\n", availability_label(k, ctx)));
        out.push_str(&format!("  default     {}\n", k.default_hint));
        out.push_str(&format!("  read by     {}\n", k.consumed_by));
        out.push_str(&format!("  {}\n", k.description));
    }
    out
}

/// Schema 转储（机器可读）。字段名对工具稳定。
pub(crate) fn list_knobs_json(all: bool, ctx: &BuildCtx) -> String {
    let mut out = String::from("{\n  \"z42vm\": ");
    push_json_str(&mut out, env!("CARGO_PKG_VERSION"));
    out.push_str(",\n  \"build\": {\n    \"profile\": ");
    push_json_str(&mut out, if ctx.debug { "debug" } else { "release" });
    out.push_str(",\n    \"features\": ");
    push_json_str_list(&mut out, &ctx.features);
    out.push_str(",\n    \"os\": ");
    push_json_str(&mut out, ctx.os);
    out.push_str("\n  },\n  \"knobs\": [");
    for (i, k) in visible_knobs(all).enumerate() {
        if i > 0 { out.push(','); }
        out.push_str("\n    {\n      \"key\": ");
        push_json_str(&mut out, k.toml_key);
        out.push_str(",\n      \"env\": ");
        push_json_str(&mut out, k.name);
        out.push_str(",\n      \"aliases\": ");
        push_json_str_list(&mut out, k.aliases);
        out.push_str(",\n      \"type\": ");
        push_json_str(&mut out, &k.value.label());
        out.push_str(",\n      \"sources\": ");
        push_json_str_list(&mut out, &k.sources.labels());
        out.push_str(",\n      \"tier\": ");
        push_json_str(&mut out, k.tier.label());
        out.push_str(",\n      \"available\": ");
        out.push_str(if is_available(k, ctx) { "true" } else { "false" });
        out.push_str(",\n      \"build\": ");
        push_json_str(&mut out, if k.build == BuildAvail::DebugOnly { "debug-only" } else { "always" });
        out.push_str(",\n      \"requires\": ");
        push_json_str_list(&mut out, k.requires);
        out.push_str(",\n      \"platforms\": ");
        push_platform_json(&mut out, k.platforms);
        out.push_str(",\n      \"default\": ");
        push_json_str(&mut out, k.default_hint);
        out.push_str(",\n      \"consumed_by\": ");
        push_json_str(&mut out, k.consumed_by);
        out.push_str(",\n      \"description\": ");
        push_json_str(&mut out, k.description);
        out.push_str("\n    }");
    }
    if visible_knobs(all).next().is_some() { out.push_str("\n  "); }
    out.push_str("]\n}");
    out
}

fn push_platform_json(out: &mut String, p: PlatformAvail) {
    match p {
        PlatformAvail::All => out.push_str("{ \"kind\": \"all\" }"),
        PlatformAvail::Only(l) => {
            out.push_str("{ \"kind\": \"only\", \"list\": ");
            push_json_str_list(out, l);
            out.push_str(" }");
        }
        PlatformAvail::Except(l) => {
            out.push_str("{ \"kind\": \"except\", \"list\": ");
            push_json_str_list(out, l);
            out.push_str(" }");
        }
    }
}

// ── --show-config / --info 的旋钮块 ──────────────────────────────────────────

fn ignore_note(reason: &IgnoreReason) -> String {
    match reason {
        IgnoreReason::Overridden => "overridden by a higher layer".to_string(),
        IgnoreReason::Unavailable(_) => "unavailable in this build".to_string(),
        IgnoreReason::Invalid(why) => format!("invalid: {why}"),
    }
}

/// 生效值 + 来源 + "某层的值为什么没生效"的解释行。
///
/// `all` 为 false 时只列 `Public` 旋钮**以及**任何有 `ignored` 记录的旋钮——
/// 用户设了却没生效的东西必须看得见，哪怕它是 internal tier。
pub(crate) fn show_config_text(res: &Resolution, all: bool) -> String {
    let mut out = String::new();
    for k in KNOWN_KNOBS {
        let Some(r) = res.get(k.name) else { continue };
        if !all && k.tier != Tier::Public && r.ignored.is_empty() && r.raw.is_none() {
            continue;
        }
        let key = if k.toml_key.is_empty() { k.name } else { k.toml_key };
        match &r.raw {
            Some(v) => out.push_str(&format!("{key} = {v}  [{}]\n", r.source.label())),
            None => out.push_str(&format!("{key} = (default: {})  [default]\n", k.default_hint)),
        }
        for ig in &r.ignored {
            out.push_str(&format!(
                "  ignored [{}] {:?}  ({})\n",
                ig.layer.label(), ig.value, ignore_note(&ig.reason)
            ));
        }
    }
    out
}

/// 生效值的机器可读形态。
pub(crate) fn show_config_json(res: &Resolution, all: bool) -> String {
    let mut out = String::from("{\n  \"knobs\": [");
    let mut count = 0usize;
    for k in KNOWN_KNOBS {
        let Some(r) = res.get(k.name) else { continue };
        if !all && k.tier != Tier::Public && r.ignored.is_empty() && r.raw.is_none() {
            continue;
        }
        if count > 0 { out.push(','); }
        count += 1;
        let key = if k.toml_key.is_empty() { k.name } else { k.toml_key };
        out.push_str("\n    {\n      \"key\": ");
        push_json_str(&mut out, key);
        out.push_str(",\n      \"env\": ");
        push_json_str(&mut out, k.name);
        out.push_str(",\n      \"value\": ");
        match &r.raw {
            Some(v) => push_json_str(&mut out, v),
            None => out.push_str("null"),
        }
        out.push_str(",\n      \"source\": ");
        push_json_str(&mut out, r.source.label());
        out.push_str(",\n      \"default\": ");
        push_json_str(&mut out, k.default_hint);
        out.push_str(",\n      \"ignored\": [");
        for (j, ig) in r.ignored.iter().enumerate() {
            if j > 0 { out.push(','); }
            out.push_str("\n        { \"layer\": ");
            push_json_str(&mut out, ig.layer.label());
            out.push_str(", \"value\": ");
            push_json_str(&mut out, &ig.value);
            out.push_str(", \"reason\": ");
            push_json_str(&mut out, &ignore_note(&ig.reason));
            out.push_str(" }");
        }
        if !r.ignored.is_empty() { out.push_str("\n      "); }
        out.push_str("]\n    }");
    }
    if count > 0 { out.push_str("\n  "); }
    out.push_str("]\n}");
    out
}

fn push_json_str_list(out: &mut String, items: &[&str]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 { out.push_str(", "); }
        push_json_str(out, item);
    }
    out.push(']');
}

fn push_json_str(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
