use super::super::startup::{libs_env_to_publish, resolve_libs_dir_from};
use super::{resolve_config_mode, Cli, ExecMode};
use clap::Parser;
use std::path::Path;

#[test]
fn explicit_libs_never_silently_switch_to_the_sdk_directory() {
    let root = std::env::temp_dir().join(format!("z42-explicit-libs-{}", std::process::id()));
    let sdk_libs = root.join("sdk/libs");
    let executable = root.join("sdk/bin/z42vm");
    std::fs::create_dir_all(&sdk_libs).unwrap();
    let missing = root.join("host-selected-missing");
    assert_eq!(resolve_libs_dir_from(Some(&missing), Some(&executable)), Some(missing));
    assert_eq!(resolve_libs_dir_from(None, Some(&executable)), Some(sdk_libs));
    assert_eq!(resolve_libs_dir_from(None, None), None);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn startup_does_not_probe_development_programs() {
    const MARKER: &str = "Z42_STARTUP_REPOSITORY_TRAP";
    if let Some(executable) = std::env::var_os(MARKER) {
        assert_eq!(resolve_libs_dir_from(None, Some(Path::new(&executable))), None);
        return;
    }
    let root = std::env::temp_dir().join(format!("z42-startup-programs-{}", std::process::id()));
    for profile in ["release", "debug"] {
        std::fs::create_dir_all(root.join("artifacts/intermediate/libraries/flat").join(profile)).unwrap();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["startup_does_not_probe_development_programs", "--nocapture"])
        .current_dir(&root).env(MARKER, root.join("unconfigured/bin/z42vm"))
        .output().unwrap();
    std::fs::remove_dir_all(root).unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "child regression test was not executed");
}

// VM resolved a dir and Z42_LIBS is unset → publish the resolved dir so the
// in-process z42c sees the same libs dir (SDK layout works with no env set).
#[test]
fn unset_env_publishes_resolved_dir() {
    let got = libs_env_to_publish(None, Some(Path::new("/sdk/libs")));
    assert_eq!(got.as_deref(), Some("/sdk/libs"));
}

// Empty string counts as unset (mirrors RuntimeConfig env handling).
#[test]
fn empty_env_is_treated_as_unset() {
    let got = libs_env_to_publish(Some("  "), Some(Path::new("/sdk/libs")));
    assert_eq!(got.as_deref(), Some("/sdk/libs"));
}

// Explicit Z42_LIBS is the caller's deliberate choice → never overridden.
#[test]
fn explicit_env_is_left_untouched() {
    assert_eq!(libs_env_to_publish(Some("/my/libs"), Some(Path::new("/sdk/libs"))), None);
}

// Nothing resolved anywhere → nothing to publish (z42c keeps its no-deps
// degraded path, unchanged from before).
#[test]
fn no_resolution_publishes_nothing() {
    assert_eq!(libs_env_to_publish(None, None), None);
}

// ── tidy-z42vm-cli: 帮助文本是用户文档 ──────────────────────────────────────

/// `--help` 里不该出现内部溯源信息。曾经的样子：
///   `--info    ... Useful for bug reports and CI preflight. docs/review.md Part 4 D5 `
///   `--strict-config  ... complete-runtime-settings P1  — the CI config-drift gate`
/// 那是给维护者的，对着 `--help` 的人不需要，还挤掉了真正该说的内容。溯源移进了
/// 紧邻的 `//` 注释（信息一条不丢，只是换了读者）——这条门守住不再漂回去。
#[test]
fn help_text_carries_no_internal_provenance() {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let help = cmd.render_long_help().to_string();

    for needle in ["docs/review.md", "docs/spec", "complete-runtime-settings",
                   "script-profiling", "add-z42-launcher", "retire-z-codes",
                   "2026-05-", "2026-06-", "2026-09-"] {
        assert!(!help.contains(needle),
            "`--help` 泄漏了内部溯源信息 {needle:?} —— 它属于代码注释，不属于用户帮助");
    }
}

#[test]
fn help_text_groups_options_by_responsibility() {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let help = cmd.render_long_help().to_string();
    for heading in ["执行:", "运行时配置:", "自省:", "诊断:"] {
        assert!(help.contains(heading), "`--help` 缺少分组 {heading:?}");
    }
}

#[test]
fn the_three_introspection_commands_are_distinguishable() {
    // 从前三条帮助都以 "Print ..." 开头，看不出区别。
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let help = cmd.render_long_help().to_string();
    assert!(help.contains("提 bug 时贴这个"), "--info 该说清它的用途");
    assert!(help.contains("有哪些旋钮"), "--list-knobs 该说清它列的是 schema");
    assert!(help.contains("当前是什么值"), "--show-config 该说清它列的是生效值");
}

