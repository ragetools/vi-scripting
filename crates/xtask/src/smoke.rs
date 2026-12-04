use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
use windows::core::{HSTRING, s};

#[repr(C)]
struct TitleInfo {
    struct_size: u32,
    version: u32,
    image_base: *mut c_void,
    image_size: u64,
    exe_path: *const u16,
}

/// Each part's log line and what it says when the part works.
const EXPECTED: [(&str, &str); 7] = [
    ("[natives] ", " natives bound to the "),
    ("[jobs] ", "checked first"),
    ("[vm] ", "type handles for scripts"),
    ("[tick] ", "hooked"),
    ("[script] ", "natives run as a game script"),
    ("[present] ", "hooked"),
    ("[input] ", "waiting for the game window"),
];

fn largest_image(dir: &Path, best: &mut Option<(u64, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            largest_image(&path, best);
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !(name.starts_with("victory-image-") && name.ends_with(".dll")) {
            continue;
        }
        let Ok(size) = entry.metadata().map(|m| m.len()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(s, _)| size > *s) {
            *best = Some((size, path));
        }
    }
}

/// VIctory caches the converted game as its largest `victory-image-*.dll`; the small ones are its helpers.
fn cached_image() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("victory")
        .join("cache")
        .join("images");
    let mut best = None;
    largest_image(&dir, &mut best);
    best.map(|(_, path)| path)
}

fn u16_at(file: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(file.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(file: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(file.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Lays the file out as the loader would (headers and sections at their RVAs), without relocating it.
fn map(file: &[u8]) -> Result<(usize, usize), String> {
    let bad = || "not a PE32+ image".to_owned();
    let pe = u32_at(file, 0x3C).ok_or_else(bad)?;
    if file.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err(bad());
    }
    let count = u16_at(file, pe + 6).ok_or_else(bad)?;
    let optional = pe + 24;
    let table = optional + u16_at(file, pe + 20).ok_or_else(bad)?;
    let size = u32_at(file, optional + 56).ok_or_else(bad)?;
    let headers = u32_at(file, optional + 60).ok_or_else(bad)?.min(file.len());
    let base = unsafe { VirtualAlloc(None, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    if base.is_null() {
        return Err(format!("no memory for a {size:#x}-byte image"));
    }
    let image = unsafe { std::slice::from_raw_parts_mut(base as *mut u8, size) };
    image[..headers.min(size)].copy_from_slice(&file[..headers.min(size)]);
    for i in 0..count {
        let at = table + i * 40;
        let (va, raw_size, raw) = (
            u32_at(file, at + 12).ok_or_else(bad)?,
            u32_at(file, at + 16).ok_or_else(bad)?,
            u32_at(file, at + 20).ok_or_else(bad)?,
        );
        let n = raw_size
            .min(size.saturating_sub(va))
            .min(file.len().saturating_sub(raw));
        image[va..va + n].copy_from_slice(&file[raw..raw + n]);
    }
    Ok((base as usize, size))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let image = match args.first() {
        Some(path) => PathBuf::from(path),
        None => cached_image().ok_or(
            "no cached game image under %LOCALAPPDATA%\\victory\\cache\\images: pass a victory-image dll",
        )?,
    };
    crate::cargo(&["build", "--release", "-p", "vi-scripting-runtime"])?;
    let dir = crate::root().join("target").join("smoke");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dll = dir.join("vi_scripting_runtime.dll");
    crate::copy(
        &crate::root()
            .join("target")
            .join("release")
            .join("vi_scripting_runtime.dll"),
        &dll,
    )?;
    println!("smoke: mapping {}", image.display());
    let file = std::fs::read(&image).map_err(|e| format!("{}: {e}", image.display()))?;
    let (base, size) = map(&file)?;
    drop(file);
    let module = unsafe { LoadLibraryW(&HSTRING::from(dll.as_os_str())) }
        .map_err(|e| format!("loading {}: {e}", dll.display()))?;
    let entry = unsafe { GetProcAddress(module, s!("victory_on_title_mapped")) }
        .ok_or("the runtime does not export victory_on_title_mapped")?;
    let exe: Vec<u16> = dir
        .join("victory.exe")
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let info = TitleInfo {
        struct_size: size_of::<TitleInfo>() as u32,
        version: 1,
        image_base: base as *mut c_void,
        image_size: size as u64,
        exe_path: exe.as_ptr(),
    };
    let entry: unsafe extern "C" fn(*const TitleInfo) -> i32 =
        unsafe { std::mem::transmute(entry) };
    let rc = unsafe { entry(&info) };
    std::thread::sleep(Duration::from_millis(1500));
    let log_path = dir.join("logs").join("vi-scripting.log");
    let log =
        std::fs::read_to_string(&log_path).map_err(|e| format!("{}: {e}", log_path.display()))?;
    println!(
        "smoke: victory_on_title_mapped returned {rc}; {}:",
        log_path.display()
    );
    for line in log.lines() {
        println!("  {line}");
    }
    let failed: Vec<&str> = EXPECTED
        .iter()
        .filter(|(part, works)| !log.lines().any(|l| l.contains(part) && l.contains(works)))
        .map(|(part, _)| part.trim())
        .collect();
    if rc != 0 || !failed.is_empty() {
        return Err(format!(
            "smoke: failed (returned {rc}; not working: {})",
            failed.join(" ")
        ));
    }
    println!("smoke: ok");
    Ok(())
}
