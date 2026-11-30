//! Keys and the mouse wheel from the game window's messages. While the console is open the game's reads of the
//! keyboard, cursor and pads answer "nothing pressed": victory.exe's imports of those reads point to ours, which
//! call the real ones otherwise. The runtime's own calls are untouched.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::XboxController::{XINPUT_GAMEPAD, XINPUT_STATE};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcA, CallWindowProcW, EnumWindows, GW_OWNER, GWLP_WNDPROC, GetCursorPos, GetWindow,
    GetWindowLongPtrA, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowUnicode,
    IsWindowVisible, SetWindowLongPtrA, SetWindowLongPtrW, WINDOW_LONG_PTR_INDEX, WM_KEYDOWN,
    WM_KEYUP, WM_KILLFOCUS, WM_MOUSEWHEEL, WM_NCDESTROY, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDPROC,
};
use windows::core::BOOL;

use crate::console;

pub const CAPTURE_KEYBOARD: u32 = 1;
pub const CAPTURE_MOUSE: u32 = 2;
pub const CAPTURE_PAD: u32 = 4;

pub type KeyHandler = fn(u32, bool);
pub type WheelHandler = fn(f32);

type WindowProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;
type KeyRead = unsafe extern "system" fn(i32) -> i16;
type CursorRead = unsafe extern "system" fn(*mut POINT) -> BOOL;
type CursorWrite = unsafe extern "system" fn(i32, i32) -> BOOL;
type PadRead = unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32;

const LOOK_EVERY: Duration = Duration::from_millis(500);

static KEYS: OnceLock<KeyHandler> = OnceLock::new();
static WHEEL: OnceLock<WheelHandler> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicIsize = AtomicIsize::new(0);
static ANSI: AtomicBool = AtomicBool::new(false);
static HELD: AtomicU32 = AtomicU32::new(0);
static FROZEN: Mutex<POINT> = Mutex::new(POINT { x: 0, y: 0 });
static PATCHED: OnceLock<usize> = OnceLock::new();

static REAL_ASYNC_KEY: AtomicUsize = AtomicUsize::new(0);
static REAL_KEY: AtomicUsize = AtomicUsize::new(0);
static REAL_GET_CURSOR: AtomicUsize = AtomicUsize::new(0);
static REAL_SET_CURSOR: AtomicUsize = AtomicUsize::new(0);
static REAL_XINPUT: AtomicUsize = AtomicUsize::new(0);

/// # Safety
/// Called once; the game window may not exist yet.
pub unsafe fn install(on_key: KeyHandler, on_wheel: WheelHandler) -> Result<(), String> {
    KEYS.set(on_key)
        .map_err(|_| "already installed".to_owned())?;
    let _ = WHEEL.set(on_wheel);
    std::thread::Builder::new()
        .name("vi-scripting-input".into())
        .spawn(run)
        .map_err(|e| format!("no thread: {e}"))?;
    INSTALLED.store(true, Ordering::Release);
    Ok(())
}

/// The game window the keys come from.
pub fn window() -> Option<HWND> {
    match WINDOW.load(Ordering::Acquire) {
        0 => None,
        w => Some(HWND(w as *mut _)),
    }
}

/// Who takes devices from the game: the console while it is open, scripts that ask for the keyboard.
#[derive(Clone, Copy)]
pub enum Holder {
    Console,
    Scripts,
}

static HOLDERS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// The devices (`CAPTURE_*` bits) `holder` takes from the game now; the game loses what any holder takes.
pub fn hold(holder: Holder, devices: u32) {
    HOLDERS[holder as usize].store(devices, Ordering::Release);
    if !INSTALLED.load(Ordering::Acquire) {
        return;
    }
    PATCHED.get_or_init(|| {
        let base = unsafe { GetModuleHandleW(None) }.map_or(0, |m| m.0 as usize);
        let patched = unsafe { patch_imports(base) };
        console::info(
            "input",
            format!("{patched} of the game's input reads can be held back"),
        );
        patched
    });
    let devices = HOLDERS
        .iter()
        .fold(0, |all, h| all | h.load(Ordering::Acquire));
    let mut frozen = FROZEN.lock().unwrap_or_else(|e| e.into_inner());
    let before = HELD.load(Ordering::Acquire);
    if before == devices {
        return;
    }
    if devices & CAPTURE_MOUSE != 0 && before & CAPTURE_MOUSE == 0 {
        let mut point = POINT::default();
        if unsafe { GetCursorPos(&mut point) }.is_ok() {
            *frozen = point;
        }
    }
    HELD.store(devices, Ordering::Release);
}

