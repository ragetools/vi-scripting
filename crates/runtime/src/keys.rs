//! The keyboard as scripts see it: the keys held down, the keys bound to commands, and the resources that keep
//! the keyboard from the game. Keys come from the game window's messages; while the console is open they are
//! the console's.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::console;
use crate::game::input;

const TOGGLE: u8 = 0x77;

static DOWN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

struct Binding {
    key: u8,
    command: String,
    description: String,
    resource: String,
}

static BINDINGS: Mutex<Vec<Binding>> = Mutex::new(Vec::new());
static BLOCKERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The keys known by name besides letters, digits, `F1`..`F24` and `NUMPAD0`..`NUMPAD9`; the first name of
/// a code is the one shown.
const NAMED: [(&str, u8); 29] = [
    ("BACKSPACE", 0x08),
    ("BACK", 0x08),
    ("TAB", 0x09),
    ("ENTER", 0x0D),
    ("RETURN", 0x0D),
    ("SHIFT", 0x10),
    ("CTRL", 0x11),
    ("CONTROL", 0x11),
    ("ALT", 0x12),
    ("MENU", 0x12),
    ("CAPSLOCK", 0x14),
    ("ESCAPE", 0x1B),
    ("ESC", 0x1B),
    ("SPACE", 0x20),
    ("PAGEUP", 0x21),
    ("PAGEDOWN", 0x22),
    ("END", 0x23),
    ("HOME", 0x24),
    ("LEFT", 0x25),
    ("UP", 0x26),
    ("RIGHT", 0x27),
    ("DOWN", 0x28),
    ("INSERT", 0x2D),
    ("DELETE", 0x2E),
    ("MULTIPLY", 0x6A),
    ("ADD", 0x6B),
    ("SUBTRACT", 0x6D),
    ("DECIMAL", 0x6E),
    ("DIVIDE", 0x6F),
];

/// A key by its name (`W`, `F9`, `SPACE`, `SHIFT`, `PAGEUP`, `NUMPAD8`...).
pub fn code(name: &str) -> Option<u8> {
    let upper = name.trim().to_ascii_uppercase();
    if let [c] = upper.as_bytes()
        && c.is_ascii_alphanumeric()
    {
        return Some(*c);
    }
    if let Some(n) = upper
        .strip_prefix('F')
        .and_then(|d| d.parse::<u8>().ok())
        .filter(|n| (1..=24).contains(n))
    {
        return Some(0x6F + n);
    }
    if let Some(n) = upper
        .strip_prefix("NUMPAD")
        .and_then(|d| d.parse::<u8>().ok())
        .filter(|n| *n <= 9)
    {
        return Some(0x60 + n);
    }
    NAMED
        .iter()
        .find(|(n, _)| *n == upper)
        .map(|&(_, code)| code)
}

pub fn name(code: u8) -> String {
    match code {
        b'0'..=b'9' | b'A'..=b'Z' => char::from(code).to_string(),
        0x60..=0x69 => format!("NUMPAD{}", code - 0x60),
        0x70..=0x87 => format!("F{}", code - 0x6F),
        _ => NAMED
            .iter()
            .find(|&&(_, c)| c == code)
            .map_or_else(|| format!("{code:#04X}"), |(n, _)| (*n).to_owned()),
    }
}

/// Held down now, and the console closed: while it is open the keys are the console's.
pub fn is_down(key: u8) -> bool {
    !console::is_open() && DOWN[usize::from(key)].load(Ordering::Acquire)
}

/// A key from the game window. A bound key runs its command at the next script tick: `cmd` when pressed, or
/// `+cmd` when pressed and `-cmd` when released.
pub fn event(vk: u32, down: bool) {
    let Ok(key) = u8::try_from(vk) else {
        return;
    };
    let was = DOWN[usize::from(key)].swap(down, Ordering::AcqRel);
    if was == down || console::is_open() {
        return;
    }
    for b in lock(&BINDINGS).iter().filter(|b| b.key == key) {
        match b.command.strip_prefix('+') {
            Some(name) if !down => console::queue(format!("-{name}")),
            Some(_) => console::queue(b.command.clone()),
            None if down => console::queue(b.command.clone()),
            None => {}
        }
    }
}

