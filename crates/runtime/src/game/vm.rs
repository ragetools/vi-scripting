//! The script VM's own objects, for natives that take or hand one back (build 1794606036): type handles found
//! by name in the program of the game script natives run as, the call frame a script's own call pushes, roots
//! that keep an object from the collector, tasks and arrays.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::natives::{guarded, title_tls_block};
use super::{read, script, tick};
use crate::memory;
use crate::natives::{Root, ScriptTask, ScriptVm, joaat};

const BUILD: u32 = 1_794_606_036;

/// The type resolver of handle-taking natives (`_REQUEST_OUTFIT_FROM_PED` and the `*_ASYNC` ones): the program
/// of the current frame (`ctx->vtbl[0x20]`), its module table, then a module's types; read from past the title
/// TLS reads VIctory may rewrite.
const RESOLVE: usize = 0x20A_0340;
const RESOLVE_SITES: [(usize, &str); 3] = [
    (
        0x33,
        "48 8B 88 78 14 00 00 48 8B 01 FF 50 20 85 F6 0F 88 ? ? ? ? 48 8B 88 48 01 00 00 8B 90 44 01 00 00",
    ),
    (
        0x9C,
        "2B 70 10 48 8B 00 48 8B 40 30 48 89 F1 48 C1 E1 07 48 8D 14 F1 83 7C 10 6C 00",
    ),
    (0xF8, "0F BA E6 1E 72 ? 81 E6 FF FF FF 3F 48 8D 0D"),
];
const BUILTINS_LEA: usize = 0x104;
/// `ctx->vtbl[0x20]`: the program of the top frame whose `+0x18` is set.
const FRAME_TOP: usize = 0x3DD_2E0;
const FRAME_TOP_BYTES: &str =
    "48 8B 41 48 48 83 C0 38 48 83 78 E0 00 48 8D 40 C8 74 F5 48 8B 40 08 C3";
/// What a script call pushes: ip, program, argument and local stack tops.
const FRAME_PUSH: usize = 0x3DE_2390;
const FRAME_PUSH_BYTES: &str = "56 57 53 48 83 EC 20 48 89 CB 48 8B 49 48 44 89 C6 48 89 D7 48 83 C1 38 \
     48 89 4B 48 E8 ? ? ? ? 89 F0 48 03 87 E8 00 00 00 48 8B 4B 48 C5 F8 57 C0 48 89 01 48 89 79 08 \
     48 8B 83 90 00 00 00 48 89 41 10 48 8B 43 70 48 89 41 18 48 89 41 20";
/// A method call checks the next frame against the end of the frames before pushing it.
const FRAME_LIMIT: usize = 0x3DE_1FE5;
const FRAME_LIMIT_BYTES: &str = "48 8B 46 48 48 83 C0 38 48 3B 46 58 72 01 CC";
/// Binding a thread to a context: `ctx+0x20` is the thread's program.
const BIND: usize = 0x4F6_7770;
const BIND_BYTES: &str = "48 8B 41 08 48 85 C0 74 10 48 8B 90 70 02 00 00 48 8B 80 C0 02 00 00 EB 04 \
                          31 C0 31 D2 48 89 41 18 48 89 51 20 C3";
/// Forgetting a run-time type: their count, then their table.
const RUNTIME_TYPES: usize = 0x3DD_E700;
const RUNTIME_TYPES_BYTES: &str =
    "56 57 48 83 EC 28 8B 71 1C 8B 05 ? ? ? ? 48 85 C0 74 22 48 8B 15";
/// `int root(object)`: a cell of this thread's root table; checked from past its TLS read.
const ROOT: usize = 0x517_1EC0;
const ROOT_BYTES: &str = "48 89 CA 48 8D 0D ? ? ? ? 48 8B 00 48 63 80 ? ? ? ? 48 8D 04 40 48 C1 E0 04 \
                          48 01 C1 E9";
const ROOT_AT: usize = 9;
const ROOT_ADD_HEAD: &str = "56 8B 41 14 44 8B 41 18 44 39 C0 74";
const ROOT_FREE: usize = 0x517_1EF0;
const ROOT_FREE_BYTES: &str = "89 CA 48 8D 0D ? ? ? ? 48 8B 00 48 63 80 ? ? ? ? 48 8D 04 40 48 C1 E0 04 \
                               48 01 C1 E9";