/// Why a resource takes devices from the game: `BlockGameKeyboard`, or an interactive ImGui window.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Keyboard,
    Ui,
}

static TAKEN: Mutex<Vec<(String, Purpose, u32)>> = Mutex::new(Vec::new());

/// The devices `resource` takes from the game for `purpose` (0 gives them back); the scripts hold what all
/// resources take together.
pub fn take(resource: &str, purpose: Purpose, devices: u32) {
    let mut taken = TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    taken.retain(|(r, p, _)| !(r == resource && *p == purpose));
    if devices != 0 {
        taken.push((resource.to_owned(), purpose, devices));
    }
    hold(Holder::Scripts, taken.iter().fold(0, |all, t| all | t.2));
}

/// True while any resource takes devices for `purpose`.
pub fn taken(purpose: Purpose) -> bool {
    TAKEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|t| t.1 == purpose)
}

fn holds(device: u32) -> bool {
    HELD.load(Ordering::Acquire) & device != 0
}

fn key_device(vk: i32) -> u32 {
    if matches!(vk, 0x01 | 0x02 | 0x04 | 0x05 | 0x06) {
        CAPTURE_MOUSE
    } else {
        CAPTURE_KEYBOARD
    }
}

fn real<T: Copy>(slot: &AtomicUsize) -> T {
    let address = slot.load(Ordering::Acquire);
    unsafe { std::mem::transmute_copy(&address) }
}

unsafe extern "system" fn game_async_key_state(vk: i32) -> i16 {
    if holds(key_device(vk)) {
        return 0;
    }
    unsafe { real::<KeyRead>(&REAL_ASYNC_KEY)(vk) }
}

unsafe extern "system" fn game_key_state(vk: i32) -> i16 {
    if holds(key_device(vk)) {
        return 0;
    }
    unsafe { real::<KeyRead>(&REAL_KEY)(vk) }
}

unsafe extern "system" fn game_get_cursor_pos(point: *mut POINT) -> BOOL {
    if holds(CAPTURE_MOUSE) && !point.is_null() {
        unsafe { *point = *FROZEN.lock().unwrap_or_else(|e| e.into_inner()) };
        return true.into();
    }
    unsafe { real::<CursorRead>(&REAL_GET_CURSOR)(point) }
}

unsafe extern "system" fn game_set_cursor_pos(x: i32, y: i32) -> BOOL {
    if holds(CAPTURE_MOUSE) {
        return true.into();
    }
    unsafe { real::<CursorWrite>(&REAL_SET_CURSOR)(x, y) }
}

unsafe extern "system" fn game_xinput_state(slot: u32, state: *mut XINPUT_STATE) -> u32 {
    let result = unsafe { real::<PadRead>(&REAL_XINPUT)(slot, state) };
    if result == 0 && holds(CAPTURE_PAD) && !state.is_null() {
        unsafe { (*state).Gamepad = XINPUT_GAMEPAD::default() };
    }
    result
}

struct Import {
    dll: &'static str,
    name: &'static str,
    with: usize,
    real: &'static AtomicUsize,
}

fn imports() -> [Import; 5] {
    let user32 = |name, with, real| Import {
        dll: "user32.dll",
        name,
        with,
        real,
    };
    [
        user32(
            "GetAsyncKeyState",
            game_async_key_state as KeyRead as usize,
            &REAL_ASYNC_KEY,
        ),
        user32("GetKeyState", game_key_state as KeyRead as usize, &REAL_KEY),
        user32(
            "GetCursorPos",
            game_get_cursor_pos as CursorRead as usize,
            &REAL_GET_CURSOR,
        ),
        user32(
            "SetCursorPos",
            game_set_cursor_pos as CursorWrite as usize,
            &REAL_SET_CURSOR,
        ),
        Import {
            dll: "xinput1_4.dll",
            name: "XInputGetState",
            with: game_xinput_state as PadRead as usize,
            real: &REAL_XINPUT,
        },
    ]
}

