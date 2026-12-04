//! Natives read the game script that calls them from the title's TLS: its id, its tags, its handler. With none,
//! `_TAG_GET_PED`, `CREATE_ITEMSET` and their kind read through null. The tick runs as one of the game's own
//! scripts, the oldest still running, entered and left with the functions the script update uses for each script
//! it runs (build 1794606036).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use super::natives::{guarded, title_tls_block};
use super::{read, tick};
use crate::console;

/// In the script update: `mov rcx, [threads]`, `movzx r8d, word [count]`, `cmp dword [rdi+id], 0`,
/// `mov al, [rdi+state]`, `call enter`, `call leave`.
const UPDATE_SITES: [(usize, &str); 6] = [
    (0x2A, "48 8B 0D"),
    (0x31, "44 0F B7 05"),
    (0x6F, "83 BF ? ? ? ? 00"),
    (0x78, "8A 87"),
    (0x113, "E8"),
    (0x13A, "E8"),
];
const ENTER_HEAD: &str = "41 57 41 56 41 54 56 57 53 48 83 EC 28 4C 8D 7C 24 24 49 89 CE 44 89 CB \
                          4C 89 C7 48 89 D6 4C 89 F9 E8 ? ? ? ? 41 8B 0F E8";
/// The enter calls the thread lookup right after reading the current script's id.
const LOOKUP_CALL: usize = 0x29;
const LOOKUP_HEAD: &str = "56 48 83 EC 20 85 C9 75 08 31 C0 48 83 C4 20 5E C3 89 CE 48 8D 0D";
/// The leave reads the current script from the TLS block: `mov rax, [r14+disp32]` at +0x1D.
const LEAVE_HEAD: &str = "41 56 56 57 55 53 48 83 EC 20 ? ? ? ? ? ? ? ? ? 48 8B 71 10 48 89 CF \
                          4C 8B 30 49 8B 86";
const LEAVE_TLS_FIELD: usize = 0x20;
const NAME_HASH: u64 = 0x2B8;
const SCOPE_SIZE: usize = 0x100;
const SCOPE_CONTEXT: usize = 0x18;
/// Set before the script runs; cleared when the script left the scope itself.
const SCOPE_LIVE: usize = 0x60;
/// States of a thread the game neither runs nor lists.
const ENDED: std::ops::RangeInclusive<u8> = 4..=7;
const MAX_THREADS: usize = 1024;
/// Natives that change the script that calls them, here a game script that is not the runtime's.
const CHANGE_THE_SCRIPT: [&str; 4] = [
    "SET_THIS_THREAD_PRIORITY",
    "_SET_THIS_SCRIPT_STATE_CALLBACK",
    "SET_THIS_SCRIPT_CAN_BE_PAUSED",
    "_SET_DONT_INTERRUPT_THIS_SCRIPT",
];
const END_A_THREAD: [&str; 2] = ["TERMINATE_THREAD", "_REQUEST_THREAD_EXIT"];

struct Code {
    threads: usize,
    count: usize,
    id: u64,
    state: u64,
    enter: usize,
    leave: usize,
    lookup: usize,
    tls_script: usize,
}

static CODE: OnceLock<Code> = OnceLock::new();
static BROKEN: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicUsize = AtomicUsize::new(0);
static ID: AtomicU32 = AtomicU32::new(0);
static ENTERED: AtomicUsize = AtomicUsize::new(0);

#[repr(C, align(16))]
struct GameScope([u8; SCOPE_SIZE]);

#[repr(C)]
struct Enter {
    function: usize,
    thread: usize,
    scope: usize,
}

unsafe fn rip_target(base: usize, at: usize, len: usize) -> usize {
    let rel = unsafe { ((base + at + len - 4) as *const i32).read_unaligned() };
    (base + at + len).wrapping_add_signed(rel as isize)
}

unsafe fn disp32(base: usize, at: usize) -> u64 {
    u64::from(unsafe { ((base + at) as *const u32).read_unaligned() })
}

