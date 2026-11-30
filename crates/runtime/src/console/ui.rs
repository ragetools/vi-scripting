//! The console drawn with Dear ImGui over the game, in ImGui's own style: the log and an input line with
//! history and completion, a resources window with each resource's profile, and toasts while it is closed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use imgui::{
    BackendFlags, Condition, FontConfig, FontSource, HistoryDirection, InputTextCallback,
    InputTextCallbackHandler, Key, ListClipper, MouseButton, StyleColor, StyleVar, TableFlags,
    TextCallbackData, WindowFlags, sys,
};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, GetClientRect, GetCursorInfo, GetCursorPos, GetForegroundWindow,
};

use super::colors;
use super::commands::{self, BUILTINS};
use super::complete::{Completion, complete};
use super::lock;
use super::render::Renderer;
use super::scripts::Replay;
use crate::log::{Level, Line};
use crate::scripting::{ResourceView, Snapshot, draw};

const CHANNEL: usize = 16;
const SUGGESTIONS: usize = 8;
const HISTORY: usize = 200;
const HINT: &str = "help, start <resource>, stop, restart, ensure, lua <code>";

pub struct Frame<'a> {
    pub device: &'a ID3D12Device,
    pub list: &'a ID3D12GraphicsCommandList,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub window: Option<HWND>,
}

enum Input {
    Key(u32, bool),
    Char(char),
    Wheel(f32),
}

static INPUT: Mutex<Vec<Input>> = Mutex::new(Vec::new());
static F8_DOWN: AtomicBool = AtomicBool::new(false);
static TYPING: AtomicBool = AtomicBool::new(false);

/// Dear ImGui takes the keys and the mouse while the console is open or a script's window asks for them.
fn takes_input() -> bool {
    super::is_open() || draw::interactive()
}

/// A key from the game window: F8 opens and closes the console, the rest is the console's while it is open
/// and the scripts' otherwise; keys typed into a script's text field do not reach its key bindings.
pub fn key(vk: u32, down: bool) {
    if vk == u32::from(VK_F8.0) {
        let was = F8_DOWN.swap(down, Ordering::AcqRel);
        if down && !was {
            super::toggle();
        }
        return;
    }
    if !down || !TYPING.load(Ordering::Acquire) {
        crate::keys::event(vk, down);
    }
    if !takes_input() {
        return;
    }
    let mut queue = lock(&INPUT);
    queue.push(Input::Key(vk, down));
    if !down {
        return;
    }
    let mut state = [0u8; 256];
    if unsafe { GetKeyboardState(&mut state) }.is_err() {
        return;
    }
    let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
    let mut buf = [0u16; 8];
    let n = unsafe { ToUnicode(vk, scan, Some(&state), &mut buf, 0) };
    if n > 0 {
        for c in char::decode_utf16(buf[..n as usize].iter().copied()).flatten() {
            if !c.is_control() {
                queue.push(Input::Char(c));
            }
        }
    }
}

pub fn wheel(notches: f32) {
    if takes_input() {
        lock(&INPUT).push(Input::Wheel(notches));
    }
}

/// Text arriving as if typed.
pub fn type_text(text: &str) {
    lock(&INPUT).extend(text.chars().map(Input::Char));
}

/// A key pressed and released.
pub fn press(vk: u32) {
    lock(&INPUT).extend([Input::Key(vk, true), Input::Key(vk, false)]);
}

fn imgui_key(vk: u32) -> Option<Key> {
    Some(match VIRTUAL_KEY(vk as u16) {
        VK_TAB => Key::Tab,
        VK_LEFT => Key::LeftArrow,
        VK_RIGHT => Key::RightArrow,
        VK_UP => Key::UpArrow,
        VK_DOWN => Key::DownArrow,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_INSERT => Key::Insert,
        VK_DELETE => Key::Delete,
        VK_BACK => Key::Backspace,
        VK_RETURN => Key::Enter,
        VK_ESCAPE => Key::Escape,
        VK_SPACE => Key::Space,
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Key::LeftCtrl,
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Key::LeftShift,
        VK_MENU | VK_LMENU | VK_RMENU => Key::LeftAlt,
        VK_A => Key::A,
        VK_C => Key::C,
        VK_V => Key::V,
        VK_X => Key::X,
        VK_Y => Key::Y,
        VK_Z => Key::Z,
        _ => return None,
    })
}