/// The window lost the focus: its key releases will not come.
pub fn release_all() {
    for key in &DOWN {
        key.store(false, Ordering::Release);
    }
}

pub fn bind(resource: &str, command: &str, description: &str, key: &str) -> Result<(), String> {
    let code = code(key).ok_or_else(|| format!("{key:?} is not a key name"))?;
    if code == TOGGLE {
        return Err("F8 opens the console".into());
    }
    let command = command.trim();
    if command.is_empty() {
        return Err("a key mapping needs a command".into());
    }
    let mut bindings = lock(&BINDINGS);
    bindings.retain(|b| !(b.resource == resource && b.command == command));
    bindings.push(Binding {
        key: code,
        command: command.to_owned(),
        description: description.to_owned(),
        resource: resource.to_owned(),
    });
    Ok(())
}

/// `(key code, command, description, resource)` of every binding.
pub fn bindings() -> Vec<(u8, String, String, String)> {
    lock(&BINDINGS)
        .iter()
        .map(|b| {
            (
                b.key,
                b.command.clone(),
                b.description.clone(),
                b.resource.clone(),
            )
        })
        .collect()
}

/// While any resource asks it, the game gets no keyboard (the console's own hold is apart).
pub fn block(resource: &str, on: bool) {
    let mut blockers = lock(&BLOCKERS);
    blockers.retain(|r| r != resource);
    if on {
        blockers.push(resource.to_owned());
    }
    let devices = if blockers.is_empty() {
        0
    } else {
        input::CAPTURE_KEYBOARD
    };
    drop(blockers);
    input::hold(input::Holder::Scripts, devices);
}

/// Drops what `resource` asked for: its key bindings and its hold on the keyboard.
pub fn forget(resource: &str) {
    lock(&BINDINGS).retain(|b| b.resource != resource);
    if lock(&BLOCKERS).iter().any(|r| r == resource) {
        block(resource, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_become_virtual_keys() {
        assert_eq!(code("w"), Some(b'W'));
        assert_eq!(code("7"), Some(b'7'));
        assert_eq!(code("F2"), Some(0x71));
        assert_eq!(code("f24"), Some(0x87));
        assert_eq!(code("Space"), Some(0x20));
        assert_eq!(code("pageup"), Some(0x21));
        assert_eq!(code("NUMPAD8"), Some(0x68));
        assert_eq!(code("F25"), None);
        assert_eq!(code("nope"), None);
        assert_eq!(code("ctrl"), code("CONTROL"));
        for shown in ["W", "7", "F9", "SPACE", "CTRL", "PAGEUP", "NUMPAD8"] {
            assert_eq!(name(code(shown).unwrap()), shown);
        }
    }

    #[test]
    fn bound_keys_queue_their_command_once_per_press() {
        bind("keys-test", "+keys_test_hold", "", "F10").unwrap();
        bind("keys-test", "keys_test_tap", "", "F11").unwrap();
        assert!(bind("keys-test", "x", "", "F8").is_err());
        console::take_queue();
        event(0x79, true);
        event(0x79, true);
        event(0x79, false);
        event(0x7A, true);
        event(0x7A, false);
        let queued: Vec<String> = console::take_queue()
            .into_iter()
            .filter(|c| c.contains("keys_test"))
            .collect();
        assert_eq!(
            queued,
            ["+keys_test_hold", "-keys_test_hold", "keys_test_tap"]
        );
        forget("keys-test");
        event(0x7A, true);
        event(0x7A, false);
        assert!(
            !console::take_queue()
                .iter()
                .any(|c| c.contains("keys_test"))
        );
    }
}
