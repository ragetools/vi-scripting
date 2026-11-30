use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("git {}: {e}", args.join(" ")))
}

fn read_source(path: &Path) -> Result<(String, String), String> {
    if path.is_dir() {
        let commit = git(path, &["rev-parse", "--short", "origin/dist"])?;
        let text = git(path, &["show", "origin/dist:natives.json"])?;
        return Ok((text, format!("origin/dist {}", commit.trim())));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((text, path.display().to_string()))
}

/// The table is embedded as ragetools/vi-natives publishes it; the runtime's own parser checks it.
pub fn run(args: &[String]) -> Result<(), String> {
    let source = args
        .first()
        .ok_or("usage: cargo xtask natives <natives.json | ragetools/vi-natives clone>")?;
    let (text, origin) = read_source(Path::new(source))?;
    let path = crate::root().join("crates/runtime/data/natives.json");
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("natives.json from {origin} written to {}", path.display());
    crate::cargo(&["test", "-p", "vi-scripting-runtime", "--lib", "natives::tests"])
}
