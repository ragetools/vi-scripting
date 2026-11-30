use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::core::PCWSTR;

pub struct Paths {
    pub root: PathBuf,
    pub resources: PathBuf,
    pub logs: PathBuf,
    pub autoexec: PathBuf,
}

static PATHS: OnceLock<Paths> = OnceLock::new();

const DEFAULTS: [(&str, &str); 11] = [
    ("autoexec.cfg", include_str!("../assets/autoexec.cfg")),
    (
        "resources/[examples]/hello/manifest.lua",
        include_str!("../assets/resources/[examples]/hello/manifest.lua"),
    ),
    (
        "resources/[examples]/hello/main.lua",
        include_str!("../assets/resources/[examples]/hello/main.lua"),
    ),
    (
        "resources/[examples]/timeofday/manifest.lua",
        include_str!("../assets/resources/[examples]/timeofday/manifest.lua"),
    ),
    (
        "resources/[examples]/timeofday/main.lua",
        include_str!("../assets/resources/[examples]/timeofday/main.lua"),
    ),
    (
        "resources/[examples]/noclip/manifest.lua",
        include_str!("../assets/resources/[examples]/noclip/manifest.lua"),
    ),
    (
        "resources/[examples]/noclip/main.lua",
        include_str!("../assets/resources/[examples]/noclip/main.lua"),
    ),
    (
        "resources/[examples]/imgui/manifest.lua",
        include_str!("../assets/resources/[examples]/imgui/manifest.lua"),
    ),
    (
        "resources/[examples]/imgui/main.lua",
        include_str!("../assets/resources/[examples]/imgui/main.lua"),
    ),
    (
        "resources/[examples]/esp/manifest.lua",
        include_str!("../assets/resources/[examples]/esp/manifest.lua"),
    ),
    (
        "resources/[examples]/esp/main.lua",
        include_str!("../assets/resources/[examples]/esp/main.lua"),
    ),
];

const SCRIPTING_TYPES: &str = include_str!("../assets/types/scripting.lua");
const IMGUI_TYPES: &str = include_str!("../assets/types/imgui.lua");

pub fn init(root: PathBuf) -> &'static Paths {
    PATHS.get_or_init(|| Paths {
        resources: root.join("resources"),
        logs: root.join("logs"),
        autoexec: root.join("autoexec.cfg"),
        root,
    })
}

pub fn get() -> Option<&'static Paths> {
    PATHS.get()
}

/// The folder the runtime DLL sits in.
pub fn module_dir() -> PathBuf {
    let mut module = HMODULE::default();
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(module_dir as *const u16),
            &mut module,
        )
    };
    if found.is_err() {
        return PathBuf::from(".");
    }
    let mut buf = vec![0u16; 32768];
    let n = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// The first start's files: the autoexec file, and the example resources while there is no resources folder.
pub fn write_defaults(paths: &Paths) -> Vec<String> {
    let fresh = !paths.resources.exists();
    let mut written = Vec::new();
    for (relative, content) in DEFAULTS {
        let path = paths.root.join(relative);
        let wanted = if relative.starts_with("resources/") {
            fresh
        } else {
            !path.exists()
        };
        if !wanted {
            continue;
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(&path, content).is_ok() {
            written.push(relative.to_owned());
        }
    }
    let _ = std::fs::create_dir_all(&paths.resources);
    written
}

/// The editor annotations of the API and of this runtime's native table, rewritten when they changed.
pub fn write_types(paths: &Paths) -> Vec<String> {
    let imgui = format!("{IMGUI_TYPES}{}", crate::scripting::imgui_annotations());
    let natives = crate::natives::luals::annotations(crate::natives::db());
    let files = [
        ("types/scripting.lua", SCRIPTING_TYPES),
        ("types/imgui.lua", imgui.as_str()),
        ("types/natives.lua", natives.as_str()),
    ];
    let mut written = Vec::new();
    for (relative, content) in files {
        let path = paths.root.join(relative);
        if std::fs::read(&path).is_ok_and(|old| old == content.as_bytes()) {
            continue;
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(&path, content).is_ok() {
            written.push(relative.to_owned());
        }
    }
    written
}
