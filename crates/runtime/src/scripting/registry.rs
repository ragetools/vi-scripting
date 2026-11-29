use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::Value;
use crate::log::{Level, Line, Sink};
use crate::natives::Backend;

/// A function of some resource, callable from any other: an event handler, an export, a command.
pub type Callable = Arc<dyn Fn(Vec<Value>) -> Result<Vec<Value>, String> + Send + Sync>;

/// Events, exports and commands calling one another past this depth are refused: a loop would end the game.
const MAX_DEPTH: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Stopped,
    Starting,
    Started,
    Stopping,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Started => "started",
            Self::Stopping => "stopping",
        }
    }
}

struct Handler {
    id: u64,
    resource: String,
    event: String,
    call: Callable,
}

struct Command {
    resource: String,
    call: Callable,
}

pub struct Registry {
    sink: Sink,
    pub natives: Arc<dyn Backend>,
    pub watchdog: Duration,
    pub memory_limit: usize,
    handlers: Mutex<Vec<Handler>>,
    exports: Mutex<BTreeMap<(String, String), Callable>>,
    commands: Mutex<BTreeMap<String, Command>>,
    states: Mutex<BTreeMap<String, State>>,
    folders: Mutex<BTreeMap<String, PathBuf>>,
    queued: Mutex<VecDeque<String>>,
    next: AtomicU64,
    depth: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Nested<'a>(&'a AtomicU32);

impl Drop for Nested<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Registry {
    pub fn new(
        sink: Sink,
        natives: Arc<dyn Backend>,
        watchdog: Duration,
        memory_limit: usize,
    ) -> Self {
        Self {
            sink,
            natives,
            watchdog,
            memory_limit,
            handlers: Mutex::new(Vec::new()),
            exports: Mutex::new(BTreeMap::new()),
            commands: Mutex::new(BTreeMap::new()),
            states: Mutex::new(BTreeMap::new()),
            folders: Mutex::new(BTreeMap::new()),
            queued: Mutex::new(VecDeque::new()),
            next: AtomicU64::new(1),
            depth: AtomicU32::new(0),
        }
    }

    pub fn log(&self, level: Level, channel: &str, text: impl Into<String>) {
        (self.sink)(Line::new(level, channel, text));
    }

    pub fn script_error(&self, resource: &str, text: &str) {
        self.log(
            Level::Error,
            &format!("script:{resource}"),
            format!("SCRIPT ERROR: {text}"),
        );
    }

    fn nested<R>(&self, what: &str, f: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
        let depth = self.depth.fetch_add(1, Ordering::AcqRel);
        let _guard = Nested(&self.depth);
        if depth >= MAX_DEPTH {
            return Err(format!(
                "{what}: events, exports and commands call one another more than {MAX_DEPTH} deep"
            ));
        }
        f()
    }

    pub fn add_handler(&self, resource: &str, event: &str, call: Callable) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.handlers).push(Handler {
            id,
            resource: resource.to_owned(),
            event: event.to_owned(),
            call,
        });
        id
    }

    pub fn remove_handler(&self, id: u64) -> bool {
        let mut handlers = lock(&self.handlers);
        let before = handlers.len();
        handlers.retain(|h| h.id != id);
        handlers.len() != before
    }

    /// Calls every handler of `event`, in the order they were added; a failing handler is reported, the
    /// others still run.
    pub fn trigger(&self, event: &str, args: &[Value]) {
        let handlers: Vec<(String, Callable)> = lock(&self.handlers)
            .iter()
            .filter(|h| h.event == event)
            .map(|h| (h.resource.clone(), h.call.clone()))
            .collect();
        for (resource, call) in handlers {
            if let Err(e) = self.nested(&format!("event {event}"), || call(args.to_vec())) {
                self.script_error(&resource, &format!("in a handler of '{event}': {e}"));
            }
        }
    }

    pub fn export(&self, resource: &str, name: &str, call: Callable) {
        lock(&self.exports).insert((resource.to_owned(), name.to_owned()), call);
    }

    pub fn call_export(
        &self,
        resource: &str,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Vec<Value>, String> {
        let call = lock(&self.exports)
            .get(&(resource.to_owned(), name.to_owned()))
            .cloned()
            .ok_or_else(|| match self.state(resource) {
                "started" => format!("resource {resource} has no export named {name}"),
                state => format!("no export {resource}.{name}: the resource is {state}"),
            })?;
        self.nested(&format!("export {resource}.{name}"), || call(args))
    }

    pub fn add_command(&self, resource: &str, name: &str, call: Callable) -> Result<(), String> {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(format!("{name:?} is not a command name"));
        }
        if crate::console::commands::is_builtin(&name) {
            return Err(format!(
                "{name} is a console command and cannot be replaced"
            ));
        }
        let previous = lock(&self.commands).insert(
            name.clone(),
            Command {
                resource: resource.to_owned(),
                call,
            },
        );
        if let Some(previous) = previous.filter(|p| p.resource != resource) {
            self.log(
                Level::Warn,
                "commands",
                format!(
                    "{resource} takes over the command {name} from {}",
                    previous.resource
                ),
            );
        }
        Ok(())
    }

    /// The command and the resource it belongs to.
    pub fn command(&self, name: &str) -> Option<(String, Callable)> {
        lock(&self.commands)
            .get(&name.to_ascii_lowercase())
            .map(|c| (c.resource.clone(), c.call.clone()))
    }

    pub fn command_names(&self) -> Vec<String> {
        lock(&self.commands).keys().cloned().collect()
    }

    /// Drops what `resource` registered: its handlers, exports and commands.
    pub fn forget(&self, resource: &str) {
        lock(&self.handlers).retain(|h| h.resource != resource);
        lock(&self.exports).retain(|(owner, _), _| owner != resource);
        lock(&self.commands).retain(|_, c| c.resource != resource);
        crate::keys::forget(resource);
    }

    pub fn set_state(&self, resource: &str, state: State) {
        lock(&self.states).insert(resource.to_owned(), state);
    }

    pub fn remove_state(&self, resource: &str) {
        lock(&self.states).remove(resource);
    }

    pub fn state(&self, resource: &str) -> &'static str {
        lock(&self.states)
            .get(resource)
            .map_or("missing", |s| s.label())
    }

    pub fn set_folder(&self, resource: &str, folder: PathBuf) {
        lock(&self.folders).insert(resource.to_owned(), folder);
    }

    pub fn folder(&self, resource: &str) -> Option<PathBuf> {
        lock(&self.folders).get(resource).cloned()
    }

    /// A console command a script asked for: run after the tick's scripts.
    pub fn queue(&self, line: String) {
        lock(&self.queued).push_back(line);
    }

    pub fn take_queued(&self) -> Vec<String> {
        lock(&self.queued).drain(..).collect()
    }
}
