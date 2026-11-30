//! What ties the parts together: the folder, the log, the native backend, the scripts run at each game tick,
//! and the snapshot the console reads.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::console::{self, commands};
use crate::game::{self, TitleInfo};
use crate::log::Level;
use crate::natives::{Backend, Unbound, db};
use crate::paths::{self, Paths};
use crate::scripting::{Config, Scripting, Snapshot};

static BACKEND: OnceLock<Arc<dyn Backend>> = OnceLock::new();
static SCRIPTING: Mutex<Option<Scripting>> = Mutex::new(None);
static SNAPSHOT: Mutex<Snapshot> = Mutex::new(Snapshot::EMPTY);
static LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_DROP_CHECK_MS: AtomicU64 = AtomicU64::new(0);
const DROP_CHECK_EVERY_MS: u64 = 500;
static BOUND: AtomicUsize = AtomicUsize::new(0);

const TICKING: Duration = Duration::from_secs(2);

fn since_start_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// The runtime's folder, log and natives; for the game, and for anything that runs the runtime without it.
pub fn install(root: PathBuf, backend: Arc<dyn Backend>) -> &'static Paths {
    let paths = paths::init(root);
    console::open_log_file(&paths.logs.join("vi-scripting.log"));
    console::info(
        "vi-scripting",
        format!(
            "VI Scripting {} in {}",
            crate::VERSION,
            paths.root.display()
        ),
    );
    for file in paths::write_defaults(paths) {
        console::info("vi-scripting", format!("created {file}"));
    }
    for file in paths::write_types(paths) {
        console::info("vi-scripting", format!("wrote {file}"));
    }
    let _ = BACKEND.set(backend);
    count_bound();
    paths
}

fn count_bound() {
    let backend = backend();
    BOUND.store(
        db().iter().filter(|n| backend.bound(n.id)).count(),
        Ordering::Relaxed,
    );
}

pub fn backend() -> Arc<dyn Backend> {
    BACKEND.get().cloned().unwrap_or_else(|| Arc::new(Unbound))
}

pub fn bound() -> usize {
    BOUND.load(Ordering::Relaxed)
}

pub fn build() -> u32 {
    game::build()
}

/// VIctory mapped the game: everything is set up before its first instruction runs.
pub fn start(info: &TitleInfo) -> i32 {
    install(paths::module_dir(), Arc::new(game::GameNatives));
    let result = game::start(info);
    count_bound();
    match result {
        Ok(()) => {
            console::toast(
                Level::Info,
                &format!("VI Scripting {}", crate::VERSION),
                "Press F8 to open the console",
                10.0,
            );
            0
        }
        Err(e) => {
            console::error("vi-scripting", e);
            -1
        }
    }
}

/// True when the game's script tick ran in the last two seconds.
pub fn ticking() -> bool {
    let last = LAST_TICK_MS.load(Ordering::Relaxed);
    last != 0 && since_start_ms().saturating_sub(last) < TICKING.as_millis() as u64
}

pub fn snapshot() -> Snapshot {
    SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The game's script tick: queued console commands, then every resource's due script threads.
pub fn tick() {
    tick_at(Instant::now());
}

/// `run.cfg` dropped in the runtime's folder by any tool: its commands run at the next tick, then it is deleted.
fn run_dropped(scripting: &mut Scripting, paths: &Paths) {
    let last = LAST_DROP_CHECK_MS.load(Ordering::Relaxed);
    let now = since_start_ms();
    if now.saturating_sub(last) < DROP_CHECK_EVERY_MS {
        return;
    }
    LAST_DROP_CHECK_MS.store(now, Ordering::Relaxed);
    let file = paths.root.join("run.cfg");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return;
    };
    let _ = std::fs::remove_file(&file);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        console::echo(&format!("{line}    (run.cfg)"));
        commands::run(scripting, line);
    }
}

pub fn tick_at(now: Instant) {
    let started = Instant::now();
    LAST_TICK_MS.store(since_start_ms(), Ordering::Relaxed);
    let Some(paths) = paths::get() else {
        return;
    };
    tick_scripts(now, paths);
    crate::perf::TICK.add(started.elapsed());
}

fn tick_scripts(now: Instant, paths: &'static Paths) {
    let mut slot = SCRIPTING.lock().unwrap_or_else(|e| e.into_inner());
    let scripting = slot.get_or_insert_with(|| {
        let mut scripting = Scripting::new(
            Config::new(paths.resources.clone()),
            console::sink(),
            backend(),
        );
        console::info(
            "resources",
            format!(
                "{} resources in {}",
                scripting.view().resources.len(),
                paths.resources.display()
            ),
        );
        if paths.autoexec.is_file()
            && let Err(e) = commands::exec(&mut scripting, &paths.autoexec)
        {
            console::error("exec", e);
        }
        scripting
    });
    for line in console::take_queue() {
        commands::run(scripting, &line);
    }
    run_dropped(scripting, paths);
    scripting.tick(now);
    for line in scripting.take_queued() {
        commands::run(scripting, &line);
    }
    *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = scripting.view();
}
