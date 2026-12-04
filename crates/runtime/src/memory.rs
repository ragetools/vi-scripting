//! Reading this process's memory without faulting: the pages are checked first, then the system copies them and
//! fails, rather than faults, on what it cannot read. No lock of the game is taken.

use std::ffi::c_void;

use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};
use windows::Win32::System::Threading::GetCurrentProcess;

/// The most one read copies.
pub const MAX_READ: usize = 1 << 20;

/// How many bytes from `address` lie in readable pages, up to `len`.
pub fn readable_len(address: u64, len: usize) -> usize {
    let end = address.saturating_add(len.min(MAX_READ) as u64);
    let mut at = address;
    while at < end {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        let got = unsafe {
            VirtualQuery(
                Some(at as *const c_void),
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        let readable = got != 0
            && info.State == MEM_COMMIT
            && info.Protect.0 != 0
            && info.Protect.0 & (PAGE_NOACCESS.0 | PAGE_GUARD.0) == 0;
        let region_end = (info.BaseAddress as u64).saturating_add(info.RegionSize as u64);
        if !readable || region_end <= at {
            break;
        }
        at = region_end.min(end);
    }
    (at - address) as usize
}

/// Fills `out` from `address`, or false when any of it is not readable.
pub fn read_into(address: u64, out: &mut [u8]) -> bool {
    if address == 0 || out.is_empty() || out.len() > MAX_READ {
        return false;
    }
    if readable_len(address, out.len()) < out.len() {
        return false;
    }
    let mut got = 0usize;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            out.as_mut_ptr().cast(),
            out.len(),
            Some(&mut got),
        )
    };
    ok.is_ok() && got == out.len()
}

pub fn read_array<const N: usize>(address: u64) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    read_into(address, &mut out).then_some(out)
}

pub fn read_bytes(address: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    read_into(address, &mut out).then_some(out)
}

/// An array of the game's scripts (`T[]`), as the game lays it out: its count at +0x8, its capacity at +0xC, the
/// size of an element at +0x10, a flag at +0x14 whose bit 0 makes the elements 8-byte references, and the elements
/// from +0x28.
#[derive(Debug, PartialEq, Eq)]
pub struct ScriptArray {
    pub count: usize,
    pub first: u64,
    pub size: usize,
}

pub fn script_array(address: u64) -> Option<ScriptArray> {
    let header = read_array::<0x18>(address)?;
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap()) as usize;
    let count = word(0x8);
    let size = if header[0x14] & 1 != 0 { 8 } else { word(0x10) };
    let bytes = count.checked_mul(size).filter(|&n| n <= MAX_READ)?;
    let first = address.checked_add(0x28)?;
    let fits = count <= word(0xC) && size != 0 && readable_len(first, bytes) == bytes;
    fits.then_some(ScriptArray { count, first, size })
}

/// The bytes at `address` up to the first NUL, at most `max`, stopping where memory stops being readable.
pub fn read_c_string(address: u64, max: usize) -> Option<Vec<u8>> {
    let len = readable_len(address, max);
    let mut text = read_bytes(address, len)?;
    if let Some(end) = text.iter().position(|&b| b == 0) {
        text.truncate(end);
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Memory::{
        MEM_RELEASE, MEM_RESERVE, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        VirtualProtect,
    };

    const PAGE: usize = 0x1000;

    /// Two pages: the first readable and ending with "abc" and no NUL, the second not readable.
    fn edge() -> usize {
        let base = unsafe { VirtualAlloc(None, 2 * PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0);
        unsafe {
            std::ptr::copy_nonoverlapping(b"abc".as_ptr(), (base + PAGE - 3) as *mut u8, 3);
            *(base as *mut u64) = 0x1122_3344_5566_7788;
            let mut old = PAGE_PROTECTION_FLAGS(0);
            VirtualProtect(
                (base + PAGE) as *const c_void,
                PAGE,
                PAGE_NOACCESS,
                &mut old,
            )
            .unwrap();
        }
        base
    }

    #[test]
    fn reads_what_is_readable_and_nothing_else() {
        let base = edge() as u64;
        let end = base + PAGE as u64;
        assert_eq!(
            read_array::<8>(base),
            Some(0x1122_3344_5566_7788u64.to_le_bytes())
        );
        assert_eq!(readable_len(end - 3, 16), 3);
        assert_eq!(read_array::<4>(end - 3), None);
        assert_eq!(read_array::<4>(end), None);
        assert_eq!(read_array::<4>(0), None);
        assert_eq!(read_array::<4>(8), None);
        assert_eq!(read_array::<4>(u64::MAX - 1), None);
        assert_eq!(read_c_string(end - 3, 64).as_deref(), Some(&b"abc"[..]));
        assert_eq!(read_c_string(base + 7, 64).as_deref(), Some(&[0x11][..]));
        assert_eq!(read_c_string(end, 64), None);
        assert_eq!(read_bytes(base, MAX_READ + 1), None);
        unsafe {
            let header = base as *mut u32;
            header.add(2).write(2);
            header.add(3).write(0x20);
            header.add(4).write(16);
        }
        let found = ScriptArray {
            count: 2,
            first: base + 0x28,
            size: 16,
        };
        assert_eq!(script_array(base), Some(found));
        unsafe { (base as *mut u8).add(0x14).write(1) };
        assert_eq!(script_array(base).map(|a| a.size), Some(8));
        unsafe { (base as *mut u32).add(2).write(0x21) };
        assert_eq!(script_array(base), None);
        assert_eq!(script_array(end - 0x10), None);
        unsafe {
            let _ = VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
