//! One Lua state per resource. Every entry into a state is a coroutine (main chunks, threads, event handlers,
//! commands, exports), so `Wait` works wherever a script runs, and each resume runs under a watchdog: a script
//! that keeps the game's thread past the limit without waiting gets an error instead of freezing the game.

mod api;
pub mod convert;
mod imgui;
mod memory;
mod natives;
mod script;
pub mod types;

pub use imgui::annotations as imgui_annotations;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use mlua::{
    Function, HookTriggers, IntoLuaMulti, Lua, LuaOptions, MultiValue, StdLib, Thread,
    ThreadStatus, Value as LuaValue, VmState, WeakLua,
};

use super::Registry;

const HOOK_EVERY: u32 = 10_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// How long one resume may run. Nested resumes share the outermost deadline.
pub struct Budget {
    limit_ms: u64,
    deadline: AtomicU64,
    depth: AtomicU32,
}

struct Armed<'a>(&'a Budget);

impl Budget {
    fn new(limit: Duration) -> Self {
        Self {
            limit_ms: limit.as_millis().max(1) as u64,
            deadline: AtomicU64::new(0),
            depth: AtomicU32::new(0),
        }
    }

    fn arm(&self) -> Armed<'_> {
        if self.depth.fetch_add(1, Ordering::AcqRel) == 0 {
            self.deadline
                .store(now_ms() + self.limit_ms, Ordering::Release);
        }
        Armed(self)
    }

    fn check(&self) -> mlua::Result<VmState> {
        let deadline = self.deadline.load(Ordering::Acquire);
        if deadline != 0 && now_ms() > deadline {
            return Err(mlua::Error::runtime(format!(
                "ran for more than {} ms without Wait(): stopped so the game keeps running",
                self.limit_ms
            )));
        }
        Ok(VmState::Continue)
    }
}

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        if self.0.depth.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.deadline.store(0, Ordering::Release);
        }
    }
}

struct Task {
    thread: Thread,
    wake: Instant,
}

pub enum Outcome {
    Waiting(Duration),
    Done(MultiValue),
}

pub struct Shared {
    pub resource: String,
    pub dir: Option<PathBuf>,
    pub registry: Arc<Registry>,
    budget: Arc<Budget>,
    tasks: Mutex<Vec<Task>>,
    lua: WeakLua,
    cpu_ns: AtomicU64,
    native_calls: AtomicU64,
    ui: Mutex<self::imgui::Recorder>,
}

fn text_of(error: &mlua::Error) -> String {
    match error {
        mlua::Error::CallbackError { traceback, cause } => {
            format!("{}\n{traceback}", text_of(cause))
        }
        mlua::Error::RuntimeError(text) => text.clone(),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::MemoryError(text) => format!("out of memory: {text}"),
        mlua::Error::WithContext { context, cause } => format!("{context}: {}", text_of(cause)),
        other => other.to_string(),
    }
}

/// The runtime's own frames (its prelude, the `error` that raises for it) say nothing to a script's author.
fn internal(frame: &str) -> bool {
    frame.contains("prelude")
        || frame.contains("[C]: in function 'error'")
        || frame.contains("[C]: in ?")
        || frame.contains("(...tail calls...)")
}

pub fn describe(error: &mlua::Error) -> String {
    let text = text_of(error);
    let Some((message, trace)) = text.split_once("stack traceback:") else {
        return text.trim_end().to_owned();
    };
    let frames: Vec<&str> = trace
        .lines()
        .filter(|l| !l.trim().is_empty() && !internal(l))
        .collect();
    if frames.is_empty() {
        return message.trim_end().to_owned();
    }
    format!(
        "{}\nstack traceback:\n{}",
        message.trim_end(),
        frames.join("\n")
    )
}