#[derive(Default)]
struct View {
    input: String,
    history: Vec<String>,
    history_at: Option<usize>,
    focus: bool,
    follow: bool,
    seen: u64,
    resources: bool,
    completion: Completion,
}

struct Ui {
    ctx: imgui::Context,
    renderer: Option<Renderer>,
    failed: bool,
    last: Instant,
    was_open: bool,
    was_feeding: bool,
    view: View,
    scripts: Replay,
}

struct Cell(Ui);

// SAFETY: only the presenting thread touches the context, under the lock.
unsafe impl Send for Cell {}

static UI: Mutex<Option<Cell>> = Mutex::new(None);

impl Ui {
    /// ImGui's own font and style, grown by whole steps on screens past 1080 lines so the font stays sharp.
    fn new(height: u32) -> Self {
        let mut ctx = imgui::Context::create();
        ctx.set_ini_filename(None);
        ctx.set_log_filename(None);
        let scale = (height / 1080).max(1) as f32;
        ctx.fonts().add_font(&[FontSource::DefaultFontData {
            config: Some(FontConfig {
                size_pixels: 13.0 * scale,
                ..FontConfig::default()
            }),
        }]);
        if scale > 1.0 {
            ctx.style_mut().scale_all_sizes(scale);
        }
        ctx.io_mut()
            .backend_flags
            .insert(BackendFlags::RENDERER_HAS_VTX_OFFSET);
        Self {
            ctx,
            renderer: None,
            failed: false,
            last: Instant::now(),
            was_open: false,
            was_feeding: false,
            view: View {
                resources: true,
                ..View::default()
            },
            scripts: Replay::default(),
        }
    }
}

fn system_cursor_shown() -> bool {
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut info) }.is_ok()
        && info.flags.0 & CURSOR_SHOWING.0 != 0
        && !info.hCursor.is_invalid()
}

fn feed(ctx: &mut imgui::Context, frame: &Frame) {
    let io = ctx.io_mut();
    io.mouse_draw_cursor = frame.window.is_some() && !system_cursor_shown();
    for input in lock(&INPUT).drain(..) {
        match input {
            Input::Key(vk, down) => {
                let Some(k) = imgui_key(vk) else {
                    continue;
                };
                io.add_key_event(k, down);
                match k {
                    Key::LeftCtrl => io.add_key_event(Key::ModCtrl, down),
                    Key::LeftShift => io.add_key_event(Key::ModShift, down),
                    Key::LeftAlt => io.add_key_event(Key::ModAlt, down),
                    _ => {}
                }
            }
            Input::Char(c) => io.add_input_character(c),
            Input::Wheel(n) => io.add_mouse_wheel_event([0.0, n]),
        }
    }
    let Some(window) = frame.window else {
        return;
    };
    let (w, h) = (frame.width as f32, frame.height as f32);
    let mut point = POINT::default();
    let mut client = RECT::default();
    unsafe {
        if GetCursorPos(&mut point).is_ok()
            && ScreenToClient(window, &mut point).as_bool()
            && GetClientRect(window, &mut client).is_ok()
        {
            let cw = (client.right - client.left).max(1) as f32;
            let ch = (client.bottom - client.top).max(1) as f32;
            io.add_mouse_pos_event([point.x as f32 * w / cw, point.y as f32 * h / ch]);
        }
        let focused = GetForegroundWindow() == window;
        io.add_mouse_button_event(
            MouseButton::Left,
            focused && GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0,
        );
        io.add_mouse_button_event(
            MouseButton::Right,
            focused && GetAsyncKeyState(i32::from(VK_RBUTTON.0)) < 0,
        );
    }
}

