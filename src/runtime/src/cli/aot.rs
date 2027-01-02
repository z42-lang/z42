//! Offline compilation arguments and execution. No VM session is created here.
use super::{Cli, ParseExit};
use crate::tracing;
use std::path::PathBuf;

pub(super) fn parse_aot_emit_kind(s: &str) -> std::result::Result<crate::host::AotEmitKind, ParseExit> {
    match s {
        "shared" => Ok(crate::host::AotEmitKind::Shared),
        "staticlib" => Ok(crate::host::AotEmitKind::StaticLib),
        "obj" => Ok(crate::host::AotEmitKind::Obj),
        other => Err(ParseExit::Error(format!(
            "error: invalid value '{other}' for '--emit <KIND>' [possible values: shared, staticlib, obj]"
        ))),
    }
}

pub(super) fn validate(cli: &Cli) -> Result<(), ParseExit> {
    if (!cli.aot_roots.is_empty() || !cli.aot_consumers.is_empty()) && !cli.aot_trim {
        return Err(ParseExit::Error("--aot-root and --aot-consumer require --aot-trim".into()));
    }
    if cli.aot_trim && cli.aot_require_native {
        return Err(ParseExit::Error("--aot-trim requires a fallback tier".into()));
    }
    if !cli.compile_aot && (cli.aot_trim || cli.aot_require_native) {
        return Err(ParseExit::Error("AOT selection requires --compile-aot".into()));
    }
    if cli.compile_aot {
        if cli.file.is_none() {
            return Err(ParseExit::Error("error: --compile-aot requires an input <FILE> (.zpkg or .zbc)".into()));
        }
        if cli.entry.is_some() || !cli.args.is_empty() {
            return Err(ParseExit::Error("error: --compile-aot does not accept [ENTRY] or program arguments".into()));
        }
        if cli.mode.is_some() || cli.debug || cli.debug_session || cli.info || cli.list_knobs || cli.show_config || cli.stats.is_some() {
            return Err(ParseExit::Error("error: --compile-aot cannot be combined with execution or introspection flags".into()));
        }
    } else if cli.output.is_some() || cli.target.is_some() || cli.emit.is_some() {
        return Err(ParseExit::Error("error: -o/--output, --target, and --emit require --compile-aot".into()));
    }
    Ok(())
}

pub(super) fn compile(cli: &Cli, file: &str) -> anyhow::Result<()> {
    let opts = crate::host::AotCompileOptions {
        input: PathBuf::from(file),
        output: cli.output.clone(),
        target: cli.target.clone(),
        emit: cli.emit.unwrap_or_default(),
    };
    let out = crate::vm::aot_compile::compile_selected(
        &opts, cli.aot_trim.then_some(cli.aot_roots.as_slice()), &cli.aot_consumers, cli.aot_require_native,
    )?;
    tracing::info!("compiled AOT artifact: {}", out.display());
    Ok(())
}
