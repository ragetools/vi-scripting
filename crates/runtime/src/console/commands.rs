use std::path::Path;

use crate::console;
use crate::natives::{db, vec3_cells};
use crate::scripting::Scripting;
use crate::game::camera::{self, Source};
use crate::scripting::draw::{self, Fov, View};

pub struct Builtin {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
}

pub const BUILTINS: [Builtin; 16] = [
    Builtin {
        name: "help",
        args: "",
        help: "List the commands",
    },
    Builtin {
        name: "clear",
        args: "",
        help: "Empty the console",
    },
    Builtin {
        name: "status",
        args: "",
        help: "Game build, natives, tick and overlay",
    },
    Builtin {
        name: "resources",
        args: "",
        help: "List the resources and their state",
    },
    Builtin {
        name: "natives",
        args: "<filter>",
        help: "Search the natives by name or namespace",
    },
    Builtin {
        name: "start",
        args: "<resource>...",
        help: "Start resources, and what they depend on",
    },
    Builtin {
        name: "stop",
        args: "<resource>...",
        help: "Stop resources, and what depends on them",
    },
    Builtin {
        name: "restart",
        args: "<resource>...",
        help: "Stop and start resources again",
    },
    Builtin {
        name: "ensure",
        args: "<resource>...",
        help: "Start resources, or restart the running ones",
    },
    Builtin {
        name: "refresh",
        args: "",
        help: "Look for new resources",
    },
    Builtin {
        name: "lua",
        args: "<code>",
        help: "Run Lua in the console's own state and print what it returns",
    },
    Builtin {
        name: "native",
        args: "<name> [args...]",
        help: "Call a native and print what it returns",
    },
    Builtin {
        name: "exec",
        args: "<file>",
        help: "Run the commands of a file of the vi-scripting folder",
    },
    Builtin {
        name: "keys",
        args: "",
        help: "List the keys resources bound to commands",
    },
    Builtin {
        name: "perf",
        args: "",
        help: "What the runtime cost the game since the last perf",
    },
    Builtin {
        name: "drawcheck",
        args: "[render | game | tick | fov reading]",
        help: "Compare Draw's world projection with the game's; with a source or a reading, use it",
    },
];

const ALIASES: [(&str, &str); 3] = [("cls", "clear"), ("?", "help"), ("list", "resources")];

/// Answered by the console itself, without the game's script thread.
const HERE: [&str; 7] = [
    "help",
    "clear",
    "status",
    "resources",
    "natives",
    "keys",
    "perf",
];

pub fn is_builtin(name: &str) -> bool {
    BUILTINS.iter().any(|b| b.name == name) || ALIASES.iter().any(|(alias, _)| *alias == name)
}

pub fn names() -> Vec<String> {
    BUILTINS.iter().map(|b| b.name.to_owned()).collect()
}

struct Token {
    text: String,
    quoted: bool,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut quoted = false;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
                quoted = true;
            }
            None if c.is_whitespace() => {
                if started {
                    out.push(Token {
                        text: std::mem::take(&mut current),
                        quoted,
                    });
                    started = false;
                    quoted = false;
                }
            }
            None => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(Token {
            text: current,
            quoted,
        });
    }
    out
}

/// The command's name (aliases resolved), its arguments, and the text after the name as typed.
pub fn split(line: &str) -> (String, Vec<String>, String) {
    let line = line.trim();
    let (name, rest) = line
        .split_once(char::is_whitespace)
        .map_or((line, ""), |(n, r)| (n, r.trim_start()));
    let name = name.to_ascii_lowercase();
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name.clone(), |(_, real)| (*real).to_owned());
    let args = tokens(rest).into_iter().map(|t| t.text).collect();
    (name, args, rest.to_owned())
}

/// The console's input line: what needs no game runs now, the rest at the game's next script tick.
pub fn submit(line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    console::echo(line);
    let (name, args, _) = split(line);
    if here(&name, &args) {
        return;
    }
    console::queue(line.to_owned());
    if !crate::host::ticking() {
        if crate::game::tick_hooked() {
            console::info("command", "waiting for the game's next script tick");
        } else {
            console::warn(
                "command",
                "no script tick in this game build: only help, clear, status, resources and natives answer",
            );
        }
    }
}