/// No mouse over any window and no key held: what Dear ImGui is told when the input goes back to the game.
fn let_go(io: &mut imgui::Io) {
    io.mouse_draw_cursor = false;
    io.add_mouse_pos_event([-f32::MAX, -f32::MAX]);
    io.add_mouse_button_event(MouseButton::Left, false);
    io.add_mouse_button_event(MouseButton::Right, false);
    unsafe { sys::ImGuiIO_ClearInputKeys(sys::igGetIO()) };
}

/// One frame of the console and the scripts' windows over the game, recorded into the frame's command list.
pub fn render(frame: &Frame) {
    let open = super::is_open();
    let toast = if open { None } else { super::current_toast() };
    draw::set_display([frame.width as f32, frame.height as f32]);
    let lists = draw::lists();
    let drawing = lists.iter().any(|p| !p.list.cmds.is_empty());
    if !open && toast.is_none() && !drawing {
        lock(&INPUT).clear();
        TYPING.store(false, Ordering::Release);
        return;
    }
    let mut slot = lock(&UI);
    let ui = &mut slot.get_or_insert_with(|| Cell(Ui::new(frame.height))).0;
    if ui.failed {
        return;
    }
    if ui.renderer.is_none() {
        match Renderer::new(frame.device, &mut ui.ctx) {
            Ok(renderer) => ui.renderer = Some(renderer),
            Err(e) => {
                ui.failed = true;
                super::error("overlay", format!("the console cannot draw: {e}"));
                return;
            }
        }
    }
    let now = Instant::now();
    {
        let io = ui.ctx.io_mut();
        io.display_size = [frame.width as f32, frame.height as f32];
        io.delta_time = (now - ui.last).as_secs_f32().clamp(1.0 / 1000.0, 0.25);
    }
    ui.last = now;
    if open && !ui.was_open {
        ui.view.focus = true;
        ui.view.follow = true;
    }
    let feeding = takes_input();
    if feeding {
        feed(&mut ui.ctx, frame);
    } else {
        lock(&INPUT).clear();
        if ui.was_feeding {
            let_go(ui.ctx.io_mut());
        }
    }
    ui.was_open = open;
    ui.was_feeding = feeding;
    let snapshot = crate::host::snapshot();
    let Ui {
        ctx,
        renderer,
        view,
        failed,
        scripts,
        ..
    } = ui;
    let size = ctx.io().display_size;
    let imgui_frame = ctx.new_frame();
    scripts.draw(&lists);
    if open {
        draw_console(imgui_frame, view, &snapshot, size);
    } else if let Some(toast) = &toast {
        draw_toast(imgui_frame, toast);
    }
    TYPING.store(
        feeding && !open && ctx.io().want_text_input,
        Ordering::Release,
    );
    let draw_data = ctx.render();
    if let Some(r) = renderer
        && let Err(e) = r.render(frame.list, frame.format, draw_data)
    {
        *failed = true;
        super::error("overlay", format!("the console stopped drawing: {e}"));
    }
}

fn draw_console(ui: &imgui::Ui, v: &mut View, snap: &Snapshot, size: [f32; 2]) {
    let height = (size[1] * 0.45).max(200.0_f32.min(size[1]));
    let mut open = true;
    let mut below_input = None;
    ui.window("VI Scripting###console")
        .position([0.0, 0.0], Condition::FirstUseEver)
        .size([size[0], height], Condition::FirstUseEver)
        .opened(&mut open)
        .build(|| {
            status_line(ui, v, snap);
            ui.separator();
            let footer = ui.frame_height_with_spacing() + ui.clone_style().item_spacing[1];
            ui.child_window("##log")
                .size([0.0, -footer])
                .horizontal_scrollbar(true)
                .build(|| draw_log(ui, v));
            ui.separator();
            below_input = Some(input_line(ui, v, snap));
        });
    if !open {
        super::set_open(false);
        return;
    }
    if v.resources {
        draw_resources(ui, v, snap, size, height);
    }
    if let Some(at) = below_input {
        draw_suggestions(ui, v, at);
    }
}