/// Points the import table entries of [`imports`] in the module at `base` to ours; how many.
///
/// # Safety
/// `base` is 0 or a mapped PE32+ image; called once per image.
unsafe fn patch_imports(base: usize) -> usize {
    if base == 0 {
        return 0;
    }
    let read = |at: usize| unsafe { std::ptr::read_unaligned((base + at) as *const u32) } as usize;
    let text = |at: usize| unsafe { std::ffi::CStr::from_ptr((base + at) as *const _) }.to_bytes();
    let directory = read(read(0x3C) + 24 + 112 + 8);
    if directory == 0 {
        return 0;
    }
    let table = imports();
    let mut patched = 0;
    for descriptor in (directory..).step_by(20) {
        let (names, dll, slots) = (
            read(descriptor),
            read(descriptor + 12),
            read(descriptor + 16),
        );
        if dll == 0 {
            break;
        }
        let dll = text(dll);
        if names == 0
            || !table
                .iter()
                .any(|i| i.dll.as_bytes().eq_ignore_ascii_case(dll))
        {
            continue;
        }
        for k in 0.. {
            let entry = unsafe { std::ptr::read_unaligned((base + names + k * 8) as *const u64) };
            if entry == 0 {
                break;
            }
            if entry >> 63 != 0 {
                continue;
            }
            let name = text(entry as usize + 2);
            let Some(import) = table
                .iter()
                .find(|i| i.dll.as_bytes().eq_ignore_ascii_case(dll) && i.name.as_bytes() == name)
            else {
                continue;
            };
            let slot = (base + slots + k * 8) as *mut usize;
            let mut old = PAGE_PROTECTION_FLAGS::default();
            unsafe {
                if VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old).is_err() {
                    continue;
                }
                import.real.store(slot.read_volatile(), Ordering::Release);
                slot.write_volatile(import.with);
                let _ = VirtualProtect(slot.cast(), 8, old, &mut old);
            }
            patched += 1;
        }
    }
    patched
}

fn run() {
    loop {
        if WINDOW.load(Ordering::Acquire) == 0
            && let Some(hwnd) = game_window()
        {
            unsafe { subclass(hwnd) };
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

/// The first visible, unowned top-level window of this process: the game's.
fn game_window() -> Option<HWND> {
    unsafe extern "system" fn visit(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process != GetCurrentProcessId()
                || !IsWindowVisible(hwnd).as_bool()
                || GetWindow(hwnd, GW_OWNER).is_ok()
            {
                return true.into();
            }
            *(found.0 as *mut Option<HWND>) = Some(hwnd);
        }
        false.into()
    }
    let mut found: Option<HWND> = None;
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

unsafe fn subclass(hwnd: HWND) {
    let ansi = unsafe { !IsWindowUnicode(hwnd).as_bool() };
    type Get = unsafe fn(HWND, WINDOW_LONG_PTR_INDEX) -> isize;
    type Set = unsafe fn(HWND, WINDOW_LONG_PTR_INDEX, isize) -> isize;
    let (get, set): (Get, Set) = if ansi {
        (GetWindowLongPtrA, SetWindowLongPtrA)
    } else {
        (GetWindowLongPtrW, SetWindowLongPtrW)
    };
    let original = unsafe { get(hwnd, GWLP_WNDPROC) };
    if original == 0 {
        return;
    }
    // Published before the swap: the window's thread may call the new procedure at once.
    ORIGINAL.store(original, Ordering::Release);
    ANSI.store(ansi, Ordering::Release);
    let previous = unsafe {
        set(
            hwnd,
            GWLP_WNDPROC,
            window_proc as WindowProc as usize as isize,
        )
    };
    if previous != original {
        if previous != 0 {
            unsafe { set(hwnd, GWLP_WNDPROC, previous) };
        }
        return;
    }
    WINDOW.store(hwnd.0 as usize, Ordering::Release);
    console::info("input", format!("keys from window {:#x}", hwnd.0 as usize));
}

fn send_key(vk: u32, down: bool) {
    if let Some(&handler) = KEYS.get() {
        let _ = catch_unwind(AssertUnwindSafe(|| handler(vk, down)));
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let original = ORIGINAL.load(Ordering::Acquire);
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let vk = (w.0 & 0xFF) as u32;
            if vk != 0 {
                send_key(vk, matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN));
            }
        }
        WM_MOUSEWHEEL => {
            let notches = f32::from((w.0 >> 16) as u16 as i16) / 120.0;
            if let Some(&handler) = WHEEL.get() {
                let _ = catch_unwind(AssertUnwindSafe(|| handler(notches)));
            }
        }
        WM_KILLFOCUS => crate::keys::release_all(),
        WM_NCDESTROY => WINDOW.store(0, Ordering::Release),
        _ => {}
    }
    let original: WNDPROC = unsafe { std::mem::transmute(original) };
    unsafe {
        if ANSI.load(Ordering::Acquire) {
            CallWindowProcA(original, hwnd, msg, w, l)
        } else {
            CallWindowProcW(original, hwnd, msg, w, l)
        }
    }
}