fn here(name: &str, args: &[String]) -> bool {
    if !HERE.contains(&name) {
        return false;
    }
    match name {
        "help" => help(),
        "clear" => console::clear(),
        "status" => status(),
        "resources" => resources(),
        "keys" => key_bindings(),
        "perf" => {
            for line in crate::perf::report() {
                console::info("perf", line);
            }
        }
        _ => natives(&args.join(" ")),
    }
    true
}

fn help() {
    console::info("help", "^5Commands^0");
    for b in &BUILTINS {
        console::info(
            "help",
            format!("  ^3{:<10}^0 {:<18} {}", b.name, b.args, b.help),
        );
    }
    let scripted = crate::host::snapshot().commands;
    if !scripted.is_empty() {
        console::info(
            "help",
            format!("^5From resources^0  {}", scripted.join("  ")),
        );
    }
    console::info(
        "help",
        "F8 opens and closes the console; Up and Down walk the history, Tab completes. A caret and a digit \
         color text: ^1red^0, ^2green^0, ^3yellow^0, ^5blue^0.",
    );
}

fn status() {
    let snapshot = crate::host::snapshot();
    let started = snapshot
        .resources
        .iter()
        .filter(|r| r.state == "started")
        .count();
    console::info(
        "status",
        format!(
            "VI Scripting {} | game build {} | natives {} of {} bound",
            crate::VERSION,
            crate::game::build(),
            crate::game::bound(),
            db().len()
        ),
    );
    console::info(
        "status",
        format!(
            "script tick {} ({} ticks) | overlay {} | resources {started} of {} started, {} script commands",
            if crate::game::tick_hooked() {
                "hooked"
            } else {
                "off"
            },
            crate::game::tick::count(),
            if crate::game::overlay() { "on" } else { "off" },
            snapshot.resources.len(),
            snapshot.commands.len()
        ),
    );
    console::info(
        "status",
        match crate::game::script::last() {
            Some(id) => format!("natives run as game script {id}"),
            None => "natives run as no game script".into(),
        },
    );
    if let Some(paths) = crate::paths::get() {
        console::info("status", format!("folder {}", paths.root.display()));
    }
}

fn resources() {
    let snapshot = crate::host::snapshot();
    if snapshot.resources.is_empty() {
        console::info(
            "resources",
            "no resources: add folders to the resources folder, then refresh",
        );
        return;
    }
    for r in &snapshot.resources {
        let color = match r.state {
            "started" => "^2",
            "stopped" => "^9",
            _ => "^3",
        };
        let detail = match &r.problem {
            Some(problem) => format!("^1{problem}^0"),
            None => r.description.clone(),
        };
        let profile = if r.state == "started" {
            format!(
                "{:>7.3} ms {:>7.3} ms peak {:>8.1} KiB",
                r.cpu_ms,
                r.peak_ms,
                r.memory as f32 / 1024.0
            )
        } else {
            format!("{:>39}", "")
        };
        console::info(
            "resources",
            format!(
                "{color}{:<9}^0 {:<20} {:<8} {profile}  {detail}",
                r.state, r.name, r.version
            ),
        );
    }
}

fn key_bindings() {
    let bindings = crate::keys::bindings();
    if bindings.is_empty() {
        console::info(
            "keys",
            "no key is bound: resources bind keys with RegisterKeyMapping",
        );
        return;
    }
    for (key, command, description, resource) in bindings {
        console::info(
            "keys",
            format!(
                "{:<9} ^3{command}^0  {description}  ({resource})",
                crate::keys::name(key)
            ),
        );
    }
}

fn natives(filter: &str) {
    const SHOWN: usize = 40;
    if filter.trim().is_empty() {
        console::warn("natives", "usage: natives <part of a name, or a namespace>");
        return;
    }
    let backend = crate::host::backend();
    let found: Vec<_> = db().search(filter.trim()).collect();
    for n in found.iter().take(SHOWN) {
        let bound = if backend.bound(n.id) {
            "^2bound^0"
        } else {
            "^1unbound^0"
        };
        console::info(
            "natives",
            format!("{n}  ^5{}^0  {bound}  ^9{}^0", n.pascal(), n.confidence),
        );
    }
    match found.len() {
        0 => console::warn("natives", format!("no native matches {filter}")),
        n if n > SHOWN => {
            console::info("natives", format!("{} more: narrow the filter", n - SHOWN))
        }
        _ => {}
    }
}

