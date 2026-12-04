//! The game's native handlers found in its image, bound to the native table by id, and calling them so a fault
//! in a handler is caught: the call returns an error, and the native lock and the engine's global locks the
//! handler kept are given back.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt;
use std::hash::Hash;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, ReadProcessMemory};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::faults;
use crate::natives::Db;

const ARG_CELLS: usize = 64;
const RET_CELLS: usize = 32;
const ARG_COUNT_CHECK: [u8; 4] = [0x83, 0x79, 0x10, 0x00];
const GS_TLS_ARRAY: [u8; 9] = [0x65, 0x48, 0x8B, 0x04, 0x25, 0x58, 0, 0, 0];
const NOP4: [u8; 4] = [0x0F, 0x1F, 0x40, 0x00];
const RELEASE_CODE: [u8; 5] = [0x48, 0x8B, 0x01, 0xFF, 0x49];
const PROLOGUE_SLACK: u32 = 8;
const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const SCN_MEM_WRITE: u32 = 0x8000_0000;
const UNW_FLAG_CHAININFO: u8 = 4;
const NO_THREAD_ID: u32 = u32::MAX;
const MAX_RELEASES: u32 = 64;
const SHOWN: usize = 6;
const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;
const REX_W: u8 = 0x48;
const LEA: u8 = 0x8D;
const RCX: u8 = 1;

/// The script VM's native call context (build 1794606036).
#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    arg_count: u32,
    ret_count: u32,
}

std::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl vi_scripting_native_call",
    "vi_scripting_native_call:",
    ".seh_proc vi_scripting_native_call",
    ".seh_handler __C_specific_handler, @except",
    "sub rsp, 40",
    ".seh_stackalloc 40",
    ".seh_endprologue",
    "mov rax, rcx",
    "mov rcx, rdx",
    "vi_scripting_native_call_try:",
    "call rax",
    "nop",
    "vi_scripting_native_call_end:",
    "xor eax, eax",
    "add rsp, 40",
    "ret",
    "vi_scripting_native_call_except:",
    "add rsp, 40",
    "ret",
    ".seh_handlerdata",
    ".long 1",
    ".long vi_scripting_native_call_try@IMGREL",
    ".long vi_scripting_native_call_end@IMGREL",
    ".long {filter}@IMGREL",
    ".long vi_scripting_native_call_except@IMGREL",
    ".text",
    ".seh_endproc",
    filter = sym native_filter,
);

/// The `__except` filter of a native call: past an assertion no frame of the game handles, the game's own
/// recovery runs; anything else ends the call.
unsafe extern "C" fn native_filter(pointers: *mut EXCEPTION_POINTERS, _frame: usize) -> i32 {
    if unsafe { faults::skip_assertion(pointers) } {
        EXCEPTION_CONTINUE_EXECUTION
    } else {
        EXCEPTION_EXECUTE_HANDLER
    }
}

std::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl vi_scripting_guarded_call",
    "vi_scripting_guarded_call:",
    ".seh_proc vi_scripting_guarded_call",
    ".seh_handler __C_specific_handler, @except",
    "push rbx",
    ".seh_pushreg rbx",
    "sub rsp, 32",
    ".seh_stackalloc 32",
    ".seh_endprologue",
    "mov rbx, r8",
    "mov rax, rcx",
    "mov rcx, rdx",
    "vi_scripting_guarded_call_try:",
    "call rax",
    "nop",
    "vi_scripting_guarded_call_end:",
    "mov qword ptr [rbx], rax",
    "xor eax, eax",
    "add rsp, 32",
    "pop rbx",
    "ret",
    "vi_scripting_guarded_call_except:",
    "add rsp, 32",
    "pop rbx",
    "ret",
    ".seh_handlerdata",
    ".long 1",
    ".long vi_scripting_guarded_call_try@IMGREL",
    ".long vi_scripting_guarded_call_end@IMGREL",
    ".long 1",
    ".long vi_scripting_guarded_call_except@IMGREL",
    ".text",
    ".seh_endproc",
);

unsafe extern "C" {
    /// `__try { handler(context) } __except (EXCEPTION_EXECUTE_HANDLER)`: 0, or the exception code.
    fn vi_scripting_native_call(handler: usize, context: *mut Context) -> u32;
    /// `__try { *out = function(arg) } __except (EXCEPTION_EXECUTE_HANDLER)`: 0, or the exception code.
    fn vi_scripting_guarded_call(function: usize, arg: usize, out: *mut usize) -> u32;
}

/// `function(arg)` with a fault in it caught: what it returned, or the exception code.
///
/// # Safety
/// `function` takes one pointer-sized argument and returns one.
pub unsafe fn guarded(function: usize, arg: usize) -> Result<usize, u32> {
    let mut out = 0usize;
    match unsafe { vi_scripting_guarded_call(function, arg, &mut out) } {
        0 => Ok(out),
        code => Err(code),
    }
}

struct Segment<'a> {
    rva: u32,
    bytes: &'a [u8],
}

/// Bytes addressed by RVA: the image mapped in this process, or a PE file laid out as the loader maps it.
pub struct Image<'a> {
    segments: Vec<Segment<'a>>,
}

impl<'a> Image<'a> {
    #[cfg(test)]
    pub fn from_file(file: &'a [u8]) -> Result<Self, String> {
        let probe = Self {
            segments: vec![Segment {
                rva: 0,
                bytes: &file[..file.len().min(0x1000)],
            }],
        };
        let headers = Headers::read(&probe)?;
        let mut segments = vec![Segment {
            rva: 0,
            bytes: file
                .get(..headers.size as usize)
                .ok_or("the PE headers run past the file")?,
        }];
        for section in &headers.sections {
            let len = section.raw_size.min(section.virtual_size) as usize;
            let start = section.raw_offset as usize;
            if len == 0 {
                continue;
            }
            let bytes = file.get(start..start + len).ok_or_else(|| {
                format!("the section at rva {:#x} runs past the file", section.rva)
            })?;
            segments.push(Segment {
                rva: section.rva,
                bytes,
            });
        }
        segments.sort_by_key(|s| s.rva);
        Ok(Self { segments })
    }