const ROOT_FREE_HEAD: &str = "85 D2 78 ? 39 51 04 7E ? 48 8B 41 08";
/// `array* new_array(count, capacity, element type)`.
const ARRAY_NEW: usize = 0xAE_B590;
const ARRAY_NEW_BYTES: &str =
    "56 48 83 EC 20 85 D2 89 CE 0F 44 D1 4C 89 C1 E8 ? ? ? ? 89 70 08 48 83 C4 20 5E C3";
/// A task's result written: where its payload starts and how long it is, from its type.
const TASK_RESULT: usize = 0xBC_CB60;
const TASK_RESULT_BYTES: &str = "48 8B 01 41 BA 01 00 00 00 4C 8D 59 18 44 8A 48 72 C4 42 B1 F7 D2 \
     41 80 F9 03 45 0F B6 CA 41 BA 10 00 00 00 4D 0F 45 D1 44 8B 48 70 0F B6 40 73";
/// A task's status set: done from 5 to 7.
const TASK_STATUS: usize = 0xDD_2CF0;
const TASK_STATUS_BYTES: &str = "41 56 56 57 53 48 83 EC 28 89 D7 88 51 12 8D 47 FB 3C 02";

const CTX_PROGRAM: usize = 0x20;
const CTX_FIRST: usize = 0x40;
const CTX_FRAME: usize = 0x48;
const CTX_END: usize = 0x58;
const CTX_LOCALS: usize = 0x70;
const CTX_ARGS: usize = 0x90;
const FRAME: usize = 0x38;
const PROGRAM_CODE: u64 = 0xE8;
const PROGRAM_COUNT: u64 = 0x144;
const PROGRAM_MODULES: u64 = 0x148;
const ENTRY: u64 = 0x18;
const ENTRY_BASE: u64 = 0x10;
const ENTRY_END: u64 = 0x14;
const MODULE_TYPES: u64 = 0x30;
const TYPE: u64 = 0x88;
const TYPE_HASH64: usize = 0x10;
const TYPE_NAME: usize = 0x18;
const TYPE_HANDLE: u64 = 0x1C;
const TYPE_BASE: u64 = 0x20;
const TYPE_FLAGS: usize = 0x6C;
const TYPE_SIZE: u64 = 0x70;
const TYPE_SHIFT: u64 = 0x72;
const TYPE_PAD: u64 = 0x73;
const OBJECT_HEADER: u64 = 0x18;
const TASK_STATE: u64 = 0x12;
const ROOT_TABLE: usize = 0x30;
const ROOT_CAPACITY: u64 = 0x4;
const ROOT_CELLS: u64 = 0x8;
const ROOT_HEAD: u64 = 0x14;
const ROOT_TAIL: u64 = 0x18;
const BUILTIN: u32 = 0x8000_0000;
const RUNTIME: u32 = 0x4000_0000;
const INDEX: u32 = 0x3FFF_FFFF;
const MAX_BUILTINS: u32 = 1024;
const MAX_MODULES: u32 = 256;
const MAX_TYPES: u64 = 0x10_0000;
const MAX_RUNTIME: u32 = 0x10_0000;
const MAX_BASES: usize = 32;
const MAX_RESULT: u64 = 0x1000;
const MAX_ROOT_TABLES: i32 = 256;
const CHUNK: u64 = memory::MAX_READ as u64 / TYPE;
const TASK_TYPE: &str = "System.Threading.Tasks.Task";

struct Code {
    builtins: u64,
    runtime_count: u64,
    runtime_table: u64,
    root_tables: usize,
    root_index: usize,
    root_add: usize,
    root_free: usize,
    array_new: usize,
}

static CODE: OnceLock<Code> = OnceLock::new();
static TASK: OnceLock<u64> = OnceLock::new();
/// The handles found, by program and name: a program's types do not change while it runs.
type Found = HashMap<(u64, Want), Option<u32>>;

static FOUND: Mutex<Option<Found>> = Mutex::new(None);
static DROPPED: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());

unsafe fn rip(base: usize, at: usize, len: usize) -> usize {
    let rel = unsafe { ((base + at + len - 4) as *const i32).read_unaligned() };
    (base + at + len).wrapping_add_signed(rel as isize)
}