fn each(args: &[String], name: &str, mut f: impl FnMut(&str) -> Result<(), String>) {
    if args.is_empty() {
        console::warn("command", format!("usage: {name} <resource>..."));
        return;
    }
    for resource in args {
        if let Err(e) = f(resource) {
            console::error("resources", e);
        }
    }
}

fn lua(scripting: &mut Scripting, code: &str) -> Result<(), String> {
    if code.trim().is_empty() {
        return Err("usage: lua <code>".into());
    }
    let values = scripting.eval(code)?;
    if !values.is_empty() {
        console::info("lua", values.join("    "));
    }
    Ok(())
}

fn native(scripting: &mut Scripting, rest: &str) -> Result<(), String> {
    let tokens = tokens(rest);
    let Some((name, args)) = tokens.split_first() else {
        return Err("usage: native <name> [args...]".into());
    };
    let native = db()
        .find(&name.text)
        .ok_or_else(|| format!("no native named {} (natives <filter> searches)", name.text))?;
    let args: Vec<String> = args
        .iter()
        .map(|t| {
            if t.quoted {
                format!("{:?}", t.text)
            } else {
                t.text.clone()
            }
        })
        .collect();
    let values = scripting.eval(&format!("{}({})", native.name, args.join(", ")))?;
    let shown = if values.is_empty() {
        "done".to_owned()
    } else {
        values.join(", ")
    };
    console::info("native", format!("{} -> {shown}", native.name));
    Ok(())
}

/// Points ahead of the camera projected by Draw from each camera source and reading of the field of view, and
/// by the game: the distance in pixels says which is right.
fn drawcheck(scripting: &Scripting, args: &[String]) -> Result<(), String> {
    if let Some(wanted) = args.first() {
        if let Some(source) = Source::ALL.into_iter().find(|s| s.name() == wanted) {
            camera::set_source(source);
            console::info(
                "drawcheck",
                format!("Draw now takes its camera from {}", source.name()),
            );
            return Ok(());
        }
        let fov = Fov::ALL
            .into_iter()
            .find(|f| f.name() == wanted)
            .ok_or_else(|| {
                let names: Vec<&str> = Source::ALL
                    .iter()
                    .map(|s| s.name())
                    .chain(Fov::ALL.iter().map(|f| f.name()))
                    .collect();
                format!("usage: drawcheck [{}]", names.join(" | "))
            })?;
        draw::set_fov(fov);
        console::info(
            "drawcheck",
            format!("the field of view now reads as {}", fov.name()),
        );
        return Ok(());
    }
    console::info("drawcheck", camera::describe());
    let [w, h] = draw::metrics().display;
    if w <= 0.0 || h <= 0.0 {
        return Err("no frame drawn yet: the screen size is not known".into());
    }
    let backend = scripting.registry().natives.clone();
    let camera = draw::read_camera(backend.as_ref())?;
    console::info(
        "drawcheck",
        format!(
            "camera at {:.2?}, rotation {:.4?}, field of view {:.4}, screen {w}x{h}",
            camera.position, camera.rotation, camera.fov
        ),
    );
    let [right, forward, up] = draw::axes(camera.rotation);
    let mut game = Vec::new();
    for [x, z] in [
        [0.0, 0.0],
        [-3.0, 0.0],
        [3.0, 0.0],
        [0.0, -2.0],
        [0.0, 2.0],
        [-3.0, 2.0],
        [3.0, -2.0],
    ] {
        let point: [f32; 3] = std::array::from_fn(|k| {
            camera.position[k] + forward[k] * 10.0 + right[k] * x + up[k] * z
        });
        let (mut sx, mut sy) = ([0f32; 4], [0f32; 4]);
        let [lo, hi] = vec3_cells(point);
        let mut ret = [0u64];
        draw::call(
            backend.as_ref(),
            "GET_SCREEN_COORD_FROM_WORLD_COORD",
            &[lo, hi, sx.as_mut_ptr() as u64, sy.as_mut_ptr() as u64],
            &mut ret,
        )?;
        let visible = ret[0] & 0xFF != 0;
        console::info(
            "drawcheck",
            format!(
                "{point:.2?}: the game says visible {visible}, at {:.4} {:.4} ({:.1} {:.1} px)",
                sx[0],
                sy[0],
                sx[0] * w,
                sy[0] * h
            ),
        );
        if visible {
            game.push((point, [sx[0] * w, sy[0] * h]));
        }
    }
    if game.is_empty() {
        return Err("the game showed none of the points: nothing to compare".into());
    }
    let in_use = camera::source();
    let mut views: Vec<(String, Option<View>, bool)> = [Source::Render, Source::Game]
        .into_iter()
        .map(|s| (s.name().to_owned(), draw::game_view(s, [w, h]), s == in_use))
        .collect();
    views.extend(Fov::ALL.into_iter().map(|fov| {
        let used = in_use == Source::Tick && fov == draw::fov();
        (format!("tick, {}", fov.name()), View::new(&camera, [w, h], fov), used)
    }));
    for (name, view, used) in views {
        let Some(view) = view else {
            console::info("drawcheck", format!("{name}: no projection"));
            continue;
        };
        let errors: Vec<f32> = game
            .iter()
            .map(|(point, [gx, gy])| {
                view.project(*point)
                    .map_or(f32::INFINITY, |[x, y]| (x - gx).hypot(y - gy))
            })
            .collect();
        let worst = errors.iter().copied().fold(0.0, f32::max);
        let mean = errors.iter().sum::<f32>() / errors.len() as f32;
        let used = if used { "  (in use)" } else { "" };
        console::info(
            "drawcheck",
            format!("{name}: {mean:.1} px off on average, {worst:.1} px at worst{used}"),
        );
    }
    Ok(())
}