thread_local! {
    /// The time each enclosing resume has spent in nested resumes, so each resource counts only its own.
    static NESTED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

fn timed<R>(own: &AtomicU64, f: impl FnOnce() -> R) -> R {
    let started = Instant::now();
    NESTED.with_borrow_mut(|stack| stack.push(0));
    let result = f();
    let total = started.elapsed().as_nanos() as u64;
    let inner = NESTED.with_borrow_mut(|stack| stack.pop().unwrap_or(0));
    own.fetch_add(total.saturating_sub(inner), Ordering::Relaxed);
    NESTED.with_borrow_mut(|stack| {
        if let Some(parent) = stack.last_mut() {
            *parent += total;
        }
    });
    result
}

/// What a resource cost since the last sample.
pub struct Sample {
    pub cpu: Duration,
    pub natives: u64,
    pub memory: usize,
}

fn wait_of(values: &MultiValue) -> Duration {
    let ms = match values.front() {
        Some(LuaValue::Integer(i)) => (*i).max(0) as u64,
        Some(LuaValue::Number(n)) if n.is_finite() => n.max(0.0) as u64,
        _ => 0,
    };
    Duration::from_millis(ms)
}

impl Shared {
    pub fn resume(&self, thread: &Thread, args: impl IntoLuaMulti) -> Result<Outcome, String> {
        let budget = self.budget.clone();
        thread.set_hook(
            HookTriggers::new().every_nth_instruction(HOOK_EVERY),
            move |_, _| budget.check(),
        );
        let depth = lock(&self.ui).depth();
        let armed = self.budget.arm();
        let result = timed(&self.cpu_ns, || thread.resume::<MultiValue>(args));
        drop(armed);
        let outcome = match result {
            Ok(values) if thread.status() == ThreadStatus::Resumable => {
                Ok(Outcome::Waiting(wait_of(&values)))
            }
            Ok(values) => Ok(Outcome::Done(values)),
            Err(e) => Err(describe(&e)),
        };
        self.check_ui(depth, outcome.is_err());
        outcome
    }

    /// A failed thread takes the resource's drawing down with it, and so does one that leaves an ImGui scope
    /// open when it waits or ends.
    fn check_ui(&self, depth: usize, failed: bool) {
        let mut ui = lock(&self.ui);
        if failed {
            ui.fail(&self.resource);
            return;
        }
        if ui.depth() <= depth {
            return;
        }
        let problem = ui.unclosed("Wait() or the end of its thread");
        ui.fail(&self.resource);
        let problem = problem.and_then(|p| ui.first_report(p));
        drop(ui);
        if let Some(problem) = problem {
            self.report(&problem);
        }
    }

    /// Runs `func` as a script thread: at once until its first `Wait`, or from a tick `delay` from now.
    pub fn spawn(
        &self,
        lua: &Lua,
        func: Function,
        args: MultiValue,
        delay: Option<Duration>,
    ) -> Result<Option<MultiValue>, String> {
        let thread = lua.create_thread(func).map_err(|e| describe(&e))?;
        if let Some(delay) = delay {
            self.park(thread, delay);
            return Ok(None);
        }
        match self.resume(&thread, args)? {
            Outcome::Waiting(wait) => {
                self.park(thread, wait);
                Ok(None)
            }
            Outcome::Done(values) => Ok(Some(values)),
        }
    }

    fn park(&self, thread: Thread, wait: Duration) {
        lock(&self.tasks).push(Task {
            thread,
            wake: Instant::now() + wait,
        });
    }

    pub fn report(&self, error: &str) {
        self.registry.script_error(&self.resource, error);
    }

    pub fn lua(&self) -> Option<Lua> {
        self.lua.try_upgrade()
    }

    pub fn count_native(&self) {
        self.native_calls.fetch_add(1, Ordering::Relaxed);
    }
}

pub struct Instance {
    lua: Lua,
    shared: Arc<Shared>,
}

fn source_of(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

impl Instance {
    pub fn new(
        registry: Arc<Registry>,
        resource: &str,
        dir: Option<PathBuf>,
    ) -> Result<Self, String> {
        let lua = Lua::new_with(
            StdLib::COROUTINE
                | StdLib::TABLE
                | StdLib::STRING
                | StdLib::UTF8
                | StdLib::MATH
                | StdLib::OS,
            LuaOptions::new(),
        )
        .map_err(|e| describe(&e))?;
        let _ = lua.set_memory_limit(registry.memory_limit);
        let shared = Arc::new(Shared {
            resource: resource.to_owned(),
            dir,
            budget: Arc::new(Budget::new(registry.watchdog)),
            registry,
            tasks: Mutex::new(Vec::new()),
            lua: lua.weak(),
            cpu_ns: AtomicU64::new(0),
            native_calls: AtomicU64::new(0),
            ui: Mutex::default(),
        });
        api::install(&lua, &shared).map_err(|e| describe(&e))?;
        Ok(Self { lua, shared })
    }

    /// Compiles and runs a script file as a thread; a script error is reported, never returned.
    pub fn run_file(&self, path: &Path, chunk: &str) {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.shared.report(&format!("{chunk}: {e}"));
                return;
            }
        };
        let compiled = self
            .lua
            .load(source_of(&bytes))
            .set_name(format!("@{chunk}"))
            .into_function();
        let result = compiled
            .map_err(|e| describe(&e))
            .and_then(|func| self.shared.spawn(&self.lua, func, MultiValue::new(), None));
        if let Err(e) = result {
            self.shared.report(&e);
        }
    }

    /// Runs console input as an expression, else as statements; what it returns, printed.
    pub fn eval(&self, code: &str) -> Result<Vec<String>, String> {
        let func = self
            .lua
            .load(format!("return {code}"))
            .set_name("=console")
            .into_function()
            .or_else(|_| self.lua.load(code).set_name("=console").into_function())
            .map_err(|e| describe(&e))?;
        let values = self
            .shared
            .spawn(&self.lua, func, MultiValue::new(), None)
            .map_err(|e| {
                e.split("\nstack traceback:")
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })?
            .unwrap_or_default();
        let tostring: Function = self
            .lua
            .globals()
            .raw_get("tostring")
            .map_err(|e| describe(&e))?;
        values
            .iter()
            .map(|v| match convert::from_lua(v) {
                Ok(value) => Ok(value.to_string()),
                Err(_) => tostring.call::<String>(v.clone()).map_err(|e| describe(&e)),
            })
            .collect()
    }

    pub fn tick(&self, now: Instant) {
        lock(&self.shared.ui).begin_tick(&self.shared.resource);
        self.run_due(now);
        let problem = lock(&self.shared.ui).finish_tick(&self.shared.resource);
        if let Some(problem) = problem {
            self.shared.report(&problem);
        }
    }

    fn run_due(&self, now: Instant) {
        let due: Vec<Task> = {
            let mut tasks = lock(&self.shared.tasks);
            let (due, later) = std::mem::take(&mut *tasks)
                .into_iter()
                .partition(|t| t.wake <= now);
            *tasks = later;
            due
        };
        for task in due {
            match self.shared.resume(&task.thread, ()) {
                Ok(Outcome::Waiting(wait)) => lock(&self.shared.tasks).push(Task {
                    thread: task.thread,
                    wake: now + wait,
                }),
                Ok(Outcome::Done(_)) => {}
                Err(e) => self.shared.report(&e),
            }
        }
    }

    /// What the resource cost since the last sample, and its memory now.
    pub fn sample(&self) -> Sample {
        Sample {
            cpu: Duration::from_nanos(self.shared.cpu_ns.swap(0, Ordering::Relaxed)),
            natives: self.shared.native_calls.swap(0, Ordering::Relaxed),
            memory: self.lua.used_memory(),
        }
    }

    pub fn threads(&self) -> usize {
        lock(&self.shared.tasks).len()
    }
}