unsafe fn locate(base: usize, size: usize) -> Result<Code, String> {
    let matches = |rva: usize, pattern: &str| unsafe { tick::matches(base, size, rva, pattern) };
    let checked = RESOLVE_SITES
        .iter()
        .all(|&(at, pattern)| matches(RESOLVE + at, pattern))
        && matches(FRAME_TOP, FRAME_TOP_BYTES)
        && matches(FRAME_PUSH, FRAME_PUSH_BYTES)
        && matches(FRAME_LIMIT, FRAME_LIMIT_BYTES)
        && matches(BIND, BIND_BYTES)
        && matches(RUNTIME_TYPES, RUNTIME_TYPES_BYTES)
        && matches(ROOT + ROOT_AT, ROOT_BYTES)
        && matches(ROOT_FREE + ROOT_AT, ROOT_FREE_BYTES)
        && matches(ARRAY_NEW, ARRAY_NEW_BYTES)
        && matches(TASK_RESULT, TASK_RESULT_BYTES)
        && matches(TASK_STATUS, TASK_STATUS_BYTES);
    if !checked {
        return Err("the script VM's code does not match this game build".into());
    }
    let target = |at: usize, len: usize| unsafe { rip(base, at, len) };
    let root_add = target(ROOT + ROOT_AT + 0x1F, 5);
    let root_free = target(ROOT_FREE + ROOT_AT + 0x1E, 5);
    let heads = root_add > base
        && root_free > base
        && matches(root_add - base, ROOT_ADD_HEAD)
        && matches(root_free - base, ROOT_FREE_HEAD);
    if !heads {
        return Err("the root's add and free are not the root table's".into());
    }
    let root_tables = target(ROOT + ROOT_AT + 3, 7);
    if root_tables != target(ROOT_FREE + ROOT_AT + 2, 7) {
        return Err("the root and its free reach different root tables".into());
    }
    let root_index = unsafe { ((base + ROOT + ROOT_AT + 0x10) as *const u32).read_unaligned() };
    Ok(Code {
        builtins: target(RESOLVE + BUILTINS_LEA, 7) as u64,
        runtime_count: target(RUNTIME_TYPES + 9, 6) as u64,
        runtime_table: target(RUNTIME_TYPES + 0x14, 7) as u64,
        root_tables,
        root_index: root_index as usize,
        root_add,
        root_free,
        array_new: base + ARRAY_NEW,
    })
}

/// # Safety
/// `base..base + size` is the game image, mapped.
pub unsafe fn init(base: usize, size: usize, build: u32) -> Result<String, String> {
    if build != BUILD {
        return Err(format!("no script VM layout for game build {build}"));
    }
    let code = unsafe { locate(base, size) }?;
    let detail = format!(
        "types at game+{:#x}, roots at game+{:#x}: tasks, arrays and type handles for scripts",
        code.builtins as usize - base,
        code.root_tables - base
    );
    let _ = CODE.set(code);
    Ok(detail)
}

#[repr(C)]
struct Call {
    function: usize,
    args: [usize; 3],
}

unsafe extern "C-unwind" fn call3(call: usize) -> usize {
    let call = unsafe { &*(call as *const Call) };
    let function = unsafe {
        std::mem::transmute::<usize, unsafe extern "C-unwind" fn(usize, usize, usize) -> usize>(
            call.function,
        )
    };
    unsafe { function(call.args[0], call.args[1], call.args[2]) }
}

/// `function(a, b, c)` with a fault in it caught.
unsafe fn call(what: &str, function: usize, args: [usize; 3]) -> Result<usize, String> {
    let call = Call { function, args };
    unsafe { guarded(call3 as *const () as usize, &call as *const Call as usize) }
        .map_err(|code| format!("{what} faulted ({code:#010X})"))
}

struct Pushed {
    ctx: usize,
    previous: u64,
    at: usize,
    saved: [u8; FRAME],
}

/// The frame a script's call to a method of its program pushes, with nothing on its stacks. Natives that take a
/// type handle read the program of the top frame: outside a script's code the frames are empty and the game
/// reads below them.
fn push(ctx: usize) -> Option<Pushed> {
    let field = |at: usize| read::<u64>((ctx + at) as u64);
    let (current, first, end) = (field(CTX_FRAME)?, field(CTX_FIRST)?, field(CTX_END)?);
    let (program, locals, args) = (field(CTX_PROGRAM)?, field(CTX_LOCALS)?, field(CTX_ARGS)?);
    let code = read::<u64>(program.checked_add(PROGRAM_CODE)?)?;
    let at = current.checked_add(FRAME as u64)?;
    if first == 0 || program == 0 || locals == 0 || at < first || at + FRAME as u64 > end {
        return None;
    }
    let saved = memory::read_array::<FRAME>(at)?;
    let frame: [u64; FRAME / 8] = [code, program, args, locals, locals, 0, 0];
    unsafe {
        (at as *mut [u64; FRAME / 8]).write_unaligned(frame);
        ((ctx + CTX_FRAME) as *mut u64).write_volatile(at);
    }
    Some(Pushed {
        ctx,
        previous: current,
        at: at as usize,
        saved,
    })
}

