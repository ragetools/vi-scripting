use std::ffi::c_void;

use iced_x86::{
    BlockEncoder, BlockEncoderOptions, Code, Decoder, DecoderOptions, FlowControl, Instruction,
    InstructionBlock, OpKind,
};
use windows::Win32::System::Diagnostics::Debug::{FlushInstructionCache, RtlLookupFunctionEntry};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    VirtualProtect, VirtualQuery,
};
use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
use windows::Win32::System::Threading::GetCurrentProcess;

const JMP_REL32_LEN: usize = 5;
const JMP_ABS_LEN: usize = 14;
const MAX_INSTRUCTION_LEN: usize = 15;
const PAGE: usize = 0x1000;
const NEAR_REACH: usize = 0x7FF0_0000;

pub struct Detour {
    pub target: usize,
    pub trampoline: usize,
}

/// The patch is live before this returns: a thread entering the detour early must wait for the trampoline.
///
/// # Safety
/// `target` is the start of a function no thread runs while it is patched; `detour` has its signature.
pub unsafe fn install(target: usize, detour: usize) -> Result<Detour, String> {
    unsafe { install_with(target, detour, false, function_extent(target)) }
}

unsafe fn install_with(
    target: usize,
    detour: usize,
    absolute: bool,
    extent: Option<(usize, usize)>,
) -> Result<Detour, String> {
    let near = if absolute {
        None
    } else {
        unsafe { alloc_near(target) }
    };
    let (page, patch_len) = match near {
        Some(page) => (page, JMP_REL32_LEN),
        None => (
            unsafe { alloc_page(None) }.ok_or("hook: no memory for a trampoline")?,
            JMP_ABS_LEN,
        ),
    };
    let patch = match unsafe { build(target, detour, page, patch_len, extent) } {
        Ok(patch) => patch,
        Err(e) => {
            let _ = unsafe { VirtualFree(page as *mut c_void, 0, MEM_RELEASE) };
            return Err(e);
        }
    };
    unsafe { write_code(target, &patch) }?;
    Ok(Detour {
        target,
        trampoline: page,
    })
}

unsafe fn build(
    target: usize,
    detour: usize,
    page: usize,
    patch_len: usize,
    extent: Option<(usize, usize)>,
) -> Result<Vec<u8>, String> {
    let code = unsafe { readable(target, patch_len + MAX_INSTRUCTION_LEN) };
    let mut block = steal(code, target as u64, patch_len)?;
    let stolen_len: usize = block.iter().map(Instruction::len).sum();
    if let Some((begin, end)) = extent
        && let Some(from) = branch_into(
            unsafe { readable(begin, end.saturating_sub(begin)) },
            begin as u64,
            target as u64,
            (target + stolen_len) as u64,
        )
    {
        return Err(format!(
            "hook: {from:#x} branches into the bytes the patch at {target:#x} overwrites"
        ));
    }
    let resume = (target + stolen_len) as u64;
    block.push(
        Instruction::with_branch(Code::Jmp_rel32_64, resume).map_err(|e| format!("hook: {e}"))?,
    );
    let mut image = BlockEncoder::encode(
        64,
        InstructionBlock::new(&block, page as u64),
        BlockEncoderOptions::NONE,
    )
    .map_err(|e| format!("hook: relocating the prologue of {target:#x}: {e}"))?
    .code_buffer;
    image.resize(image.len().next_multiple_of(16), 0xCC);
    let mut patch = Vec::with_capacity(stolen_len);
    if patch_len == JMP_REL32_LEN {
        let stub = page + image.len();
        let rel = i32::try_from(stub as i64 - (target + JMP_REL32_LEN) as i64)
            .map_err(|_| format!("hook: stub {stub:#x} out of reach of {target:#x}"))?;
        image.extend_from_slice(&jmp_abs(detour));
        patch.push(0xE9);
        patch.extend_from_slice(&rel.to_le_bytes());
    } else {
        patch.extend_from_slice(&jmp_abs(detour));
    }
    patch.resize(stolen_len, 0xCC);
    if image.len() > PAGE {
        return Err(format!("hook: trampoline for {target:#x} too large"));
    }
    unsafe {
        std::ptr::copy_nonoverlapping(image.as_ptr(), page as *mut u8, image.len());
        let mut old = PAGE_PROTECTION_FLAGS(0);
        VirtualProtect(page as *const c_void, PAGE, PAGE_EXECUTE_READ, &mut old)
            .map_err(|e| format!("hook: sealing the trampoline: {e}"))?;
        FlushInstructionCache(
            GetCurrentProcess(),
            Some(page as *const c_void),
            image.len(),
        )
        .map_err(|e| format!("hook: flushing the trampoline: {e}"))?;
    }
    Ok(patch)
}

