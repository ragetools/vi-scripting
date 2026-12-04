pub mod camera;
pub mod faults;
pub mod hook;
pub mod input;
pub mod jobs;
pub mod natives;
pub mod present;
pub mod script;
pub mod tick;
pub mod vm;

use std::ffi::c_void;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::core::Interface;

use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::console;
use crate::natives::{Backend, Failure, ScriptVm, db};

/// VIctory's `TitleInfo` (`VICTORY_LOAD_DLLS`, version 1).
#[repr(C)]
pub struct TitleInfo {
    pub struct_size: u32,
    pub version: u32,
    pub image_base: *mut c_void,
    pub image_size: u64,
    pub exe_path: *const u16,
}

static NATIVES: OnceLock<natives::Natives> = OnceLock::new();
static BUILD: AtomicU32 = AtomicU32::new(0);
static BOUND: AtomicUsize = AtomicUsize::new(0);
static BASE: AtomicUsize = AtomicUsize::new(0);
static TICK_HOOKED: AtomicBool = AtomicBool::new(false);
static OVERLAY: AtomicBool = AtomicBool::new(false);

pub fn build() -> u32 {
    BUILD.load(Ordering::Relaxed)
}

pub fn bound() -> usize {
    BOUND.load(Ordering::Relaxed)
}

pub fn tick_hooked() -> bool {
    TICK_HOOKED.load(Ordering::Relaxed)
}

pub fn overlay() -> bool {
    OVERLAY.load(Ordering::Relaxed)
}

/// The game's handlers, callable only from the tick, on the game's script thread.
pub struct GameNatives;

impl Backend for GameNatives {
    fn bound(&self, id: u64) -> bool {
        NATIVES.get().is_some_and(|n| n.handler(id).is_some())
    }

    fn invoke(&self, id: u64, args: &[u64], ret: &mut [u64]) -> Result<(), Failure> {
        if !tick::in_tick() {
            return Err(Failure::Refused(
                "natives run only inside the game's script tick".into(),
            ));
        }
        let handler = NATIVES
            .get()
            .and_then(|n| n.handler(id))
            .ok_or_else(|| Failure::Refused("no handler for this native in the game".into()))?;
        let native = db().by_id(id);
        let name = native.map_or("a native", |n| n.name);
        if let Some(why) = script::refusal(name, args) {
            return Err(Failure::Refused(why));
        }
        if name == "SET_ENTITY_COORDS"
            && let [lo, hi, ..] = args
        {
            jobs::coords_guard(*lo, *hi)
                .map_err(|e| Failure::Refused(format!("{name} not called: {e}")))?;
        }
        let started = Instant::now();
        let result =
            vm::with_frame(|| unsafe { natives::invoke(handler, args, ret) }).map_err(|e| {
                Failure::Fault(match script::recover() {
                    Some(note) => format!("{e}; {note}"),
                    None => e,
                })
            });
        crate::perf::native(name, started.elapsed());
        result
    }

    fn entity_address(&self, lo: u64, hi: u64) -> Result<Option<u64>, Failure> {
        if !tick::in_tick() {
            return Err(Failure::Refused(
                "entities resolve only inside the game's script tick".into(),
            ));
        }
        jobs::entity_object(lo, hi)
            .map(|object| Some(object).filter(|&o| o != 0))
            .map_err(Failure::Refused)
    }

    fn game_base(&self) -> Option<u64> {
        Some(BASE.load(Ordering::Relaxed) as u64).filter(|&base| base != 0)
    }

    fn vm(&self) -> Option<Arc<dyn ScriptVm>> {
        static VM: OnceLock<Arc<dyn ScriptVm>> = OnceLock::new();
        vm::GameVm::available().then(|| VM.get_or_init(|| Arc::new(vm::GameVm)).clone())
    }
}

fn wide_path(text: *const u16) -> PathBuf {
    if text.is_null() {
        return PathBuf::new();
    }
    let len = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    let wide = unsafe { std::slice::from_raw_parts(text, len) };
    PathBuf::from(std::ffi::OsString::from_wide(wide))
}