    fn bytes(&self, rva: u32, len: usize) -> Option<&'a [u8]> {
        let i = self
            .segments
            .partition_point(|s| s.rva <= rva)
            .checked_sub(1)?;
        let segment = &self.segments[i];
        let at = (rva - segment.rva) as usize;
        segment.bytes.get(at..at.checked_add(len)?)
    }

    fn array<const N: usize>(&self, rva: u32) -> Option<[u8; N]> {
        self.bytes(rva, N)?.try_into().ok()
    }

    fn u8(&self, rva: u32) -> Option<u8> {
        self.array::<1>(rva).map(|b| b[0])
    }

    fn u16(&self, rva: u32) -> Option<u16> {
        self.array(rva).map(u16::from_le_bytes)
    }

    fn u32(&self, rva: u32) -> Option<u32> {
        self.array(rva).map(u32::from_le_bytes)
    }

    fn runs(&self, rva: u32, len: u32) -> impl Iterator<Item = (u32, &'a [u8])> + '_ {
        let end = u64::from(rva) + u64::from(len);
        self.segments.iter().filter_map(move |s| {
            let start = u64::from(s.rva).max(u64::from(rva));
            let stop = (u64::from(s.rva) + s.bytes.len() as u64).min(end);
            (start < stop).then(|| {
                let at = (start - u64::from(s.rva)) as usize;
                (start as u32, &s.bytes[at..at + (stop - start) as usize])
            })
        })
    }
}