unsafe fn locate(base: usize, size: usize) -> Result<Code, String> {
    let matches = |rva: usize, pattern: &str| unsafe { tick::matches(base, size, rva, pattern) };
    let update = tick::UPDATE;
    if !matches(update, tick::UPDATE_BYTES)
        || UPDATE_SITES
            .iter()
            .any(|&(at, pattern)| !matches(update + at, pattern))
    {
        return Err("the script update does not match this game build".into());
    }
    let target = |at: usize, len: usize| unsafe { rip_target(base, at, len) } - base;
    let (enter, leave) = (target(update + 0x113, 5), target(update + 0x13A, 5));
    if !matches(enter, ENTER_HEAD) || !matches(leave, LEAVE_HEAD) {
        return Err(format!(
            "game+{enter:#x} and game+{leave:#x} are not the script update's enter and leave"
        ));
    }
    let lookup = target(enter + LOOKUP_CALL, 5);
    if !matches(lookup, LOOKUP_HEAD) {
        return Err(format!("game+{lookup:#x} is not the script thread lookup"));
    }
    Ok(Code {
        threads: base + target(update + 0x2A, 7),
        count: base + target(update + 0x31, 8),
        id: unsafe { disp32(base, update + 0x71) },
        state: unsafe { disp32(base, update + 0x7A) },
        enter: base + enter,
        leave: base + leave,
        lookup: base + lookup,
        tls_script: unsafe { disp32(base, leave + LEAVE_TLS_FIELD) } as usize,
    })
}

/// Before the tick's hook patches the update's first bytes.
///
/// # Safety
/// `base..base + size` is the game image, mapped.
pub unsafe fn init(base: usize, size: usize) -> Result<String, String> {
    let code = unsafe { locate(base, size) }?;
    let detail = format!(
        "natives run as a game script, entered at game+{:#x} and left at game+{:#x}",
        code.enter - base,
        code.leave - base
    );
    let _ = CODE.set(code);
    Ok(detail)
}

fn registered(code: &Code, thread: usize, id: u32) -> bool {
    let found = unsafe { guarded(code.lookup, id as usize) };
    found == Ok(thread)
}

fn running(code: &Code, thread: u64) -> Option<u32> {
    let id = read::<u32>(thread + code.id).filter(|&id| id != 0)?;
    read::<u8>(thread + code.state)
        .filter(|state| !ENDED.contains(state))
        .map(|_| id)
}

/// The game script the tick runs as: the last one while it runs, else the oldest that runs.
fn pick(code: &Code) -> Option<(usize, u32)> {
    let (kept, kept_id) = (THREAD.load(Ordering::Relaxed), ID.load(Ordering::Relaxed));
    if kept != 0 && running(code, kept as u64) == Some(kept_id) && registered(code, kept, kept_id) {
        return Some((kept, kept_id));
    }
    let count = usize::from(read::<u16>(code.count as u64)?).min(MAX_THREADS);
    let threads = read::<u64>(code.threads as u64)?;
    let (thread, id) = (0..count as u64)
        .filter_map(|i| read::<u64>(threads + 8 * i).filter(|&t| t != 0))
        .filter_map(|thread| running(code, thread).map(|id| (thread as usize, id)))
        .min_by_key(|&(_, id)| id)
        .filter(|&(thread, id)| registered(code, thread, id))?;
    THREAD.store(thread, Ordering::Relaxed);
    ID.store(id, Ordering::Relaxed);
    let hash = read::<u32>(thread as u64 + NAME_HASH).unwrap_or(0);
    console::info(
        "natives",
        format!("natives run as game script {id} ({hash:#010x})"),
    );
    Some((thread, id))
}

unsafe extern "C-unwind" fn enter_scope(call: usize) -> usize {
    let call = unsafe { &*(call as *const Enter) };
    let enter = unsafe {
        std::mem::transmute::<usize, unsafe extern "C-unwind" fn(usize, usize, usize, u32, u32)>(
            call.function,
        )
    };
    unsafe { enter(call.thread, 0, call.scope, 1, 0) };
    0
}

fn give_up(what: &str, code: u32) {
    BROKEN.store(true, Ordering::Relaxed);
    console::error(
        "natives",
        format!("{what} faulted ({code:#010X}): natives run as no game script from now on"),
    );
}