/// The lines of a command file, run one after the other; `#` and `//` start comments.
pub fn exec(scripting: &mut Scripting, path: &Path) -> Result<usize, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut ran = 0;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        run(scripting, line);
        ran += 1;
    }
    Ok(ran)
}

/// Any command, on the game's script thread.
pub fn run(scripting: &mut Scripting, line: &str) {
    let (name, args, rest) = split(line);
    if name.is_empty() || here(&name, &args) {
        return;
    }
    let result = match name.as_str() {
        "start" => {
            each(&args, "start", |r| scripting.start(r));
            Ok(())
        }
        "stop" => {
            each(&args, "stop", |r| scripting.stop(r));
            Ok(())
        }
        "restart" => {
            each(&args, "restart", |r| scripting.restart(r));
            Ok(())
        }
        "ensure" => {
            each(&args, "ensure", |r| scripting.ensure(r));
            Ok(())
        }
        "refresh" => {
            let (all, new) = scripting.refresh();
            console::info("resources", format!("{all} resources, {new} new"));
            Ok(())
        }
        "lua" => lua(scripting, &rest),
        "drawcheck" => drawcheck(scripting, &args),
        "native" => native(scripting, &rest),
        "exec" => match crate::paths::get() {
            Some(paths) => exec(scripting, &paths.root.join(rest.trim()))
                .map(|n| console::info("exec", format!("{n} commands from {}", rest.trim()))),
            None => Err("exec: no vi-scripting folder".into()),
        },
        _ if scripting.command(&name, &args, line.trim()) => Ok(()),
        _ => Err(format!("No such command: {name}. Type help for the list.")),
    };
    if let Err(e) = result {
        console::error("command", e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_into_name_arguments_and_rest() {
        let (name, args, rest) = split("  START hello  'with space' \"x\" ");
        assert_eq!(name, "start");
        assert_eq!(args, ["hello", "with space", "x"]);
        assert_eq!(rest, "hello  'with space' \"x\"");
        assert_eq!(split("cls").0, "clear");
        assert_eq!(split("lua print('a b')").2, "print('a b')");
        assert_eq!(split("").0, "");
    }

    #[test]
    fn quoted_tokens_are_marked() {
        let t = tokens("GET_X 1 'two' \"\"");
        let marked: Vec<(&str, bool)> = t.iter().map(|t| (t.text.as_str(), t.quoted)).collect();
        assert_eq!(
            marked,
            [("GET_X", false), ("1", false), ("two", true), ("", true)]
        );
    }

    #[test]
    fn builtins_are_reserved() {
        assert!(is_builtin("restart") && is_builtin("cls"));
        assert!(!is_builtin("pos"));
    }
}
