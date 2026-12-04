//! Resources: folders of scripts that start, stop and restart on their own, each in its own Lua state, talking
//! to one another through events, exports and console commands.

pub mod draw;
mod lua;
pub mod manifest;
pub mod registry;
pub mod value;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use manifest::Manifest;
pub use lua::imgui_annotations;
pub use registry::{Callable, Registry, State};
pub use value::Value;

use crate::log::{Level, Sink};
use crate::natives::Backend;

const CONSOLE: &str = "console";

pub struct Config {
    pub resources: PathBuf,
    pub watchdog: Duration,
    pub memory_limit: usize,
}

impl Config {
    pub fn new(resources: PathBuf) -> Self {
        Self {
            resources,
            watchdog: Duration::from_millis(1000),
            memory_limit: 256 << 20,
        }
    }
}

/// How many ticks the profile keeps: two seconds at 60 ticks a second.
pub const PROFILED_TICKS: usize = 120;

#[derive(Clone, Debug, Default)]
pub struct ResourceView {
    pub name: String,
    pub state: &'static str,
    pub description: String,
    pub version: String,
    pub threads: usize,
    pub problem: Option<String>,
    /// The resource's own script time per tick, averaged over the profiled ticks, and the worst of them.
    pub cpu_ms: f32,
    pub peak_ms: f32,
    /// Script time of each profiled tick, oldest first.
    pub history: Vec<f32>,
    pub memory: usize,
    pub natives_per_tick: f32,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub resources: Vec<ResourceView>,
    pub commands: Vec<String>,
    pub ticks: u64,
}

impl Snapshot {
    pub const EMPTY: Self = Self {
        resources: Vec::new(),
        commands: Vec::new(),
        ticks: 0,
    };
}

struct Known {
    dir: PathBuf,
    manifest: Result<Manifest, String>,
}

#[derive(Default)]
struct Profile {
    cpu: std::collections::VecDeque<f32>,
    natives: std::collections::VecDeque<u64>,
    memory: usize,
}

impl Profile {
    fn add(&mut self, sample: lua::Sample) {
        self.cpu.push_back(sample.cpu.as_secs_f32() * 1000.0);
        self.natives.push_back(sample.natives);
        self.memory = sample.memory;
        while self.cpu.len() > PROFILED_TICKS {
            self.cpu.pop_front();
            self.natives.pop_front();
        }
    }

    fn fill(&self, view: &mut ResourceView) {
        let n = self.cpu.len().max(1) as f32;
        view.cpu_ms = self.cpu.iter().sum::<f32>() / n;
        view.peak_ms = self.cpu.iter().copied().fold(0.0, f32::max);
        view.history = self.cpu.iter().copied().collect();
        view.memory = self.memory;
        view.natives_per_tick = self.natives.iter().sum::<u64>() as f32 / n;
    }
}

struct Running {
    instance: lua::Instance,
    manifest: Manifest,
    profile: Profile,
}

pub struct Scripting {
    config: Config,
    registry: Arc<Registry>,
    known: BTreeMap<String, Known>,
    running: BTreeMap<String, Running>,
    console: Option<lua::Instance>,
    ticks: u64,
}

fn chunk_name(resource: &str, dir: &Path, script: &Path) -> String {
    let relative = script.strip_prefix(dir).unwrap_or(script);
    format!("{resource}/{}", relative.display()).replace('\\', "/")
}