fn status_line(ui: &imgui::Ui, v: &mut View, snap: &Snapshot) {
    let started = snap
        .resources
        .iter()
        .filter(|r| r.state == "started")
        .count();
    let tick = if crate::host::ticking() {
        "running"
    } else if crate::game::tick_hooked() {
        "waiting"
    } else {
        "off"
    };
    ui.text_disabled(format!(
        "{}   build {}   natives {}/{}   resources {started}/{}   script tick {tick}",
        crate::VERSION,
        crate::host::build(),
        crate::host::bound(),
        crate::natives::db().len(),
        snap.resources.len()
    ));
    let style = ui.clone_style();
    let width = ui.calc_text_size("Resources")[0]
        + ui.calc_text_size("Clear")[0]
        + style.frame_padding[0] * 4.0
        + style.item_spacing[0];
    ui.same_line_with_pos(ui.content_region_max()[0] - width);
    if ui.small_button("Resources") {
        v.resources = !v.resources;
    }
    ui.same_line();
    if ui.small_button("Clear") {
        super::clear();
    }
}

fn draw_log(ui: &imgui::Ui, v: &mut View) {
    let text = ui.style_color(StyleColor::Text);
    super::with_lines(|lines| {
        let clipper = ListClipper::new(lines.lines.len() as i32).begin(ui);
        for i in clipper.iter() {
            if let Some(line) = lines.lines.get(i as usize) {
                draw_line(ui, line, text);
            }
        }
        let grew = lines.total != v.seen;
        v.seen = lines.total;
        if v.follow || (grew && ui.scroll_y() >= ui.scroll_max_y() - 2.0) {
            ui.set_scroll_here_y_with_ratio(1.0);
            v.follow = false;
        }
    });
}

fn channel_label(channel: &str) -> String {
    let count = channel.chars().count();
    let shown: String = if count > CHANNEL {
        let tail: String = channel.chars().skip(count - (CHANNEL - 2)).collect();
        format!("..{tail}")
    } else {
        channel.to_owned()
    };
    format!("[{shown:>width$}]", width = CHANNEL)
}

fn draw_line(ui: &imgui::Ui, line: &Line, text: colors::Rgba) {
    ui.text_disabled(channel_label(&line.channel));
    for (i, (color, run)) in colors::segments(&line.text, colors::level(line.level, text))
        .into_iter()
        .enumerate()
    {
        if i == 0 {
            ui.same_line();
        } else {
            ui.same_line_with_spacing(0.0, 0.0);
        }
        ui.text_colored(color, run);
    }
}

fn memory(bytes: usize) -> String {
    let kib = bytes as f32 / 1024.0;
    if kib < 1024.0 {
        format!("{kib:.1} KiB")
    } else {
        format!("{:.2} MiB", kib / 1024.0)
    }
}

fn state_color(ui: &imgui::Ui, state: &str) -> colors::Rgba {
    match state {
        "started" => colors::GOOD,
        "stopped" => ui.style_color(StyleColor::TextDisabled),
        _ => colors::WARN,
    }
}

fn resource_tooltip(ui: &imgui::Ui, r: &ResourceView) {
    ui.tooltip(|| {
        ui.text(format!("{} {}", r.name, r.version));
        if !r.description.is_empty() {
            ui.text(&r.description);
        }
        if let Some(problem) = &r.problem {
            ui.text_colored(colors::BAD, problem);
        }
        if r.state == "started" {
            ui.text_disabled(format!(
                "{:.3} ms a tick on average, {:.3} ms at worst, over the last {} ticks",
                r.cpu_ms,
                r.peak_ms,
                r.history.len()
            ));
            ui.text_disabled(format!("{} script thread(s) waiting", r.threads));
        }
    });
}

