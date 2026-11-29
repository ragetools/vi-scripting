//! SET_ENTITY_COORDS on a ped first waits for the ped's update jobs of the current phase, holding the native
//! lock. The runtime ticks after the game's scripts, sometimes inside a job those ped jobs depend on: the
//! wait never ends and the game freezes. Reading the same job state first tells whether the call would wait
//! (build 1794606036).

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::GetCurrentProcess;

use super::natives::guarded;

const BUILD: u32 = 1_794_606_036;
/// `object*(const ref16*)`: the engine object behind an entity, or null.
const ENTITY_RESOLVE: usize = 0x4372D0;
/// push r15/r14/r12/rsi/rdi/rbx; sub rsp, 38h; cmp qword [rcx], 0
const ENTITY_RESOLVE_HEAD: [u8; 17] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x83, 0x39,
    0x00,
];
const PHASE: u64 = 0x9E4_0E88;
const ARCHETYPES: u64 = 0xABB_F3B0;
const ARCHETYPE_SIZE: u64 = 0x238;
const COLUMN_SWITCH: u64 = 0x997_4AB0;
const KIND: u64 = 0x30;
const KIND_PED: u8 = 3;
const ECS_ID: u64 = 0x9C;
const JOB_GROUP: u64 = 0x30;
const JOBS: u64 = 0xA0;
const PHASE_SLOTS: u64 = 0x19;
const NO_JOB: u8 = 0x1E;
/// The slots the wait covers when SET_ENTITY_COORDS calls it.
const WAITED_SLOTS: [u64; 4] = [0, 2, 3, 4];
/// The job's state byte: 0 once done.
const JOB_STATE: u64 = 0xFE;

static BASE: AtomicUsize = AtomicUsize::new(0);
static RESOLVE: AtomicUsize = AtomicUsize::new(0);

pub fn init(base: usize, size: usize, build: u32) -> Result<(), String> {
    BASE.store(base, Ordering::Release);
    if build != BUILD {
        return Err(format!("no job check for game build {build}"));
    }
    if ENTITY_RESOLVE + ENTITY_RESOLVE_HEAD.len() > size
        || read::<[u8; 17]>((base + ENTITY_RESOLVE) as u64) != Some(ENTITY_RESOLVE_HEAD)
    {
        return Err(format!(
            "game+{ENTITY_RESOLVE:#x} is not the entity resolver of build {BUILD}"
        ));
    }
    RESOLVE.store(base + ENTITY_RESOLVE, Ordering::Release);
    Ok(())
}

fn read<T: Copy + Default>(address: u64) -> Option<T> {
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

/// The component of an entity id in the engine's archetype tables (game+0x4D9FA60).
fn component(base: u64, id: u32) -> Option<u64> {
    let record = base + ARCHETYPES + u64::from((id >> 17) & 0x1F) * ARCHETYPE_SIZE;
    let stride = read::<u32>(record + 0x14).filter(|&s| s != 0)?;
    let columns_at = if read::<u8>(base + COLUMN_SWITCH)? != 0 {
        record
    } else {
        record + 0x1_FFFF
    };
    let column = read::<u8>(columns_at + 0x38).filter(|&c| c != 0xFF)?;
    let cell = stride
        .wrapping_mul(id & 0x1_FFFF)
        .wrapping_add(u32::from(column));
    let row =
        read::<u16>(read::<u64>(record + 0x20)? + u64::from(cell) * 2).filter(|&r| r != 0xFFFF)?;
    let columns = read::<u64>(record + 0x30)? + u64::from(column) * 16;
    Some(
        u64::from(row)
            .wrapping_mul(read::<u64>(columns + 8)?)
            .wrapping_add(read::<u64>(columns)?),
    )
}

/// Whether the ped object's update jobs are still running: SET_ENTITY_COORDS would wait for them.
fn ped_busy(base: u64, ped: u64) -> Result<bool, String> {
    let id = read::<u32>(ped + ECS_ID).ok_or("the ped's entity id is unreadable")?;
    let group = component(base, id)
        .and_then(|c| read::<u64>(c + JOB_GROUP))
        .filter(|&g| g != 0)
        .ok_or_else(|| format!("no job group for entity {id:#x}"))?;
    let phase = u64::from(read::<u8>(base + PHASE).ok_or("the update phase is unreadable")?);
    for k in WAITED_SLOTS {
        let slot = read::<u8>(group + 6 * phase + PHASE_SLOTS + k)
            .ok_or("the ped's job slots are unreadable")?;
        if slot == NO_JOB {
            continue;
        }
        let job = read::<u64>(group + JOBS + u64::from(slot) * 8).unwrap_or(0);
        if job != 0 && read::<u8>(job + JOB_STATE).is_none_or(|s| s != 0) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Before SET_ENTITY_COORDS: an error when the entity is a ped whose jobs would make it wait, or whose job
/// state cannot be read. Only on the game's script thread.
pub fn coords_guard(lo: u64, hi: u64) -> Result<(), String> {
    let resolve = RESOLVE.load(Ordering::Acquire);
    if resolve == 0 {
        return Err("the ped job check is not available in this game build".into());
    }
    let reference = [lo, hi];
    let object = unsafe { guarded(resolve, reference.as_ptr() as usize) }
        .map_err(|code| format!("resolving the entity faulted ({code:#010X})"))?
        as u64;
    if object == 0 || read::<u8>(object + KIND) != Some(KIND_PED) {
        return Ok(());
    }
    let base = BASE.load(Ordering::Acquire) as u64;
    match ped_busy(base, object) {
        Ok(false) => Ok(()),
        Ok(true) => Err(
            "the ped's update jobs are running: it would wait for them and could freeze the game, \
             try again at the next tick"
                .into(),
        ),
        Err(e) => Err(format!("the ped's jobs cannot be checked ({e})")),
    }
}
