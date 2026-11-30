mod natives;
mod smoke;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "\
usage: cargo xtask <task>

  natives <natives.json | vi-natives clone>   replace crates/runtime/data/natives.json and check it
  dist                                        build the release runtime and launcher into dist/
  install <game folder>                       dist, then copy it next to victory.exe
  smoke [victory-image dll]                   load the release runtime against a cached game image";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("natives") => natives::run(&args[1..]),
        Some("dist") => dist().map(|_| ()),
        Some("install") => install(&args[1..]),
        Some("smoke") => smoke::run(&args[1..]),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels under the workspace")
        .to_path_buf()
}

pub fn cargo(args: &[&str]) -> Result<(), String> {
    cargo_with(args, &[])
}

fn cargo_with(args: &[&str], env: &[(&str, &str)]) -> Result<(), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .args(args)
        .envs(env.iter().copied())
        .current_dir(root())
        .status()
        .map_err(|e| format!("cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cargo {} failed ({status})", args.join(" ")))
    }
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::copy(from, to)
        .map(drop)
        .map_err(|e| format!("copying {} to {}: {e}", from.display(), to.display()))
}

/// Dear ImGui's asserts are built out of what ships: inside the game's Present, a failed one aborts the game.
const RELEASE_CXXFLAGS: (&str, &str) = ("CXXFLAGS_x86_64_pc_windows_msvc", "/DNDEBUG");

fn dist() -> Result<PathBuf, String> {
    cargo_with(
        &[
            "build",
            "--release",
            "-p",
            "vi-scripting-runtime",
            "-p",
            "vi-scripting-launcher",
        ],
        &[RELEASE_CXXFLAGS],
    )?;
    let release = root().join("target").join("release");
    let dist = root().join("dist");
    copy(
        &release.join("vi_scripting_runtime.dll"),
        &dist.join("vi-scripting").join("vi_scripting_runtime.dll"),
    )?;
    copy(
        &release.join("vi-scripting.exe"),
        &dist.join("vi-scripting.exe"),
    )?;
    println!("dist: {}", dist.display());
    Ok(dist)
}

fn install(args: &[String]) -> Result<(), String> {
    let game = PathBuf::from(
        args.first()
            .ok_or("usage: cargo xtask install <game folder>")?,
    );
    if !game.join("victory.exe").is_file() {
        return Err(format!("no victory.exe in {}", game.display()));
    }
    let dist = dist()?;
    copy(
        &dist.join("vi-scripting").join("vi_scripting_runtime.dll"),
        &game.join("vi-scripting").join("vi_scripting_runtime.dll"),
    )
    .map_err(|e| format!("{e} (is the game still running?)"))?;
    copy(
        &dist.join("vi-scripting.exe"),
        &game.join("vi-scripting.exe"),
    )?;
    add_examples(&game.join("vi-scripting").join("resources"))?;
    println!(
        "installed: start {} to play with the console (F8)",
        game.join("vi-scripting.exe").display()
    );
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let entries = std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Example resources a game folder does not have yet; the runtime writes them all itself on its first start,
/// and those already there are never touched.
fn add_examples(resources: &Path) -> Result<(), String> {
    if !resources.is_dir() {
        return Ok(());
    }
    let examples = root().join("crates/runtime/assets/resources/[examples]");
    let entries =
        std::fs::read_dir(&examples).map_err(|e| format!("{}: {e}", examples.display()))?;
    for entry in entries.flatten().filter(|e| e.path().is_dir()) {
        let target = resources.join("[examples]").join(entry.file_name());
        if target.exists() {
            continue;
        }
        copy_dir(&entry.path(), &target)?;
        println!(
            "added the example resource {}",
            entry.file_name().to_string_lossy()
        );
    }
    Ok(())
}
