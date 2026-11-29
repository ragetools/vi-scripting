//! A resource is a folder of scripts. Its `manifest.lua` (optional) lists them in the usual directive style:
//! `description '...'`, `version '...'`, `scripts { 'main.lua', 'client/*.lua' }`, `dependency 'other'`.
//! Without one, every `.lua` file at the folder's root runs, in name order. Folders named `[like this]` only
//! group resources.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, LuaOptions, StdLib, Table, Value as LuaValue, VmState};

pub const FILE: &str = "manifest.lua";
const PARSE_LIMIT: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub description: String,
    pub version: String,
    pub author: String,
    pub scripts: Vec<PathBuf>,
    pub dependencies: Vec<String>,
    pub notes: Vec<String>,
}

type Records = Arc<Mutex<Vec<(String, Vec<String>)>>>;

fn directives(source: &str, chunk: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let lua = Lua::new_with(
        StdLib::STRING | StdLib::TABLE | StdLib::MATH,
        LuaOptions::new(),
    )
    .map_err(|e| e.to_string())?;
    let records: Records = Arc::new(Mutex::new(Vec::new()));
    let env = lua.create_table().map_err(|e| e.to_string())?;
    let meta = lua.create_table().map_err(|e| e.to_string())?;
    let sink = records.clone();
    let index = lua
        .create_function(move |lua, (_, key): (Table, String)| {
            let sink = sink.clone();
            lua.create_function(move |_, value: LuaValue| {
                let values = match value {
                    LuaValue::Nil => Vec::new(),
                    LuaValue::String(s) => vec![s.to_string_lossy()],
                    LuaValue::Table(t) => t
                        .sequence_values::<String>()
                        .collect::<mlua::Result<Vec<_>>>()?,
                    other => {
                        return Err(mlua::Error::runtime(format!(
                            "{key} takes a string or a list of strings, not a {}",
                            other.type_name()
                        )));
                    }
                };
                sink.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push((key.clone(), values));
                Ok(())
            })
        })
        .map_err(|e| e.to_string())?;
    meta.set("__index", index).map_err(|e| e.to_string())?;
    env.set_metatable(Some(meta));
    let started = Instant::now();
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(10_000),
        move |_, _| {
            if started.elapsed() > PARSE_LIMIT {
                Err(mlua::Error::runtime("the manifest runs for too long"))
            } else {
                Ok(VmState::Continue)
            }
        },
    );
    lua.load(source)
        .set_name(format!("@{chunk}"))
        .set_environment(env)
        .exec()
        .map_err(|e| e.to_string())?;
    let found = records.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(found)
}

fn wildcard(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (
        pattern.to_ascii_lowercase().chars().collect(),
        name.to_ascii_lowercase().chars().collect(),
    );
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn inside(pattern: &str) -> Result<&Path, String> {
    let path = Path::new(pattern);
    let escapes = path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    if escapes || pattern.trim().is_empty() {
        return Err(format!(
            "{pattern}: scripts must stay inside the resource folder"
        ));
    }
    Ok(path)
}

fn expand(
    dir: &Path,
    patterns: &[String],
    notes: &mut Vec<String>,
) -> Result<Vec<PathBuf>, String> {
    let mut scripts: Vec<PathBuf> = Vec::new();
    for pattern in patterns {
        let path = inside(pattern)?;
        let Some(file) = path.file_name().map(|f| f.to_string_lossy().into_owned()) else {
            return Err(format!("{pattern}: not a file"));
        };
        if !file.contains(['*', '?']) {
            let full = dir.join(path);
            if !full.is_file() {
                return Err(format!("{pattern} is listed but does not exist"));
            }
            scripts.push(full);
            continue;
        }
        let folder = dir.join(path.parent().unwrap_or(Path::new("")));
        let mut matched: Vec<PathBuf> = std::fs::read_dir(&folder)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .filter(|p| {
                        p.file_name().is_some_and(|n| {
                            let n = n.to_string_lossy();
                            wildcard(&file, &n) && !n.eq_ignore_ascii_case(FILE)
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        matched.sort();
        if matched.is_empty() {
            notes.push(format!("{pattern} matches no file"));
        }
        scripts.extend(matched);
    }
    let mut seen = std::collections::HashSet::new();
    scripts.retain(|p| seen.insert(p.clone()));
    Ok(scripts)
}

pub fn read(dir: &Path) -> Result<Manifest, String> {
    let file = dir.join(FILE);
    let mut manifest = Manifest::default();
    let mut patterns = Vec::new();
    if file.is_file() {
        let source = std::fs::read_to_string(&file).map_err(|e| format!("{FILE}: {e}"))?;
        let source = source.strip_prefix('\u{feff}').unwrap_or(&source);
        let chunk = format!(
            "{}/{FILE}",
            dir.file_name().unwrap_or_default().to_string_lossy()
        );
        for (key, values) in directives(source, &chunk)? {
            match key.as_str() {
                "script" | "scripts" | "client_script" | "client_scripts" | "shared_script"
                | "shared_scripts" => patterns.extend(values),
                "server_script" | "server_scripts" => manifest.notes.push(format!(
                    "{key} skipped: there is no server in single player"
                )),
                "dependency" | "dependencies" => manifest.dependencies.extend(values),
                "description" => manifest.description = values.join(" "),
                "version" => manifest.version = values.join(" "),
                "author" => manifest.author = values.join(" "),
                _ => {}
            }
        }
        if patterns.is_empty() {
            manifest.notes.push(format!("{FILE} lists no scripts"));
        }
    } else {
        patterns.push("*.lua".to_owned());
    }
    let mut notes = std::mem::take(&mut manifest.notes);
    manifest.scripts = expand(dir, &patterns, &mut notes)?;
    manifest.notes = notes;
    Ok(manifest)
}

fn holds_scripts(dir: &Path) -> bool {
    dir.join(FILE).is_file()
        || std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.path()
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("lua"))
            })
        })
}