impl Image<'static> {
    /// # Safety
    /// `base..base + size` is an image mapped in this process that stays mapped and keeps its readable pages.
    pub unsafe fn mapped(base: usize, size: usize) -> Self {
        let mut segments: Vec<Segment<'static>> = Vec::new();
        let end = base.saturating_add(size);
        let mut at = base;
        while at < end {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let got = unsafe {
                VirtualQuery(
                    Some(at as *const c_void),
                    &mut info,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if got == 0 {
                break;
            }
            let region_end = (info.BaseAddress as usize)
                .saturating_add(info.RegionSize)
                .min(end);
            if region_end <= at {
                break;
            }
            let readable = info.State == MEM_COMMIT
                && info.Protect.0 != 0
                && info.Protect.0 & (PAGE_NOACCESS.0 | PAGE_GUARD.0) == 0;
            if readable {
                let rva = (at - base) as u32;
                match segments.last_mut() {
                    Some(last) if last.rva as usize + last.bytes.len() == rva as usize => {
                        let start = base + last.rva as usize;
                        last.bytes = unsafe {
                            std::slice::from_raw_parts(start as *const u8, region_end - start)
                        };
                    }
                    _ => segments.push(Segment {
                        rva,
                        bytes: unsafe {
                            std::slice::from_raw_parts(at as *const u8, region_end - at)
                        },
                    }),
                }
            }
            at = region_end;
        }
        Self { segments }
    }
}

struct Section {
    rva: u32,
    virtual_size: u32,
    #[cfg(test)]
    raw_offset: u32,
    #[cfg(test)]
    raw_size: u32,
    characteristics: u32,
}

struct Headers {
    #[cfg(test)]
    size: u32,
    sections: Vec<Section>,
    exceptions: (u32, u32),
}

impl Headers {
    fn read(image: &Image) -> Result<Self, String> {
        let bad = || "not a PE32+ image".to_string();
        let pe = image.u32(0x3C).ok_or_else(bad)?;
        if image.array::<4>(pe) != Some(*b"PE\0\0") {
            return Err(bad());
        }
        let count = image.u16(pe + 6).ok_or_else(bad)?;
        let optional = pe + 24;
        let optional_size = image.u16(pe + 20).ok_or_else(bad)?;
        if image.u16(optional) != Some(0x20B) {
            return Err(bad());
        }
        let directories = image.u32(optional + 108).ok_or_else(bad)?;
        let exceptions = if directories > 3 {
            (
                image.u32(optional + 136).ok_or_else(bad)?,
                image.u32(optional + 140).ok_or_else(bad)?,
            )
        } else {
            (0, 0)
        };
        let table = optional + u32::from(optional_size);
        let sections = (0..u32::from(count))
            .map(|i| {
                let at = table + i * 40;
                Some(Section {
                    virtual_size: image.u32(at + 8)?,
                    rva: image.u32(at + 12)?,
                    #[cfg(test)]
                    raw_size: image.u32(at + 16)?,
                    #[cfg(test)]
                    raw_offset: image.u32(at + 20)?,
                    characteristics: image.u32(at + 36)?,
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(bad)?;
        Ok(Self {
            #[cfg(test)]
            size: image.u32(optional + 60).ok_or_else(bad)?,
            sections,
            exceptions,
        })
    }
}

struct Handler {
    start: u32,
    id: u64,
    lock: Option<(u32, u32)>,
    release: Option<u32>,
}

fn rex_w(b: u8) -> bool {
    b & 0xF8 == 0x48
}

fn mov_reg_reg(b: &[u8]) -> bool {
    b.len() >= 3 && rex_w(b[0]) && matches!(b[1], 0x89 | 0x8B) && b[2] >= 0xC0
}

/// Length of a ModRM operand that is a bare `[reg]`: `[rsp]`/`[r12]` need a SIB, `[rbp]`/`[r13]` a zero disp8.
fn bare_memory(b: &[u8]) -> Option<usize> {
    let modrm = *b.first()?;
    match (modrm >> 6, modrm & 7) {
        (0, 4) => (b.get(1) == Some(&0x24)).then_some(2),
        (0, 5) => None,
        (0, _) => Some(1),
        (1, 5) => (b.get(1) == Some(&0)).then_some(2),
        _ => None,
    }
}

fn rel32(b: &[u8]) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(..4)?.try_into().ok()?))
}

/// The id in a handler's cold block: `mov r64,[ctx]; mov r64, imm64; mov [r64], r64; jmp resume`.
fn cold_id(image: &Image, cold: u32, resume: u32) -> Option<u64> {
    let b = image.bytes(cold, 32)?;
    if !rex_w(b[0]) || b[1] != 0x8B {
        return None;
    }
    let mut at = 2 + bare_memory(&b[2..])?;
    if !matches!(b[at], 0x48 | 0x49) || !(0xB8..=0xBF).contains(&b[at + 1]) {
        return None;
    }
    let id = u64::from_le_bytes(b[at + 2..at + 10].try_into().ok()?);
    at += 10;
    if !rex_w(b[at]) || b[at + 1] != 0x89 {
        return None;
    }
    at += 2 + bare_memory(&b[at + 2..])?;
    let back = match b[at] {
        0xEB => (cold + at as u32 + 2).wrapping_add_signed(i32::from(b[at + 1] as i8)),
        0xE9 => (cold + at as u32 + 5).wrapping_add_signed(rel32(&b[at + 1..])?),
        _ => return None,
    };
    (back == resume).then_some(id)
}

fn function_start(image: &Image, pdata: &[u8], rva: u32) -> Option<u32> {
    let field = |i: usize, k: usize| {
        u32::from_le_bytes(
            pdata[i * 12 + k * 4..i * 12 + k * 4 + 4]
                .try_into()
                .unwrap(),
        )
    };
    let count = pdata.len() / 12;
    let (mut lo, mut hi) = (0, count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if field(mid, 0) <= rva {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if let Some(i) = lo.checked_sub(1)
        && rva < field(i, 1)
    {
        let begin = field(i, 0);
        let [flags, prologue] = image.array::<2>(field(i, 2))?;
        let chained = flags >> 3 & UNW_FLAG_CHAININFO != 0;
        return (!chained && rva - begin <= u32::from(prologue) + PROLOGUE_SLACK).then_some(begin);
    }
    (rva.is_multiple_of(16) || image.u8(rva.wrapping_sub(1)) == Some(0xCC)).then_some(rva)
}

/// `lea r64, [lock]; (mov rcx, r64;) call acquire` where the handler resumes after its `js`.
fn lock_taken(image: &Image, at: u32) -> Option<(u32, u32)> {
    let b = image.bytes(at, 16)?;
    if !matches!(b[0], 0x48 | 0x4C) || b[1] != 0x8D || b[2] & 0xC7 != 0x05 {
        return None;
    }
    let lock = (at + 7).wrapping_add_signed(rel32(&b[3..])?);
    let call = if mov_reg_reg(&b[7..]) { 10 } else { 7 };
    (b[call] == 0xE8).then_some(())?;
    let acquire = (at + call as u32 + 5).wrapping_add_signed(rel32(&b[call + 1..])?);
    Some((lock, acquire))
}

/// `lea rcx, [lock]`, or `lea r64, [lock]; mov rcx, r64`, then `call`: the lock and what is called (RVAs).
fn lock_passed(image: &Image, at: u32) -> Option<(u32, u32)> {
    let b = image.bytes(at, 15)?;
    if b[0] & 0xFB != REX_W || b[1] != LEA || b[2] & 0xC7 != 0x05 {
        return None;
    }
    let reg = (b[0] & 4) << 1 | (b[2] >> 3) & 7;
    let lock = (at + 7).wrapping_add_signed(rel32(&b[3..])?);
    let call = if reg == RCX {
        7
    } else if moves_into_rcx(&b[7..10], reg) {
        10
    } else {
        return None;
    };
    (b[call] == 0xE8).then_some(())?;
    let target = (at + call as u32 + 5).wrapping_add_signed(rel32(&b[call + 1..])?);
    Some((lock, target))
}

/// `mov rcx, reg` in either encoding.
fn moves_into_rcx(b: &[u8], reg: u8) -> bool {
    let (low, high) = (reg & 7, reg >> 3);
    (b[0] == REX_W | high << 2 && b[1] == 0x89 && b[2] == 0xC0 | low << 3 | RCX)
        || (b[0] == REX_W | high && b[1] == 0x8B && b[2] == 0xC8 | low)
}

/// Where the code names a global lock it hands to `function`, sorted by RVA, with the lock: in writable data.
fn lock_sites(image: &Image, sections: &[Section], function: u32) -> Vec<(u32, u32)> {
    let writable = |rva: u32| {
        sections.iter().any(|s| {
            s.characteristics & (SCN_MEM_WRITE | SCN_MEM_EXECUTE) == SCN_MEM_WRITE
                && (s.rva..s.rva.saturating_add(s.virtual_size)).contains(&rva)
        })
    };
    let mut sites: Vec<(u32, u32)> = sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
        .flat_map(|s| image.runs(s.rva, s.virtual_size))
        .flat_map(|(rva, bytes)| {
            bytes
                .windows(3)
                .enumerate()
                .filter(|(_, w)| w[0] & 0xFB == REX_W && w[1] == LEA && w[2] & 0xC7 == 0x05)
                .filter_map(move |(i, _)| {
                    let at = rva + i as u32;
                    lock_passed(image, at).map(|(lock, target)| (at, lock, target))
                })
        })
        .filter(|&(_, lock, target)| target == function && writable(lock))
        .map(|(at, lock, _)| (at, lock))
        .collect();
    sites.sort_unstable();
    sites
}

fn handler_at(image: &Image, pdata: &[u8], check: u32) -> Option<Handler> {
    let after = check + 4;
    let b = image.bytes(after, 16)?;
    let mut at = 0;
    while at < 6 && mov_reg_reg(&b[at..]) {
        at += 3;
    }
    let (cold, resume) = match b[at] {
        0x78 => {
            let resume = after + at as u32 + 2;
            (
                resume.wrapping_add_signed(i32::from(b[at + 1] as i8)),
                resume,
            )
        }
        0x0F if b[at + 1] == 0x88 => {
            let resume = after + at as u32 + 6;
            (resume.wrapping_add_signed(rel32(&b[at + 2..])?), resume)
        }
        _ => return None,
    };
    let id = cold_id(image, cold, resume)?;
    let start = function_start(image, pdata, check)?;
    let release = image
        .array::<5>(cold.wrapping_sub(5))
        .filter(|j| j[0] == 0xE9)
        .and_then(|j| cold.checked_add_signed(rel32(&j[1..])?));
    Some(Handler {
        start,
        id,
        lock: lock_taken(image, resume),
        release,
    })
}

fn most_common<T: Copy + Eq + Hash>(items: impl Iterator<Item = T>) -> Option<(T, usize)> {
    let mut counts = HashMap::new();
    for item in items {
        *counts.entry(item).or_insert(0usize) += 1;
    }
    counts.into_iter().max_by_key(|&(_, n)| n)
}

/// The engine's native lock as the handlers use it (RVAs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockCode {
    pub lock: u32,
    pub acquire: u32,
    pub release: u32,
    pub depth: u8,
    pub tls_site: u32,
    pub owner: u32,
    pub takers: usize,
}

/// Where the acquire reads the title TLS array (`mov rax, gs:[58h]`, or VIctory's `call thunk; nop4`) and the
/// offset of this thread's lock id in the TLS block (`mov rax,[rax]; mov r32,[rax+disp32]`).
fn tls_owner_site(image: &Image, acquire: u32) -> Option<(u32, u32)> {
    let b = image.bytes(acquire, 96)?;
    (0..64).find_map(|j| {
        let site = &b[j..j + 9];
        if site != GS_TLS_ARRAY && (site[0] != 0xE8 || site[5..] != NOP4) {
            return None;
        }
        (j + 9..j + 17).find_map(|k| {
            let load = &b[k..k + 9];
            (load[..4] == [0x48, 0x8B, 0x00, 0x8B] && load[4] & 0xC7 == 0x80).then(|| {
                (
                    acquire + j as u32,
                    u32::from_le_bytes(load[5..9].try_into().unwrap()),
                )
            })
        })
    })
}

fn lock_code(image: &Image, handlers: &[Handler]) -> Result<LockCode, String> {
    let ((lock, acquire), takers) =
        most_common(handlers.iter().filter_map(|h| h.lock)).ok_or("no handler takes a lock")?;
    let (release, _) = most_common(handlers.iter().filter_map(|h| h.release))
        .ok_or("no handler ends with a jump")?;
    let code = image
        .array::<6>(release)
        .ok_or_else(|| format!("the native lock's release game+{release:#x} is unreadable"))?;
    if code[..5] != RELEASE_CODE {
        return Err(format!(
            "unexpected code at the native lock's release game+{release:#x}: {code:02X?}"
        ));
    }
    let (tls_site, owner) = tls_owner_site(image, acquire).ok_or_else(|| {
        format!("no thread id read in the native lock's acquire game+{acquire:#x}")
    })?;
    Ok(LockCode {
        lock,
        acquire,
        release,
        depth: code[5],
        tls_site,
        owner,
        takers,
    })
}

/// The global locks the game takes with the native lock's acquire, but the native lock (RVAs).
fn engine_locks(image: &Image, sections: &[Section], code: &LockCode) -> Vec<u32> {
    let mut locks: Vec<u32> = lock_sites(image, sections, code.acquire)
        .into_iter()
        .map(|(_, lock)| lock)
        .filter(|&lock| lock != code.lock)
        .collect();
    locks.sort_unstable();
    locks.dedup();
    locks
}

type Scan = (Vec<Handler>, Result<LockCode, String>, Vec<u32>);

fn scan(image: &Image) -> Result<Scan, String> {
    let headers = Headers::read(image)?;
    let (pdata_rva, pdata_size) = headers.exceptions;
    let pdata = image.bytes(pdata_rva, pdata_size as usize).unwrap_or(&[]);
    let mut handlers = Vec::new();
    for section in headers
        .sections
        .iter()
        .filter(|s| s.characteristics & SCN_MEM_EXECUTE != 0)
    {
        for (rva, bytes) in image.runs(section.rva, section.virtual_size) {
            handlers.extend(
                bytes
                    .windows(4)
                    .enumerate()
                    .filter(|(_, w)| *w == ARG_COUNT_CHECK)
                    .filter_map(|(i, _)| handler_at(image, pdata, rva + i as u32)),
            );
        }
    }
    handlers.sort_by_key(|h| h.start);
    handlers.dedup_by_key(|h| h.start);
    let lock = lock_code(image, &handlers);
    let engine = lock
        .as_ref()
        .map(|code| engine_locks(image, &headers.sections, code))
        .unwrap_or_default();
    Ok((handlers, lock, engine))
}

#[derive(Debug)]
pub struct Report {
    pub handlers: usize,
    pub known: usize,
    pub bound: usize,
    /// Table natives whose handler sits elsewhere than the table says.
    pub moved: Vec<String>,
    /// Table natives no handler of this image answers to.
    pub unbound: Vec<String>,
    pub lock: Result<LockCode, String>,
    /// The other global locks taken with the same acquire (RVAs), given back too after a fault.
    pub engine_locks: Vec<u32>,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} of {} natives bound to the {} handlers in the game",
            self.bound, self.known, self.handlers
        )?;
        for (what, list) in [
            ("unbound", &self.unbound),
            ("at another address than the table's", &self.moved),
        ] {
            if !list.is_empty() {
                let shown: Vec<&str> = list.iter().take(SHOWN).map(String::as_str).collect();
                write!(f, "; {} {what}: {}", list.len(), shown.join(", "))?;
                if list.len() > SHOWN {
                    write!(f, "...")?;
                }
            }
        }
        match &self.lock {
            Ok(l) => write!(
                f,
                "; native lock game+{:#x} (taken by {} handlers), {} other engine locks",
                l.lock,
                l.takers,
                self.engine_locks.len()
            ),
            Err(e) => write!(f, "; native lock not found: {e}"),
        }
    }
}

