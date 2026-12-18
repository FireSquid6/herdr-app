//! Opt-in numeric stage timings. No URLs, input contents or session capabilities.
use std::{fmt::Arguments, sync::OnceLock, time::Instant};

pub(super) fn start() -> Option<Instant> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    ENABLED
        .get_or_init(|| std::env::var_os("HERDR_BROWSER_PERF").is_some_and(|value| value == "1"))
        .then(Instant::now)
}

pub(super) fn record(started: Instant, stage: &str, fields: Arguments<'_>) {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let elapsed = started.elapsed();
    let at = Instant::now().duration_since(*EPOCH.get_or_init(|| started));
    eprintln!(
        "browser-perf pid={} at_us={} stage={stage} elapsed_us={} {fields}",
        std::process::id(),
        at.as_micros(),
        elapsed.as_micros(),
    );
}