fn pop(pushed: Pushed) {
    unsafe {
        ((pushed.ctx + CTX_FRAME) as *mut u64).write_volatile(pushed.previous);
        (pushed.at as *mut [u8; FRAME]).write_unaligned(pushed.saved);
    }
}

/// `f` as a script's own call would run it: in a frame of the program of the game script natives run as.
pub fn with_frame<R>(f: impl FnOnce() -> R) -> R {
    let pushed = CODE.get().and_then(|_| script::context()).and_then(push);
    let result = f();
    if let Some(pushed) = pushed {
        pop(pushed);
    }
    result
}

/// The program natives run in now, 0 outside the tick or a game script.
fn program() -> u64 {
    script::context()
        .and_then(|ctx| read::<u64>((ctx + CTX_PROGRAM) as u64))
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Want {
    Name(u32),
    Hash64(u64),
}

impl Want {
    fn parse(name: &str) -> Self {
        let name = name.trim();
        let hex = name.strip_prefix("0x").or_else(|| name.strip_prefix("0X"));
        match hex.and_then(|h| u64::from_str_radix(h, 16).ok()) {
            Some(hash) => Self::Hash64(hash),
            None => Self::Name(joaat(name)),
        }
    }

    fn matches(self, descriptor: &[u8]) -> bool {
        match self {
            Self::Name(hash) => descriptor[TYPE_NAME..TYPE_NAME + 4] == hash.to_le_bytes(),
            Self::Hash64(hash) => descriptor[TYPE_HASH64..TYPE_HASH64 + 8] == hash.to_le_bytes(),
        }
    }
}

/// A type a module defines, not one it imports.
fn own(descriptor: &[u8]) -> bool {
    i32::from_le_bytes(descriptor[TYPE_FLAGS..TYPE_FLAGS + 4].try_into().unwrap()) >= 0
}

/// Where the VM's types are: the built-in ones, those made at run time, and a program's modules.
struct Tables {
    builtins: u64,
    runtime_count: u64,
    runtime_table: u64,
}

impl Tables {
    fn builtin(&self, index: u32) -> Option<u64> {
        let at = self.builtins + u64::from(index) * TYPE;
        (index < MAX_BUILTINS && read::<u32>(at + TYPE_HANDLE) == Some(BUILTIN | index))
            .then_some(at)
    }

    fn runtime(&self, index: u32) -> Option<u64> {
        let count = read::<u32>(self.runtime_count)?;
        if index >= count.min(MAX_RUNTIME) {
            return None;
        }
        let table = read::<u64>(self.runtime_table)?;
        read::<u64>(table + u64::from(index) * 8).filter(|&t| t != 0)
    }

    /// The modules of a program: each with its first handle, its end and its types.
    fn modules(program: u64) -> Vec<(u32, u32, u64)> {
        if program == 0 {
            return Vec::new();
        }
        let count = read::<u32>(program + PROGRAM_COUNT).unwrap_or(0);
        let table = read::<u64>(program + PROGRAM_MODULES).unwrap_or(0);
        if table == 0 || count > MAX_MODULES {
            return Vec::new();
        }
        (0..u64::from(count))
            .filter_map(|i| {
                let entry = table + i * ENTRY;
                let module = read::<u64>(entry)?;
                let base = read::<u32>(entry + ENTRY_BASE)?;
                let end = read::<u32>(entry + ENTRY_END)?;
                let types = read::<u64>(module + MODULE_TYPES).filter(|&t| t != 0)?;
                (end >= base && u64::from(end - base) <= MAX_TYPES).then_some((base, end, types))
            })
            .collect()
    }

    /// The handle of the first type of that name: built-in, then in the program's modules (a type a module
    /// defines before one it imports), then made at run time.
    fn find(&self, program: u64, want: Want) -> Option<u32> {
        let builtin = (0..MAX_BUILTINS)
            .map_while(|i| self.builtin(i).map(|at| (i, at)))
            .find(|&(_, at)| {
                memory::read_bytes(at, TYPE as usize).is_some_and(|d| want.matches(&d))
            });
        if let Some((i, _)) = builtin {
            return Some(BUILTIN | i);
        }
        let mut imported = None;
        for (base, end, types) in Self::modules(program) {
            let count = u64::from(end - base);
            let mut first = 0;
            while first < count {
                let n = (count - first).min(CHUNK);
                let Some(bytes) = memory::read_bytes(types + first * TYPE, (n * TYPE) as usize)
                else {
                    break;
                };
                for (k, descriptor) in bytes.as_chunks::<{ TYPE as usize }>().0.iter().enumerate() {
                    if !want.matches(descriptor) {
                        continue;
                    }
                    let handle = base + (first + k as u64) as u32;
                    if own(descriptor) {
                        return Some(handle);
                    }
                    imported.get_or_insert(handle);
                }
                first += n;
            }
        }
        if imported.is_some() {
            return imported;
        }
        let count = read::<u32>(self.runtime_count)
            .unwrap_or(0)
            .min(MAX_RUNTIME);
        (0..count).find_map(|i| {
            let at = self.runtime(i)?;
            memory::read_bytes(at, TYPE as usize)
                .filter(|d| want.matches(d))
                .map(|_| BUILTIN | RUNTIME | i)
        })
    }

    /// The type a handle names, as the game's resolver reads it; `None` for a type a module imports.
    fn descriptor(&self, program: u64, handle: u32) -> Option<u64> {
        if handle & BUILTIN != 0 {
            return if handle & RUNTIME == 0 {
                self.builtin(handle & INDEX)
            } else {
                self.runtime(handle & INDEX)
            };
        }
        let (base, _, types) = Self::modules(program)
            .into_iter()
            .find(|&(base, end, _)| (base..end).contains(&handle))?;
        let at = types + u64::from(handle - base) * TYPE;
        let flags = read::<i32>(at + TYPE_FLAGS as u64)?;
        (flags >= 0).then_some(at)
    }

    fn task_type(&self) -> Option<u64> {
        if let Some(&found) = TASK.get() {
            return Some(found);
        }
        let handle = self.find(0, Want::Name(joaat(TASK_TYPE)))?;
        let found = self.builtin(handle & INDEX)?;
        Some(*TASK.get_or_init(|| found))
    }
}

/// What the task `object` says, `None` when its type does not derive from the task type `task`.
fn task_at(task: u64, object: u64) -> Option<ScriptTask> {
    if object < 0x1_0000 || !object.is_multiple_of(8) {
        return None;
    }
    let ty = read::<u64>(object)?;
    let mut base = ty;
    for _ in 0..MAX_BASES {
        if base == 0 || base == task {
            break;
        }
        base = read::<u64>(base + TYPE_BASE)?;
    }
    if base != task {
        return None;
    }
    let status = read::<u8>(object + TASK_STATE)?;
    let size = u64::from(read::<u16>(ty + TYPE_SIZE)?);
    let shift = read::<u8>(ty + TYPE_SHIFT)?;
    let pad = u64::from(read::<u8>(ty + TYPE_PAD)?);
    let lead = if shift == 3 {
        0x10
    } else {
        (1u64 << (shift & 7)) & 0xFF
    };
    let len = size.saturating_sub(pad + lead).min(MAX_RESULT);
    let result = if len == 0 {
        Vec::new()
    } else {
        memory::read_bytes(object + OBJECT_HEADER + lead, len as usize)?
    };
    Some(ScriptTask { status, result })
}

fn tables(code: &Code) -> Tables {
    Tables {
        builtins: code.builtins,
        runtime_count: code.runtime_count,
        runtime_table: code.runtime_table,
    }
}

fn in_tick() -> Result<&'static Code, String> {
    if !tick::in_tick() {
        return Err("the script VM is reached only inside the game's script tick".into());
    }
    CODE.get()
        .ok_or_else(|| "the script VM is not known in this game build".into())
}