pub struct Natives {
    handlers: HashMap<u64, usize>,
    report: Report,
}

impl Natives {
    pub fn load(base: usize, size: usize, db: &Db) -> Result<Self, String> {
        let image = unsafe { Image::mapped(base, size) };
        let natives = Self::from_image(&image, base, db)?;
        if let Ok(code) = &natives.report.lock {
            let _ = GAME_LOCK.set(NativeLock::at(base, code, &natives.report.engine_locks));
        }
        Ok(natives)
    }

    pub fn from_image(image: &Image, base: usize, db: &Db) -> Result<Self, String> {
        let (found, lock, engine_locks) = scan(image)?;
        if found.is_empty() {
            return Err("no native handler in the game image".into());
        }
        let starts: HashMap<u64, u32> = found.iter().map(|h| (h.id, h.start)).collect();
        let mut report = Report {
            handlers: found.len(),
            known: db.len(),
            bound: 0,
            moved: Vec::new(),
            unbound: Vec::new(),
            lock,
            engine_locks,
        };
        for native in db.iter() {
            match starts.get(&native.id) {
                None => report.unbound.push(native.name.to_owned()),
                Some(&start) => {
                    report.bound += 1;
                    if native.rva.is_some_and(|rva| rva != start) {
                        report.moved.push(native.name.to_owned());
                    }
                }
            }
        }
        Ok(Self {
            handlers: starts
                .into_iter()
                .map(|(id, start)| (id, base + start as usize))
                .collect(),
            report,
        })
    }

