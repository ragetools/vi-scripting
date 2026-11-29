//! What the runtime costs the game: its tick, its natives, its overlay. Read and reset by the `perf` command;
//! a native that holds the game's thread too long is also logged as it happens.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::console;

const SLOW_NATIVE: Duration = Duration::from_millis(4);
const SLOW_NOTE_EVERY: Duration = Duration::from_secs(1);

pub struct Stat {
    count: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
}

impl Default for Stat {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Read {
    pub count: u64,
    pub average_ms: f64,
    pub max_ms: f64,
}

impl Stat {
    pub const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            total_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
        }
    }

    pub fn add(&self, took: Duration) {
        let ns = took.as_nanos() as u64;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_ns.fetch_add(ns, Ordering::Relaxed);
        self.max_ns.fetch_max(ns, Ordering::Relaxed);
    }

    pub fn take(&self) -> Read {
        let count = self.count.swap(0, Ordering::Relaxed);
        let total = self.total_ns.swap(0, Ordering::Relaxed) as f64 / 1e6;
        Read {
            count,
            average_ms: if count == 0 {
                0.0
            } else {
                total / count as f64
            },
            max_ms: self.max_ns.swap(0, Ordering::Relaxed) as f64 / 1e6,
        }
    }
}

pub static TICK: Stat = Stat::new();
pub static NATIVES: Stat = Stat::new();
pub static OVERLAY: Stat = Stat::new();
pub static OVERLAY_WAIT: Stat = Stat::new();
pub static PRESENT_GAP: Stat = Stat::new();

struct Slowest {
    since: Option<Instant>,
    noted: Option<Instant>,
    worst: Option<(Duration, String)>,
}

static SLOWEST: Mutex<Slowest> = Mutex::new(Slowest {
    since: None,
    noted: None,
    worst: None,
});

pub fn native(name: &str, took: Duration) {
    NATIVES.add(took);
    let mut slowest = SLOWEST.lock().unwrap_or_else(|e| e.into_inner());
    if slowest.worst.as_ref().is_none_or(|(d, _)| took > *d) {
        slowest.worst = Some((took, name.to_owned()));
    }
    if took < SLOW_NATIVE || slowest.noted.is_some_and(|t| t.elapsed() < SLOW_NOTE_EVERY) {
        return;
    }
    slowest.noted = Some(Instant::now());
    drop(slowest);
    console::warn(
        "perf",
        format!(
            "{name} held the game's thread {:.1} ms",
            took.as_secs_f64() * 1000.0
        ),
    );
}

/// Everything measured since the last report.
pub fn report() -> Vec<String> {
    let mut slowest = SLOWEST.lock().unwrap_or_else(|e| e.into_inner());
    let span = slowest
        .since
        .replace(Instant::now())
        .map_or(0.0, |t| t.elapsed().as_secs_f64());
    let worst = slowest.worst.take();
    drop(slowest);
    let per_second = |n: u64| if span > 0.0 { n as f64 / span } else { 0.0 };
    let (tick, natives, overlay, wait, gap) = (
        TICK.take(),
        NATIVES.take(),
        OVERLAY.take(),
        OVERLAY_WAIT.take(),
        PRESENT_GAP.take(),
    );
    let mut lines = vec![
        format!(
            "over {span:.1} s: {} script ticks ({:.0}/s), the runtime's part {:.3} ms on average, {:.3} at worst",
            tick.count,
            per_second(tick.count),
            tick.average_ms,
            tick.max_ms
        ),
        format!(
            "natives: {} calls, {:.3} ms on average, {:.3} at worst{}",
            natives.count,
            natives.average_ms,
            natives.max_ms,
            worst.map_or_else(String::new, |(_, name)| format!(" ({name})"))
        ),
        format!(
            "overlay: {} frames ({:.0}/s), {:.3} ms on average, {:.3} at worst, of which waiting for the card {:.3} at worst",
            overlay.count,
            per_second(overlay.count),
            overlay.average_ms,
            overlay.max_ms,
            wait.max_ms
        ),
    ];
    if gap.count > 0 {
        lines.push(format!(
            "presents: {:.1} ms apart on average, {:.1} at worst",
            gap.average_ms, gap.max_ms
        ));
    }
    if span == 0.0 {
        lines.push("first report: the next one covers the time from now".into());
    }
    lines
}