#[test]
fn explicit_mode_is_resolved_above_environment_and_sidecar() {
    use clap::Parser;
    use z42::config::{BuildCtx, Inputs, Layer, RuntimeConfig};
    let app: toml::Table = toml::from_str(r#"mode = "interp""#).unwrap();
    for mode in ["interp", "jit"] {
        let cli = Cli::try_parse_from(["z42vm", "--mode", mode]).unwrap();
        let knobs = super::cli_knob_inputs(&cli).unwrap();
        let (cfg, res) = RuntimeConfig::resolve_with(
            &|name: &str| (name == "Z42_MODE").then(|| "interp".to_string()),
            &Inputs { cli: knobs, app_config: Some(&app), ..Default::default() },
            &BuildCtx::current(),
        );
        assert_eq!(cfg.mode.as_deref(), Some(mode));
        assert_eq!(res.get("Z42_MODE").unwrap().source, Layer::Cli);
    }
}

#[test]
fn mode_set_spelling_and_conflict_share_cli_assembly() {
    use clap::Parser;
    let cli = Cli::try_parse_from(["z42vm", "--set", "mode=interp"]).unwrap();
    assert_eq!(super::cli_knob_inputs(&cli).unwrap().get("Z42_MODE").map(String::as_str), Some("interp"));
    for mode in ["interp", "jit"] {
        let cli = Cli::try_parse_from(["z42vm", "--mode", mode, "--set", "mode=interp"]).unwrap();
        assert!(super::cli_knob_inputs(&cli).unwrap_err().contains("same precedence layer"));
    }
}

#[test]
fn absent_mode_keeps_lower_priority_configuration() {
    use clap::Parser;
    use z42::config::{BuildCtx, Inputs, Layer, RuntimeConfig};
    let cli = Cli::try_parse_from(["z42vm"]).unwrap();
    let knobs = super::cli_knob_inputs(&cli).unwrap();
    assert!(!knobs.contains_key("Z42_MODE"));
    let (cfg, res) = RuntimeConfig::resolve_with(
        &|name: &str| (name == "Z42_MODE").then(|| "interp".to_string()),
        &Inputs { cli: knobs, ..Default::default() }, &BuildCtx::current(),
    );
    assert_eq!(cfg.mode.as_deref(), Some("interp"));
    assert_eq!(res.get("Z42_MODE").unwrap().source, Layer::Env);
}

#[test]
fn jit_mode_request_survives_parsing_independently_of_static_linkage() {
    let parsed = Cli::try_parse_from(["z42vm", "app.zpkg", "--mode", "jit"]).unwrap();
    assert!(matches!(parsed.mode, Some(ExecMode::Jit)));
    assert_eq!(resolve_config_mode(Some("jit")), Some(z42::host::ExecMode::Jit));
}

#[test]
fn cli_panic_report_chains_the_hook_and_persists_the_stderr_report() {
    const CHILD: &str = "Z42_TEST_CLI_PANIC_REPORT";
    const PREVIOUS: &str = "previous panic hook ran";
    const PAYLOAD: &str = "panic report test payload";
    if std::env::var_os(CHILD).is_some() {
        std::panic::set_hook(Box::new(|_| eprintln!("{PREVIOUS}")));
        super::run_from(["z42vm".into(), "--info".into()]).unwrap();
        assert!(std::panic::catch_unwind(|| panic!("{PAYLOAD}")).is_err());
        return;
    }

    let dir = std::env::temp_dir().join(format!("z42-cli-panic-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([std::thread::current().name().unwrap(), "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env("Z42_CRASH_DIR", &dir)
        .output().unwrap();
    let mut reports = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        let report = std::fs::read_to_string(entry.path()).unwrap();
        // The signal handler can also open an empty file during startup.
        if !report.is_empty() {
            reports.push((entry.file_name(), report));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let [(filename, report)] = reports.as_slice() else { panic!("expected one panic report: {stderr}") };
    let filename = filename.to_string_lossy();
    assert!(filename.starts_with("z42vm-crash-") && filename.ends_with(".txt"));
    let (_, after_previous) = stderr.split_once(PREVIOUS).expect("previous hook was called");
    assert!(after_previous.contains(report.as_str()), "{stderr}");
    assert!(report.contains("=== z42vm internal panic ==="));
    assert!(report.contains(&format!("payload: {PAYLOAD}")));
    assert!(report.contains("panic location:"));
    assert!(report.contains("rust backtrace:"));
}
