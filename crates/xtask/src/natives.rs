use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

const KINDS: [(&str, usize); 8] = [
    ("int", 1),
    ("unsigned int", 1),
    ("BOOL", 1),
    ("float", 1),
    ("Any", 1),
    ("Any*", 1),
    ("Entity", 2),
    ("Vector3", 2),
];

struct Row {
    id: u64,
    namespace: String,
    name: String,
    ret: String,
    ret_cells: usize,
    arg_cells: usize,
    params: Vec<String>,
    rva: Option<u32>,
    confidence: String,
}

fn cells(kind: &str) -> Result<usize, String> {
    KINDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|&(_, n)| n)
        .ok_or_else(|| format!("unknown type {kind:?}"))
}

fn hex(text: &str) -> Option<u64> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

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
    let file = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    Ok((text, file))
}

fn row(namespace: &str, id: &str, native: &Value) -> Result<Row, String> {
    let at = |what: &str| format!("{namespace} {id}: {what}");
    let id = hex(id).ok_or_else(|| at("bad id"))?;
    let name = native["name"]
        .as_str()
        .ok_or_else(|| at("no name"))?
        .to_owned();
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(at(&format!("unexpected name {name:?}")));
    }
    let params = native["params"]
        .as_array()
        .ok_or_else(|| at("no params"))?
        .iter()
        .map(|p| {
            p["type"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| at("param without type"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let computed = params
        .iter()
        .map(|p| cells(p))
        .sum::<Result<usize, _>>()
        .map_err(|e| at(&e))?;
    let ret = native["return_type"]
        .as_str()
        .ok_or_else(|| at("no return type"))?
        .to_owned();
    let ret_computed = if ret == "void" {
        0
    } else {
        cells(&ret).map_err(|e| at(&e))?
    };
    let research = &native["research"];
    let arg_cells = research["arg_cells"]
        .as_u64()
        .map_or(computed, |n| n as usize);
    if arg_cells != computed {
        return Err(at(&format!(
            "{name}: its parameters take {computed} cells, the executable reads {arg_cells}"
        )));
    }
    let ret_cells = research["return_cells"]
        .as_u64()
        .map_or(ret_computed, |n| n as usize);
    if ret_cells > 32 {
        return Err(at(&format!("{name}: {ret_cells} return cells")));
    }
    let rva = research["rva"]
        .as_str()
        .and_then(hex)
        .and_then(|v| u32::try_from(v).ok());
    let confidence = native["confidence"]
        .as_str()
        .unwrap_or("unknown")
        .replace('\t', " ");
    Ok(Row {
        id,
        namespace: namespace.to_owned(),
        name,
        ret,
        ret_cells,
        arg_cells,
        params,
        rva,
        confidence,
    })
}

pub fn run(args: &[String]) -> Result<(), String> {
    let source = args
        .first()
        .ok_or("usage: cargo xtask natives <natives.json | ragetools/vi-natives clone>")?;
    let (text, origin) = read_source(Path::new(source))?;
    let root: Value = serde_json::from_str(&text).map_err(|e| format!("natives.json: {e}"))?;
    let namespaces = root.as_object().ok_or("natives.json: not an object")?;
    let mut rows = Vec::new();
    for (namespace, natives) in namespaces {
        let natives = natives
            .as_object()
            .ok_or_else(|| format!("{namespace}: not an object"))?;
        for (id, native) in natives {
            rows.push(row(namespace, id, native)?);
        }
    }
    rows.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    let mut names = std::collections::HashSet::new();
    let duplicates: Vec<&str> = rows
        .iter()
        .filter(|r| !names.insert(r.name.as_str()))
        .map(|r| r.name.as_str())
        .collect();
    if !duplicates.is_empty() {
        return Err(format!("duplicate names: {}", duplicates.join(", ")));
    }
    let mut out = format!(
        "# GTA VI script natives, generated by `cargo xtask natives` from ragetools/vi-natives ({origin}). Do not edit.\n\
         # id\tnamespace\tname\treturn\treturn cells\targument cells\tparameters\trva\tconfidence\n"
    );
    for r in &rows {
        let rva = r.rva.map_or_else(|| "-".to_owned(), |v| format!("{v:X}"));
        let _ = writeln!(
            out,
            "{:016X}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.id,
            r.namespace,
            r.name,
            r.ret,
            r.ret_cells,
            r.arg_cells,
            r.params.join(","),
            rva,
            r.confidence
        );
    }
    let path = crate::root().join("crates/runtime/data/natives.tsv");
    std::fs::create_dir_all(path.parent().expect("a file path has a parent"))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::write(&path, out).map_err(|e| format!("{}: {e}", path.display()))?;
    println!(
        "{} natives from {origin} written to {}",
        rows.len(),
        path.display()
    );
    Ok(())
}
