//! The F8 console: the runtime's log, the commands typed into it, and the toasts shown while it is closed.

pub mod colors;
pub mod commands;
pub mod complete;
pub mod render;
pub mod scripts;
pub mod ui;

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::game::input;
use crate::log::{Level, Line, Sink, strip_colors};

const KEEP: usize = 5000;
const TOAST_FADE: f32 = 0.6;

pub struct Lines {
    pub lines: VecDeque<Line>,
    pub total: u64,
}

pub struct Toast {
    pub title: String,
    pub text: String,
    pub level: Level,
    seconds: f32,
    shown: Option<Instant>,
}

static LINES: Mutex<Lines> = Mutex::new(Lines {
    lines: VecDeque::new(),
    total: 0,
});
static FILE: Mutex<Option<File>> = Mutex::new(None);
static OPEN: AtomicBool = AtomicBool::new(false);
static QUEUE: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static TOAST: Mutex<Option<Toast>> = Mutex::new(None);

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The log file of this run; the previous run's is kept beside it.
pub fn open_log_file(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if path.exists() {
        let _ = std::fs::rename(path, path.with_extension("previous.log"));
    }
    if let Ok(file) = File::create(path) {
        *lock(&FILE) = Some(file);
    }
}

fn clock() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

pub fn push(line: Line) {
    let text = line.text.replace('\t', "    ");
    if let Some(file) = lock(&FILE).as_mut() {
        let stamp = clock();
        let mut out = String::new();
        for part in text.lines() {
            out.push_str(&format!(
                "{stamp} [{}] {}\n",
                line.channel,
                strip_colors(part)
            ));
        }
        let _ = file.write_all(out.as_bytes());
    }
    if line.level == Level::Error && !is_open() {
        let first = strip_colors(text.lines().next().unwrap_or_default());
        let short: String = first.chars().take(110).collect();
        toast(
            Level::Error,
            &line.channel,
            &format!("{short}  (F8 for details)"),
            6.0,
        );
    }
    let mut lines = lock(&LINES);
    for part in text.split('\n') {
        lines.lines.push_back(Line {
            level: line.level,
            channel: line.channel.clone(),
            text: part.trim_end_matches('\r').to_owned(),
        });
        lines.total += 1;
    }
    while lines.lines.len() > KEEP {
        lines.lines.pop_front();
    }
}

pub fn info(channel: &str, text: impl Into<String>) {
    push(Line::new(Level::Info, channel, text));
}

pub fn warn(channel: &str, text: impl Into<String>) {
    push(Line::new(Level::Warn, channel, text));
}

pub fn error(channel: &str, text: impl Into<String>) {
    push(Line::new(Level::Error, channel, text));
}

pub fn echo(text: &str) {
    push(Line::new(Level::Echo, "command", format!("> {text}")));
}

pub fn sink() -> Sink {
    Arc::new(push)
}

pub fn clear() {
    lock(&LINES).lines.clear();
}

pub fn with_lines<R>(f: impl FnOnce(&Lines) -> R) -> R {
    f(&lock(&LINES))
}

pub fn is_open() -> bool {
    OPEN.load(Ordering::Acquire)
}

/// The console takes the keyboard, the mouse and the pads from the game while it is open.
pub fn set_open(open: bool) {
    OPEN.store(open, Ordering::Release);
    input::hold(
        input::Holder::Console,
        if open {
            input::CAPTURE_KEYBOARD | input::CAPTURE_MOUSE | input::CAPTURE_PAD
        } else {
            0
        },
    );
}

pub fn toggle() {
    set_open(!is_open());
}

/// A command for the game's script thread, run at its next tick.
pub fn queue(line: String) {
    lock(&QUEUE).push_back(line);
}

pub fn take_queue() -> Vec<String> {
    lock(&QUEUE).drain(..).collect()
}

/// A note in the corner while the console is closed; its time runs from the first frame that shows it.
pub fn toast(level: Level, title: &str, text: &str, seconds: f32) {
    *lock(&TOAST) = Some(Toast {
        title: title.to_owned(),
        text: text.to_owned(),
        level,
        seconds,
        shown: None,
    });
}

/// The toast to draw now and its opacity.
pub fn current_toast() -> Option<(String, String, Level, f32)> {
    let mut slot = lock(&TOAST);
    let toast = slot.as_mut()?;
    let shown = *toast.shown.get_or_insert_with(Instant::now);
    let left = toast.seconds - shown.elapsed().as_secs_f32();
    if left <= 0.0 {
        *slot = None;
        return None;
    }
    let alpha = (left / TOAST_FADE).min(1.0);
    Some((toast.title.clone(), toast.text.clone(), toast.level, alpha))
}