/// Gives back the cells of the roots scripts dropped: once a tick, on the game's script thread.
pub fn release_dropped() {
    let Some(code) = CODE.get() else {
        return;
    };
    let dropped = std::mem::take(&mut *DROPPED.lock().unwrap_or_else(|e| e.into_inner()));
    for (table, index) in dropped {
        let _ = unsafe { call("freeing a root", code.root_free, [table, index as usize, 0]) };
    }
}

/// The game's script VM, for the natives of scripts.
pub struct GameVm;

impl GameVm {
    pub fn available() -> bool {
        CODE.get().is_some()
    }
}

impl ScriptVm for GameVm {
    fn type_handle(&self, name: &str) -> Result<Option<u32>, String> {
        let code = in_tick()?;
        let program = program();
        let want = Want::parse(name);
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        let cache = found.get_or_insert_with(HashMap::new);
        if let Some(&handle) = cache.get(&(program, want)) {
            return Ok(handle);
        }
        let handle = tables(code).find(program, want);
        cache.insert((program, want), handle);
        Ok(handle)
    }

    fn root(&self, object: u64) -> Result<Root, String> {
        let code = in_tick()?;
        if object == 0 {
            return Err("no object to keep".into());
        }
        let block = title_tls_block()?;
        let index = read::<i32>((block + code.root_index) as u64)
            .filter(|i| (0..MAX_ROOT_TABLES).contains(i))
            .ok_or("this thread has no root table")?;
        let table = code.root_tables + index as usize * ROOT_TABLE;
        let at = table as u64;
        if read::<u32>(at + ROOT_HEAD) == read::<u32>(at + ROOT_TAIL) {
            return Err("the root table is full".into());
        }
        let slot = unsafe {
            call(
                "rooting an object",
                code.root_add,
                [table, object as usize, 0],
            )
        }? as u32;
        let capacity = read::<u32>(at + ROOT_CAPACITY).unwrap_or(0);
        let cells = read::<u64>(at + ROOT_CELLS).unwrap_or(0);
        if slot >= capacity || cells == 0 {
            return Err(format!("the root table gave cell {slot} of {capacity}"));
        }
        let release = Box::new(move || {
            DROPPED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((table, slot))
        });
        Ok(Root::new(cells + u64::from(slot) * 8, release))
    }