fn steal(code: &[u8], ip: u64, need: usize) -> Result<Vec<Instruction>, String> {
    let mut decoder = Decoder::with_ip(64, code, ip, DecoderOptions::NONE);
    let mut stolen = Vec::new();
    let mut len = 0;
    while len < need {
        if !decoder.can_decode() {
            return Err(format!("hook: {ip:#x} runs past readable memory"));
        }
        let instr = decoder.decode();
        if instr.is_invalid() {
            return Err(format!("hook: invalid instruction at {:#x}", instr.ip()));
        }
        len += instr.len();
        let ends = matches!(
            instr.flow_control(),
            FlowControl::Return
                | FlowControl::UnconditionalBranch
                | FlowControl::IndirectBranch
                | FlowControl::Interrupt
                | FlowControl::Exception
        );
        if ends && len < need {
            return Err(format!(
                "hook: {ip:#x} ends at {:#x}, before the {need} bytes a patch takes",
                instr.ip()
            ));
        }
        stolen.push(instr);
    }
    Ok(stolen)
}

fn branch_into(code: &[u8], ip: u64, start: u64, end: u64) -> Option<u64> {
    let mut decoder = Decoder::with_ip(64, code, ip, DecoderOptions::NONE);
    let mut instr = Instruction::default();
    while decoder.can_decode() {
        decoder.decode_out(&mut instr);
        if (start..end).contains(&instr.ip()) {
            continue;
        }
        if matches!(
            instr.op0_kind(),
            OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
        ) {
            let to = instr.near_branch_target();
            if to > start && to < end {
                return Some(instr.ip());
            }
        }
    }
    None
}

fn jmp_abs(to: usize) -> [u8; JMP_ABS_LEN] {
    let mut jmp = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    jmp[6..].copy_from_slice(&(to as u64).to_le_bytes());
    jmp
}

unsafe fn function_extent(at: usize) -> Option<(usize, usize)> {
    let mut image = 0u64;
    let entry = unsafe { RtlLookupFunctionEntry(at as u64, &mut image, None).as_ref() }?;
    let image = image as usize;
    Some((
        image + entry.BeginAddress as usize,
        image + entry.EndAddress as usize,
    ))
}

unsafe fn query(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    let n = unsafe { VirtualQuery(Some(at as *const c_void), &mut info, size_of_val(&info)) };
    (n != 0).then_some(info)
}

unsafe fn readable(at: usize, want: usize) -> &'static [u8] {
    let len = match unsafe { query(at) } {
        Some(r) if r.State == MEM_COMMIT => (r.BaseAddress as usize + r.RegionSize - at).min(want),
        _ => 0,
    };
    unsafe { std::slice::from_raw_parts(at as *const u8, len) }
}

unsafe fn alloc_page(at: Option<usize>) -> Option<usize> {
    let page = unsafe {
        VirtualAlloc(
            at.map(|a| a as *const c_void),
            PAGE,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    (!page.is_null()).then_some(page as usize)
}

unsafe fn alloc_near(target: usize) -> Option<usize> {
    let mut info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut info) };
    let granularity = info.dwAllocationGranularity as usize;
    let lowest = (info.lpMinimumApplicationAddress as usize).max(target.saturating_sub(NEAR_REACH));
    let highest =
        (info.lpMaximumApplicationAddress as usize).min(target.saturating_add(NEAR_REACH));
    let mut at = target - target % granularity;
    while at >= lowest {
        let Some(region) = (unsafe { query(at) }) else {
            break;
        };
        let below = if region.State == MEM_FREE {
            if let Some(page) = unsafe { alloc_page(Some(at)) } {
                return Some(page);
            }
            at
        } else {
            region.AllocationBase as usize
        };
        let Some(next) = (below - below % granularity).checked_sub(granularity) else {
            break;
        };
        at = next;
    }
    let mut at = target.next_multiple_of(granularity);
    while at + PAGE <= highest {
        let Some(region) = (unsafe { query(at) }) else {
            break;
        };
        if region.State == MEM_FREE {
            if let Some(page) = unsafe { alloc_page(Some(at)) } {
                return Some(page);
            }
            at += granularity;
        } else {
            at = (region.BaseAddress as usize + region.RegionSize).next_multiple_of(granularity);
        }
    }
    None
}

