//! Zero-dependency `Z42_LOG` directive filter (`target=level` list) and stderr log emitter.

use std::sync::{
    atomic::{AtomicU8, Ordering},
    OnceLock,
};

/// Log severity level for `crate::tracing::*` events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[allow(dead_code)]
#[repr(u8)]
pub(crate) enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl LogLevel {
    const fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum LevelFilter {
    Off = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl std::str::FromStr for LevelFilter {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("off") || s == "0" {
            Ok(Self::Off)
        } else if s.eq_ignore_ascii_case("error") || s == "1" {
            Ok(Self::Error)
        } else if s.eq_ignore_ascii_case("warn") || s == "2" {
            Ok(Self::Warn)
        } else if s.eq_ignore_ascii_case("info") || s == "3" {
            Ok(Self::Info)
        } else if s.eq_ignore_ascii_case("debug") || s == "4" {
            Ok(Self::Debug)
        } else if s.eq_ignore_ascii_case("trace") || s == "5" {
            Ok(Self::Trace)
        } else {
            Err(())
        }
    }
}

static MAX_LOG_LEVEL: AtomicU8 = AtomicU8::new(0);
static INSTALLED_FILTER: OnceLock<LogFilter> = OnceLock::new();

#[inline]
pub(crate) fn log_enabled(level: LogLevel, target: &str) -> bool {
    if (level as u8) > MAX_LOG_LEVEL.load(Ordering::Relaxed) {
        return false;
    }
    INSTALLED_FILTER.get().is_some_and(|filter| filter.allows(target, level))
}

pub(crate) fn log_emit(level: LogLevel, target: &str, args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{:>5} {target}: {args}", level.label());
}

/// Install the process log filter using:
/// 1. `log_filter` (from `Z42_LOG` via `RuntimeConfig`), falling back on syntax error
/// 2. `verbose` → `z42=info`
/// 3. Otherwise → `z42=warn`
pub(crate) fn init_tracing(verbose: bool, log_filter: Option<&str>) {
    let (filter, rejected) = log_filter_for(verbose, log_filter);
    let max_level = filter.max_level() as u8;
    if INSTALLED_FILTER.set(filter).is_ok() {
        MAX_LOG_LEVEL.store(max_level, Ordering::Relaxed);
    }
    if let Some(s) = rejected {
        crate::tracing::warn!(
            "Z42_LOG `{s}` is not a `target=level` list; using {} instead",
            default_filter(verbose)
        );
    }
}

/// The filter to install, and the `Z42_LOG` it replaces when that string cannot be read.
pub(crate) fn log_filter_for(verbose: bool, log_filter: Option<&str>) -> (LogFilter, Option<&str>) {
    let fallback = || LogFilter {
        directives: vec![(
            Some("z42".to_owned()),
            if verbose { LevelFilter::Info } else { LevelFilter::Warn },
        )],
    };
    match log_filter.map(LogFilter::parse) {
        Some(Ok(filter)) => (filter, None),
        Some(Err(_)) => (fallback(), log_filter),
        None => (fallback(), None),
    }
}

fn default_filter(verbose: bool) -> &'static str {
    if verbose { "z42=info" } else { "z42=warn" }
}

/// The `target=level` directives of `Z42_LOG`, read the way tracing-subscriber's `EnvFilter`
/// reads them. Span and field filters are rejected so the library ships without a regex parser.
#[derive(Debug)]
pub(crate) struct LogFilter {
    /// Longest target first, because the first one that prefixes an event's target decides;
    /// the directive without a target is the default and comes last.
    pub(crate) directives: Vec<(Option<String>, LevelFilter)>,
}

impl LogFilter {
    pub(crate) fn parse(directives: &str) -> Result<Self, &'static str> {
        let mut parsed: Vec<(Option<String>, LevelFilter)> = Vec::new();
        for directive in directives.split(',').filter(|s| !s.is_empty()) {
            let directive = Self::directive(directive)?;
            match parsed.iter_mut().find(|(target, _)| *target == directive.0) {
                // A later directive for the same target replaces the earlier one.
                Some(earlier) => *earlier = directive,
                None => parsed.push(directive),
            }
        }
        // Longest target first; the directive without a target has length zero and comes last.
        let length = |target: &Option<String>| target.as_ref().map_or(0, String::len);
        parsed.sort_by(|(a, _), (b, _)| length(b).cmp(&length(a)));
        Ok(Self { directives: parsed })
    }

    fn directive(directive: &str) -> Result<(Option<String>, LevelFilter), &'static str> {
        let first = directive.chars().next();
        if first.is_some_and(|c| !c.is_alphanumeric() && !matches!(c, '-' | ':' | '_')) {
            return Err("a directive starts with a target or a level");
        }
        if directive.contains('[') {
            return Err("span and field filters are not supported");
        }
        let mut parts = directive.split('=');
        let head = parts.next().unwrap_or("");
        match (parts.next(), parts.next()) {
            (Some(level), None) if !head.is_empty() => {
                let level = if level.is_empty() { Ok(LevelFilter::Trace) } else { level.parse() };
                Ok((Some(head.to_owned()), level.map_err(|_| "unknown level")?))
            }
            (None, None) => Ok(match head.parse() {
                Ok(level) => (None, level),
                // A bare word that is not a level is a target opened to `trace`.
                Err(_) => (Some(head.to_owned()), LevelFilter::Trace),
            }),
            _ => Err("a directive is `target=level` or a level"),
        }
    }

    /// The level a target may log at; `None` silences it.
    pub(crate) fn limit(&self, target: &str) -> Option<LevelFilter> {
        self.directives
            .iter()
            .find(|(prefix, _)| prefix.as_ref().map_or(true, |prefix| target.starts_with(prefix)))
            .map(|(_, level)| *level)
    }

    pub(crate) fn allows(&self, target: &str, level: LogLevel) -> bool {
        self.limit(target).is_some_and(|limit| (level as u8) <= (limit as u8))
    }

    pub(crate) fn max_level(&self) -> LevelFilter {
        self.directives.iter().map(|(_, level)| *level).max().unwrap_or(LevelFilter::Off)
    }
}

#[cfg(test)]
#[path = "log_filter_tests.rs"]
mod log_filter_tests;
