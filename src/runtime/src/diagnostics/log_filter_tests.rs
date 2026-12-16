use super::{log_filter_for, LevelFilter, LogFilter, LogLevel};

#[test]
fn log_filter_keeps_the_most_specific_directive_per_target() {
    use LevelFilter as L;
    let filter = LogFilter::parse("z42=info,z42::jit=debug,z42=debug,warn").unwrap();
    assert_eq!(filter.directives, [
        (Some("z42::jit".to_owned()), L::Debug),
        (Some("z42".to_owned()), L::Debug),
        (None, L::Warn),
    ]);
    assert_eq!(filter.limit("z42::jit::compile"), Some(L::Debug));
    assert_eq!(filter.limit("z42::gc"), Some(L::Debug));
    assert_eq!(filter.limit("other"), Some(L::Warn));
    assert_eq!(filter.max_level(), L::Debug);
    // A bare word that is not a level is a target opened to `trace`.
    assert_eq!(LogFilter::parse("warn,z42::gc").unwrap().directives, [
        (Some("z42::gc".to_owned()), L::Trace),
        (None, L::Warn),
    ]);
    // An empty string silences everything, as `EnvFilter::try_new("")` does.
    let empty = LogFilter::parse("").unwrap();
    assert_eq!(empty.limit("z42"), None);
    assert_eq!(empty.max_level(), L::Off);
}

#[test]
fn log_filter_rejects_what_it_cannot_read() {
    use LevelFilter as L;
    for directives in [
        "z42[mark]=debug",
        "[{field=value}]=debug",
        "=warn",
        "z42=a=b",
        "z42=nope",
        "=debug",
    ] {
        assert!(!LogFilter::parse(directives).unwrap_err().is_empty(), "{directives}");
    }
    // A level left empty is `trace`, and whitespace is part of the target, as in `EnvFilter`.
    assert_eq!(LogFilter::parse("z42=").unwrap().limit("z42::gc"), Some(L::Trace));
    assert_eq!(LogFilter::parse("z42 =debug").unwrap().limit("z42"), None);
    assert_eq!(LogFilter::parse("z42=OFF,z42::gc=2").unwrap().limit("z42::gc"), Some(L::Warn));
}

#[test]
fn unreadable_log_filter_falls_back_to_the_default() {
    use LevelFilter as L;
    let (filter, rejected) = log_filter_for(true, Some("z42[mark]=debug"));
    assert_eq!(rejected, Some("z42[mark]=debug"));
    assert_eq!(filter.directives, [(Some("z42".to_owned()), L::Info)]);
    let (filter, rejected) = log_filter_for(false, Some("z42::gc"));
    assert_eq!(rejected, None);
    assert_eq!(filter.directives, [(Some("z42::gc".to_owned()), L::Trace)]);
    let (filter, rejected) = log_filter_for(false, None);
    assert_eq!(rejected, None);
    assert_eq!(filter.directives, [(Some("z42".to_owned()), L::Warn)]);
}

/// Captures what one reference subscriber writes, so a probe event can be observed.
#[derive(Clone, Default)]
struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = &'a Sink;
    fn make_writer(&'a self) -> Self::Writer { self }
}

impl std::io::Write for &Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

/// Emits one probe under a scoped reference dispatcher and reports whether the sink got it.
macro_rules! lets_through {
    ($subscriber:expr, $target:literal, $level:ident, $sink:expr) => {{
        $sink.0.lock().unwrap().clear();
        ::tracing::subscriber::with_default($subscriber.clone(), || {
            ::tracing::event!(target: $target, ::tracing::Level::$level, "probe")
        });
        !$sink.0.lock().unwrap().is_empty()
    }};
}

/// Compares our LogFilter against `tracing_subscriber::EnvFilter` on one level at every target.
macro_rules! compare_target {
    ($directives:literal, $level:ident, $our_level:ident, $reference:expr, $ours:expr, $theirs:expr,
     $compared:expr, $passed:expr; [$($target:literal),*]) => {{
        $(
            {
                let expected = lets_through!($reference, $target, $level, $theirs);
                let actual = $ours.allows($target, LogLevel::$our_level);
                assert_eq!(actual, expected, "{} @ {} {}", $directives, $target, stringify!($level));
                $compared += 1;
                $passed += expected as usize;
            }
        )*
    }};
}

/// Compares the two filters on every target and level.
macro_rules! compare_on {
    ($directives:literal, $reference:expr, $ours:expr, $theirs:expr,
     $compared:expr, $passed:expr; $targets:tt, [$(($level:ident, $our_level:ident)),*]) => {
        $(compare_target!($directives, $level, $our_level, $reference, $ours, $theirs,
                         $compared, $passed; $targets);)*
    };
}

/// `Z42_LOG` used to be handed to `EnvFilter` verbatim. For the `target=level` part of its
/// syntax our zero-dep `LogFilter` must keep making the same decisions.
#[test]
fn log_filter_agrees_with_env_filter() {
    use tracing_subscriber::layer::SubscriberExt;
    type Shared = std::sync::Arc<dyn ::tracing::Subscriber + Send + Sync>;
    let (mut compared, mut passed) = (0, 0);
    macro_rules! agree {
        ($directives:literal) => {{
            let ours = LogFilter::parse($directives).unwrap();
            let theirs = Sink::default();
            let reference: Shared = std::sync::Arc::new(
                tracing_subscriber::fmt()
                    .with_max_level(::tracing::level_filters::LevelFilter::TRACE)
                    .with_writer(theirs.clone())
                    .finish()
                    .with(tracing_subscriber::EnvFilter::try_new($directives).unwrap()));
            compare_on!($directives, reference, ours, theirs, compared, passed;
                ["z42", "z42::jit", "z42::jit::compile", "z42::jitty", "z42::gc", "z42::gc::mark", "z42_zpkg",
                 "z42_zpkg::index", "other", "a"],
                [(TRACE, Trace), (DEBUG, Debug), (INFO, Info), (WARN, Warn), (ERROR, Error)]);
        }};
    }
    agree!("z42::jit=debug,z42=warn");
    agree!("z42=debug");
    agree!("z42::gc=trace,z42=off");
    agree!("warn");
    agree!("z42::jit");
    agree!("z42=info,z42=debug");
    agree!("z42=");
    agree!("3");
    agree!("z42::gc=off,z42=trace");
    agree!("z42_zpkg=debug,z42=off");
    agree!("z42::a=debug,z42::a::b=off");
    agree!("z42=OFF");
    agree!("z42::jit=Debug,z42=INFO");
    agree!("z42=debug,,z42::gc=info");
    agree!("");
    agree!("a=debug");
    agree!("z42 =debug");
    agree!("z42=0");
    assert_eq!(compared, 18 * 10 * 5);
    assert!(passed > 100, "the probes must reach both filters: {passed}");
}
