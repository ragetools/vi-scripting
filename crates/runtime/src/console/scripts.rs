//! The scripts' draw lists replayed with Dear ImGui at every frame, inside the frame the console draws in. The
//! lists come balanced from the recorder; a scope Dear ImGui does not open here skips its recorded body, and one
//! the script was told closed is closed again at once.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::{null, null_mut};

use imgui::sys;

use crate::scripting::draw::{
    self, Answer, Cmd, Delivery, EDGES, Event, Field, List, Number, Opener, Published, Query,
    Scope, Shape, Solid, Target, View,
};

const MAX_TEXT: usize = 1 << 16;
const NO_FORMAT_INT: &CStr = c"%d";
const NO_FORMAT_FLOAT: &CStr = c"%.3f";
const PLAIN: &CStr = c"%s";

fn v2([x, y]: [f32; 2]) -> sys::ImVec2 {
    sys::ImVec2 { x, y }
}

fn v4([x, y, z, w]: [f32; 4]) -> sys::ImVec4 {
    sys::ImVec4 { x, y, z, w }
}

fn ptr(text: &Option<CString>) -> *const c_char {
    text.as_ref().map_or(null(), |t| t.as_ptr())
}

struct Typed {
    buf: Vec<u8>,
    seq: u64,
    frame: u64,
}

#[derive(Default)]
struct Live {
    epoch: u64,
    seq: u64,
    frame: u64,
    values: HashMap<u64, (Answer, u64, u64)>,
    texts: HashMap<u64, Typed>,
}

/// What the presenting thread keeps for each resource between frames: the values the player is changing and
/// the text being typed, until the script has read them.
#[derive(Default)]
pub struct Replay {
    live: HashMap<String, Live>,
}

impl Replay {
    /// Inside a frame: every published list, in resource order, and what the player did delivered back.
    pub fn draw(&mut self, lists: &[Published]) {
        self.live
            .retain(|name, _| lists.iter().any(|p| &p.resource == name));
        let io = unsafe { &*sys::igGetIO() };
        let display = [io.DisplaySize.x, io.DisplaySize.y];
        draw::set_metrics(draw::Metrics {
            display,
            line_height: unsafe { sys::igGetTextLineHeight() },
            frame_height: unsafe { sys::igGetFrameHeight() },
        });
        let mut tables = HashMap::new();
        let game_view = draw::game_view(crate::game::camera::source(), display);
        for published in lists {
            if published.list.cmds.is_empty() {
                continue;
            }
            let live = self.live.entry(published.resource.clone()).or_default();
            if live.epoch != published.epoch {
                *live = Live {
                    epoch: published.epoch,
                    ..Live::default()
                };
            }
            live.frame += 1;
            let view = game_view.or_else(|| {
                published
                    .list
                    .camera
                    .as_ref()
                    .and_then(|camera| View::new(camera, display, draw::fov()))
            });
            let mut frame = Frame {
                tag: live.seq + 1,
                live,
                list: &published.list,
                view,
                tables: &mut tables,
                out: Delivery::default(),
                changed: false,
            };
            unsafe { frame.run() };
            let Frame {
                live, out, changed, ..
            } = frame;
            if changed {
                live.seq += 1;
            }
            let now = live.frame;
            live.values.retain(|_, v| v.2 == now);
            live.texts.retain(|_, t| t.frame == now);
            let delivery = Delivery {
                seq: live.seq,
                ..out
            };
            draw::deliver(&published.resource, published.epoch, delivery);
        }
    }
}

struct Frame<'a> {
    live: &'a mut Live,
    list: &'a List,
    view: Option<View>,
    tables: &'a mut HashMap<u32, i32>,
    out: Delivery,
    tag: u64,
    changed: bool,
}