    pub fn handler(&self, id: u64) -> Option<usize> {
        self.handlers.get(&id).copied()
    }

    pub fn report(&self) -> &Report {
        &self.report
    }
}

#[derive(Clone, Copy, Debug)]
struct Held {
    owner: u32,
    depth: u32,
}

struct NativeLock {
    lock: usize,
    release: usize,
    depth: usize,
    tls_site: usize,
    owner: usize,
    engine: Vec<usize>,
}

static GAME_LOCK: OnceLock<NativeLock> = OnceLock::new();

thread_local! {
    /// The engine locks this thread held when it first called a native in the tick, and that tick.
    static BASELINE: RefCell<(u64, Vec<(usize, u32)>)> = const { RefCell::new((u64::MAX, Vec::new())) };
}

fn read<T: Copy + Default>(address: usize) -> Option<T> {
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

fn teb_tls_array() -> usize {
    let array: usize;
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    array
}

/// This thread's block of the title's TLS, where the game keeps its lock id and its current script.
pub fn title_tls_block() -> Result<usize, String> {
    let lock = GAME_LOCK.get().ok_or("no native lock known")?;
    read::<usize>(lock.title_tls_array()?).ok_or_else(|| "no title TLS block".into())
}

impl NativeLock {
    fn at(base: usize, code: &LockCode, engine: &[u32]) -> Self {
        Self {
            lock: base + code.lock as usize,
            release: base + code.release as usize,
            depth: usize::from(code.depth),
            tls_site: base + code.tls_site as usize,
            owner: code.owner as usize,
            engine: engine.iter().map(|&rva| base + rva as usize).collect(),
        }
    }

    fn held_at(&self, lock: usize) -> Held {
        let word = unsafe { (*(lock as *const AtomicU64)).load(Ordering::Acquire) };
        let depth = unsafe { (*((lock + self.depth) as *const AtomicU32)).load(Ordering::Acquire) };
        Held {
            owner: (word >> 32) as u32,
            depth,
        }
    }

    fn held(&self) -> Held {
        self.held_at(self.lock)
    }

    /// The title's TLS array as the acquire reaches it: `gs:[58h]`, or VIctory's thunk that adds an offset.
    fn title_tls_array(&self) -> Result<usize, String> {
        let site = self.tls_site;
        let code = read::<[u8; 9]>(site).ok_or("the lock's TLS access is unreadable")?;
        if code == GS_TLS_ARRAY {
            return Ok(teb_tls_array());
        }
        if code[0] != 0xE8 {
            return Err(format!("unknown TLS access at {site:#x}: {code:02X?}"));
        }
        let stub = (site + 5).wrapping_add_signed(rel32(&code[1..]).unwrap_or(0) as isize);
        let body = read::<[u8; 17]>(stub).ok_or("VIctory's TLS thunk is unreadable")?;
        if body[..9] != GS_TLS_ARRAY || body[9..12] != [0x48, 0x8D, 0x80] || body[16] != 0xC3 {
            return Err(format!("unknown TLS thunk at {stub:#x}: {body:02X?}"));
        }
        let add = rel32(&body[12..]).unwrap_or(0) as isize;
        Ok(teb_tls_array().wrapping_add_signed(add))
    }

    fn thread_id(&self) -> Result<u32, String> {
        let block = read::<usize>(self.title_tls_array()?).ok_or("no title TLS block")?;
        read::<u32>(block + self.owner).ok_or_else(|| "this thread's lock id is unreadable".into())
    }

    /// Releases through the game's own release what this thread holds of `lock` beyond `before`; the count.
    fn give_back_at(&self, lock: usize, me: u32, before: Held) -> u32 {
        if me == NO_THREAD_ID {
            return 0;
        }
        let release =
            unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize)>(self.release) };
        let mut released = 0;
        while released < MAX_RELEASES {
            let now = self.held_at(lock);
            if now.owner != me || (before.owner == me && now.depth <= before.depth) {
                break;
            }
            unsafe { release(lock) };
            released += 1;
        }
        released
    }

    fn give_back(&self, me: u32, before: Held) -> u32 {
        self.give_back_at(self.lock, me, before)
    }

    /// The engine locks `me` holds, with their depth.
    fn owned(&self, me: u32) -> Vec<(usize, u32)> {
        if me == NO_THREAD_ID {
            return Vec::new();
        }
        self.engine
            .iter()
            .filter_map(|&lock| {
                let held = self.held_at(lock);
                (held.owner == me).then_some((lock, held.depth))
            })
            .collect()
    }

    /// Releases the engine locks `me` holds beyond `baseline`; how many locks it gave back.
    fn give_back_engine(&self, me: u32, baseline: &[(usize, u32)]) -> usize {
        self.engine
            .iter()
            .filter(|&&lock| {
                let before = baseline.iter().find(|(held, _)| *held == lock).map_or(
                    Held {
                        owner: NO_THREAD_ID,
                        depth: 0,
                    },
                    |&(_, depth)| Held { owner: me, depth },
                );
                self.give_back_at(lock, me, before) > 0
            })
            .count()
    }
}