fn enter(scope: &mut GameScope) -> Option<usize> {
    let code = CODE.get().filter(|_| !BROKEN.load(Ordering::Relaxed))?;
    let (thread, _) = pick(code)?;
    scope.0 = [0; SCOPE_SIZE];
    scope.0[SCOPE_LIVE] = 1;
    let call = Enter {
        function: code.enter,
        thread,
        scope: scope as *mut GameScope as usize,
    };
    if let Err(e) = unsafe {
        guarded(
            enter_scope as *const () as usize,
            &call as *const Enter as usize,
        )
    } {
        give_up("entering the game script", e);
        return None;
    }
    let context = usize::from_le_bytes(
        scope.0[SCOPE_CONTEXT..SCOPE_CONTEXT + 8]
            .try_into()
            .unwrap(),
    );
    ENTERED.store(context, Ordering::Relaxed);
    Some(context)
}

fn leave(scope: &mut GameScope) {
    let _ = recover();
    ENTERED.store(0, Ordering::Relaxed);
    let Some(code) = CODE.get() else {
        return;
    };
    if scope.0[SCOPE_LIVE] != 1 {
        return;
    }
    if let Err(e) = unsafe { guarded(code.leave, scope as *mut GameScope as usize) } {
        give_up("leaving the game script", e);
    }
}

/// `f` with the game's current script set to the one the tick runs as, when there is one.
pub fn run_as_game_script(f: impl FnOnce()) {
    let mut scope = GameScope([0; SCOPE_SIZE]);
    let entered = enter(&mut scope).is_some();
    f();
    if entered {
        leave(&mut scope);
    }
}

/// After a native faulted: the current script set back to the one the tick runs as, when the fault left another.
pub fn recover() -> Option<String> {
    let entered = ENTERED.load(Ordering::Relaxed);
    let code = CODE.get().filter(|_| entered != 0)?;
    let slot = title_tls_block().ok()? + code.tls_script;
    if read::<usize>(slot as u64)? == entered {
        return None;
    }
    unsafe { (slot as *mut usize).write_volatile(entered) };
    Some("the current game script set back".into())
}

/// The game script natives run as now, inside the tick.
pub fn current() -> Option<u32> {
    (ENTERED.load(Ordering::Relaxed) != 0).then(|| ID.load(Ordering::Relaxed))
}

/// The context of the game script natives run as now, inside the tick: the one the title TLS points at.
pub fn context() -> Option<usize> {
    Some(ENTERED.load(Ordering::Relaxed)).filter(|&ctx| ctx != 0)
}

/// The game script natives ran as last.
pub fn last() -> Option<u32> {
    Some(ID.load(Ordering::Relaxed)).filter(|&id| id != 0)
}

/// Why a native is not called: it would change or end the game script natives run as.
pub fn refusal(name: &str, args: &[u64]) -> Option<String> {
    let id = current()?;
    let ends = END_A_THREAD.contains(&name) && args.first().is_some_and(|&a| a as u32 == id);
    (ends || CHANGE_THE_SCRIPT.contains(&name)).then(|| {
        format!("{name} not called: it would change game script {id}, which natives run as")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_enter_and_leave_in_the_cached_game_image() {
        let Some(file) = tick::tests::cached_image() else {
            eprintln!("skipped: no cached game image");
            return;
        };
        let image = tick::tests::map_sections(&file);
        let base = image.as_ptr() as usize;
        let code = unsafe { locate(base, image.len()) }.unwrap();
        assert_eq!(
            (
                code.threads - base,
                code.count - base,
                code.id,
                code.state,
                code.enter - base,
                code.leave - base,
                code.lookup - base,
                code.tls_script,
            ),
            (
                0x9DF_7858, 0x9DF_7860, 0x348, 0x344, 0x6_6080, 0x6_5FD0, 0x4F6_1F30, 0x1478
            )
        );
    }

    #[test]
    fn refuses_only_what_changes_the_script_natives_run_as() {
        ENTERED.store(0, Ordering::Relaxed);
        assert_eq!(refusal("SET_THIS_SCRIPT_CAN_BE_PAUSED", &[0]), None);
        ID.store(7, Ordering::Relaxed);
        ENTERED.store(1, Ordering::Relaxed);
        assert!(refusal("SET_THIS_SCRIPT_CAN_BE_PAUSED", &[0]).is_some());
        assert!(refusal("TERMINATE_THREAD", &[7]).is_some());
        assert_eq!(refusal("TERMINATE_THREAD", &[8]), None);
        assert_eq!(refusal("GET_ID_OF_THIS_THREAD", &[]), None);
        ENTERED.store(0, Ordering::Relaxed);
        ID.store(0, Ordering::Relaxed);
    }
}