    fn new_array(&self, element: u32, capacity: u32) -> Result<Root, String> {
        let code = in_tick()?;
        let descriptor = tables(code)
            .descriptor(program(), element)
            .ok_or_else(|| format!("no type of handle {element:#x} in the game script"))?;
        let array = unsafe {
            call(
                "making an array",
                code.array_new,
                [0, capacity as usize, descriptor as usize],
            )
        }?;
        self.root(array as u64)
    }

    fn task(&self, object: u64) -> Option<ScriptTask> {
        let task = tables(CODE.get()?).task_type()?;
        task_at(task, object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Descriptor = [u8; TYPE as usize];

    fn descriptor(name: &str, hash64: u64, handle: u32, base: u64, flags: i32) -> Descriptor {
        let mut d = [0u8; TYPE as usize];
        d[TYPE_HASH64..TYPE_HASH64 + 8].copy_from_slice(&hash64.to_le_bytes());
        d[TYPE_NAME..TYPE_NAME + 4].copy_from_slice(&joaat(name).to_le_bytes());
        d[TYPE_HANDLE as usize..TYPE_HANDLE as usize + 4].copy_from_slice(&handle.to_le_bytes());
        d[TYPE_BASE as usize..TYPE_BASE as usize + 8].copy_from_slice(&base.to_le_bytes());
        d[TYPE_FLAGS..TYPE_FLAGS + 4].copy_from_slice(&flags.to_le_bytes());
        d
    }

    fn address<T>(value: &T) -> u64 {
        value as *const T as u64
    }

    /// Two built-in types, a program of two modules (the first imports `HashString` from the second) and a type
    /// made at run time, laid out as the game lays them out.
    struct Fake {
        builtins: Box<[Descriptor; 2]>,
        modules: Box<[[Descriptor; 2]; 2]>,
        module_objects: Box<[[u64; 8]; 2]>,
        entries: Box<[[u64; 3]; 2]>,
        program: Box<[u64; 0x30]>,
        runtime_types: Box<[Descriptor; 1]>,
        runtime_table: Box<[u64; 1]>,
        runtime_count: Box<u32>,
        runtime_slot: Box<u64>,
    }

    impl Fake {
        fn new() -> Self {
            let builtins = Box::new([
                descriptor("System.Object", 1, BUILTIN, 0, 0),
                descriptor(TASK_TYPE, 2, BUILTIN | 1, 0, 0),
            ]);
            let modules = Box::new([
                [
                    descriptor("A", 3, 0, 0, 0),
                    descriptor("HashString", 4, 0, 0, -1),
                ],
                [
                    descriptor("B", 5, 0, 0, 0),
                    descriptor("HashString", 0x46D5_B7AE_6999_B6B4, 0, 0, 0),
                ],
            ]);
            let mut module_objects = Box::new([[0u64; 8]; 2]);
            for (object, types) in module_objects.iter_mut().zip(modules.iter()) {
                object[(MODULE_TYPES / 8) as usize] = types.as_ptr() as u64;
            }
            let entries = Box::new([
                [address(&module_objects[0]), 0, 2 << 32],
                [address(&module_objects[1]), 0, 2 | (4 << 32)],
            ]);
            let mut program = Box::new([0u64; 0x30]);
            program[(PROGRAM_COUNT / 8) as usize] = 2 << 32;
            program[(PROGRAM_MODULES / 8) as usize] = entries.as_ptr() as u64;
            let runtime_types = Box::new([descriptor("Made", 6, BUILTIN | RUNTIME, 0, 0)]);
            let runtime_table = Box::new([runtime_types.as_ptr() as u64]);
            let runtime_slot = Box::new(runtime_table.as_ptr() as u64);
            Self {
                builtins,
                modules,
                module_objects,
                entries,
                program,
                runtime_types,
                runtime_table,
                runtime_count: Box::new(1),
                runtime_slot,
            }
        }

        fn tables(&self) -> Tables {
            Tables {
                builtins: self.builtins.as_ptr() as u64,
                runtime_count: address(&*self.runtime_count),
                runtime_table: address(&*self.runtime_slot),
            }
        }

        fn program(&self) -> u64 {
            self.program.as_ptr() as u64
        }
    }

    #[test]
    fn types_are_found_by_name_or_hash_in_builtins_modules_and_run_time() {
        let fake = Fake::new();
        let (tables, program) = (fake.tables(), fake.program());
        let find = |name: &str| tables.find(program, Want::parse(name));
        assert_eq!(find("system.object"), Some(BUILTIN));
        assert_eq!(find(TASK_TYPE), Some(BUILTIN | 1));
        assert_eq!(find("A"), Some(0));
        assert_eq!(find("B"), Some(2));
        assert_eq!(find("HashString"), Some(3), "the type its module defines");
        assert_eq!(find("0x46D5B7AE6999B6B4"), Some(3));
        assert_eq!(find("Made"), Some(BUILTIN | RUNTIME));
        assert_eq!(find("Nowhere"), None);
        assert_eq!(tables.find(0, Want::parse("A")), None);
        let _ = (
            &fake.modules,
            &fake.module_objects,
            &fake.entries,
            &fake.runtime_table,
        );
    }

    #[test]
    fn handles_lead_back_to_their_type() {
        let fake = Fake::new();
        let (tables, program) = (fake.tables(), fake.program());
        let at = |m: usize, i: usize| address(&fake.modules[m][i]);
        assert_eq!(tables.descriptor(program, 0), Some(at(0, 0)));
        assert_eq!(tables.descriptor(program, 1), None, "an imported type");
        assert_eq!(tables.descriptor(program, 3), Some(at(1, 1)));
        assert_eq!(tables.descriptor(program, 4), None);
        assert_eq!(
            tables.descriptor(program, BUILTIN | 1),
            Some(address(&fake.builtins[1]))
        );
        assert_eq!(
            tables.descriptor(program, BUILTIN | RUNTIME),
            Some(address(&fake.runtime_types[0]))
        );
        assert_eq!(tables.descriptor(program, BUILTIN | 9), None);
    }

    /// `Task`1<CharacterAppearanceHandle>`: 0x20 bytes after the header, 4 of padding, the result at +0x28.
    #[test]
    fn a_task_reads_its_status_and_result_as_its_type_lays_it_out() {
        let task = Box::new(descriptor(TASK_TYPE, 0, BUILTIN | 1, 0, 0));
        let generic = Box::new(descriptor(
            "System.Threading.Tasks.Task`1",
            0,
            0,
            address(&*task),
            0,
        ));
        let mut instance = Box::new(descriptor("T", 0, 0, address(&*generic), 0));
        instance[TYPE_SIZE as usize..TYPE_SIZE as usize + 4].copy_from_slice(&[0x20, 0, 3, 4]);
        let mut object = Box::new([0u8; 0x40]);
        object[..8].copy_from_slice(&address(&*instance).to_le_bytes());
        object[TASK_STATE as usize] = 5;
        object[0x28..0x34].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        let read = task_at(address(&*task), address(&*object)).unwrap();
        assert!(read.done());
        assert_eq!(read.status_name(), "completed");
        assert_eq!(read.result, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);

        object[TASK_STATE as usize] = 3;
        let running = task_at(address(&*task), address(&*object)).unwrap();
        assert!(!running.done());
        assert_eq!(running.status_name(), "running");

        let mut other = Box::new([0u8; 0x40]);
        let not_a_task = Box::new(descriptor("Other", 0, 0, 0, 0));
        other[..8].copy_from_slice(&address(&*not_a_task).to_le_bytes());
        assert_eq!(task_at(address(&*task), address(&*other)), None);
        assert_eq!(task_at(address(&*task), 12), None);
    }

    #[repr(C, align(16))]
    struct Frames([u64; 32]);

    #[test]
    fn the_frame_goes_on_the_frames_and_comes_off_as_it_was() {
        let mut program = Box::new([0u64; 0x40]);
        program[(PROGRAM_CODE / 8) as usize] = 0xC0DE;
        let frames = Box::new(Frames([0xAB; 32]));
        let first = frames.0.as_ptr() as u64;
        let mut ctx = Box::new([0u64; 0x20]);
        ctx[CTX_PROGRAM / 8] = program.as_ptr() as u64;
        ctx[CTX_FIRST / 8] = first;
        ctx[CTX_FRAME / 8] = first - FRAME as u64;
        ctx[CTX_END / 8] = first + 4 * FRAME as u64;
        ctx[CTX_LOCALS / 8] = 0x1000;
        ctx[CTX_ARGS / 8] = 0x2000;
        let ctx_at = ctx.as_mut_ptr() as usize;
        let field = |at: usize| unsafe { ((ctx_at + at) as *const u64).read_volatile() };
        let frame = |i: usize| unsafe { (first as *const u64).add(i).read_volatile() };

        let pushed = push(ctx_at).expect("a frame fits");
        assert_eq!(field(CTX_FRAME), first);
        let words: Vec<u64> = (0..7).map(frame).collect();
        assert_eq!(
            words,
            [
                0xC0DE,
                program.as_ptr() as u64,
                0x2000,
                0x1000,
                0x1000,
                0,
                0
            ]
        );
        pop(pushed);
        assert_eq!(field(CTX_FRAME), first - FRAME as u64);
        assert!((0..7).all(|i| frame(i) == 0xAB));

        unsafe { ((ctx_at + CTX_FRAME) as *mut u64).write(first + 3 * FRAME as u64) };
        assert!(push(ctx_at).is_none(), "no room left");
        unsafe {
            ((ctx_at + CTX_FRAME) as *mut u64).write(first - FRAME as u64);
            ((ctx_at + CTX_LOCALS) as *mut u64).write(0);
        }
        assert!(push(ctx_at).is_none(), "no local stack");
    }

    #[test]
    fn type_names_and_hashes_parse() {
        assert_eq!(Want::parse(" HashString "), Want::Name(joaat("HashString")));
        assert_eq!(
            Want::parse("0x46D5B7AE6999B6B4"),
            Want::Hash64(0x46D5_B7AE_6999_B6B4)
        );
        assert_eq!(
            Want::parse("System.Threading.Tasks.Task`1<PedMethods+CharacterAppearanceHandle>"),
            Want::Name(0x2E39_1C0B),
            "the name hash the game keeps at +0x18 of that type"
        );
    }

    #[test]
    fn finds_the_vm_in_the_cached_game_image() {
        let Some(file) = tick::tests::cached_image() else {
            eprintln!("skipped: no cached game image");
            return;
        };
        let image = tick::tests::map_sections(&file);
        let base = image.as_ptr() as usize;
        let code = unsafe { locate(base, image.len()) }.unwrap();
        assert_eq!(
            (
                code.builtins as usize - base,
                code.runtime_count as usize - base,
                code.runtime_table as usize - base,
                code.root_tables - base,
                code.root_index,
                code.root_add - base,
                code.root_free - base,
                code.array_new - base,
            ),
            (
                0xABC_3CB0, 0x98C_4854, 0x98C_4858, 0xABC_3B80, 0x1458, 0x2A_5BB0, 0x2A_5C20,
                0xAE_B590
            )
        );
    }
}
