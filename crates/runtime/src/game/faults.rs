//! Where a native faulted: a vectored handler records the exception on the calling thread while the call runs,
//! then lets the call's own `__except` take it. It never allocates: it runs on the faulting thread.

use std::ffi::c_void;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::core::PCWSTR;

const CONTINUE_SEARCH: i32 = 0;
const NO_ACCESS: u32 = u32::MAX;

static HANDLER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GAME_BASE: AtomicU64 = AtomicU64::new(0);
static GAME_END: AtomicU64 = AtomicU64::new(0);
static CALL_THREAD: AtomicU32 = AtomicU32::new(0);
static SEEN: AtomicBool = AtomicBool::new(false);
static CODE: AtomicU32 = AtomicU32::new(0);
static ADDRESS: AtomicU64 = AtomicU64::new(0);
static ACCESS: AtomicU32 = AtomicU32::new(NO_ACCESS);
static TARGET: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
pub struct Fault {
    pub code: u32,
    pub address: u64,
    access: u32,
    target: u64,
}

pub fn install(base: usize, size: usize) {
    GAME_BASE.store(base as u64, Ordering::Relaxed);
    GAME_END.store((base + size) as u64, Ordering::Relaxed);
    if HANDLER.load(Ordering::Acquire).is_null() {
        let handle = unsafe { AddVectoredExceptionHandler(1, Some(on_exception)) };
        HANDLER.store(handle, Ordering::Release);
    }
}

pub fn begin() {
    SEEN.store(false, Ordering::Relaxed);
    CALL_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
}

/// The last exception seen on this thread since `begin`.
pub fn end() -> Option<Fault> {
    CALL_THREAD.store(0, Ordering::Release);
    SEEN.load(Ordering::Acquire).then(|| Fault {
        code: CODE.load(Ordering::Relaxed),
        address: ADDRESS.load(Ordering::Relaxed),
        access: ACCESS.load(Ordering::Relaxed),
        target: TARGET.load(Ordering::Relaxed),
    })
}

unsafe extern "system" fn on_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    if CALL_THREAD.load(Ordering::Acquire) != unsafe { GetCurrentThreadId() } {
        return CONTINUE_SEARCH;
    }
    let Some(record) =
        (unsafe { info.as_ref() }).and_then(|i| unsafe { i.ExceptionRecord.as_ref() })
    else {
        return CONTINUE_SEARCH;
    };
    let code = record.ExceptionCode.0 as u32;
    if matches!(code, 0x406D_1388 | 0x4001_0006 | 0x4001_000A) {
        return CONTINUE_SEARCH;
    }
    let (access, target) = if code == 0xC000_0005 && record.NumberParameters >= 2 {
        (
            record.ExceptionInformation[0] as u32,
            record.ExceptionInformation[1] as u64,
        )
    } else {
        (NO_ACCESS, 0)
    };
    CODE.store(code, Ordering::Relaxed);
    ADDRESS.store(record.ExceptionAddress as u64, Ordering::Relaxed);
    ACCESS.store(access, Ordering::Relaxed);
    TARGET.store(target, Ordering::Relaxed);
    SEEN.store(true, Ordering::Release);
    CONTINUE_SEARCH
}

pub fn location(address: u64) -> String {
    let base = GAME_BASE.load(Ordering::Relaxed);
    if base != 0 && (base..GAME_END.load(Ordering::Relaxed)).contains(&address) {
        return format!("game+{:#x}", address - base);
    }
    let mut module = HMODULE::default();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut module,
        )
    };
    if found.is_err() {
        return format!("{address:#x}");
    }
    let mut name = [0u16; 260];
    let n = unsafe { GetModuleFileNameW(Some(module), &mut name) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit('\\').next().unwrap_or(&path);
    format!("{file}+{:#x}", address - module.0 as u64)
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "exception {:#010X} at {}",
            self.code,
            location(self.address)
        )?;
        let kind = match self.access {
            0 => "read",
            1 => "write",
            8 => "execute",
            NO_ACCESS => return Ok(()),
            _ => "access",
        };
        write!(f, " ({kind} of {:#x})", self.target)
    }
}
