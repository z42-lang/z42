//! Rust panic reports for the command-line host.

use std::path::Path;

/// Run the previously installed hook first, then write the runtime report.
pub(crate) fn install_panic_report(crash_dir: Option<&'static Path>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);

        let mut report = String::new();
        report.push_str("\n=== z42vm internal panic ===\n");
        report.push_str(&format!("z42vm version: {}\n", env!("CARGO_PKG_VERSION")));
        report.push_str(&format!("target: {}/{}\n", std::env::consts::OS, std::env::consts::ARCH));
        report.push_str(&format!("build profile: {}\n",
            if cfg!(debug_assertions) { "debug" } else { "release" }));

        if let Some(loc) = info.location() {
            report.push_str(&format!("panic location: {}:{}:{}\n", loc.file(), loc.line(), loc.column()));
        }

        let payload = info.payload();
        let msg: &str = payload.downcast_ref::<&str>().copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("(non-string payload)");
        report.push_str(&format!("payload: {msg}\n"));

        // Rust backtrace — env var `RUST_BACKTRACE=1` controls capture
        let bt = std::backtrace::Backtrace::capture();
        report.push_str(&format!("rust backtrace:\n{bt}\n"));

        report.push_str("(z42 call stack capture pending — Part 4 D4 Phase 2)\n");
        report.push_str("============================\n");

        // Always print to stderr
        eprint!("{report}");

        if let Some(dir) = crash_dir {
            // Best-effort: create dir, write file, swallow errors (already panicking).
            let _ = std::fs::create_dir_all(dir);
            let ts_ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = dir.join(format!("z42vm-crash-{ts_ns}.txt"));
            if let Err(e) = std::fs::write(&path, &report) {
                eprintln!("[panic hook] failed to write crash report to {}: {e}", path.display());
            } else {
                eprintln!("[panic hook] crash report written to {}", path.display());
            }
        }
    }));
}