fn pe_timestamp(base: usize, size: usize) -> Option<u32> {
    let read = |at: usize| -> Option<u32> {
        (at.checked_add(4)? <= size)
            .then(|| unsafe { std::ptr::read_unaligned((base + at) as *const u32) })
    };
    let pe = read(0x3C)? as usize;
    (read(pe)? == u32::from_le_bytes(*b"PE\0\0")).then_some(())?;
    read(pe + 8)
}

fn report(part: &str, result: Result<String, String>) -> bool {
    match result {
        Ok(detail) => {
            console::info(part, detail);
            true
        }
        Err(e) => {
            console::error(part, format!("not installed: {e}"));
            false
        }
    }
}

fn on_present(info: &present::PresentInfo) {
    let (Some(device), Some(list)) = (unsafe {
        (
            ID3D12Device::from_raw_borrowed(&info.device),
            ID3D12GraphicsCommandList::from_raw_borrowed(&info.command_list),
        )
    }) else {
        return;
    };
    let window = input::window().or_else(|| {
        unsafe { IDXGISwapChain1::from_raw_borrowed(&info.swap_chain) }
            .and_then(|c| unsafe { c.GetHwnd() }.ok())
    });
    console::ui::render(&console::ui::Frame {
        device,
        list,
        width: info.width,
        height: info.height,
        format: info.format,
        window,
    });
}

/// Before any title code runs: the natives, the tick, the overlay and the keys.
pub fn start(info: &TitleInfo) -> Result<(), String> {
    if (info.struct_size as usize) < size_of::<TitleInfo>()
        || info.version < 1
        || info.image_base.is_null()
    {
        return Err("VIctory handed an unexpected TitleInfo".into());
    }
    let (base, size) = (info.image_base as usize, info.image_size as usize);
    BASE.store(base, Ordering::Relaxed);
    let build = pe_timestamp(base, size).unwrap_or(0);
    BUILD.store(build, Ordering::Relaxed);
    console::info(
        "game",
        format!(
            "{} build {build} mapped at {base:#x} ({size:#x} bytes)",
            wide_path(info.exe_path).display()
        ),
    );
    faults::install(base, size);
    match natives::Natives::load(base, size, db()) {
        Ok(found) => {
            console::info("natives", found.report().to_string());
            BOUND.store(found.report().bound, Ordering::Relaxed);
            let _ = NATIVES.set(found);
        }
        Err(e) => console::error("natives", format!("none bound: {e}")),
    }
    report(
        "jobs",
        jobs::init(base, size, build)
            .map(|()| "SET_ENTITY_COORDS on a ped waits for its update jobs: checked first".into()),
    );
    report("camera", camera::init(base, size, build));
    report("vm", unsafe { vm::init(base, size, build) });
    let script = unsafe { script::init(base, size) };
    let hooked = report("tick", unsafe {
        tick::install(base, size, crate::host::tick)
    });
    TICK_HOOKED.store(hooked, Ordering::Relaxed);
    if hooked {
        report("script", script);
    }
    let drawn = report(
        "present",
        unsafe { present::install(on_present) }.map(|()| "swap chain presents hooked".into()),
    );
    OVERLAY.store(drawn, Ordering::Relaxed);
    report(
        "input",
        unsafe { input::install(console::ui::key, console::ui::wheel) }
            .map(|()| "waiting for the game window".into()),
    );
    Ok(())
}

/// A value of the game's memory, or `None` where nothing readable is mapped.
pub(crate) fn read<T: Copy + Default>(address: u64) -> Option<T> {
    if address == 0 {
        return None;
    }
    let mut out = T::default();
    let mut got = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            (&mut out as *mut T).cast(),
            size_of::<T>(),
            Some(&mut got),
        )
    };
    (ok.is_ok() && got == size_of::<T>()).then_some(out)
}