/// Before a native call: the engine locks this thread holds, read once a tick.
fn mark_engine_locks(lock: &NativeLock, tick: u64) {
    if BASELINE.with_borrow(|(at, _)| *at == tick) {
        return;
    }
    let held = lock
        .thread_id()
        .map(|me| lock.owned(me))
        .unwrap_or_default();
    BASELINE.set((tick, held));
}

/// After a fault: the native lock and the engine locks this thread took in the call, given back.
fn give_back_all(lock: &NativeLock, before: Held) -> String {
    let me = match lock.thread_id() {
        Ok(me) => me,
        Err(e) => return format!("native lock not given back: {e}"),
    };
    let native = lock.give_back(me, before);
    let engine = BASELINE.with_borrow(|(_, baseline)| lock.give_back_engine(me, baseline));
    BASELINE.with_borrow_mut(|(_, baseline)| *baseline = lock.owned(me));
    match engine {
        0 => format!("{native} native lock release(s)"),
        n => format!("{native} native lock release(s), {n} engine lock(s) given back"),
    }
}

/// An error when the handler faulted: the fault is caught and the locks it kept are given back. An assertion of
/// the game that no frame of the game handles is not a fault: the call goes on into the game's own recovery, then
/// returns an error.
///
/// # Safety
/// `handler` is a native handler of the game; called on a thread where the game runs natives.
pub unsafe fn invoke(handler: usize, args: &[u64], ret: &mut [u64]) -> Result<(), String> {
    if handler == 0 {
        return Err("no native handler".into());
    }
    if args.len() > ARG_CELLS || ret.len() > RET_CELLS {
        return Err(format!(
            "{} argument and {} return cells, at most {ARG_CELLS} and {RET_CELLS}",
            args.len(),
            ret.len()
        ));
    }
    let mut arg_cells = [0u64; ARG_CELLS];
    arg_cells[..args.len()].copy_from_slice(args);
    let mut ret_cells = [0u64; RET_CELLS];
    let mut context = Context {
        args: arg_cells.as_mut_ptr(),
        ret: ret_cells.as_mut_ptr(),
        arg_count: args.len() as u32,
        ret_count: RET_CELLS as u32,
    };
    let lock = GAME_LOCK.get();
    if let Some(lock) = lock {
        mark_engine_locks(lock, super::tick::count());
    }
    let before = lock.map(NativeLock::held);
    faults::begin();
    let code = unsafe { vi_scripting_native_call(handler, &mut context) };
    let fault = faults::end();
    let skipped = faults::skipped();
    if code == 0 && skipped == 0 {
        ret.copy_from_slice(&ret_cells[..ret.len()]);
        return Ok(());
    }
    ret.fill(0);
    if code == 0 {
        let at = fault.map_or_else(|| "in the game".into(), |f| faults::location(f.address));
        return Err(format!(
            "assertion of the game at {at}, gone on past into the game's own recovery: the native returned, its              result dropped"
        ));
    }
    let lock_note = match lock.zip(before) {
        Some((lock, before)) => give_back_all(lock, before),
        None => "no native lock known".into(),
    };
    let what = match fault {
        Some(f) if f.code == code => f.to_string(),
        _ => format!("exception {code:#010X}"),
    };
    Err(format!("{what}, caught ({lock_note})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::natives::db;
    use windows::Win32::System::Diagnostics::Debug::{
        IMAGE_RUNTIME_FUNCTION_ENTRY, IMAGE_RUNTIME_FUNCTION_ENTRY_0, RtlAddFunctionTable,
        RtlDeleteFunctionTable,
    };
    use windows::Win32::System::Memory::{
        MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    const PREFERRED_BASE: usize = 0x1_4000_0000;

    #[test]
    fn scans_the_cached_game_image() {
        let Some(file) = crate::game::tick::tests::cached_image() else {
            eprintln!("skipped: no cached game image");
            return;
        };
        let image = Image::from_file(&file).unwrap();
        let natives = Natives::from_image(&image, PREFERRED_BASE, db()).unwrap();
        let report = natives.report();
        println!("{report}");
        assert!((6_700..=6_900).contains(&report.handlers), "{report}");
        assert!(report.bound >= 6_790, "{report}");
        assert!(report.moved.is_empty(), "{report}");
        assert!((700..=800).contains(&report.engine_locks.len()), "{report}");
        for lock in [0x9DF_78B0, 0x98C_1878] {
            assert!(report.engine_locks.contains(&lock), "game+{lock:#x}");
        }
        assert!(!report.engine_locks.contains(&0xAAD_44E0));
        let lock = report.lock.as_ref().unwrap();
        assert_eq!(
            (
                lock.lock,
                lock.acquire,
                lock.release,
                lock.depth,
                lock.owner
            ),
            (0xAAD_44E0, 0x4B40, 0x4D9_DAB0, 0x10, 0x1454)
        );
        for name in [
            "GET_ENTITY_COORDS",
            "PLAYER_PED_ID",
            "SET_CLOCK_TIME",
            "GET_CLOCK_HOURS",
        ] {
            let native = db().find(name).unwrap();
            assert_eq!(
                natives.handler(native.id),
                native.rva.map(|rva| PREFERRED_BASE + rva as usize),
                "{name}"
            );
        }
    }

    unsafe extern "C" fn sums(context: *mut Context) {
        let c = unsafe { &*context };
        let args = unsafe { std::slice::from_raw_parts(c.args, c.arg_count as usize) };
        let ret = unsafe { std::slice::from_raw_parts_mut(c.ret, 4) };
        ret[0] = args.iter().fold(0u64, |a, &b| a.wrapping_add(b));
        ret[1] = u64::from(c.arg_count);
        ret[3] = unsafe { *c.args.add(ARG_CELLS - 1) } | 0x5649;
    }

    #[inline(never)]
    unsafe extern "C" fn writes_to(address: usize) {
        unsafe { std::arch::asm!("mov qword ptr [{0}], 1", in(reg) address) };
    }

    unsafe extern "C" fn faulting(_context: *mut Context) {
        unsafe { writes_to(8) };
    }

    unsafe extern "C" fn faulting_with_saved_registers(_context: *mut Context) {
        unsafe {
            std::arch::asm!(
                "mov r12, 1",
                "mov r13, 2",
                "mov r14, 3",
                "mov r15, 4",
                "mov rsi, 5",
                "mov rdi, 6",
                "mov qword ptr [r12 + 7], 0",
                out("r12") _,
                out("r13") _,
                out("r14") _,
                out("r15") _,
                out("rsi") _,
                out("rdi") _,
            )
        };
    }

    #[inline(never)]
    fn call_keeping_locals(handler: usize) -> (Result<(), String>, u64) {
        let locals: [u64; 6] =
            std::array::from_fn(|i| std::hint::black_box(0x1111 * (i as u64 + 1)));
        let mut ret = [7u64; 4];
        let result = unsafe { invoke(handler, &[1, 2], &mut ret) };
        assert_eq!(ret[2], 0);
        (result, locals.iter().sum())
    }

    /// Faults are told apart by the thread that calls: one native call at a time, as on the game's script thread.
    static ONE_CALL_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn invoke_catches_faults_and_says_where() {
        let _one = ONE_CALL_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        super::faults::install(0, 0);
        for handler in [
            faulting as *const () as usize,
            faulting_with_saved_registers as *const () as usize,
        ] {
            let (result, sum) = call_keeping_locals(handler);
            let error = result.unwrap_err();
            assert!(error.contains("0xC0000005"), "{error}");
            assert!(error.contains("write of 0x"), "{error}");
            assert_eq!(sum, 0x1111 * 21);
        }
        let mut ret = [7u64; 4];
        unsafe { invoke(sums as *const () as usize, &[1, 2, 3], &mut ret) }.unwrap();
        assert_eq!(ret, [6, 3, 0, 0x5649]);
        let mut ret = [7u64; 4];
        let error = unsafe { invoke(faulting as *const () as usize, &[], &mut ret) }.unwrap_err();
        assert!(error.contains("no native lock known"), "{error}");
        assert_eq!(ret, [0; 4]);
    }

    unsafe extern "C" fn doubles(arg: usize) -> usize {
        arg * 2 + 1
    }

    unsafe extern "C" fn faults_after_using_registers(_: usize) -> usize {
        unsafe {
            std::arch::asm!(
                "mov r12, 1",
                "mov r13, 2",
                "mov rsi, 5",
                "mov rdi, 6",
                "mov qword ptr [r12 + 7], 0",
                out("r12") _,
                out("r13") _,
                out("rsi") _,
                out("rdi") _,
            )
        };
        0
    }

    #[inline(never)]
    fn guarded_keeping_locals(function: usize) -> (Result<usize, u32>, u64) {
        let locals: [u64; 6] =
            std::array::from_fn(|i| std::hint::black_box(0x2222 * (i as u64 + 1)));
        let result = unsafe { guarded(function, 20) };
        (result, locals.iter().sum())
    }

    #[test]
    fn guarded_calls_return_a_value_or_the_fault() {
        assert_eq!(
            unsafe { guarded(doubles as *const () as usize, 20) },
            Ok(41)
        );
        let (result, sum) =
            guarded_keeping_locals(faults_after_using_registers as *const () as usize);
        assert_eq!(result, Err(0xC000_0005));
        assert_eq!(sum, 0x2222 * 21);
        assert_eq!(unsafe { guarded(doubles as *const () as usize, 1) }, Ok(3));
    }

    fn image_of(code: &[u8]) -> Image<'_> {
        Image {
            segments: vec![Segment {
                rva: 0x1000,
                bytes: code,
            }],
        }
    }

    #[test]
    fn reads_the_lock_a_call_is_handed() {
        let call = |at: u32| -> [u8; 5] {
            let mut b = [0xE8, 0, 0, 0, 0];
            b[1..].copy_from_slice(&(0x2000i32 - (0x1000 + at as i32 + 5)).to_le_bytes());
            b
        };
        let lea = |rex: u8, modrm: u8| [rex, 0x8D, modrm, 0x10, 0, 0, 0];
        type Case<'a> = (&'a [u8], &'a [u8], u32, Option<(u32, u32)>);
        let cases: [Case; 6] = [
            (&lea(0x48, 0x0D), &[], 7, Some((0x1017, 0x2000))),
            (
                &lea(0x48, 0x3D),
                &[0x48, 0x89, 0xF9],
                10,
                Some((0x1017, 0x2000)),
            ),
            (
                &lea(0x4C, 0x05),
                &[0x4C, 0x89, 0xC1],
                10,
                Some((0x1017, 0x2000)),
            ),
            (
                &lea(0x48, 0x05),
                &[0x48, 0x8B, 0xC8],
                10,
                Some((0x1017, 0x2000)),
            ),
            (&lea(0x48, 0x3D), &[0x48, 0x89, 0xFA], 10, None),
            (&lea(0x48, 0x0C), &[], 7, None),
        ];
        for (i, (lea, mov, at, want)) in cases.into_iter().enumerate() {
            let mut code = [lea, mov, &call(at)[..]].concat();
            code.resize(16, 0xCC);
            assert_eq!(lock_passed(&image_of(&code), 0x1000), want, "case {i}");
        }
    }

    #[repr(C)]
    struct FakeLock {
        word: u64,
        spare: u64,
        depth: u32,
    }

    unsafe extern "C" fn fake_release(lock: *mut FakeLock) {
        let lock = unsafe { &mut *lock };
        lock.depth = lock.depth.wrapping_sub(1);
        if lock.depth == 0 {
            lock.word = 0xFFFF_FFFF_0000_0000 | u64::from((lock.word as u32).wrapping_sub(1));
        }
    }

    #[test]
    fn gives_back_only_what_the_fault_kept() {
        let me = 0x42u32;
        let mut fake = Box::new(FakeLock {
            word: u64::from(me) << 32 | 1,
            spare: 0,
            depth: 3,
        });
        let site = NativeLock {
            lock: &mut *fake as *mut FakeLock as usize,
            release: fake_release as *const () as usize,
            depth: 0x10,
            tls_site: 0,
            owner: 0,
            engine: Vec::new(),
        };
        assert_eq!(
            site.give_back(
                me,
                Held {
                    owner: me,
                    depth: 1
                }
            ),
            2
        );
        assert_eq!(site.held().depth, 1);
        assert_eq!(site.give_back(NO_THREAD_ID, Held { owner: 7, depth: 0 }), 0);
        assert_eq!(site.give_back(me, Held { owner: 7, depth: 0 }), 1);
        assert_eq!(site.held().owner, NO_THREAD_ID);
        assert_eq!(site.give_back(me, Held { owner: 7, depth: 0 }), 0);
        assert_eq!(fake.spare, 0);
    }

    #[test]
    fn gives_back_the_engine_locks_taken_since_the_tick_began() {
        let me = 0x42u32;
        let mut locks = [
            FakeLock {
                word: u64::from(me) << 32 | 1,
                spare: 0,
                depth: 2,
            },
            FakeLock {
                word: u64::from(me) << 32 | 1,
                spare: 0,
                depth: 1,
            },
            FakeLock {
                word: 7u64 << 32 | 1,
                spare: 0,
                depth: 1,
            },
            FakeLock {
                word: 0xFFFF_FFFF_0000_0000,
                spare: 0,
                depth: 0,
            },
        ];
        let addresses: Vec<usize> = locks
            .iter_mut()
            .map(|l| l as *mut FakeLock as usize)
            .collect();
        let site = NativeLock {
            lock: 0,
            release: fake_release as *const () as usize,
            depth: 0x10,
            tls_site: 0,
            owner: 0,
            engine: addresses.clone(),
        };
        assert_eq!(site.owned(me), vec![(addresses[0], 2), (addresses[1], 1)]);
        assert_eq!(site.give_back_engine(me, &[(addresses[0], 1)]), 2);
        assert_eq!(site.owned(me), vec![(addresses[0], 1)]);
        assert_eq!(locks[1].word >> 32, 0xFFFF_FFFF);
        assert_eq!((locks[2].word >> 32, locks[2].depth), (7, 1));
        assert_eq!(site.give_back_engine(me, &[(addresses[0], 1)]), 0);
        assert_eq!(site.owned(NO_THREAD_ID), vec![]);
    }

    struct Code {
        page: usize,
        table: Box<[IMAGE_RUNTIME_FUNCTION_ENTRY; 2]>,
    }

    impl Drop for Code {
        fn drop(&mut self) {
            unsafe {
                RtlDeleteFunctionTable(self.table.as_ptr());
                let _ = VirtualFree(self.page as *mut c_void, 0, MEM_RELEASE);
            }
        }
    }

    /// Two functions that store 42 in `cell` after an `int3`: in the flow at +0, before padding at +0x40.
    fn asserting(cell: &mut u64) -> Code {
        let page = unsafe {
            VirtualAlloc(
                None,
                0x1000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as usize;
        assert_ne!(page, 0);
        let mut store = vec![0x48, 0xB8];
        store.extend_from_slice(&(cell as *mut u64 as u64).to_le_bytes());
        store.extend_from_slice(&[0x90; 6]);
        let flow = [&store[..], &[0xCC, 0x48, 0xC7, 0x00, 0x2A, 0, 0, 0, 0xC3]].concat();
        let padding = [
            &store[..],
            &[0xCC, 0xCC, 0x48, 0xC7, 0x00, 0x2A, 0, 0, 0, 0xC3],
        ]
        .concat();
        let unwind_info = [1u8, 0, 0, 0];
        unsafe {
            for (at, bytes) in [
                (0, &flow[..]),
                (0x40, &padding[..]),
                (0x80, &unwind_info[..]),
            ] {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (page + at) as *mut u8, bytes.len());
            }
        }
        let entry = |begin: u32| IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: begin,
            EndAddress: begin + 0x20,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                UnwindInfoAddress: 0x80,
            },
        };
        let table = Box::new([entry(0), entry(0x40)]);
        assert!(unsafe { RtlAddFunctionTable(&table[..], page as u64) });
        Code { page, table }
    }

    #[test]
    fn goes_on_past_an_assertion_into_the_recovery() {
        let _one = ONE_CALL_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut cell = 0u64;
        let code = asserting(&mut cell);
        let mut ret = [7u64; 2];
        let error = unsafe { invoke(code.page, &[], &mut ret) }.unwrap_err();
        assert!(error.contains("assertion of the game"), "{error}");
        assert_eq!((std::hint::black_box(cell), ret), (42, [0, 0]));
        cell = 0;
        let error = unsafe { invoke(code.page + 0x40, &[], &mut ret) }.unwrap_err();
        assert!(error.contains("0x80000003"), "{error}");
        assert_eq!(std::hint::black_box(cell), 0);
    }
}