unsafe fn write_code(at: usize, bytes: &[u8]) -> Result<(), String> {
    let mut old = PAGE_PROTECTION_FLAGS(0);
    unsafe {
        VirtualProtect(
            at as *const c_void,
            bytes.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        )
        .map_err(|e| format!("hook: unprotecting {at:#x}: {e}"))?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        let mut ignored = PAGE_PROTECTION_FLAGS(0);
        let _ = VirtualProtect(at as *const c_void, bytes.len(), old, &mut ignored);
        FlushInstructionCache(GetCurrentProcess(), Some(at as *const c_void), bytes.len())
            .map_err(|e| format!("hook: flushing {at:#x}: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Fn2 = unsafe extern "C" fn(u64, u64) -> u64;

    fn exec(code: &[u8]) -> usize {
        let page =
            unsafe { VirtualAlloc(None, PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) }
                as usize;
        assert_ne!(page, 0);
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len()) };
        page
    }

    fn call(f: usize, a: u64, b: u64) -> u64 {
        let f: Fn2 = unsafe { std::mem::transmute(f) };
        unsafe { f(a, b) }
    }

    fn addr(f: Fn2) -> usize {
        f as usize
    }

    fn bytes(at: usize, len: usize) -> Vec<u8> {
        unsafe { std::slice::from_raw_parts(at as *const u8, len) }.to_vec()
    }

    static PLAIN: AtomicUsize = AtomicUsize::new(0);
    static RIP: AtomicUsize = AtomicUsize::new(0);
    static BRANCH: AtomicUsize = AtomicUsize::new(0);
    static FAR: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn plain_detour(a: u64, b: u64) -> u64 {
        call(PLAIN.load(Ordering::Acquire), a, b) * 10
    }
    unsafe extern "C" fn rip_detour(a: u64, b: u64) -> u64 {
        call(RIP.load(Ordering::Acquire), a, b) + 1
    }
    unsafe extern "C" fn branch_detour(a: u64, b: u64) -> u64 {
        call(BRANCH.load(Ordering::Acquire), a, b) + 100
    }
    unsafe extern "C" fn far_detour(a: u64, b: u64) -> u64 {
        call(FAR.load(Ordering::Acquire), a, b) * 10
    }

    const ADD: [u8; 7] = [0x48, 0x89, 0xC8, 0x48, 0x01, 0xD0, 0xC3];

    #[test]
    fn plain_prologue_runs_through_the_trampoline() {
        let f = exec(&ADD);
        let hook = unsafe { install(f, addr(plain_detour)) }.unwrap();
        PLAIN.store(hook.trampoline, Ordering::Release);
        assert_eq!(bytes(f, 1), [0xE9]);
        assert_eq!(bytes(f + 5, 2), [0xCC, 0xC3]);
        assert_eq!(call(hook.trampoline, 2, 3), 5);
        assert_eq!(call(f, 2, 3), 50);
    }

    #[test]
    fn rip_relative_load_is_relocated() {
        let mut code = vec![0x48, 0x8B, 0x05, 9, 0, 0, 0, 0x48, 0x01, 0xC8, 0xC3];
        code.resize(16, 0xCC);
        code.extend_from_slice(&1000u64.to_le_bytes());
        let f = exec(&code);
        let hook = unsafe { install(f, addr(rip_detour)) }.unwrap();
        RIP.store(hook.trampoline, Ordering::Release);
        assert_eq!(call(hook.trampoline, 5, 0), 1005);
        assert_eq!(call(f, 5, 0), 1006);
    }

    #[test]
    fn early_branch_is_relocated() {
        let f = exec(&[
            0x48, 0x85, 0xC9, 0x74, 0x05, 0x48, 0x8D, 0x41, 0x01, 0xC3, 0xB8, 0x2A, 0x00, 0x00,
            0x00, 0xC3,
        ]);
        let hook = unsafe { install(f, addr(branch_detour)) }.unwrap();
        BRANCH.store(hook.trampoline, Ordering::Release);
        assert_eq!(call(hook.trampoline, 0, 0), 42);
        assert_eq!(call(hook.trampoline, 7, 0), 8);
        assert_eq!(call(f, 0, 0), 142);
        assert_eq!(call(f, 7, 0), 108);
    }

    #[test]
    fn absolute_patch_takes_fourteen_bytes() {
        let f = exec(&[
            0x48, 0x89, 0xC8, 0x48, 0x01, 0xD0, 0x48, 0x01, 0xD0, 0x48, 0x01, 0xD0, 0x48, 0x29,
            0xD0, 0xC3,
        ]);
        let hook = unsafe { install_with(f, addr(far_detour), true, None) }.unwrap();
        FAR.store(hook.trampoline, Ordering::Release);
        assert_eq!(bytes(f, 6), [0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(bytes(f + 14, 2), [0xCC, 0xC3]);
        assert_eq!(call(hook.trampoline, 1, 2), 5);
        assert_eq!(call(f, 1, 2), 50);
    }

    #[test]
    fn refuses_functions_shorter_than_the_patch() {
        let code = [0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC];
        let ret = exec(&code);
        assert!(unsafe { install(ret, addr(plain_detour)) }.is_err());
        assert_eq!(bytes(ret, code.len()), code);
        let zero = exec(&[0x31, 0xC0, 0xC3, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC]);
        assert!(unsafe { install(zero, addr(plain_detour)) }.is_err());
    }

    #[test]
    fn refuses_a_branch_into_the_patched_bytes() {
        let code = [
            0x48, 0x31, 0xC0, 0x48, 0xFF, 0xC0, 0x48, 0x39, 0xC8, 0x72, 0xF8, 0xC3,
        ];
        let f = exec(&code);
        let refused = unsafe { install_with(f, addr(plain_detour), false, Some((f, f + 12))) };
        assert!(refused.err().unwrap().contains("branches into"));
        assert_eq!(bytes(f, code.len()), code);
        assert_eq!(branch_into(&code, 0, 0, 6), Some(9));
        assert_eq!(branch_into(&code, 0, 0, 3), None);
    }
}
