//! The tick runs where the game's own scripts run: right after the script manager's update (game+0x3DEC110,
//! build 1794606036), inside the frame task that holds the script lock and marks its worker as the script thread,
//! as one of the game's scripts.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::hook;

pub type TickFn = fn();

type UpdateFn = unsafe extern "C-unwind" fn(usize, usize, usize, usize) -> usize;

pub(super) const UPDATE: usize = 0x3DEC110;
pub(super) const UPDATE_BYTES: &str = "41 57 41 56 56 57 53 48 81 EC A0 00 00 00 89 CB E8 ? ? ? ? E8 ? ? ? ? \
                            80 3D ? ? ? ? 01 C6 05 ? ? ? ? 00 75 1F 48 8B 0D";
const TASK_CALL: usize = 0x29ED091;
const TASK_CALL_BYTES: &str = "8A 88 F6 06 00 00 E8 ? ? ? ?";

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ON_TICK: OnceLock<TickFn> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
static TICKS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static IN_TICK: Cell<bool> = const { Cell::new(false) };
}

/// True on the game's script thread while the tick runs: the only place natives may be called.
pub fn in_tick() -> bool {
    IN_TICK.get()
}

pub fn count() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// # Safety
/// Called once, before any title code runs.
pub unsafe fn install(base: usize, size: usize, on_tick: TickFn) -> Result<String, String> {
    if ORIGINAL.load(Ordering::Acquire) != 0 {
        return Err("already installed".into());
    }
    let target = unsafe { locate(base, size) }?;
    let _ = ON_TICK.set(on_tick);
    let detour = unsafe { hook::install(target, update as *const () as usize) }?;
    ORIGINAL.store(detour.trampoline, Ordering::Release);
    Ok(format!(
        "script update game+{:#x} hooked, trampoline {:#x}",
        detour.target - base,
        detour.trampoline
    ))
}

unsafe fn locate(base: usize, size: usize) -> Result<usize, String> {
    if !(unsafe { matches(base, size, UPDATE, UPDATE_BYTES) }
        && unsafe { matches(base, size, TASK_CALL, TASK_CALL_BYTES) })
    {
        return Err("the script update does not match this game build".into());
    }
    let call = base + TASK_CALL + 6;
    let rel = unsafe { ((call + 1) as *const i32).read_unaligned() };
    if call.wrapping_add(5).wrapping_add_signed(rel as isize) != base + UPDATE {
        return Err("the script task does not call the script update".into());
    }
    Ok(base + UPDATE)
}

pub(super) unsafe fn matches(base: usize, size: usize, rva: usize, pattern: &str) -> bool {
    let tokens: Vec<&str> = pattern.split_whitespace().collect();
    if rva.checked_add(tokens.len()).is_none_or(|end| end > size) {
        return false;
    }
    let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, tokens.len()) };
    tokens
        .iter()
        .zip(found)
        .all(|(t, b)| *t == "?" || u8::from_str_radix(t, 16) == Ok(*b))
}

unsafe extern "C-unwind" fn update(a: usize, b: usize, c: usize, d: usize) -> usize {
    let original = loop {
        match ORIGINAL.load(Ordering::Acquire) {
            0 => std::hint::spin_loop(),
            f => break f,
        }
    };
    let original: UpdateFn = unsafe { std::mem::transmute(original) };
    let r = unsafe { original(a, b, c, d) };
    tick();
    r
}

fn tick() {
    let Some(on_tick) = ON_TICK.get() else {
        return;
    };
    if BUSY
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    TICKS.fetch_add(1, Ordering::Relaxed);
    IN_TICK.set(true);
    super::script::run_as_game_script(|| {
        super::vm::release_dropped();
        let _ = std::panic::catch_unwind(*on_tick);
    });
    IN_TICK.set(false);
    BUSY.store(false, Ordering::Release);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn cached_image() -> Option<Vec<u8>> {
        let dir = std::env::var_os("LOCALAPPDATA")?;
        std::fs::read(std::path::Path::new(&dir).join(
            r"victory\cache\images\native-1440p-upscaler-performance-sdr\victory-image-b99f876b74d4a77f.dll",
        ))
        .ok()
    }

    /// The file laid out as the loader maps it (no relocations).
    pub(crate) fn map_sections(file: &[u8]) -> Vec<u8> {
        let u16_at = |o: usize| u16::from_le_bytes([file[o], file[o + 1]]) as usize;
        let u32_at = |o: usize| u32::from_le_bytes(file[o..o + 4].try_into().unwrap()) as usize;
        let pe = u32_at(0x3C);
        let sections = pe + 24 + u16_at(pe + 20);
        let mut image = vec![0u8; u32_at(pe + 24 + 56)];
        let headers = u32_at(pe + 24 + 60).min(file.len());
        image[..headers].copy_from_slice(&file[..headers]);
        for i in 0..u16_at(pe + 6) {
            let s = sections + i * 40;
            let (va, raw_size, raw) = (u32_at(s + 12), u32_at(s + 16), u32_at(s + 20));
            let n = raw_size
                .min(image.len().saturating_sub(va))
                .min(file.len().saturating_sub(raw));
            image[va..va + n].copy_from_slice(&file[raw..raw + n]);
        }
        image
    }

    #[test]
    fn pattern_matches_with_wildcards_and_bounds() {
        let image = [0x41u8, 0x57, 0xE8, 1, 2, 3, 4, 0x90];
        let base = image.as_ptr() as usize;
        assert!(unsafe { matches(base, image.len(), 0, "41 57 E8 ? ? ? ? 90") });
        assert!(!unsafe { matches(base, image.len(), 0, "41 56") });
        assert!(!unsafe { matches(base, image.len(), 1, "57 E8 ? ? ? ? 90 00") });
    }

    #[test]
    fn locate_follows_the_task_call() {
        let mut image = vec![0u8; UPDATE + 64];
        let update = [
            0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0xA0, 0x00, 0x00, 0x00,
            0x89, 0xCB, 0xE8, 0, 0, 0, 0, 0xE8, 0, 0, 0, 0, 0x80, 0x3D, 0, 0, 0, 0, 0x01, 0xC6,
            0x05, 0, 0, 0, 0, 0x00, 0x75, 0x1F, 0x48, 0x8B, 0x0D,
        ];
        image[UPDATE..UPDATE + update.len()].copy_from_slice(&update);
        let rel = (UPDATE as i64 - (TASK_CALL + 6 + 5) as i64) as i32;
        image[TASK_CALL..TASK_CALL + 6].copy_from_slice(&[0x8A, 0x88, 0xF6, 0x06, 0x00, 0x00]);
        image[TASK_CALL + 6] = 0xE8;
        image[TASK_CALL + 7..TASK_CALL + 11].copy_from_slice(&rel.to_le_bytes());
        let base = image.as_ptr() as usize;
        assert_eq!(unsafe { locate(base, image.len()) }, Ok(base + UPDATE));
        image[TASK_CALL + 7] ^= 1;
        assert!(unsafe { locate(base, image.len()) }.is_err());
        assert!(unsafe { locate(base, UPDATE) }.is_err());
    }

    #[test]
    fn signature_matches_the_cached_game_image() {
        let Some(file) = cached_image() else {
            eprintln!("skipped: no cached game image");
            return;
        };
        let image = map_sections(&file);
        let base = image.as_ptr() as usize;
        assert_eq!(unsafe { locate(base, image.len()) }, Ok(base + UPDATE));
    }
}