fn draw_resources(ui: &imgui::Ui, v: &mut View, snap: &Snapshot, size: [f32; 2], below: f32) {
    let width = (size[0] * 0.5).clamp(420.0, 860.0).min(size[0]);
    ui.window("Resources###resources")
        .position(
            [size[0] - width - 8.0, below + 8.0],
            Condition::FirstUseEver,
        )
        .size([width, (size[1] * 0.3).max(160.0)], Condition::FirstUseEver)
        .opened(&mut v.resources)
        .build(|| {
            let total: f32 = snap.resources.iter().map(|r| r.cpu_ms).sum();
            let memory_total: usize = snap.resources.iter().map(|r| r.memory).sum();
            ui.text(format!(
                "{} resources   scripts {total:.3} ms a tick   Lua memory {}",
                snap.resources.len(),
                memory(memory_total)
            ));
            ui.same_line();
            if ui.small_button("Refresh") {
                commands::submit("refresh");
            }
            let scale = snap
                .resources
                .iter()
                .map(|r| r.peak_ms)
                .fold(0.1_f32, f32::max);
            let flags = TableFlags::ROW_BG
                | TableFlags::BORDERS_INNER_V
                | TableFlags::SIZING_FIXED_FIT
                | TableFlags::SCROLL_Y;
            let Some(_table) = ui.begin_table_with_flags("##resources", 8, flags) else {
                return;
            };
            ui.table_setup_scroll_freeze(0, 1);
            for name in [
                "Resource",
                "State",
                "CPU ms",
                "Peak",
                "Last ticks",
                "Memory",
                "Natives",
                "",
            ] {
                ui.table_setup_column(name);
            }
            ui.table_headers_row();
            let graph = [ui.calc_text_size("0000000000000")[0], ui.text_line_height()];
            for (i, r) in snap.resources.iter().enumerate() {
                let _id = ui.push_id_usize(i);
                let running = r.state == "started";
                ui.table_next_row();
                ui.table_next_column();
                ui.text(&r.name);
                if ui.is_item_hovered() {
                    resource_tooltip(ui, r);
                }
                ui.table_next_column();
                ui.text_colored(state_color(ui, r.state), r.state);
                ui.table_next_column();
                if running {
                    ui.text(format!("{:.3}", r.cpu_ms));
                    ui.table_next_column();
                    ui.text(format!("{:.3}", r.peak_ms));
                    ui.table_next_column();
                    ui.plot_lines("##cpu", &r.history)
                        .graph_size(graph)
                        .scale_min(0.0)
                        .scale_max(scale)
                        .build();
                    ui.table_next_column();
                    ui.text(memory(r.memory));
                    ui.table_next_column();
                    ui.text(format!("{:.1}", r.natives_per_tick));
                } else {
                    for _ in 0..5 {
                        ui.text_disabled("-");
                        ui.table_next_column();
                    }
                }
                if running {
                    ui.table_next_column();
                }
                let labels: &[&str] = if running {
                    &["Restart", "Stop"]
                } else {
                    &["Start"]
                };
                for (k, label) in labels.iter().enumerate() {
                    if k > 0 {
                        ui.same_line();
                    }
                    if ui.small_button(label) {
                        commands::submit(&format!("{} {}", label.to_ascii_lowercase(), r.name));
                    }
                }
            }
        });
}

struct Edits<'a> {
    history: &'a [String],
    at: &'a mut Option<usize>,
    fill: Option<String>,
}

impl InputTextCallbackHandler for Edits<'_> {
    fn on_history(&mut self, direction: HistoryDirection, mut data: TextCallbackData) {
        if self.history.is_empty() {
            return;
        }
        let last = self.history.len() - 1;
        let next = match (direction, *self.at) {
            (HistoryDirection::Up, None) => Some(last),
            (HistoryDirection::Up, Some(i)) => Some(i.saturating_sub(1)),
            (HistoryDirection::Down, Some(i)) if i < last => Some(i + 1),
            (HistoryDirection::Down, _) => None,
        };
        *self.at = next;
        data.clear();
        if let Some(i) = next {
            data.push_str(&self.history[i]);
        }
    }

    fn on_completion(&mut self, mut data: TextCallbackData) {
        if let Some(fill) = &self.fill {
            data.clear();
            data.push_str(fill);
        }
    }
}