fn visit(dir: &Path, found: &mut BTreeMap<String, PathBuf>, notes: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    folders.sort();
    for folder in folders {
        let name = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('[') && name.ends_with(']') {
            visit(&folder, found, notes);
        } else if holds_scripts(&folder) {
            if let Some(first) = found.get(&name) {
                notes.push(format!(
                    "two resources are named {name}: {} is used, {} is not",
                    first.display(),
                    folder.display()
                ));
            } else {
                found.insert(name, folder);
            }
        }
    }
}

/// The resources under `dir`, by name.
pub fn discover(dir: &Path) -> (BTreeMap<String, PathBuf>, Vec<String>) {
    let mut found = BTreeMap::new();
    let mut notes = Vec::new();
    visit(dir, &mut found, &mut notes);
    (found, notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scripting::tests::Folder;

    #[test]
    fn directives_list_scripts_dependencies_and_metadata() {
        let folder = Folder::new("manifest");
        folder.write(
            "res/manifest.lua",
            "fx_version 'cerulean'\ndescription 'Demo'\nversion '2.1'\ndependency 'base'\n\
             scripts { 'b.lua', 'lib/*.lua' }\nserver_script 'server.lua'\n",
        );
        folder.write("res/b.lua", "");
        folder.write("res/lib/one.lua", "");
        folder.write("res/lib/two.lua", "");
        folder.write("res/lib/notes.txt", "");
        let m = read(&folder.path("res")).unwrap();
        assert_eq!(
            (m.description.as_str(), m.version.as_str()),
            ("Demo", "2.1")
        );
        assert_eq!(m.dependencies, ["base"]);
        let names: Vec<String> = m
            .scripts
            .iter()
            .map(|p| {
                p.strip_prefix(folder.path("res"))
                    .unwrap()
                    .display()
                    .to_string()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(names, ["b.lua", "lib/one.lua", "lib/two.lua"]);
        assert!(
            m.notes.iter().any(|n| n.contains("server_script")),
            "{:?}",
            m.notes
        );
    }

    #[test]
    fn a_folder_without_manifest_runs_its_lua_files_in_order() {
        let folder = Folder::new("no-manifest");
        folder.write("res/z.lua", "");
        folder.write("res/a.lua", "");
        let m = read(&folder.path("res")).unwrap();
        let names: Vec<_> = m
            .scripts
            .iter()
            .map(|p| p.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["a.lua", "z.lua"]);
    }

    #[test]
    fn scripts_outside_the_folder_and_missing_files_are_refused() {
        let folder = Folder::new("escape");
        folder.write("res/manifest.lua", "scripts { '../evil.lua' }");
        assert!(
            read(&folder.path("res"))
                .unwrap_err()
                .contains("inside the resource")
        );
        folder.write("res/manifest.lua", "script 'missing.lua'");
        assert!(
            read(&folder.path("res"))
                .unwrap_err()
                .contains("does not exist")
        );
        folder.write("res/manifest.lua", "while true do end");
        assert!(read(&folder.path("res")).unwrap_err().contains("too long"));
    }

    #[test]
    fn discovery_walks_category_folders() {
        let folder = Folder::new("discover");
        folder.write("[group]/one/main.lua", "");
        folder.write("two/manifest.lua", "");
        folder.write("[group]/[nested]/three/x.lua", "");
        folder.write("empty/readme.txt", "");
        let (found, notes) = discover(&folder.path(""));
        assert_eq!(found.keys().collect::<Vec<_>>(), ["one", "three", "two"]);
        assert!(notes.is_empty());
    }

    #[test]
    fn wildcards_match_like_file_globs() {
        assert!(wildcard("*.lua", "Main.LUA"));
        assert!(wildcard("cl_*.lua", "cl_menu.lua"));
        assert!(!wildcard("cl_*.lua", "sv_menu.lua"));
        assert!(wildcard("a?c", "abc"));
    }
}