/// Grows an InputText buffer as the player types, up to [`MAX_TEXT`].
unsafe extern "C" fn grow(data: *mut sys::ImGuiInputTextCallbackData) -> i32 {
    let Some(data) = (unsafe { data.as_mut() }) else {
        return 0;
    };
    if data.EventFlag != sys::ImGuiInputTextFlags_CallbackResize as i32 || data.UserData.is_null() {
        return 0;
    }
    let buf = unsafe { &mut *(data.UserData as *mut Vec<u8>) };
    let wanted = (data.BufSize.max(1) as usize).min(MAX_TEXT);
    buf.resize(wanted, 0);
    data.BufSize = wanted as i32;
    data.BufTextLen = data.BufTextLen.min(wanted as i32 - 1);
    data.Buf = buf.as_mut_ptr() as *mut c_char;
    0
}

fn text_bytes(text: &str) -> Vec<u8> {
    let mut buf: Vec<u8> = text
        .bytes()
        .filter(|b| *b != 0)
        .take(MAX_TEXT - 1)
        .collect();
    buf.push(0);
    buf
}

fn text_of(buf: &[u8]) -> String {
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

impl Frame<'_> {
    /// The widget's value: the player's when newer than what the script recorded.
    fn value(&mut self, key: u64, recorded: Answer) -> Answer {
        let seen = self.list.seen;
        let frame = self.live.frame;
        match self.live.values.get_mut(&key) {
            Some((value, seq, used)) if *seq > seen => {
                *used = frame;
                value.clone()
            }
            _ => recorded,
        }
    }

    fn changed(&mut self, key: u64, value: Answer, fired: bool) {
        self.live
            .values
            .insert(key, (value.clone(), self.tag, self.live.frame));
        self.changed = true;
        self.out.events.push((
            key,
            Event {
                value: Some(value),
                fired,
            },
        ));
    }

    fn fired(&mut self, key: u64, fired: bool) {
        if fired {
            self.out.events.push((
                key,
                Event {
                    value: None,
                    fired: true,
                },
            ));
        }
    }

    fn state(&mut self, key: u64, answer: Answer) {
        self.out.state.push((key, answer));
    }

    fn flag(&mut self, key: u64, recorded: bool) -> bool {
        match self.value(key, Answer::Bool(recorded)) {
            Answer::Bool(b) => b,
            _ => recorded,
        }
    }

    unsafe fn run(&mut self) {
        let cmds = &self.list.cmds;
        let mut i = 0;
        while let Some(cmd) = cmds.get(i) {
            i += 1;
            if let Cmd::Open { key, opener, end } = cmd {
                let opened = unsafe { self.open(*key, opener) };
                self.state(*key, Answer::Bool(opened));
                match (opened, end) {
                    (true, None) => unsafe { close(opener.scope()) },
                    (false, Some(end)) => i = end + 1,
                    _ => {}
                }
                continue;
            }
            unsafe { self.step(cmd) };
        }
    }

    unsafe fn open(&mut self, key: u64, opener: &Opener) -> bool {
        unsafe {
            match opener {
                Opener::TreeNode { label, flags } => sys::igTreeNodeEx_Str(label.as_ptr(), *flags),
                Opener::TabBar { id, flags } => sys::igBeginTabBar(id.as_ptr(), *flags),
                Opener::TabItem { label, open, flags } => self.closable(key, *open, |p| {
                    sys::igBeginTabItem(label.as_ptr(), p, *flags)
                }),
                Opener::Table {
                    id,
                    columns,
                    flags,
                    size,
                    inner_width,
                } => {
                    let table = sys::igGetID_Str(id.as_ptr());
                    if *self.tables.entry(table).or_insert(*columns) != *columns {
                        return false;
                    }
                    sys::igBeginTable(id.as_ptr(), *columns, *flags, v2(*size), *inner_width)
                }
                Opener::MenuBar => sys::igBeginMenuBar(),
                Opener::MainMenuBar => sys::igBeginMainMenuBar(),
                Opener::Menu { label, enabled } => sys::igBeginMenu(label.as_ptr(), *enabled),
                Opener::Popup { id, flags } => sys::igBeginPopup(id.as_ptr(), *flags),
                Opener::PopupModal { name, open, flags } => self.closable(key, *open, |p| {
                    sys::igBeginPopupModal(name.as_ptr(), p, *flags)
                }),
                Opener::PopupContextItem { id, flags } => {
                    sys::igBeginPopupContextItem(id.as_ptr(), *flags)
                }
                Opener::PopupContextWindow { id, flags } => {
                    sys::igBeginPopupContextWindow(ptr(id), *flags)
                }
                Opener::Combo {
                    label,
                    preview,
                    flags,
                } => sys::igBeginCombo(label.as_ptr(), preview.as_ptr(), *flags),
                Opener::ListBox { label, size } => sys::igBeginListBox(label.as_ptr(), v2(*size)),
            }
        }
    }

    /// A Begin that may show a close button: the player closing it is an event on the scope's `open` key.
    fn closable(
        &mut self,
        key: u64,
        open: Option<bool>,
        begin: impl FnOnce(*mut bool) -> bool,
    ) -> bool {
        let Some(open) = open else {
            return begin(null_mut());
        };
        let open_key = draw::key(key, "open", b"");
        let mut now = self.flag(open_key, open);
        let before = now;
        let shown = begin(&mut now);
        if now != before {
            self.changed(open_key, Answer::Bool(now), true);
        }
        shown
    }

    unsafe fn number(
        &mut self,
        key: u64,
        label: &CStr,
        value: Number,
        field: &Field,
        format: &Option<CString>,
        flags: i32,
    ) {
        let recorded = match value {
            Number::Int(v) => Answer::Int(i64::from(v)),
            Number::Float(v) => Answer::Float(f64::from(v)),
        };
        let current = self.value(key, recorded);
        let before = current.clone();
        let label = label.as_ptr();
        let (answer, fired) = unsafe {
            match (current, value) {
                (Answer::Int(v), Number::Int(_)) => {
                    let mut v = v as i32;
                    let format = format
                        .as_ref()
                        .map_or(NO_FORMAT_INT.as_ptr(), |f| f.as_ptr());
                    let int = |n: &Number| match n {
                        Number::Int(n) => *n,
                        Number::Float(n) => *n as i32,
                    };
                    let fired = match field {
                        Field::Slider { min, max } => {
                            sys::igSliderInt(label, &mut v, int(min), int(max), format, flags)
                        }
                        Field::Drag { speed, min, max } => {
                            sys::igDragInt(label, &mut v, *speed, int(min), int(max), format, flags)
                        }
                        Field::Input { step, step_fast } => {
                            sys::igInputInt(label, &mut v, int(step), int(step_fast), flags)
                        }
                    };
                    (Answer::Int(i64::from(v)), fired)
                }
                (Answer::Float(v), Number::Float(_)) => {
                    let mut v = v as f32;
                    let format = format
                        .as_ref()
                        .map_or(NO_FORMAT_FLOAT.as_ptr(), |f| f.as_ptr());
                    let float = |n: &Number| match n {
                        Number::Int(n) => *n as f32,
                        Number::Float(n) => *n,
                    };
                    let fired = match field {
                        Field::Slider { min, max } => {
                            sys::igSliderFloat(label, &mut v, float(min), float(max), format, flags)
                        }
                        Field::Drag { speed, min, max } => sys::igDragFloat(
                            label,
                            &mut v,
                            *speed,
                            float(min),
                            float(max),
                            format,
                            flags,
                        ),
                        Field::Input { step, step_fast } => sys::igInputFloat(
                            label,
                            &mut v,
                            float(step),
                            float(step_fast),
                            format,
                            flags,
                        ),
                    };
                    (Answer::Float(f64::from(v)), fired)
                }
                _ => return,
            }
        };
        if fired || answer != before {
            self.changed(key, answer, fired);
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn input_text(
        &mut self,
        key: u64,
        label: &CStr,
        hint: &Option<CString>,
        recorded: &str,
        multiline: Option<[f32; 2]>,
        flags: i32,
    ) {
        let seen = self.list.seen;
        let frame = self.live.frame;
        let typed = self.live.texts.entry(key).or_insert_with(|| Typed {
            buf: text_bytes(recorded),
            seq: 0,
            frame,
        });
        typed.frame = frame;
        if typed.seq <= seen && text_of(&typed.buf) != recorded {
            typed.buf = text_bytes(recorded);
        }
        let before = typed.buf.clone();
        let flags = flags | sys::ImGuiInputTextFlags_CallbackResize as i32;
        let data = &mut typed.buf as *mut Vec<u8> as *mut c_void;
        let size = typed.buf.len();
        let buf = typed.buf.as_mut_ptr() as *mut c_char;
        let fired = unsafe {
            match (multiline, hint) {
                (Some(area), _) => sys::igInputTextMultiline(
                    label.as_ptr(),
                    buf,
                    size,
                    v2(area),
                    flags,
                    Some(grow),
                    data,
                ),
                (None, Some(hint)) => sys::igInputTextWithHint(
                    label.as_ptr(),
                    hint.as_ptr(),
                    buf,
                    size,
                    flags,
                    Some(grow),
                    data,
                ),
                (None, None) => {
                    sys::igInputText(label.as_ptr(), buf, size, flags, Some(grow), data)
                }
            }
        };
        let Some(typed) = self.live.texts.get_mut(&key) else {
            return;
        };
        let edited = text_of(&typed.buf) != text_of(&before);
        if edited {
            typed.seq = self.tag;
        }
        if edited || fired {
            let now = text_of(&typed.buf);
            self.changed = self.changed || edited;
            self.out.events.push((
                key,
                Event {
                    value: Some(Answer::Text(now)),
                    fired,
                },
            ));
        }
    }

    unsafe fn pick(
        &mut self,
        key: u64,
        label: &CStr,
        current: i32,
        items: &[CString],
        height: i32,
        list: bool,
    ) {
        let mut now = match self.value(key, Answer::Int(i64::from(current))) {
            Answer::Int(v) => v as i32,
            _ => current,
        };
        let pointers: Vec<*const c_char> = items.iter().map(|i| i.as_ptr()).collect();
        let count = pointers.len() as i32;
        let fired = unsafe {
            if list {
                sys::igListBox_Str_arr(label.as_ptr(), &mut now, pointers.as_ptr(), count, height)
            } else {
                sys::igCombo_Str_arr(label.as_ptr(), &mut now, pointers.as_ptr(), count, height)
            }
        };
        if fired {
            self.changed(key, Answer::Int(i64::from(now)), true);
        }
    }

    unsafe fn query(&mut self, key: u64, what: &Query) {
        let pair = |f: unsafe extern "C" fn(*mut sys::ImVec2)| {
            let mut out = sys::ImVec2 { x: 0.0, y: 0.0 };
            unsafe { f(&mut out) };
            Answer::Pair([out.x, out.y])
        };
        let answer = unsafe {
            match what {
                Query::ItemHovered(flags) => Answer::Bool(sys::igIsItemHovered(*flags)),
                Query::ItemActive => Answer::Bool(sys::igIsItemActive()),
                Query::ItemFocused => Answer::Bool(sys::igIsItemFocused()),
                Query::ItemVisible => Answer::Bool(sys::igIsItemVisible()),
                Query::ItemClicked(button) => {
                    let clicked = sys::igIsItemClicked(*button);
                    self.fired(key, clicked);
                    return;
                }
                Query::ItemRectMin => pair(sys::igGetItemRectMin),
                Query::ItemRectMax => pair(sys::igGetItemRectMax),
                Query::ItemRectSize => pair(sys::igGetItemRectSize),
                Query::WindowPos => pair(sys::igGetWindowPos),
                Query::WindowSize => pair(sys::igGetWindowSize),
                Query::WindowHovered(flags) => Answer::Bool(sys::igIsWindowHovered(*flags)),
                Query::WindowFocused(flags) => Answer::Bool(sys::igIsWindowFocused(*flags)),
                Query::CursorPos => pair(sys::igGetCursorPos),
                Query::CursorScreenPos => pair(sys::igGetCursorScreenPos),
                Query::ContentRegionAvail => pair(sys::igGetContentRegionAvail),
                Query::PopupOpen(id) => Answer::Bool(sys::igIsPopupOpen(id.as_ptr(), 0)),
                Query::TextSize(text, wrap) => {
                    let mut out = sys::ImVec2 { x: 0.0, y: 0.0 };
                    sys::igCalcTextSize(&mut out, text.as_ptr(), null(), false, *wrap);
                    Answer::Pair([out.x, out.y])
                }
            }
        };
        self.state(key, answer);
    }

    unsafe fn step(&mut self, cmd: &Cmd) {
        unsafe {
            match cmd {
                Cmd::Nop | Cmd::Open { .. } => {}
                Cmd::Window {
                    key,
                    name,
                    open,
                    flags,
                } => {
                    let visible =
                        self.closable(*key, *open, |p| sys::igBegin(name.as_ptr(), p, *flags));
                    self.state(*key, Answer::Bool(visible));
                }
                Cmd::Child {
                    key,
                    id,
                    size,
                    border,
                    flags,
                } => {
                    let visible = sys::igBeginChild_Str(id.as_ptr(), v2(*size), *border, *flags);
                    self.state(*key, Answer::Bool(visible));
                }
                Cmd::Group => sys::igBeginGroup(),
                Cmd::Disabled(disabled) => sys::igBeginDisabled(*disabled),
                Cmd::Tooltip => sys::igBeginTooltip(),
                Cmd::Close(scope) => close(*scope),
                Cmd::NextWindowPos { at, cond, pivot } => {
                    sys::igSetNextWindowPos(v2(*at), *cond, v2(*pivot))
                }
                Cmd::NextWindowSize { size, cond } => sys::igSetNextWindowSize(v2(*size), *cond),
                Cmd::NextWindowBgAlpha(alpha) => sys::igSetNextWindowBgAlpha(*alpha),
                Cmd::NextItemWidth(width) => sys::igSetNextItemWidth(*width),
                Cmd::NextItemOpen { open, cond } => sys::igSetNextItemOpen(*open, *cond),
                Cmd::PushStyleColor(index, color) => sys::igPushStyleColor_Vec4(*index, v4(*color)),
                Cmd::PopStyleColor(count) => sys::igPopStyleColor(*count),
                Cmd::PushStyleVar(index, value, true) => {
                    sys::igPushStyleVar_Vec2(*index, v2(*value))
                }
                Cmd::PushStyleVar(index, value, false) => {
                    sys::igPushStyleVar_Float(*index, value[0])
                }
                Cmd::PopStyleVar(count) => sys::igPopStyleVar(*count),
                Cmd::PushId(id) => sys::igPushID_Str(id.as_ptr()),
                Cmd::PopId => sys::igPopID(),
                Cmd::PushItemWidth(width) => sys::igPushItemWidth(*width),
                Cmd::PopItemWidth => sys::igPopItemWidth(),
                Cmd::PushTextWrapPos(at) => sys::igPushTextWrapPos(*at),
                Cmd::PopTextWrapPos => sys::igPopTextWrapPos(),
                Cmd::Text(text) => sys::igTextUnformatted(text.as_ptr(), null()),
                Cmd::TextColored(color, text) => {
                    sys::igTextColored(v4(*color), PLAIN.as_ptr(), text.as_ptr())
                }
                Cmd::TextWrapped(text) => sys::igTextWrapped(PLAIN.as_ptr(), text.as_ptr()),
                Cmd::TextDisabled(text) => sys::igTextDisabled(PLAIN.as_ptr(), text.as_ptr()),
                Cmd::LabelText(label, text) => {
                    sys::igLabelText(label.as_ptr(), PLAIN.as_ptr(), text.as_ptr())
                }
                Cmd::BulletText(text) => sys::igBulletText(PLAIN.as_ptr(), text.as_ptr()),
                Cmd::Bullet => sys::igBullet(),
                Cmd::Button { key, label, size } => {
                    let fired = sys::igButton(label.as_ptr(), v2(*size));
                    self.fired(*key, fired);
                }
                Cmd::SmallButton { key, label } => {
                    let fired = sys::igSmallButton(label.as_ptr());
                    self.fired(*key, fired);
                }
                Cmd::InvisibleButton { key, id, size } => {
                    let fired = sys::igInvisibleButton(id.as_ptr(), v2(*size), 0);
                    self.fired(*key, fired);
                }
                Cmd::ArrowButton { key, id, dir } => {
                    let fired = sys::igArrowButton(id.as_ptr(), *dir);
                    self.fired(*key, fired);
                }
                Cmd::Checkbox { key, label, value } => {
                    let mut now = self.flag(*key, *value);
                    if sys::igCheckbox(label.as_ptr(), &mut now) {
                        self.changed(*key, Answer::Bool(now), true);
                    }
                }
                Cmd::RadioButton { key, label, active } => {
                    let fired = sys::igRadioButton_Bool(label.as_ptr(), *active);
                    self.fired(*key, fired);
                }
                Cmd::Selectable {
                    key,
                    label,
                    selected,
                    flags,
                    size,
                } => {
                    let fired =
                        sys::igSelectable_Bool(label.as_ptr(), *selected, *flags, v2(*size));
                    self.fired(*key, fired);
                }
                Cmd::MenuItem {
                    key,
                    label,
                    shortcut,
                    selected,
                    enabled,
                } => {
                    let fired =
                        sys::igMenuItem_Bool(label.as_ptr(), ptr(shortcut), *selected, *enabled);
                    self.fired(*key, fired);
                }
                Cmd::Header {
                    key,
                    label,
                    flags,
                    collapsing,
                } => {
                    let open = if *collapsing {
                        sys::igCollapsingHeader_TreeNodeFlags(label.as_ptr(), *flags)
                    } else {
                        sys::igTreeNodeEx_Str(label.as_ptr(), *flags)
                    };
                    self.state(*key, Answer::Bool(open));
                }
                Cmd::Number {
                    key,
                    label,
                    value,
                    field,
                    format,
                    flags,
                } => self.number(*key, label, *value, field, format, *flags),
                Cmd::InputText {
                    key,
                    label,
                    hint,
                    text,
                    multiline,
                    flags,
                } => self.input_text(*key, label, hint, text, *multiline, *flags),
                Cmd::Combo {
                    key,
                    label,
                    current,
                    items,
                    height,
                } => self.pick(*key, label, *current, items, *height, false),
                Cmd::ListBox {
                    key,
                    label,
                    current,
                    items,
                    height,
                } => self.pick(*key, label, *current, items, *height, true),
                Cmd::ColorEdit {
                    key,
                    label,
                    color,
                    alpha,
                    flags,
                } => {
                    let mut now = match self.value(*key, Answer::Color(*color)) {
                        Answer::Color(c) => c,
                        _ => *color,
                    };
                    let fired = if *alpha {
                        sys::igColorEdit4(label.as_ptr(), now.as_mut_ptr(), *flags)
                    } else {
                        sys::igColorEdit3(label.as_ptr(), now.as_mut_ptr(), *flags)
                    };
                    if fired {
                        self.changed(*key, Answer::Color(now), true);
                    }
                }
                Cmd::ProgressBar {
                    fraction,
                    size,
                    overlay,
                } => sys::igProgressBar(*fraction, v2(*size), ptr(overlay)),
                Cmd::Plot {
                    label,
                    values,
                    overlay,
                    scale,
                    size,
                    histogram,
                } => {
                    let plot = if *histogram {
                        sys::igPlotHistogram_FloatPtr
                    } else {
                        sys::igPlotLines_FloatPtr
                    };
                    plot(
                        label.as_ptr(),
                        values.as_ptr(),
                        values.len() as i32,
                        0,
                        ptr(overlay),
                        scale[0],
                        scale[1],
                        v2(*size),
                        size_of::<f32>() as i32,
                    );
                }
                Cmd::Separator => sys::igSeparator(),
                Cmd::SameLine(offset, spacing) => sys::igSameLine(*offset, *spacing),
                Cmd::NewLine => sys::igNewLine(),
                Cmd::Spacing => sys::igSpacing(),
                Cmd::Dummy(size) => sys::igDummy(v2(*size)),
                Cmd::Indent(width) => sys::igIndent(*width),
                Cmd::Unindent(width) => sys::igUnindent(*width),
                Cmd::AlignTextToFramePadding => sys::igAlignTextToFramePadding(),
                Cmd::SetCursorPos(at) => sys::igSetCursorPos(v2(*at)),
                Cmd::TableNextRow(flags, height) => sys::igTableNextRow(*flags, *height),
                Cmd::TableNextColumn => {
                    sys::igTableNextColumn();
                }
                Cmd::TableSetColumnIndex(column) => {
                    sys::igTableSetColumnIndex(*column);
                }
                Cmd::TableSetupColumn(label, flags, width) => {
                    sys::igTableSetupColumn(label.as_ptr(), *flags, *width, 0)
                }
                Cmd::TableSetupScrollFreeze(columns, rows) => {
                    sys::igTableSetupScrollFreeze(*columns, *rows)
                }
                Cmd::TableHeadersRow => sys::igTableHeadersRow(),
                Cmd::OpenPopup(id, flags) => sys::igOpenPopup_Str(id.as_ptr(), *flags),
                Cmd::CloseCurrentPopup => sys::igCloseCurrentPopup(),
                Cmd::SetTooltip(text) => sys::igSetTooltip(PLAIN.as_ptr(), text.as_ptr()),
                Cmd::Query(key, what) => self.query(*key, what),
                Cmd::Draw(target, color, shape) => paint(target_list(*target), *color, shape),
                Cmd::World(color, solid) => {
                    if let Some(view) = self.view {
                        world(&view, *color, solid);
                    }
                }
            }
        }
    }
}

unsafe fn close(scope: Scope) {
    unsafe {
        match scope {
            Scope::Window => sys::igEnd(),
            Scope::Child => sys::igEndChild(),
            Scope::Group => sys::igEndGroup(),
            Scope::Disabled => sys::igEndDisabled(),
            Scope::Tooltip => sys::igEndTooltip(),
            Scope::TreeNode => sys::igTreePop(),
            Scope::TabBar => sys::igEndTabBar(),
            Scope::TabItem => sys::igEndTabItem(),
            Scope::Table => sys::igEndTable(),
            Scope::MenuBar => sys::igEndMenuBar(),
            Scope::MainMenuBar => sys::igEndMainMenuBar(),
            Scope::Menu => sys::igEndMenu(),
            Scope::Popup => sys::igEndPopup(),
            Scope::Combo => sys::igEndCombo(),
            Scope::ListBox => sys::igEndListBox(),
        }
    }
}

unsafe fn target_list(target: Target) -> *mut sys::ImDrawList {
    unsafe {
        match target {
            Target::Foreground => sys::igGetForegroundDrawList(),
            Target::Background => sys::igGetBackgroundDrawList(),
            Target::Window => sys::igGetWindowDrawList(),
        }
    }
}

const OUTLINE: [[f32; 2]; 8] = [
    [-1.0, -1.0],
    [0.0, -1.0],
    [1.0, -1.0],
    [-1.0, 0.0],
    [1.0, 0.0],
    [-1.0, 1.0],
    [0.0, 1.0],
    [1.0, 1.0],
];

unsafe fn label(
    list: *mut sys::ImDrawList,
    at: [f32; 2],
    color: u32,
    text: &CStr,
    size: f32,
    center: bool,
    outline: bool,
) {
    unsafe {
        let font = sys::igGetFont();
        let size = if size > 0.0 {
            size
        } else {
            sys::igGetFontSize()
        };
        let mut at = at;
        if center {
            let mut extent = sys::ImVec2 { x: 0.0, y: 0.0 };
            sys::ImFont_CalcTextSizeA(
                &mut extent,
                font,
                size,
                f32::MAX,
                0.0,
                text.as_ptr(),
                null(),
                null_mut(),
            );
            at = [at[0] - extent.x / 2.0, at[1] - extent.y / 2.0];
        }
        if outline {
            let shadow = color & 0xFF00_0000;
            for [dx, dy] in OUTLINE {
                sys::ImDrawList_AddText_FontPtr(
                    list,
                    font,
                    size,
                    v2([at[0] + dx, at[1] + dy]),
                    shadow,
                    text.as_ptr(),
                    null(),
                    0.0,
                    null(),
                );
            }
        }
        sys::ImDrawList_AddText_FontPtr(
            list,
            font,
            size,
            v2(at),
            color,
            text.as_ptr(),
            null(),
            0.0,
            null(),
        );
    }
}

unsafe fn paint(list: *mut sys::ImDrawList, color: u32, shape: &Shape) {
    if list.is_null() {
        return;
    }
    unsafe {
        match shape {
            Shape::Line { a, b, thickness } => {
                sys::ImDrawList_AddLine(list, v2(*a), v2(*b), color, *thickness)
            }
            Shape::Rect {
                a,
                b,
                rounding,
                filled: true,
                ..
            } => sys::ImDrawList_AddRectFilled(list, v2(*a), v2(*b), color, *rounding, 0),
            Shape::Rect {
                a,
                b,
                rounding,
                thickness,
                filled: false,
            } => sys::ImDrawList_AddRect(list, v2(*a), v2(*b), color, *rounding, 0, *thickness),
            Shape::Circle {
                center,
                radius,
                segments,
                thickness,
                filled,
            } => {
                if *filled {
                    sys::ImDrawList_AddCircleFilled(list, v2(*center), *radius, color, *segments)
                } else {
                    sys::ImDrawList_AddCircle(
                        list,
                        v2(*center),
                        *radius,
                        color,
                        *segments,
                        *thickness,
                    )
                }
            }
            Shape::Triangle {
                a,
                b,
                c,
                thickness,
                filled,
            } => {
                if *filled {
                    sys::ImDrawList_AddTriangleFilled(list, v2(*a), v2(*b), v2(*c), color)
                } else {
                    sys::ImDrawList_AddTriangle(list, v2(*a), v2(*b), v2(*c), color, *thickness)
                }
            }
            Shape::Text {
                at,
                text,
                size,
                center,
                outline,
            } => label(list, *at, color, text, *size, *center, *outline),
            Shape::Polyline {
                points,
                closed,
                thickness,
            } => sys::ImDrawList_AddPolyline(
                list,
                points.as_ptr() as *const sys::ImVec2,
                points.len() as i32,
                color,
                i32::from(*closed),
                *thickness,
            ),
        }
    }
}

unsafe fn world(view: &View, color: u32, solid: &Solid) {
    unsafe {
        let list = sys::igGetForegroundDrawList();
        if list.is_null() {
            return;
        }
        match solid {
            Solid::Line { a, b, thickness } => {
                if let Some((a, b)) = view.segment(*a, *b) {
                    sys::ImDrawList_AddLine(list, v2(a), v2(b), color, *thickness);
                }
            }
            Solid::Box { corners, thickness } => {
                for (i, j) in EDGES {
                    if let Some((a, b)) = view.segment(corners[i], corners[j]) {
                        sys::ImDrawList_AddLine(list, v2(a), v2(b), color, *thickness);
                    }
                }
            }
            Solid::Text { at, text, size } => {
                if let Some(at) = view.project(*at) {
                    label(list, at, color, text, *size, true, true);
                }
            }
        }
    }
}