/// Returns where the suggestions go: just under the input line.
fn input_line(ui: &imgui::Ui, v: &mut View, snap: &Snapshot) -> [f32; 2] {
    let mut names = commands::names();
    names.extend(snap.commands.iter().cloned());
    let resources: Vec<String> = snap.resources.iter().map(|r| r.name.clone()).collect();
    v.completion = complete(&v.input, &names, &resources);
    let at = ui.cursor_screen_pos();
    ui.set_next_item_width(-1.0);
    if v.focus || !ui.is_any_item_active() {
        ui.set_keyboard_focus_here();
        v.focus = false;
    }
    let edits = Edits {
        history: &v.history,
        at: &mut v.history_at,
        fill: v.completion.fill.clone(),
    };
    let entered = ui
        .input_text("##input", &mut v.input)
        .hint(HINT)
        .enter_returns_true(true)
        .callback(
            InputTextCallback::HISTORY | InputTextCallback::COMPLETION,
            edits,
        )
        .build();
    if entered {
        let line = std::mem::take(&mut v.input);
        let line = line.trim();
        if !line.is_empty() {
            if v.history.last().map(String::as_str) != Some(line) {
                v.history.push(line.to_owned());
            }
            if v.history.len() > HISTORY {
                v.history.remove(0);
            }
            commands::submit(line);
        }
        v.history_at = None;
        v.focus = true;
        v.follow = true;
    }
    [at[0], at[1] + ui.frame_height() + 4.0]
}

fn draw_suggestions(ui: &imgui::Ui, v: &View, at: [f32; 2]) {
    let shown = &v.completion.suggestions;
    if v.input.trim().is_empty() || shown.is_empty() {
        return;
    }
    if shown.len() == 1 && v.input.trim() == shown[0] {
        return;
    }
    let flags = WindowFlags::NO_DECORATION
        | WindowFlags::ALWAYS_AUTO_RESIZE
        | WindowFlags::NO_SAVED_SETTINGS
        | WindowFlags::NO_FOCUS_ON_APPEARING
        | WindowFlags::NO_NAV
        | WindowFlags::NO_INPUTS
        | WindowFlags::NO_MOVE;
    ui.window("##suggestions")
        .position(at, Condition::Always)
        .flags(flags)
        .build(|| {
            for name in shown.iter().take(SUGGESTIONS) {
                ui.text(name);
                if let Some(b) = BUILTINS.iter().find(|b| b.name == name) {
                    ui.same_line();
                    ui.text_disabled(format!("{}  {}", b.args, b.help));
                }
            }
            if shown.len() > SUGGESTIONS {
                ui.text_disabled(format!("{} more", shown.len() - SUGGESTIONS));
            }
            ui.text_disabled("Tab completes");
        });
}

fn draw_toast(ui: &imgui::Ui, (title, text, level, alpha): &(String, String, Level, f32)) {
    let _alpha = ui.push_style_var(StyleVar::Alpha(*alpha));
    let flags = WindowFlags::NO_DECORATION
        | WindowFlags::ALWAYS_AUTO_RESIZE
        | WindowFlags::NO_SAVED_SETTINGS
        | WindowFlags::NO_FOCUS_ON_APPEARING
        | WindowFlags::NO_NAV
        | WindowFlags::NO_INPUTS
        | WindowFlags::NO_MOVE;
    ui.window("##toast")
        .position([10.0, 10.0], Condition::Always)
        .flags(flags)
        .build(|| {
            let text_color = ui.style_color(StyleColor::Text);
            ui.text_colored(colors::level(*level, text_color), title);
            ui.text(text);
        });
}