impl Scripting {
    pub fn new(config: Config, sink: Sink, natives: Arc<dyn Backend>) -> Self {
        let registry = Arc::new(Registry::new(
            sink,
            natives,
            config.watchdog,
            config.memory_limit,
        ));
        let mut scripting = Self {
            config,
            registry,
            known: BTreeMap::new(),
            running: BTreeMap::new(),
            console: None,
            ticks: 0,
        };
        scripting.refresh();
        scripting
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    pub fn resources_dir(&self) -> &Path {
        &self.config.resources
    }

    fn log(&self, level: Level, text: impl Into<String>) {
        self.registry.log(level, "resources", text);
    }

    /// Looks for resources again: how many there are, and how many are new.
    pub fn refresh(&mut self) -> (usize, usize) {
        let (found, notes) = manifest::discover(&self.config.resources);
        for note in notes {
            self.log(Level::Warn, note);
        }
        let new = found
            .keys()
            .filter(|name| !self.known.contains_key(*name))
            .count();
        for gone in self
            .known
            .keys()
            .filter(|name| !found.contains_key(*name) && !self.running.contains_key(*name))
        {
            self.registry.remove_state(gone);
        }
        let mut known = BTreeMap::new();
        for (name, dir) in found {
            self.registry.set_folder(&name, dir.clone());
            if !self.running.contains_key(&name) {
                self.registry.set_state(&name, State::Stopped);
            }
            let manifest = manifest::read(&dir);
            known.insert(name, Known { dir, manifest });
        }
        self.known = known;
        (self.known.len(), new)
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.running.contains_key(name)
    }

    pub fn start(&mut self, name: &str) -> Result<(), String> {
        if self.running.contains_key(name) {
            return Err(format!("{name} is already started (restart reloads it)"));
        }
        self.start_chain(name, &mut Vec::new())
    }

    fn start_chain(&mut self, name: &str, chain: &mut Vec<String>) -> Result<(), String> {
        if self.running.contains_key(name) {
            return Ok(());
        }
        if chain.iter().any(|c| c == name) {
            return Err(format!("dependency loop: {} -> {name}", chain.join(" -> ")));
        }
        if !self.known.contains_key(name) {
            self.refresh();
        }
        let dir = self.known.get(name).map(|k| k.dir.clone()).ok_or_else(|| {
            format!(
                "no resource named {name} in {}",
                self.config.resources.display()
            )
        })?;
        let manifest = manifest::read(&dir).map_err(|e| format!("{name}: {e}"));
        if let Some(known) = self.known.get_mut(name) {
            known.manifest = manifest.clone();
        }
        let manifest = manifest?;
        chain.push(name.to_owned());
        for dependency in &manifest.dependencies {
            self.start_chain(dependency, chain)
                .map_err(|e| format!("{name} needs {dependency}: {e}"))?;
        }
        chain.pop();
        for note in &manifest.notes {
            self.log(Level::Warn, format!("{name}: {note}"));
        }
        self.registry.set_state(name, State::Starting);
        self.registry
            .trigger("onResourceStarting", &[Value::Str(name.to_owned())]);
        let instance = match lua::Instance::new(self.registry.clone(), name, Some(dir.clone())) {
            Ok(instance) => instance,
            Err(e) => {
                self.registry.forget(name);
                self.registry.set_state(name, State::Stopped);
                return Err(format!("{name}: {e}"));
            }
        };
        for script in &manifest.scripts {
            let chunk = chunk_name(name, &dir, script);
            if script
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lua"))
            {
                instance.run_file(script, &chunk);
            } else {
                self.log(
                    Level::Warn,
                    format!("{chunk}: only Lua scripts run for now"),
                );
            }
        }
        let mut profile = Profile::default();
        profile.add(instance.sample());
        self.running.insert(
            name.to_owned(),
            Running {
                instance,
                manifest,
                profile,
            },
        );
        self.registry.set_state(name, State::Started);
        self.log(Level::Info, format!("Started resource ^2{name}^0"));
        self.registry
            .trigger("onResourceStart", &[Value::Str(name.to_owned())]);
        Ok(())
    }

    fn dependents(&self, name: &str) -> Vec<String> {
        self.running
            .iter()
            .filter(|(other, r)| {
                other.as_str() != name && r.manifest.dependencies.iter().any(|d| d == name)
            })
            .map(|(other, _)| other.clone())
            .collect()
    }

    fn all_dependents(&self, name: &str) -> Vec<String> {
        let mut found: BTreeSet<String> = BTreeSet::new();
        let mut todo = vec![name.to_owned()];
        while let Some(next) = todo.pop() {
            for dependent in self.dependents(&next) {
                if found.insert(dependent.clone()) {
                    todo.push(dependent);
                }
            }
        }
        found.into_iter().collect()
    }

    pub fn stop(&mut self, name: &str) -> Result<(), String> {
        if !self.running.contains_key(name) {
            return Err(format!("{name} is not started"));
        }
        for dependent in self.dependents(name) {
            let _ = self.stop(&dependent);
        }
        self.registry.set_state(name, State::Stopping);
        self.registry
            .trigger("onResourceStop", &[Value::Str(name.to_owned())]);
        self.registry.forget(name);
        self.running.remove(name);
        draw::forget(name);
        self.registry.set_state(name, State::Stopped);
        self.log(Level::Info, format!("Stopped resource ^3{name}^0"));
        Ok(())
    }

    /// Stops and starts again, and brings back the resources that depended on it.
    pub fn restart(&mut self, name: &str) -> Result<(), String> {
        if !self.running.contains_key(name) {
            return Err(format!("{name} is not started (start or ensure runs it)"));
        }
        let dependents = self.all_dependents(name);
        self.stop(name)?;
        self.start(name)?;
        for dependent in dependents {
            if !self.running.contains_key(&dependent)
                && let Err(e) = self.start(&dependent)
            {
                self.log(Level::Error, e);
            }
        }
        Ok(())
    }

    /// Starts the resource, or restarts it when it runs.
    pub fn ensure(&mut self, name: &str) -> Result<(), String> {
        if self.running.contains_key(name) {
            self.restart(name)
        } else {
            self.start(name)
        }
    }

    pub fn tick(&mut self, now: Instant) {
        self.ticks += 1;
        for running in self.running.values() {
            running.instance.tick(now);
        }
        if let Some(console) = &self.console {
            console.tick(now);
        }
        for running in self.running.values_mut() {
            let sample = running.instance.sample();
            running.profile.add(sample);
        }
    }

    /// Lua typed in the console, run in its own state with the scripts' API.
    pub fn eval(&mut self, code: &str) -> Result<Vec<String>, String> {
        if self.console.is_none() {
            self.console = Some(lua::Instance::new(self.registry.clone(), CONSOLE, None)?);
        }
        match &self.console {
            Some(console) => console.eval(code),
            None => Ok(Vec::new()),
        }
    }

    /// Runs a command a resource registered; false when no resource has one by this name.
    pub fn command(&self, name: &str, args: &[String], raw: &str) -> bool {
        let Some((resource, call)) = self.registry.command(name) else {
            return false;
        };
        let values = vec![
            Value::Int(0),
            Value::List(args.iter().cloned().map(Value::Str).collect()),
            Value::Str(raw.to_owned()),
        ];
        if let Err(e) = call(values) {
            self.registry
                .script_error(&resource, &format!("in command {name}: {e}"));
        }
        true
    }

    pub fn take_queued(&self) -> Vec<String> {
        self.registry.take_queued()
    }

    pub fn view(&self) -> Snapshot {
        let resources = self
            .known
            .iter()
            .map(|(name, known)| {
                let running = self.running.get(name);
                let manifest = running
                    .map(|r| &r.manifest)
                    .or(known.manifest.as_ref().ok());
                let mut view = ResourceView {
                    name: name.clone(),
                    state: self.registry.state(name),
                    description: manifest.map(|m| m.description.clone()).unwrap_or_default(),
                    version: manifest.map(|m| m.version.clone()).unwrap_or_default(),
                    threads: running.map_or(0, |r| r.instance.threads()),
                    problem: known.manifest.as_ref().err().cloned(),
                    ..ResourceView::default()
                };
                if let Some(running) = running {
                    running.profile.fill(&mut view);
                }
                view
            })
            .collect();
        Snapshot {
            resources,
            commands: self.registry.command_names(),
            ticks: self.ticks,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use crate::log::Line;
    use crate::natives::{Failure, Root, ScriptTask, ScriptVm, db, vec3_cells};

    pub(crate) struct Folder(PathBuf);

    impl Folder {
        pub(crate) fn new(name: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "vi-scripting-test-{}-{name}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub(crate) fn path(&self, relative: &str) -> PathBuf {
            if relative.is_empty() {
                self.0.clone()
            } else {
                self.0.join(relative)
            }
        }

        pub(crate) fn write(&self, relative: &str, content: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A script array of the player and 0x11:0x21, laid out as the game lays out its script arrays.
    static NEARBY: [u64; 9] = [0, 2 | (0x20 << 32), 16, 0, 0, 0x10, 0x20, 0x11, 0x21];

    /// A stand-in game: PLAYER_PED_ID is entity 0x10:0x20, whose object holds its coords, GET_ENTITY_COORDS
    /// (1.5, -2, 3), GET_CLOCK_HOURS 7, GET_CLOSEST_PED finds the player, GET_PED_NEARBY_PEDS gives `NEARBY`, and
    /// any native whose first argument is 0xDEAD faults.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) calls: Mutex<Vec<(&'static str, Vec<u64>)>>,
        timer: std::sync::atomic::AtomicU64,
        pub(crate) vm: Arc<FakeVm>,
    }

    /// An empty script array, and one of two 8-byte elements, laid out as the game lays them out.
    static EMPTY: [u64; 5] = [0, 0, 8, 0, 0];
    static FILLED: [u64; 7] = [0, 2 | (2 << 32), 8, 0, 0, 0xA1, 0xB2];

    /// A task the game completes when the test says, its result 12 bytes at +0x28; roots counted as they go.
    pub(crate) struct FakeVm {
        task: Box<Mutex<[u8; 0x40]>>,
        pub(crate) roots: AtomicU32,
    }

    impl Default for FakeVm {
        fn default() -> Self {
            Self {
                task: Box::new(Mutex::new([0; 0x40])),
                roots: AtomicU32::new(0),
            }
        }
    }

    impl FakeVm {
        fn task_address(&self) -> u64 {
            self.task.lock().unwrap().as_ptr() as u64
        }

        pub(crate) fn complete(&self, result: [u8; 12]) {
            let mut task = self.task.lock().unwrap();
            task[0x12] = ScriptTask::COMPLETED;
            task[0x28..0x34].copy_from_slice(&result);
        }
    }

    impl ScriptVm for FakeVm {
        fn type_handle(&self, name: &str) -> Result<Option<u32>, String> {
            Ok(match name {
                "System.Threading.Tasks.Task`1<PedMethods+CharacterAppearanceHandle>" => Some(0xB5D1),
                "HashString" => Some(0xB5D5),
                _ => None,
            })
        }

        fn root(&self, object: u64) -> Result<Root, String> {
            let cell = Box::into_raw(Box::new(object)) as u64;
            self.roots.fetch_add(1, Ordering::Relaxed);
            let roots: *const AtomicU32 = &self.roots;
            let roots = roots as usize;
            Ok(Root::new(
                cell,
                Box::new(move || {
                    drop(unsafe { Box::from_raw(cell as *mut u64) });
                    unsafe { &*(roots as *const AtomicU32) }.fetch_sub(1, Ordering::Relaxed);
                }),
            ))
        }

        fn new_array(&self, element: u32, _: u32) -> Result<Root, String> {
            if element != 0xB5D5 {
                return Err(format!("no type {element:#x}"));
            }
            self.root(EMPTY.as_ptr() as u64)
        }

        fn task(&self, object: u64) -> Option<ScriptTask> {
            (object == self.task_address()).then(|| {
                let task = self.task.lock().unwrap();
                ScriptTask {
                    status: task[0x12],
                    result: task[0x28..0x34].to_vec(),
                }
            })
        }
    }

    impl Backend for Fake {
        fn bound(&self, _: u64) -> bool {
            true
        }

        fn invoke(&self, id: u64, args: &[u64], ret: &mut [u64]) -> Result<(), Failure> {
            let name = db().by_id(id).map_or("?", |n| n.name);
            self.calls.lock().unwrap().push((name, args.to_vec()));
            if args.first() == Some(&0xDEAD) {
                return Err(Failure::Fault(
                    "exception 0xC0000005 at game+0x1234 (read of 0x0), caught".into(),
                ));
            }
            match name {
                "PLAYER_PED_ID" => {
                    ret[0] = 0x10;
                    ret[1] = 0x20;
                }
                "GET_ENTITY_COORDS" => ret[..2].copy_from_slice(&vec3_cells([1.5, -2.0, 3.0])),
                "GET_CLOCK_HOURS" => ret[0] = 7,
                "GET_CLOSEST_PED" => {
                    unsafe { (args[5] as *mut [u64; 2]).write([0x10, 0x20]) };
                    ret[0] = 1;
                }
                "GET_PED_NEARBY_PEDS" => unsafe {
                    (args[2] as *mut u64).write(NEARBY.as_ptr() as u64)
                },
                "GET_GAME_TIMER" => ret[0] = self.timer.fetch_add(100, Ordering::Relaxed),
                "GET_ENTITY_MODEL" => ret[0] = 0x6B13_B6B4_3F95_9856,
                "_GET_ENTITY_LABEL_HASH" => ret[0] = 0xDEAD_BEEF,
                "_REQUEST_OUTFIT_FROM_PED" => ret[0] = self.vm.task_address(),
                "_GET_GARMENTS_OF_KIT" => unsafe {
                    (args[2] as *mut u64).write(FILLED.as_ptr() as u64)
                },
                _ => {}
            }
            Ok(())
        }

        fn vm(&self) -> Option<Arc<dyn ScriptVm>> {
            Some(self.vm.clone())
        }

        fn entity_address(&self, lo: u64, hi: u64) -> Result<Option<u64>, Failure> {
            static PED: [f32; 3] = [1.5, -2.0, 3.0];
            Ok(((lo, hi) == (0x10, 0x20)).then_some(PED.as_ptr() as u64))
        }

        fn game_base(&self) -> Option<u64> {
            Some(0x1_4000_0000)
        }
    }

    pub(crate) struct Harness {
        pub(crate) scripting: Scripting,
        pub(crate) lines: Arc<Mutex<Vec<Line>>>,
        pub(crate) fake: Arc<Fake>,
        _folder: Folder,
        offset: Duration,
    }

    impl Harness {
        pub(crate) fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let folder = Folder::new(name);
            for (path, content) in files {
                folder.write(path, content);
            }
            let lines: Arc<Mutex<Vec<Line>>> = Arc::default();
            let sink_lines = lines.clone();
            let fake = Arc::new(Fake::default());
            let mut config = Config::new(folder.path(""));
            config.watchdog = Duration::from_millis(150);
            let scripting = Scripting::new(
                config,
                Arc::new(move |line| sink_lines.lock().unwrap().push(line)),
                fake.clone(),
            );
            Self {
                scripting,
                lines,
                fake,
                _folder: folder,
                offset: Duration::ZERO,
            }
        }

        pub(crate) fn tick(&mut self, ms: u64) {
            self.offset += Duration::from_millis(ms);
            self.scripting.tick(Instant::now() + self.offset);
        }

        /// The lines printed since the last call, color codes left out.
        pub(crate) fn take(&self) -> Vec<String> {
            self.lines
                .lock()
                .unwrap()
                .drain(..)
                .map(|l| crate::log::strip_colors(&l.text))
                .collect()
        }

        pub(crate) fn printed(&self, wanted: &str) -> bool {
            self.lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| crate::log::strip_colors(&l.text).contains(wanted))
        }
    }

    fn one(name: &str, main: &str) -> Harness {
        Harness::new(name, &[("test/main.lua", main)])
    }

    #[test]
    fn natives_take_and_return_entities_and_vectors() {
        let mut h = one(
            "natives",
            "local ped = PlayerPedId()\n\
             local c = GetEntityCoords(ped, false)\n\
             print(tostring(ped), c.x, c.y, c.z, ped == PLAYER_PED_ID(), #vector3(3, 4, 0))",
        );
        h.scripting.start("test").unwrap();
        assert!(
            h.printed("Entity(0x10:0x20)    1.5    -2.0    3.0    true    5.0"),
            "{:?}",
            h.take()
        );
        let calls = h.fake.calls.lock().unwrap().clone();
        assert_eq!(calls[0], ("PLAYER_PED_ID", vec![]));
        assert_eq!(calls[1], ("GET_ENTITY_COORDS", vec![0x10, 0x20, 0]));
    }

    #[test]
    fn wrong_arguments_never_reach_the_game() {
        let mut h = one(
            "arguments",
            "print(pcall(GetEntityCoords, 'not an entity'))\n\
             print(pcall(SetClockTime, 1, 2, 3, false, 'extra'))\n\
             print(pcall(SetClockTime, {}, 2, 3, false))",
        );
        h.scripting.start("test").unwrap();
        let out = h.take().join("\n");
        assert!(
            out.contains("false    GET_ENTITY_COORDS argument 1 (Entity): expected an entity"),
            "{out}"
        );
        assert!(
            out.contains("SET_CLOCK_TIME takes 4 argument(s), 5 given"),
            "{out}"
        );
        assert!(
            out.contains("SET_CLOCK_TIME argument 1 (int): cannot pass this, got table"),
            "{out}"
        );
        assert!(h.fake.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn memory_reads_return_nil_where_nothing_is_readable() {
        let mut h = one(
            "memory",
            "local at = Memory.GetEntityAddress(PlayerPedId())\n\
             local v = Memory.ReadVector3(at)\n\
             print(v.x, v.y, v.z, Memory.ReadFloat(at + 4), Memory.IsReadable(at, 12))\n\
             print(Memory.ReadInt(0), Memory.ReadInt64(8), Memory.ReadString(16), Memory.IsReadable(0))\n\
             local b = NativeBuffer(16)\n\
             b:WriteInt(0, -2)\n\
             b:WriteInt(4, 0x6948)\n\
             print(Memory.ReadInt(b), Memory.ReadUInt(b.address), Memory.ReadString(b.address + 4))\n\
             print(#Memory.ReadBytes(b, 16), Memory.ReadByte(b.address + 1), Memory.ReadBool(b.address + 8))\n\
             print(Memory.GetGameBase(), pcall(Memory.GetEntityAddress, 0))\n\
             print(pcall(Memory.ReadBytes, b, 0))\n\
             print(pcall(Memory.ReadInt, 'text'))",
        );
        h.scripting.start("test").unwrap();
        let out = h.take().join("\n");
        for want in [
            "1.5    -2.0    3.0    -2.0    true",
            "nil    nil    nil    false",
            "-2    4294967294    Hi",
            "16    255    false",
            "5368709120    false    runtime error: expected an entity",
            "false    runtime error: a read takes 1 to 1048576 bytes",
            "false    runtime error: expected an address, got string",
        ] {
            assert!(out.contains(want), "{out}");
        }
    }

    #[test]
    fn entities_come_back_from_what_natives_write() {
        let mut h = one(
            "written",
            "local found, buf = GetClosestPed(vector3(0, 0, 0), 15.0, false, true, nil, false, true, false, false)\n\
             local ped = buf:ReadEntity(0)\n\
             print(found, ped == PlayerPedId(), GetPedHeight(ped))\n\
             local n, at, size = Memory.ReadScriptArray(GetPedNearbyPeds(ped, nil, 0):ReadInt64(0))\n\
             print(n, size, Memory.ReadEntity(at) == ped, tostring(Memory.ReadEntity(at + size)))\n\
             print(Memory.ReadScriptArray(0), Memory.ReadEntity(0), pcall(buf.ReadEntity, buf, 4090))",
        );
        h.scripting.start("test").unwrap();
        let out = h.take().join("\n");
        for want in [
            "true    true    0.0",
            "2    16    true    Entity(0x11:0x21)",
            "nil    nil    false",
        ] {
            assert!(out.contains(want), "{out}");
        }
        let calls = h.fake.calls.lock().unwrap().clone();
        assert!(
            calls.contains(&("_GET_PED_HEIGHT", vec![0x10, 0x20])),
            "{calls:?}"
        );
    }

    #[test]
    fn a_faulting_native_is_an_error_and_the_game_goes_on() {
        let mut h = one(
            "fault",
            "print(pcall(SetClockTime, 0xDEAD, 0, 0, false))\nprint('still here')",
        );
        h.scripting.start("test").unwrap();
        let out = h.take().join("\n");
        assert!(out.contains("SET_CLOCK_TIME faulted in test"), "{out}");
        assert!(
            out.contains("false    SET_CLOCK_TIME faulted: exception 0xC0000005"),
            "{out}"
        );
        assert!(out.contains("still here"), "{out}");
    }

    #[test]
    fn threads_wait_on_the_clock() {
        let mut h = one(
            "threads",
            "CreateThread(function() print('a') Wait(1000) print('b') end)\n\
             SetTimeout(3000, function() print('c') end)\n\
             print('main')",
        );
        h.scripting.start("test").unwrap();
        assert!(h.take().contains(&"main".to_owned()));
        h.tick(10);
        assert_eq!(h.take(), ["a"]);
        h.tick(400);
        assert!(h.take().is_empty());
        h.tick(1000);
        assert_eq!(h.take(), ["b"]);
        h.tick(2500);
        assert_eq!(h.take(), ["c"]);
    }

    #[test]
    fn events_reach_every_resource_and_a_failing_handler_hurts_no_one() {
        let mut h = Harness::new(
            "events",
            &[
                (
                    "one/main.lua",
                    "AddEventHandler('ping', function(n, t) print('one got', n, t.k, t[1]) end)",
                ),
                (
                    "two/main.lua",
                    "AddEventHandler('ping', function() error('boom') end)",
                ),
                (
                    "three/main.lua",
                    "AddEventHandler('ping', function(n) Wait(500) print('three after wait', n) end)",
                ),
            ],
        );
        for name in ["one", "two", "three"] {
            h.scripting.start(name).unwrap();
        }
        h.take();
        h.scripting
            .eval("TriggerEvent('ping', 42, { k = 'v', 'first' })")
            .unwrap();
        let out = h.take().join("\n");
        assert!(out.contains("one got    42    v    first"), "{out}");
        assert!(
            out.contains("SCRIPT ERROR: in a handler of 'ping'"),
            "{out}"
        );
        assert!(out.contains("boom"), "{out}");
        h.tick(600);
        assert_eq!(h.take(), ["three after wait    42"]);
    }

    #[test]
    fn exports_answer_other_resources() {
        let mut h = Harness::new(
            "exports",
            &[
                (
                    "lib/main.lua",
                    "exports('greet', function(name) return 'hi ' .. name, 7 end)",
                ),
                (
                    "app/manifest.lua",
                    "dependency 'lib'\nscripts { 'main.lua' }",
                ),
                (
                    "app/main.lua",
                    "print(exports.lib:greet('a'))\nprint(exports['lib'].greet('b'))\n\
                     print(pcall(function() return exports.lib:nope() end))",
                ),
            ],
        );
        h.scripting.start("app").unwrap();
        assert!(h.scripting.is_running("lib"));
        let out = h.take().join("\n");
        assert!(out.contains("hi a    7"), "{out}");
        assert!(out.contains("hi b    7"), "{out}");
        assert!(
            out.contains("resource lib has no export named nope"),
            "{out}"
        );
    }

    #[test]
    fn commands_reach_their_resource_and_leave_with_it() {
        let mut h = one(
            "commands",
            "RegisterCommand('hi', function(source, args, raw) print(source, #args, args[1], raw) end)\n\
             AddEventHandler('onResourceStop', function(name) print('stopping', name) end)",
        );
        h.scripting.start("test").unwrap();
        assert!(
            h.scripting
                .command("hi", &["a".into(), "b".into()], "hi a b")
        );
        assert!(h.printed("0    2    a    hi a b"));
        h.scripting.stop("test").unwrap();
        assert!(h.printed("stopping    test"));
        assert!(!h.scripting.command("hi", &[], "hi"));
        assert_eq!(h.scripting.registry().state("test"), "stopped");
    }

    #[test]
    fn dependencies_start_first_and_loops_are_refused() {
        let mut h = Harness::new(
            "dependencies",
            &[
                ("a/manifest.lua", "dependency 'b'\nscript 'main.lua'"),
                ("a/main.lua", "print('a up')"),
                ("b/manifest.lua", "script 'main.lua'"),
                ("b/main.lua", "print('b up')"),
                ("x/manifest.lua", "dependency 'y'\nscript 'main.lua'"),
                ("x/main.lua", ""),
                ("y/manifest.lua", "dependency 'x'\nscript 'main.lua'"),
                ("y/main.lua", ""),
            ],
        );
        h.scripting.start("a").unwrap();
        let order: Vec<String> = h
            .take()
            .into_iter()
            .filter(|l| l.ends_with(" up"))
            .collect();
        assert_eq!(order, ["b up", "a up"]);
        let loop_error = h.scripting.start("x").unwrap_err();
        assert!(
            loop_error.contains("dependency loop: x -> y -> x"),
            "{loop_error}"
        );
        h.scripting.restart("b").unwrap();
        assert!(h.scripting.is_running("a"), "a comes back after b restarts");
    }

    #[test]
    fn the_watchdog_stops_a_runaway_script_and_the_rest_runs_on() {
        let mut h = Harness::new(
            "watchdog",
            &[
                (
                    "busy/main.lua",
                    "CreateThread(function() while true do end end)",
                ),
                (
                    "calm/main.lua",
                    "CreateThread(function() while true do Wait(0) print('tick') end end)",
                ),
            ],
        );
        h.scripting.start("busy").unwrap();
        h.scripting.start("calm").unwrap();
        h.take();
        let started = Instant::now();
        h.tick(10);
        assert!(started.elapsed() < Duration::from_secs(2));
        let out = h.take().join("\n");
        assert!(
            out.contains("SCRIPT ERROR: ran for more than 150 ms without Wait()"),
            "{out}"
        );
        assert!(out.contains("busy/main.lua:1"), "{out}");
        for _ in 0..3 {
            h.tick(10);
            assert_eq!(h.take(), ["tick"]);
        }
    }

    #[test]
    fn script_errors_name_the_file_and_line() {
        let mut h = Harness::new(
            "errors",
            &[
                ("lua/main.lua", "local x = nil\nx.y = 1\n"),
                ("native/main.lua", "print('first')\nGetEntityCoords('x')\n"),
            ],
        );
        h.scripting.start("lua").unwrap();
        h.scripting.start("native").unwrap();
        let out = h.take().join("\n");
        assert!(out.contains("SCRIPT ERROR: lua/main.lua:2:"), "{out}");
        assert!(
            out.contains("SCRIPT ERROR: native/main.lua:2: GET_ENTITY_COORDS argument 1 (Entity)"),
            "{out}"
        );
    }

    #[test]
    fn the_sandbox_has_no_exit_and_no_files() {
        let mut h = one(
            "sandbox",
            "print(os.exit, io, dofile, loadfile, package, os.time ~= nil)\n\
             print(pcall(load, string.dump(function() end)))",
        );
        h.scripting.start("test").unwrap();
        let out = h.take().join("\n");
        assert!(
            out.contains("nil    nil    nil    nil    nil    true"),
            "{out}"
        );
        assert!(out.contains("attempt to load a binary chunk"), "{out}");
    }

    #[test]
    fn the_console_evaluates_expressions_and_statements() {
        let mut h = one("console", "");
        assert_eq!(h.scripting.eval("1 + 2").unwrap(), ["3"]);
        assert_eq!(
            h.scripting.eval("vector3(1, 2.5, 3)").unwrap(),
            ["vector3(1, 2.5, 3)"]
        );
        assert!(h.scripting.eval("x = 5").unwrap().is_empty());
        assert_eq!(h.scripting.eval("x, GetClockHours()").unwrap(), ["5", "7"]);
        assert!(h.scripting.eval("this is not lua").is_err());
    }

    #[test]
    fn the_profile_counts_each_resource_on_its_own() {
        let mut h = Harness::new(
            "profile",
            &[
                (
                    "heavy/main.lua",
                    "exports('work', function() local s = 0 for i = 1, 300000 do s = s + i end return s end)\n\
                     CreateThread(function() while true do GetClockHours() GetClockHours() Wait(0) end end)",
                ),
                (
                    "light/main.lua",
                    "CreateThread(function() while true do exports.heavy:work() Wait(0) end end)",
                ),
            ],
        );
        h.scripting.start("heavy").unwrap();
        h.scripting.start("light").unwrap();
        for _ in 0..5 {
            h.tick(16);
        }
        let view = h.scripting.view();
        let heavy = view.resources.iter().find(|r| r.name == "heavy").unwrap();
        let light = view.resources.iter().find(|r| r.name == "light").unwrap();
        assert!(heavy.cpu_ms > light.cpu_ms, "{heavy:?} {light:?}");
        assert!(heavy.peak_ms >= heavy.cpu_ms);
        assert!(heavy.memory > 0 && light.memory > 0);
        assert!(
            (1.5..=2.5).contains(&heavy.natives_per_tick),
            "{}",
            heavy.natives_per_tick
        );
        assert_eq!(light.natives_per_tick, 0.0);
        assert_eq!(heavy.history.len(), 6);
    }

    #[test]
    fn the_noclip_example_flies_along_the_camera() {
        let mut h = Harness::new(
            "noclip",
            &[
                (
                    "noclip/manifest.lua",
                    include_str!("../../assets/resources/[examples]/noclip/manifest.lua"),
                ),
                (
                    "noclip/main.lua",
                    include_str!("../../assets/resources/[examples]/noclip/main.lua"),
                ),
            ],
        );
        h.scripting.start("noclip").unwrap();
        assert!(
            crate::keys::bindings()
                .iter()
                .any(|(key, command, _, resource)| *key == 0x78
                    && command == "noclip"
                    && resource == "noclip")
        );
        assert!(h.scripting.command("noclip", &[], "noclip"));
        crate::keys::event(u32::from(b'W'), true);
        h.tick(16);
        h.tick(16);
        crate::keys::event(u32::from(b'W'), false);
        let calls = h.fake.calls.lock().unwrap().clone();
        let called = |name: &str, args: &[u64]| calls.iter().any(|(n, a)| *n == name && a == args);
        assert!(
            called("FREEZE_ENTITY_POSITION", &[0x10, 0x20, 1]),
            "{calls:?}"
        );
        assert!(called("SET_ENTITY_VISIBLE", &[0x10, 0x20, 0]), "{calls:?}");
        let moved = calls
            .iter()
            .find(|(n, _)| *n == "SET_ENTITY_COORDS")
            .expect("the noclip moves the player");
        let [x, y, z] = crate::natives::cells_vec3(&moved.1[2..4]);
        assert_eq!((x, z), (1.5, 3.0));
        assert!((y - -1.0).abs() < 1e-4, "10 m/s for 0.1 s along +y: {y}");
        h.scripting.stop("noclip").unwrap();
        let calls = h.fake.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .rev()
                .any(|(n, a)| *n == "FREEZE_ENTITY_POSITION" && a == &[0x10, 0x20, 0]),
            "stopping the resource lands the player"
        );
        assert!(
            !crate::keys::bindings()
                .iter()
                .any(|(_, _, _, r)| r == "noclip")
        );
    }

    #[test]
    fn snapshots_list_resources_with_their_manifest() {
        let mut h = Harness::new(
            "snapshot",
            &[
                (
                    "[group]/one/manifest.lua",
                    "description 'First'\nversion '1.2'\nscript 'main.lua'",
                ),
                (
                    "[group]/one/main.lua",
                    "RegisterCommand('first', function() end)",
                ),
                ("two/main.lua", ""),
            ],
        );
        h.scripting.start("one").unwrap();
        let view = h.scripting.view();
        let one = view.resources.iter().find(|r| r.name == "one").unwrap();
        assert_eq!(
            (one.state, one.description.as_str(), one.version.as_str()),
            ("started", "First", "1.2")
        );
        assert_eq!(
            view.resources
                .iter()
                .find(|r| r.name == "two")
                .unwrap()
                .state,
            "stopped"
        );
        assert_eq!(view.commands, ["first"]);
    }

    #[test]
    fn async_natives_hand_back_tasks_that_scripts_await() {
        let mut h = one(
            "tasks",
            "CreateThread(function()\n\
                 local outfit = Script.TaskType('PedMethods+CharacterAppearanceHandle')\n\
                 local task = RequestOutfitFromPed(PlayerPedId(), 0x31979DC0, 0, outfit)\n\
                 print('waiting', task:IsCompleted(), task:Status(), task:Await(0), task:Result())\n\
                 print('awaited', task:Await())\n\
                 local a, b = task:Cells()\n\
                 print(string.format('cells %x %x', a, b), task:Result():ReadInt(8))\n\
                 ApplyInventoryItemToPed(PlayerPedId(), a, b, false)\n\
                 task:Release()\n\
                 print(tostring(task), pcall(task.Status, task))\n\
             end)",
        );
        h.scripting.start("test").unwrap();
        h.tick(16);
        h.tick(16);
        assert!(
            h.printed("waiting    false    running    running    nil"),
            "{:?}",
            h.take()
        );
        assert_eq!(h.fake.vm.roots.load(Ordering::Relaxed), 1, "the task is held");
        h.fake.vm.complete([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        h.tick(16);
        let out = h.take().join("\n");
        assert!(out.contains("awaited    completed"), "{out}");
        assert!(out.contains("cells 807060504030201 c0b0a09    202050057"), "{out}");
        assert!(
            out.contains("ScriptObject(released)    false") && out.contains("was released"),
            "{out}"
        );
        assert_eq!(h.fake.vm.roots.load(Ordering::Relaxed), 0, "the task was let go");
        let calls = h.fake.calls.lock().unwrap().clone();
        let request = calls
            .iter()
            .find(|(n, _)| *n == "_REQUEST_OUTFIT_FROM_PED")
            .unwrap();
        assert_eq!(request.1, [0x10, 0x20, 0x31979DC0, 0, 0xB5D1]);
        let apply = calls
            .iter()
            .find(|(n, _)| *n == "_APPLY_INVENTORY_ITEM_TO_PED")
            .unwrap();
        assert_eq!(apply.1, [0x10, 0x20, 0x0807_0605_0403_0201, 0x0C0B_0A09, 0]);
    }

    #[test]
    fn arrays_pass_by_ref_and_follow_what_the_native_leaves() {
        let mut h = one(
            "arrays",
            "local tags = Script.NewArray('HashString')\n\
             print('empty', tags:Read())\n\
             GetGarmentsOfKit(5, nil, tags)\n\
             local count, first, size = tags:Read()\n\
             print('filled', count, size, Memory.ReadInt64(first), Memory.ReadInt64(first + size))\n\
             print(pcall(Script.NewArray, 'Nowhere'))\n\
             print(Script.TypeHandle('HashString'), Script.TypeHandle('Nowhere'))",
        );
        h.scripting.start("test").unwrap();
        let out = h.take().join("\n");
        assert!(out.contains("empty    0"), "{out}");
        assert!(out.contains("filled    2    8    161    178"), "{out}");
        assert!(
            out.contains("false") && out.contains("no type Nowhere in the game script"),
            "{out}"
        );
        assert!(out.contains("46549    nil"), "{out}");
        let calls = h.fake.calls.lock().unwrap().clone();
        let (_, args) = calls
            .iter()
            .find(|(n, _)| *n == "_GET_GARMENTS_OF_KIT")
            .unwrap();
        assert_eq!(args[0], 5);
        assert_ne!(args[2], EMPTY.as_ptr() as u64, "the cell, not the array");
    }

    #[test]
    fn hashes_come_back_whole_in_64_bits_and_as_32_bits_otherwise() {
        let mut h = one(
            "hashes",
            "print(string.format('%x %x', GetEntityModel(PlayerPedId()), GetEntityLabelHash(PlayerPedId())))",
        );
        h.scripting.start("test").unwrap();
        assert!(h.printed("6b13b6b43f959856 deadbeef"), "{:?}", h.take());
    }
}
