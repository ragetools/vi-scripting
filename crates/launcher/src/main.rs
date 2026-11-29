use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::HSTRING;

const DLL: &str = "vi_scripting_runtime.dll";
const GAME: &str = "victory.exe";
const LOAD_DLLS: &str = "VICTORY_LOAD_DLLS";

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("vi-scripting: {e}");
            unsafe {
                MessageBoxW(
                    None,
                    &HSTRING::from(e.as_str()),
                    &HSTRING::from("VI Scripting"),
                    MB_OK | MB_ICONERROR,
                );
            }
            std::process::exit(1);
        }
    }
}

fn run() -> Result<i32, String> {
    let exe = std::env::current_exe().map_err(|e| format!("own path: {e}"))?;
    let dir = exe
        .parent()
        .ok_or("the launcher has no folder")?
        .to_path_buf();
    let dll = runtime_dll(&dir).ok_or_else(|| {
        format!(
            "{DLL} is missing: keep the vi-scripting folder next to {}.",
            exe.display()
        )
    })?;
    let game = dir.join(GAME);
    if !game.is_file() {
        return Err(format!(
            "No {GAME} in {}: put vi-scripting.exe and the vi-scripting folder next to {GAME}.",
            dir.display()
        ));
    }
    let dlls = load_list(&dll, std::env::var_os(LOAD_DLLS));
    println!(
        "vi-scripting: starting {} with {}",
        game.display(),
        dll.display()
    );
    let status = Command::new(&game)
        .args(std::env::args_os().skip(1))
        .current_dir(&dir)
        .env(LOAD_DLLS, &dlls)
        .status()
        .map_err(|e| format!("starting {}: {e}", game.display()))?;
    Ok(status.code().unwrap_or(1))
}

fn runtime_dll(dir: &Path) -> Option<PathBuf> {
    [dir.join("vi-scripting").join(DLL), dir.join(DLL)]
        .into_iter()
        .find(|p| p.is_file())
}

/// The runtime first, then what the environment already loads, other copies of the runtime left out.
fn load_list(dll: &Path, existing: Option<OsString>) -> OsString {
    let mut list = dll.as_os_str().to_owned();
    let Some(existing) = existing else {
        return list;
    };
    for entry in existing
        .to_string_lossy()
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        let ours = Path::new(entry)
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(DLL));
        if !ours {
            list.push(";");
            list.push(entry);
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_comes_first_and_only_once() {
        let dll = Path::new(r"C:\game\vi-scripting\vi_scripting_runtime.dll");
        assert_eq!(load_list(dll, None), OsString::from(dll));
        let existing =
            OsString::from(r" C:\other\VI_SCRIPTING_RUNTIME.DLL ; C:\game\shvi\shvi_core.dll;;");
        assert_eq!(
            load_list(dll, Some(existing)),
            OsString::from(
                r"C:\game\vi-scripting\vi_scripting_runtime.dll;C:\game\shvi\shvi_core.dll"
            )
        );
    }
}
