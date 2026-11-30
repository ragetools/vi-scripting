//! The `ImGui` and `Draw` tables. Calls made during a script tick record into the resource's draw list, published
//! at the end of the tick and replayed by the presenting thread at every frame until the next one. What the player
//! does comes back at the next tick, and layout queries answer with the previous frame's value. Nesting is checked
//! as calls come, so a misuse is a Lua error at the script's line and the replay only ever gets balanced lists.

use crate::game::camera::Source;
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Arc;

use ::imgui::sys;
use mlua::{Function, IntoLuaMulti, Lua, MultiValue, Table, Value as LuaValue};

use super::api::{failed, ok};
use super::types::{Entity, Vector3};
use super::{Shared, lock};
use crate::scripting::draw::{
    self, Answer, Camera, Cmd, Event, Field, List, Number, Opener, Query, Scope, Shape, Solid,
    Target, View, key as hash,
};

type Ret = Result<MultiValue, String>;
type Api = fn(&mut Call) -> Ret;

const COLOR: usize = 0;
const VAR: usize = 1;
const ID: usize = 2;
const WIDTH: usize = 3;
const WRAP: usize = 4;
const STACKS: [&str; 5] = [
    "PushStyleColor",
    "PushStyleVar",
    "PushID",
    "PushItemWidth",
    "PushTextWrapPos",
];

const MAX_ITEMS: usize = 10_000;
const MAX_PLOT: usize = 100_000;
const MAX_COMMANDS: usize = 250_000;
const LIMIT: f64 = 1.0e6;

/// The part of a label Dear ImGui takes its ID from: all of it, or what follows `###`.
fn id_part(label: &str) -> &[u8] {
    match label.find("###") {
        Some(at) => &label.as_bytes()[at..],
        None => label.as_bytes(),
    }
}

fn text(value: impl Into<Vec<u8>>) -> CString {
    let mut bytes = value.into();
    bytes.retain(|b| *b != 0);
    CString::new(bytes).unwrap_or_default()
}

fn is_window(scope: Scope) -> bool {
    matches!(
        scope,
        Scope::Window
            | Scope::Child
            | Scope::Tooltip
            | Scope::Popup
            | Scope::Menu
            | Scope::Combo
            | Scope::ListBox
            | Scope::MainMenuBar
    )
}

/// Windows Dear ImGui always ends: colors and style variables pushed before them may be popped inside.
fn is_relaxed(scope: Scope) -> bool {
    matches!(scope, Scope::Window | Scope::Child | Scope::Tooltip)
}

fn is_boundary(scope: Scope) -> bool {
    !matches!(scope, Scope::TreeNode | Scope::Group | Scope::Disabled)
}

fn begin_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Window => "Begin",
        Scope::Child => "BeginChild",
        Scope::Group => "BeginGroup",
        Scope::Disabled => "BeginDisabled",
        Scope::Tooltip => "BeginTooltip",
        Scope::TreeNode => "TreeNode",
        Scope::TabBar => "BeginTabBar",
        Scope::TabItem => "BeginTabItem",
        Scope::Table => "BeginTable",
        Scope::MenuBar => "BeginMenuBar",
        Scope::MainMenuBar => "BeginMainMenuBar",
        Scope::Menu => "BeginMenu",
        Scope::Popup => "BeginPopup",
        Scope::Combo => "BeginCombo",
        Scope::ListBox => "BeginListBox",
    }
}

fn end_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Window => "End",
        Scope::Child => "EndChild",
        Scope::Group => "EndGroup",
        Scope::Disabled => "EndDisabled",
        Scope::Tooltip => "EndTooltip",
        Scope::TreeNode => "TreePop",
        Scope::TabBar => "EndTabBar",
        Scope::TabItem => "EndTabItem",
        Scope::Table => "EndTable",
        Scope::MenuBar => "EndMenuBar",
        Scope::MainMenuBar => "EndMainMenuBar",
        Scope::Menu => "EndMenu",
        Scope::Popup => "EndPopup",
        Scope::Combo => "EndCombo",
        Scope::ListBox => "EndListBox",
    }
}

struct TableState {
    columns: i32,
    flags: i32,
    declared: i32,
    locked: bool,
}

struct Opened {
    scope: Scope,
    at: usize,
    begin: [u32; 5],
    floor: [u32; 5],
    location: String,
    table: Option<TableState>,
}

struct Level {
    seed: u64,
    items: u32,
}

/// One resource's draw list being recorded, and what the presenting thread answered for the last one.
pub struct Recorder {
    cmds: Vec<Cmd>,
    opened: Vec<Opened>,
    levels: Vec<Level>,
    counts: [u32; 5],
    last_item: u64,
    next_window: Vec<usize>,
    next_item: Option<usize>,
    state: HashMap<u64, Answer>,
    events: HashMap<u64, Event>,
    seen: u64,
    camera: Option<Result<Camera, String>>,
    models: HashMap<u32, ([f32; 3], [f32; 3])>,
    broken: bool,
    interactive: bool,
    used: bool,
    published: bool,
    reported: Option<String>,
}

impl Default for Recorder {
    fn default() -> Self {
        Self {
            cmds: Vec::new(),
            opened: Vec::new(),
            levels: vec![Level { seed: 0, items: 0 }],
            counts: [0; 5],
            last_item: 0,
            next_window: Vec::new(),
            next_item: None,
            state: HashMap::new(),
            events: HashMap::new(),
            seen: 0,
            camera: None,
            models: HashMap::new(),
            broken: false,
            interactive: false,
            used: false,
            published: false,
            reported: None,
        }
    }
}

impl Recorder {
    /// The start of a script tick: what the player did since the last one.
    pub fn begin_tick(&mut self, resource: &str) {
        if !self.used {
            return;
        }
        let taken = draw::take(resource);
        if taken.delivered {
            self.state = taken.state;
        }
        self.events = taken.events;
        self.seen = taken.seq;
    }

    /// The end of a script tick: the list is published, or withdrawn when the tick left it broken. Returns
    /// what to report.
    pub fn finish_tick(&mut self, resource: &str) -> Option<String> {
        if !self.used {
            return None;
        }
        let problem = self
            .unclosed("the end of the tick")
            .and_then(|p| self.first_report(p));
        let broken = self.broken || problem.is_some();
        self.next_item = None;
        for at in std::mem::take(&mut self.next_window) {
            self.cmds[at] = Cmd::Nop;
        }
        let cmds = std::mem::take(&mut self.cmds);
        let camera = self.camera.take().and_then(Result::ok);
        self.reset();
        if broken {
            draw::withdraw(resource);
            self.published = false;
            return problem;
        }
        if cmds.is_empty() && !self.published {
            return None;
        }
        self.published = !cmds.is_empty();
        self.reported = None;
        draw::publish(
            resource,
            List {
                cmds,
                seen: self.seen,
                camera,
            },
            self.interactive,
        );
        None
    }

    fn reset(&mut self) {
        self.cmds.clear();
        self.opened.clear();
        self.levels.truncate(1);
        if let Some(root) = self.levels.first_mut() {
            root.items = 0;
        }
        self.counts = [0; 5];
        self.last_item = 0;
        self.next_window.clear();
        self.next_item = None;
        self.broken = false;
    }

    /// `problem` when it is not the one reported last: a script that keeps making the same mistake at every
    /// tick is told once.
    pub fn first_report(&mut self, problem: String) -> Option<String> {
        if self.reported.as_ref() == Some(&problem) {
            return None;
        }
        self.reported = Some(problem.clone());
        Some(problem)
    }

    pub fn depth(&self) -> usize {
        self.opened.len()
    }

    /// The scope left open, as the error to give, when there is one.
    pub fn unclosed(&self, before: &str) -> Option<String> {
        self.opened.last().map(|o| {
            format!(
                "ImGui.{} at {} has no ImGui.{} before {before}",
                begin_name(o.scope),
                o.location,
                end_name(o.scope)
            )
        })
    }

    /// A thread of the resource failed: nothing it drew this tick is shown, and its last list goes at once.
    pub fn fail(&mut self, resource: &str) {
        if !self.used {
            return;
        }
        self.reset();
        self.broken = true;
        self.published = false;
        draw::withdraw(resource);
    }

    fn seed(&self) -> u64 {
        self.levels.last().map_or(0, |l| l.seed)
    }

    fn key(&self, tag: &str, label: &str) -> u64 {
        hash(self.seed(), tag, id_part(label))
    }

    fn in_window(&self) -> bool {
        self.opened.iter().any(|o| is_window(o.scope))
    }

    fn boundary(&self) -> Option<&Opened> {
        self.opened.iter().rev().find(|o| is_boundary(o.scope))
    }

    fn ready(&self, needs_window: bool, window_begin: bool) -> Result<(), String> {
        if !self.next_window.is_empty() && !window_begin {
            return Err("SetNextWindowPos, SetNextWindowSize and SetNextWindowBgAlpha go right before \
                        the window they set (Begin, BeginChild, BeginPopup, BeginPopupModal, BeginCombo, \
                        BeginTooltip)"
                .into());
        }
        if needs_window && !self.in_window() {
            return Err("needs a window: call it between ImGui.Begin and ImGui.End".into());
        }
        Ok(())
    }

    fn push(&mut self, cmd: Cmd) -> usize {
        self.cmds.push(cmd);
        self.cmds.len() - 1
    }

    fn mark_item(&mut self, key: Option<u64>) {
        self.next_item = None;
        let seed = self.seed();
        if let Some(level) = self.levels.last_mut() {
            level.items += 1;
            self.last_item = key.unwrap_or_else(|| hash(seed, "item", &level.items.to_le_bytes()));
        }
    }

    /// A widget, or anything Dear ImGui lays out as an item.
    fn item(&mut self, key: Option<u64>, cmd: Cmd) -> Result<(), String> {
        self.ready(true, false)?;
        self.push(cmd);
        self.mark_item(key);
        Ok(())
    }

    fn plain(&mut self, needs_window: bool, cmd: Cmd) -> Result<(), String> {
        self.ready(needs_window, false)?;
        self.push(cmd);
        Ok(())
    }

    fn floor(&self, relaxed: bool) -> [u32; 5] {
        let mut floor = self.counts;
        if relaxed {
            let outer = self.opened.last().map_or([0; 5], |o| o.floor);
            floor[COLOR] = outer[COLOR];
            floor[VAR] = outer[VAR];
        }
        floor
    }

    fn enter(&mut self, scope: Scope, at: usize, seed: u64, location: String) {
        self.opened.push(Opened {
            scope,
            at,
            begin: self.counts,
            floor: self.floor(is_relaxed(scope)),
            location,
            table: None,
        });
        let items = match scope {
            Scope::Group | Scope::Disabled => self.levels.last().map_or(0, |l| l.items),
            _ => 0,
        };
        self.levels.push(Level { seed, items });
    }

    /// A scope Dear ImGui always opens and always closes.
    fn begin(
        &mut self,
        scope: Scope,
        seed: u64,
        location: String,
        needs_window: bool,
        cmd: Cmd,
    ) -> Result<(), String> {
        let window_begin = matches!(scope, Scope::Window | Scope::Child | Scope::Tooltip);
        self.ready(needs_window, window_begin)?;
        let at = self.push(cmd);
        self.next_window.clear();
        if scope == Scope::Child {
            self.mark_item(Some(seed));
        }
        self.enter(scope, at, seed, location);
        Ok(())
    }

    /// A scope that opens only when Dear ImGui says so: `opened` is what the script was told, the last frame's
    /// answer. Told closed, it records no body and the replay closes it at once if it opens.
    #[allow(clippy::too_many_arguments)]
    fn open(
        &mut self,
        key: u64,
        opener: Opener,
        opened: bool,
        location: String,
        needs_window: bool,
        window_begin: bool,
        item: bool,
    ) -> Result<(), String> {
        self.ready(needs_window, window_begin)?;
        let scope = opener.scope();
        let table = match &opener {
            Opener::Table { columns, flags, .. } => Some(TableState {
                columns: *columns,
                flags: *flags,
                declared: 0,
                locked: false,
            }),
            _ => None,
        };
        let at = self.push(Cmd::Open {
            key,
            opener,
            end: None,
        });
        if window_begin {
            self.next_window.clear();
        }
        if item {
            self.mark_item(Some(key));
        }
        if opened {
            self.enter(scope, at, key, location);
            if let Some(top) = self.opened.last_mut() {
                top.table = table;
            }
        }
        Ok(())
    }

    fn close(&mut self, scope: Scope) -> Result<(), String> {
        self.ready(false, false)?;
        let Some(top) = self.opened.last() else {
            return Err(format!("no ImGui.{} is open", begin_name(scope)));
        };
        if top.scope != scope {
            return Err(format!(
                "the innermost open scope is ImGui.{} at {}: close it with ImGui.{} first",
                begin_name(top.scope),
                top.location,
                end_name(top.scope)
            ));
        }
        for (k, what) in STACKS.iter().enumerate() {
            let leaked = if is_relaxed(scope) && (k == COLOR || k == VAR) {
                self.counts[k] > top.begin[k]
            } else {
                self.counts[k] != top.begin[k]
            };
            if leaked {
                return Err(format!(
                    "a {what} made since ImGui.{} at {} is not popped",
                    begin_name(scope),
                    top.location
                ));
            }
        }
        if let Some(at) = self.next_item.take() {
            self.cmds[at] = Cmd::Nop;
        }
        let at = top.at;
        self.opened.pop();
        let level = self.levels.pop();
        if let (Scope::Group | Scope::Disabled, Some(level), Some(outer)) =
            (scope, level, self.levels.last_mut())
        {
            outer.items = level.items;
        }
        let end = self.push(Cmd::Close(scope));
        if let Some(Cmd::Open { end: slot, .. }) = self.cmds.get_mut(at) {
            *slot = Some(end);
        }
        Ok(())
    }

    fn pushed(&mut self, stack: usize, needs_window: bool, cmd: Cmd) -> Result<(), String> {
        self.plain(needs_window, cmd)?;
        self.counts[stack] += 1;
        Ok(())
    }

    fn popped(
        &mut self,
        stack: usize,
        count: u32,
        needs_window: bool,
        cmd: Cmd,
    ) -> Result<(), String> {
        self.ready(needs_window, false)?;
        let floor = self.opened.last().map_or(0, |o| o.floor[stack]);
        if self.counts[stack] < floor + count {
            let left = self.counts[stack].saturating_sub(floor);
            return Err(format!(
                "pops {count} but only {left} {} made in this scope {} left to pop",
                STACKS[stack],
                if left == 1 { "is" } else { "are" }
            ));
        }
        self.push(cmd);
        self.counts[stack] -= count;
        Ok(())
    }

    fn table(&mut self) -> Result<&mut TableState, String> {
        let in_table = self.boundary().is_some_and(|o| o.scope == Scope::Table);
        if !in_table {
            return Err(
                "needs a table: call it between ImGui.BeginTable and ImGui.EndTable".into(),
            );
        }
        self.opened
            .iter_mut()
            .rev()
            .find(|o| is_boundary(o.scope))
            .and_then(|o| o.table.as_mut())
            .ok_or_else(|| "needs a table".to_owned())
    }

    fn flag(&self, key: u64, default: bool) -> bool {
        match self.state.get(&key) {
            Some(Answer::Bool(b)) => *b,
            _ => default,
        }
    }

    fn event(&mut self, key: u64) -> Event {
        self.events.remove(&key).unwrap_or_default()
    }

    fn camera(&mut self, shared: &Shared) -> Result<Camera, String> {
        let camera = self.camera.get_or_insert_with(|| {
            for _ in 0..3 {
                shared.count_native();
            }
            draw::read_camera(shared.registry.natives.as_ref())
        });
        camera.clone()
    }
}

struct Args {
    values: Vec<LuaValue>,
    at: usize,
}

impl Args {
    fn next(&mut self) -> LuaValue {
        let value = self.values.get(self.at).cloned().unwrap_or(LuaValue::Nil);
        self.at += 1;
        value
    }

    fn peek_nil(&self) -> bool {
        self.values.get(self.at).is_none_or(LuaValue::is_nil)
    }

    fn wrong(&self, wanted: &str, got: &LuaValue) -> String {
        format!(
            "argument {}: expected {wanted}, got {}",
            self.at,
            got.type_name()
        )
    }

    fn string(&mut self) -> Result<String, String> {
        match self.next() {
            LuaValue::String(s) => Ok(s.to_string_lossy()),
            v @ (LuaValue::Integer(_) | LuaValue::Number(_)) => {
                v.to_string().map_err(|e| e.to_string())
            }
            other => Err(self.wrong("a string", &other)),
        }
    }

    fn opt_string(&mut self) -> Result<Option<String>, String> {
        if self.peek_nil() {
            self.at += 1;
            return Ok(None);
        }
        self.string().map(Some)
    }

    fn label(&mut self) -> Result<(String, CString), String> {
        let label = self.string()?;
        let c = text(label.as_str());
        Ok((label, c))
    }

    fn number(&mut self) -> Result<f64, String> {
        let value = self.next();
        let n = match value {
            LuaValue::Integer(i) => i as f64,
            LuaValue::Number(n) => n,
            ref other => return Err(self.wrong("a number", other)),
        };
        if !n.is_finite() {
            return Err(format!("argument {}: {n} is not a finite number", self.at));
        }
        Ok(n)
    }

    fn opt_number(&mut self, default: f64) -> Result<f64, String> {
        if self.peek_nil() {
            self.at += 1;
            return Ok(default);
        }
        self.number()
    }

    fn float(&mut self) -> Result<f32, String> {
        Ok(self.number()?.clamp(-LIMIT, LIMIT) as f32)
    }

    fn opt_float(&mut self, default: f32) -> Result<f32, String> {
        Ok(self.opt_number(f64::from(default))?.clamp(-LIMIT, LIMIT) as f32)
    }

    fn int(&mut self) -> Result<i64, String> {
        let at = self.at + 1;
        let n = self.number()?;
        if n.fract() != 0.0 {
            return Err(format!("argument {at}: expected an integer, got {n}"));
        }
        Ok(n as i64)
    }

    fn opt_int(&mut self, default: i64) -> Result<i64, String> {
        if self.peek_nil() {
            self.at += 1;
            return Ok(default);
        }
        self.int()
    }

    fn boolean(&mut self) -> Result<bool, String> {
        match self.next() {
            LuaValue::Boolean(b) => Ok(b),
            other => Err(self.wrong("a boolean", &other)),
        }
    }

    fn opt_bool(&mut self) -> Result<Option<bool>, String> {
        if self.peek_nil() {
            self.at += 1;
            return Ok(None);
        }
        self.boolean().map(Some)
    }

    fn flags(&mut self, allowed: i32, kind: &str) -> Result<i32, String> {
        let flags = self.opt_int(0)?;
        let at = self.at;
        let flags = i32::try_from(flags)
            .ok()
            .filter(|f| f & !allowed == 0)
            .ok_or_else(|| format!("argument {at}: {flags:#x} is not a set of ImGui.{kind}"))?;
        Ok(flags)
    }

    fn cond(&mut self) -> Result<i32, String> {
        let cond = self.opt_int(0)?;
        if !matches!(cond, 0 | 1 | 2 | 4 | 8) {
            return Err(format!(
                "argument {}: {cond} is not one ImGui.Cond",
                self.at
            ));
        }
        Ok(cond as i32)
    }

    fn pair(&mut self) -> Result<[f32; 2], String> {
        Ok([self.float()?, self.float()?])
    }

    fn opt_pair(&mut self) -> Result<[f32; 2], String> {
        Ok([self.opt_float(0.0)?, self.opt_float(0.0)?])
    }

    fn color(&mut self) -> Result<([f32; 4], bool), String> {
        let value = self.next();
        color_of(&value).ok_or_else(|| {
            self.wrong(
                "a color (0xAARRGGBB, or an {r, g, b, a} table of 0-255)",
                &value,
            )
        })
    }

    fn vector(&mut self) -> Result<[f32; 3], String> {
        let value = self.next();
        vector_of(&value).ok_or_else(|| self.wrong("a vector3 or an {x, y, z} table", &value))
    }

    fn table(&mut self) -> Result<Table, String> {
        match self.next() {
            LuaValue::Table(t) => Ok(t),
            other => Err(self.wrong("a table", &other)),
        }
    }

    fn entity(&mut self) -> Result<Entity, String> {
        let value = self.next();
        match &value {
            LuaValue::UserData(ud) => ud.borrow::<Entity>().ok().map(|e| *e),
            _ => None,
        }
        .ok_or_else(|| self.wrong("an entity", &value))
    }
}

/// A color from `0xAARRGGBB` or `{r, g, b, a}` (0-255, `a` 255 when left out); true when it came as a table.
fn color_of(value: &LuaValue) -> Option<([f32; 4], bool)> {
    match value {
        LuaValue::Integer(i) => {
            let c = u32::try_from(*i).ok()?;
            let channel = |shift: u32| ((c >> shift) & 0xFF) as f32 / 255.0;
            Some(([channel(16), channel(8), channel(0), channel(24)], false))
        }
        LuaValue::Number(n) if n.fract() == 0.0 => color_of(&LuaValue::Integer(*n as i64)),
        LuaValue::Table(t) => {
            let channel = |i: i64| -> Option<f32> {
                match t.raw_get::<LuaValue>(i).ok()? {
                    LuaValue::Integer(v) => Some(v as f32),
                    LuaValue::Number(v) if v.is_finite() => Some(v as f32),
                    LuaValue::Nil if i == 4 => Some(255.0),
                    _ => None,
                }
                .map(|v| v.clamp(0.0, 255.0) / 255.0)
            };
            Some(([channel(1)?, channel(2)?, channel(3)?, channel(4)?], true))
        }
        _ => None,
    }
}

fn color_back(lua: &Lua, color: [f32; 4], as_table: bool) -> mlua::Result<LuaValue> {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as i64;
    if as_table {
        let t = lua.create_table()?;
        for (i, v) in color.iter().enumerate() {
            t.raw_set(i + 1, byte(*v))?;
        }
        return Ok(LuaValue::Table(t));
    }
    let [r, g, b, a] = color.map(byte);
    Ok(LuaValue::Integer(a << 24 | r << 16 | g << 8 | b))
}

/// Dear ImGui's packed color: red in the low byte.
fn packed(color: [f32; 4]) -> u32 {
    let [r, g, b, a] = color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u32);
    r | g << 8 | b << 16 | a << 24
}

fn vector_of(value: &LuaValue) -> Option<[f32; 3]> {
    let v = match value {
        LuaValue::UserData(ud) => {
            let v = ud.borrow::<Vector3>().ok()?;
            [v.x, v.y, v.z]
        }
        LuaValue::Table(t) => {
            let field = |key: &str, index: i64| -> Option<f64> {
                t.get::<Option<f64>>(key)
                    .ok()
                    .flatten()
                    .or_else(|| t.get::<Option<f64>>(index).ok().flatten())
            };
            [field("x", 1)?, field("y", 2)?, field("z", 3)?]
        }
        _ => return None,
    };
    v.iter().all(|c| c.is_finite()).then(|| v.map(|c| c as f32))
}

/// A printf format with at most one conversion of the widget's type and nothing that reads or writes more.
fn format_of(format: Option<String>, int: bool) -> Result<Option<CString>, String> {
    let Some(format) = format else {
        return Ok(None);
    };
    let bytes = format.as_bytes();
    let mut conversions = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            i += 1;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'%') {
            i += 2;
            continue;
        }
        let start = i;
        i += 1;
        while i < bytes.len() && b"-+ #0".contains(&bytes[i]) {
            i += 1;
        }
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        let kind = bytes.get(i).copied().unwrap_or(0);
        let fits = if int {
            b"diuxXo".contains(&kind)
        } else {
            b"fFeEgGaA".contains(&kind)
        };
        if !fits || i - start > 12 {
            return Err(format!(
                "format {format:?}: use one {} conversion such as {}",
                if int { "integer" } else { "float" },
                if int { "%d" } else { "%.3f" }
            ));
        }
        conversions += 1;
        i += 1;
    }
    if conversions > 1 || format.len() > 64 {
        return Err(format!(
            "format {format:?}: one conversion and 64 characters at most"
        ));
    }
    Ok(Some(text(format)))
}

fn items_of(table: &Table) -> Result<Vec<CString>, String> {
    let mut items = Vec::new();
    for value in table.sequence_values::<LuaValue>() {
        let value = value.map_err(|e| e.to_string())?;
        let item = match &value {
            LuaValue::String(s) => s.to_string_lossy(),
            LuaValue::Integer(_) | LuaValue::Number(_) => {
                value.to_string().map_err(|e| e.to_string())?
            }
            other => return Err(format!("an item is a {}, not a string", other.type_name())),
        };
        items.push(text(item));
        if items.len() > MAX_ITEMS {
            return Err(format!("more than {MAX_ITEMS} items"));
        }
    }
    Ok(items)
}

/// Where the script called from: two levels up, past the wrapper that raises its errors.
fn location(lua: &Lua) -> String {
    lua.inspect_stack(2)
        .map(|d| {
            let source = d.source();
            format!(
                "{}:{}",
                source.short_src.as_deref().unwrap_or("?"),
                d.curr_line()
            )
        })
        .unwrap_or_else(|| "?".into())
}

struct Call<'a> {
    lua: &'a Lua,
    shared: &'a Shared,
    rec: &'a mut Recorder,
    args: Args,
    target: Target,
}

impl Call<'_> {
    fn ret(&self, values: impl IntoLuaMulti) -> Ret {
        values.into_lua_multi(self.lua).map_err(|e| e.to_string())
    }

    fn here(&self) -> String {
        location(self.lua)
    }
}

fn none() -> Ret {
    Ok(MultiValue::new())
}

const WINDOW_FLAGS: i32 = 0x1F_FFFF & !0x2_0000;
const INPUT_TEXT_FLAGS: i32 = (sys::ImGuiInputTextFlags_CharsDecimal
    | sys::ImGuiInputTextFlags_CharsHexadecimal
    | sys::ImGuiInputTextFlags_CharsUppercase
    | sys::ImGuiInputTextFlags_CharsNoBlank
    | sys::ImGuiInputTextFlags_AutoSelectAll
    | sys::ImGuiInputTextFlags_EnterReturnsTrue
    | sys::ImGuiInputTextFlags_AllowTabInput
    | sys::ImGuiInputTextFlags_CtrlEnterForNewLine
    | sys::ImGuiInputTextFlags_NoHorizontalScroll
    | sys::ImGuiInputTextFlags_AlwaysOverwrite
    | sys::ImGuiInputTextFlags_ReadOnly
    | sys::ImGuiInputTextFlags_Password
    | sys::ImGuiInputTextFlags_NoUndoRedo
    | sys::ImGuiInputTextFlags_CharsScientific
    | sys::ImGuiInputTextFlags_EscapeClearsAll) as i32;
const TREE_FLAGS: i32 = 0x3FFF;
const SELECTABLE_FLAGS: i32 = 0x1F;
const COMBO_FLAGS: i32 = 0x7F;
const TAB_BAR_FLAGS: i32 = 0xFF;
const TAB_ITEM_FLAGS: i32 = 0xFF & !(sys::ImGuiTabItemFlags_NoPushId as i32);
const TABLE_FLAGS: i32 = 0x0FFF_FFFF;
const COLUMN_FLAGS: i32 = 0x3_FFFF;
const SLIDER_FLAGS: i32 = (sys::ImGuiSliderFlags_AlwaysClamp
    | sys::ImGuiSliderFlags_Logarithmic
    | sys::ImGuiSliderFlags_NoRoundToFormat
    | sys::ImGuiSliderFlags_NoInput) as i32;
const COLOR_FLAGS: i32 = 0x1FFF_07FE;
const ITEM_HOVERED_FLAGS: i32 = (sys::ImGuiHoveredFlags_AllowWhenBlockedByPopup
    | sys::ImGuiHoveredFlags_AllowWhenBlockedByActiveItem
    | sys::ImGuiHoveredFlags_AllowWhenOverlapped
    | sys::ImGuiHoveredFlags_AllowWhenDisabled
    | sys::ImGuiHoveredFlags_NoNavOverride
    | sys::ImGuiHoveredFlags_DelayNormal
    | sys::ImGuiHoveredFlags_DelayShort
    | sys::ImGuiHoveredFlags_NoSharedDelay) as i32;
const WINDOW_HOVERED_FLAGS: i32 = (sys::ImGuiHoveredFlags_ChildWindows
    | sys::ImGuiHoveredFlags_RootWindow
    | sys::ImGuiHoveredFlags_AnyWindow
    | sys::ImGuiHoveredFlags_NoPopupHierarchy
    | sys::ImGuiHoveredFlags_AllowWhenBlockedByPopup
    | sys::ImGuiHoveredFlags_AllowWhenBlockedByActiveItem) as i32;
const FOCUSED_FLAGS: i32 = 0xF;
const POPUP_FLAGS: i32 = sys::ImGuiPopupFlags_NoOpenOverExistingPopup as i32;
const CONTEXT_FLAGS: i32 = (sys::ImGuiPopupFlags_MouseButtonMask_
    | sys::ImGuiPopupFlags_NoOpenOverExistingPopup
    | sys::ImGuiPopupFlags_NoOpenOverItems) as i32;
const TEXT_CENTER: i32 = 1;
const TEXT_OUTLINE: i32 = 2;

/// At most one bit of each group set.
fn one_of(flags: i32, groups: &[i32], kind: &str) -> Result<(), String> {
    match groups.iter().find(|g| (flags & **g).count_ones() > 1) {
        Some(group) => Err(format!(
            "ImGui.{kind} {:#x} takes one of its options at a time",
            flags & group
        )),
        None => Ok(()),
    }
}

fn mouse_button(args: &mut Args) -> Result<i32, String> {
    let button = args.opt_int(0)?;
    if !(0..=2).contains(&button) {
        return Err(format!(
            "argument {}: {button} is not an ImGui.MouseButton",
            args.at
        ));
    }
    Ok(button as i32)
}

fn begin(c: &mut Call) -> Ret {
    let name = c.args.string()?;
    let open = c.args.opt_bool()?;
    let flags = c.args.flags(WINDOW_FLAGS, "WindowFlags")?;
    if name.is_empty() {
        return Err("a window needs a name".into());
    }
    let key = hash(0, "Begin", id_part(&name));
    let open_key = hash(key, "open", b"");
    let visible = c.rec.flag(key, true);
    let location = c.here();
    let resource = &c.shared.resource;
    c.rec.begin(
        Scope::Window,
        key,
        location,
        false,
        Cmd::Window {
            key,
            name: text(format!("{name}##{resource}")),
            open,
            flags,
        },
    )?;
    let open = match (open, c.rec.event(open_key).value) {
        (Some(_), Some(Answer::Bool(now))) => now,
        (Some(open), _) => open,
        (None, _) => true,
    };
    c.ret((visible, open))
}

fn end(c: &mut Call) -> Ret {
    c.rec.close(Scope::Window)?;
    none()
}

fn begin_child(c: &mut Call) -> Ret {
    let (label, id) = c.args.label()?;
    let size = c.args.opt_pair()?;
    let border = c.args.opt_bool()?.unwrap_or(false);
    let flags = c.args.flags(WINDOW_FLAGS, "WindowFlags")?;
    let key = c.rec.key("BeginChild", &label);
    let visible = c.rec.flag(key, true);
    let location = c.here();
    c.rec.begin(
        Scope::Child,
        key,
        location,
        true,
        Cmd::Child {
            key,
            id,
            size,
            border,
            flags,
        },
    )?;
    c.ret(visible)
}

fn end_child(c: &mut Call) -> Ret {
    c.rec.close(Scope::Child)?;
    none()
}

fn next_window(c: &mut Call, cmd: Cmd) -> Ret {
    let at = c.rec.push(cmd);
    c.rec.next_window.push(at);
    none()
}

fn set_next_window_pos(c: &mut Call) -> Ret {
    let at = c.args.pair()?;
    let cond = c.args.cond()?;
    let pivot = c.args.opt_pair()?;
    next_window(c, Cmd::NextWindowPos { at, cond, pivot })
}

fn set_next_window_size(c: &mut Call) -> Ret {
    let size = c.args.pair()?;
    let cond = c.args.cond()?;
    next_window(c, Cmd::NextWindowSize { size, cond })
}

fn set_next_window_bg_alpha(c: &mut Call) -> Ret {
    let alpha = c.args.float()?.clamp(0.0, 1.0);
    next_window(c, Cmd::NextWindowBgAlpha(alpha))
}

fn text_item(c: &mut Call, make: fn(CString) -> Cmd) -> Ret {
    let shown = text(c.args.string()?);
    c.rec.item(None, make(shown))?;
    none()
}

fn imgui_text(c: &mut Call) -> Ret {
    text_item(c, Cmd::Text)
}

fn text_wrapped(c: &mut Call) -> Ret {
    text_item(c, Cmd::TextWrapped)
}

fn text_disabled(c: &mut Call) -> Ret {
    text_item(c, Cmd::TextDisabled)
}

fn bullet_text(c: &mut Call) -> Ret {
    text_item(c, Cmd::BulletText)
}

fn text_colored(c: &mut Call) -> Ret {
    let (color, _) = c.args.color()?;
    let shown = text(c.args.string()?);
    c.rec.item(None, Cmd::TextColored(color, shown))?;
    none()
}

fn label_text(c: &mut Call) -> Ret {
    let (label, label_c) = c.args.label()?;
    let shown = text(c.args.string()?);
    let key = c.rec.key("LabelText", &label);
    c.rec.item(Some(key), Cmd::LabelText(label_c, shown))?;
    none()
}

fn bullet(c: &mut Call) -> Ret {
    c.rec.item(None, Cmd::Bullet)?;
    none()
}

fn clicked(c: &mut Call, key: u64, cmd: Cmd) -> Ret {
    c.rec.item(Some(key), cmd)?;
    let fired = c.rec.event(key).fired;
    c.ret(fired)
}

fn button(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let size = c.args.opt_pair()?;
    let key = c.rec.key("Button", &name);
    clicked(c, key, Cmd::Button { key, label, size })
}

fn small_button(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let key = c.rec.key("SmallButton", &name);
    clicked(c, key, Cmd::SmallButton { key, label })
}

fn invisible_button(c: &mut Call) -> Ret {
    let (name, id) = c.args.label()?;
    let size = c.args.pair()?;
    if size[0] <= 0.0 || size[1] <= 0.0 {
        return Err("an invisible button needs a width and a height above 0".into());
    }
    let key = c.rec.key("InvisibleButton", &name);
    clicked(c, key, Cmd::InvisibleButton { key, id, size })
}

fn arrow_button(c: &mut Call) -> Ret {
    let (name, id) = c.args.label()?;
    let dir = c.args.int()?;
    if !(0..=3).contains(&dir) {
        return Err(format!("{dir} is not an ImGui.Dir"));
    }
    let key = c.rec.key("ArrowButton", &name);
    clicked(
        c,
        key,
        Cmd::ArrowButton {
            key,
            id,
            dir: dir as i32,
        },
    )
}

fn checkbox(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let value = c.args.boolean()?;
    let key = c.rec.key("Checkbox", &name);
    c.rec.item(Some(key), Cmd::Checkbox { key, label, value })?;
    let event = c.rec.event(key);
    let now = match event.value {
        Some(Answer::Bool(b)) => b,
        _ => value,
    };
    c.ret((now, event.fired))
}

fn same_value(a: &LuaValue, b: &LuaValue) -> bool {
    match (a, b) {
        (
            LuaValue::Integer(_) | LuaValue::Number(_),
            LuaValue::Integer(_) | LuaValue::Number(_),
        ) => a.as_f64() == b.as_f64(),
        _ => a == b,
    }
}

fn radio_button(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let current = c.args.next();
    let choice = (c.args.values.len() > 2).then(|| c.args.next());
    let active = match &choice {
        Some(choice) => same_value(&current, choice),
        None => match current {
            LuaValue::Boolean(b) => b,
            ref other => return Err(c.args.wrong("a boolean", other)),
        },
    };
    let key = c.rec.key("RadioButton", &name);
    c.rec
        .item(Some(key), Cmd::RadioButton { key, label, active })?;
    let fired = c.rec.event(key).fired;
    match choice {
        Some(choice) => c.ret((if fired { choice } else { current }, fired)),
        None => c.ret(fired),
    }
}

fn progress_bar(c: &mut Call) -> Ret {
    let fraction = c.args.float()?;
    let size = [
        c.args.opt_float(-f32::MIN_POSITIVE)?,
        c.args.opt_float(0.0)?,
    ];
    let overlay = c.args.opt_string()?.map(text);
    c.rec.item(
        None,
        Cmd::ProgressBar {
            fraction,
            size,
            overlay,
        },
    )?;
    none()
}

fn selectable(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let selected = c.args.opt_bool()?;
    let flags = c.args.flags(SELECTABLE_FLAGS, "SelectableFlags")?;
    let size = c.args.opt_pair()?;
    let key = c.rec.key("Selectable", &name);
    c.rec.item(
        Some(key),
        Cmd::Selectable {
            key,
            label,
            selected: selected.unwrap_or(false),
            flags,
            size,
        },
    )?;
    let fired = c.rec.event(key).fired;
    match selected {
        Some(selected) => c.ret((selected != fired, fired)),
        None => c.ret(fired),
    }
}

fn number_widget(c: &mut Call, tag: &str, int: bool, kind: u8) -> Ret {
    let (name, label) = c.args.label()?;
    let number = |args: &mut Args| -> Result<Number, String> {
        Ok(if int {
            Number::Int(
                args.int()?
                    .clamp(i64::from(i32::MIN / 2), i64::from(i32::MAX / 2)) as i32,
            )
        } else {
            Number::Float(args.float()?)
        })
    };
    let opt = |args: &mut Args, default: f64| -> Result<Number, String> {
        if args.peek_nil() {
            args.at += 1;
            return Ok(if int {
                Number::Int(default as i32)
            } else {
                Number::Float(default as f32)
            });
        }
        number(args)
    };
    let value = number(&mut c.args)?;
    let field = match kind {
        0 => Field::Slider {
            min: number(&mut c.args)?,
            max: number(&mut c.args)?,
        },
        1 => Field::Drag {
            speed: c.args.opt_float(1.0)?,
            min: opt(&mut c.args, 0.0)?,
            max: opt(&mut c.args, 0.0)?,
        },
        _ => Field::Input {
            step: opt(&mut c.args, if int { 1.0 } else { 0.0 })?,
            step_fast: opt(&mut c.args, if int { 100.0 } else { 0.0 })?,
        },
    };
    let format = if kind == 2 && int {
        None
    } else {
        format_of(c.args.opt_string()?, int)?
    };
    let flags = if kind == 2 {
        c.args.flags(INPUT_TEXT_FLAGS, "InputTextFlags")?
    } else {
        c.args.flags(SLIDER_FLAGS, "SliderFlags")?
    };
    let key = c.rec.key(tag, &name);
    c.rec.item(
        Some(key),
        Cmd::Number {
            key,
            label,
            value,
            field,
            format,
            flags,
        },
    )?;
    let event = c.rec.event(key);
    match (event.value, value) {
        (Some(Answer::Int(v)), Number::Int(_)) => c.ret((v, event.fired)),
        (Some(Answer::Float(v)), Number::Float(_)) => c.ret((v, event.fired)),
        (_, Number::Int(v)) => c.ret((v, false)),
        (_, Number::Float(v)) => c.ret((f64::from(v), false)),
    }
}

fn slider_float(c: &mut Call) -> Ret {
    number_widget(c, "SliderFloat", false, 0)
}

fn slider_int(c: &mut Call) -> Ret {
    number_widget(c, "SliderInt", true, 0)
}

fn drag_float(c: &mut Call) -> Ret {
    number_widget(c, "DragFloat", false, 1)
}

fn drag_int(c: &mut Call) -> Ret {
    number_widget(c, "DragInt", true, 1)
}

fn input_int(c: &mut Call) -> Ret {
    number_widget(c, "InputInt", true, 2)
}

fn input_float(c: &mut Call) -> Ret {
    number_widget(c, "InputFloat", false, 2)
}

fn text_input(c: &mut Call, tag: &str, hint: bool, multiline: bool) -> Ret {
    let (name, label) = c.args.label()?;
    let hint = if hint {
        Some(text(c.args.string()?))
    } else {
        None
    };
    let value = c.args.string()?;
    let multiline = if multiline {
        Some(c.args.opt_pair()?)
    } else {
        None
    };
    let flags = c.args.flags(INPUT_TEXT_FLAGS, "InputTextFlags")?;
    let key = c.rec.key(tag, &name);
    c.rec.item(
        Some(key),
        Cmd::InputText {
            key,
            label,
            hint,
            text: value.clone(),
            multiline,
            flags,
        },
    )?;
    let event = c.rec.event(key);
    match event.value {
        Some(Answer::Text(now)) => c.ret((now, event.fired)),
        _ => c.ret((value, event.fired)),
    }
}

fn input_text(c: &mut Call) -> Ret {
    text_input(c, "InputText", false, false)
}

fn input_text_multiline(c: &mut Call) -> Ret {
    text_input(c, "InputTextMultiline", false, true)
}

fn input_text_with_hint(c: &mut Call) -> Ret {
    text_input(c, "InputTextWithHint", true, false)
}

fn pick(c: &mut Call, tag: &str, list: bool) -> Ret {
    let (name, label) = c.args.label()?;
    let current = c.args.int()?;
    let items = items_of(&c.args.table()?)?;
    let height = c.args.opt_int(-1)?.clamp(-1, 1000) as i32;
    let current0 = (current - 1).clamp(-1, items.len() as i64) as i32;
    let key = c.rec.key(tag, &name);
    let cmd = if list {
        Cmd::ListBox {
            key,
            label,
            current: current0,
            items,
            height,
        }
    } else {
        Cmd::Combo {
            key,
            label,
            current: current0,
            items,
            height,
        }
    };
    c.rec.item(Some(key), cmd)?;
    let event = c.rec.event(key);
    match event.value {
        Some(Answer::Int(now)) => c.ret((now + 1, event.fired)),
        _ => c.ret((current, false)),
    }
}

fn begin_combo(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let preview = text(c.args.opt_string()?.unwrap_or_default());
    let flags = c.args.flags(COMBO_FLAGS, "ComboFlags")?;
    one_of(
        flags,
        &[sys::ImGuiComboFlags_HeightMask_ as i32],
        "ComboFlags",
    )?;
    let both = (sys::ImGuiComboFlags_NoArrowButton | sys::ImGuiComboFlags_NoPreview) as i32;
    if flags & both == both {
        return Err("ImGui.ComboFlags NoArrowButton and NoPreview go one at a time".into());
    }
    let key = c.rec.key("BeginCombo", &name);
    let open = c.rec.flag(key, false);
    let location = c.here();
    c.rec.open(
        key,
        Opener::Combo {
            label,
            preview,
            flags,
        },
        open,
        location,
        true,
        true,
        true,
    )?;
    c.ret(open)
}

fn end_combo(c: &mut Call) -> Ret {
    c.rec.close(Scope::Combo)?;
    none()
}

fn begin_list_box(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let size = c.args.opt_pair()?;
    let key = c.rec.key("BeginListBox", &name);
    let open = c.rec.flag(key, true);
    let location = c.here();
    c.rec.open(
        key,
        Opener::ListBox { label, size },
        open,
        location,
        true,
        false,
        true,
    )?;
    c.ret(open)
}

fn end_list_box(c: &mut Call) -> Ret {
    c.rec.close(Scope::ListBox)?;
    none()
}

fn combo(c: &mut Call) -> Ret {
    pick(c, "Combo", false)
}

fn list_box(c: &mut Call) -> Ret {
    pick(c, "ListBox", true)
}

fn color_edit(c: &mut Call, tag: &str, alpha: bool) -> Ret {
    let (name, label) = c.args.label()?;
    let (color, as_table) = c.args.color()?;
    let flags = c.args.flags(COLOR_FLAGS, "ColorEditFlags")?;
    one_of(
        flags,
        &[
            sys::ImGuiColorEditFlags_DisplayMask_ as i32,
            sys::ImGuiColorEditFlags_DataTypeMask_ as i32,
            sys::ImGuiColorEditFlags_PickerMask_ as i32,
            sys::ImGuiColorEditFlags_InputMask_ as i32,
        ],
        "ColorEditFlags",
    )?;
    let key = c.rec.key(tag, &name);
    c.rec.item(
        Some(key),
        Cmd::ColorEdit {
            key,
            label,
            color,
            alpha,
            flags,
        },
    )?;
    let event = c.rec.event(key);
    let now = match event.value {
        Some(Answer::Color(now)) => now,
        _ => color,
    };
    let value = color_back(c.lua, now, as_table).map_err(|e| e.to_string())?;
    c.ret((value, event.fired))
}

fn color_edit3(c: &mut Call) -> Ret {
    color_edit(c, "ColorEdit3", false)
}

fn color_edit4(c: &mut Call) -> Ret {
    color_edit(c, "ColorEdit4", true)
}

fn tree_node(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let flags = c.args.flags(TREE_FLAGS, "TreeNodeFlags")?;
    let key = c.rec.key("TreeNode", &name);
    let default = flags & sys::ImGuiTreeNodeFlags_DefaultOpen as i32 != 0;
    let open = c.rec.flag(key, default);
    if flags & sys::ImGuiTreeNodeFlags_NoTreePushOnOpen as i32 != 0 {
        c.rec.item(
            Some(key),
            Cmd::Header {
                key,
                label,
                flags,
                collapsing: false,
            },
        )?;
        return c.ret(open);
    }
    let location = c.here();
    c.rec.open(
        key,
        Opener::TreeNode { label, flags },
        open,
        location,
        true,
        false,
        true,
    )?;
    c.ret(open)
}

fn tree_pop(c: &mut Call) -> Ret {
    c.rec.close(Scope::TreeNode)?;
    none()
}

fn collapsing_header(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let flags = c.args.flags(TREE_FLAGS, "TreeNodeFlags")?;
    let key = c.rec.key("CollapsingHeader", &name);
    let open = c
        .rec
        .flag(key, flags & sys::ImGuiTreeNodeFlags_DefaultOpen as i32 != 0);
    c.rec.item(
        Some(key),
        Cmd::Header {
            key,
            label,
            flags,
            collapsing: true,
        },
    )?;
    c.ret(open)
}

fn set_next_item_open(c: &mut Call) -> Ret {
    let open = c.args.boolean()?;
    let cond = c.args.cond()?;
    set_next_item(c, Cmd::NextItemOpen { open, cond })
}

fn set_next_item(c: &mut Call, cmd: Cmd) -> Ret {
    c.rec.ready(true, false)?;
    if let Some(at) = c.rec.next_item.take() {
        c.rec.cmds[at] = Cmd::Nop;
    }
    let at = c.rec.push(cmd);
    c.rec.next_item = Some(at);
    none()
}

fn set_next_item_width(c: &mut Call) -> Ret {
    let width = c.args.float()?;
    set_next_item(c, Cmd::NextItemWidth(width))
}

fn begin_tab_bar(c: &mut Call) -> Ret {
    let (name, id) = c.args.label()?;
    let flags = c.args.flags(TAB_BAR_FLAGS, "TabBarFlags")?;
    one_of(
        flags,
        &[sys::ImGuiTabBarFlags_FittingPolicyMask_ as i32],
        "TabBarFlags",
    )?;
    let key = c.rec.key("BeginTabBar", &name);
    let open = c.rec.flag(key, true);
    let location = c.here();
    c.rec.open(
        key,
        Opener::TabBar { id, flags },
        open,
        location,
        true,
        false,
        false,
    )?;
    c.ret(open)
}

fn end_tab_bar(c: &mut Call) -> Ret {
    c.rec.close(Scope::TabBar)?;
    none()
}

fn begin_tab_item(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let open = c.args.opt_bool()?;
    let flags = c.args.flags(TAB_ITEM_FLAGS, "TabItemFlags")?;
    one_of(
        flags,
        &[(sys::ImGuiTabItemFlags_Leading | sys::ImGuiTabItemFlags_Trailing) as i32],
        "TabItemFlags",
    )?;
    if c.rec.boundary().is_none_or(|o| o.scope != Scope::TabBar) {
        return Err(
            "needs a tab bar: call it between ImGui.BeginTabBar and ImGui.EndTabBar".into(),
        );
    }
    let key = c.rec.key("BeginTabItem", &name);
    let open_key = hash(key, "open", b"");
    let selected = c.rec.flag(key, false);
    let location = c.here();
    c.rec.open(
        key,
        Opener::TabItem { label, open, flags },
        selected,
        location,
        true,
        false,
        true,
    )?;
    let open = match (open, c.rec.event(open_key).value) {
        (Some(_), Some(Answer::Bool(now))) => now,
        (Some(open), _) => open,
        (None, _) => true,
    };
    c.ret((selected, open))
}

fn end_tab_item(c: &mut Call) -> Ret {
    c.rec.close(Scope::TabItem)?;
    none()
}

fn begin_table(c: &mut Call) -> Ret {
    let (name, id) = c.args.label()?;
    let columns = c.args.int()?;
    let flags = c.args.flags(TABLE_FLAGS, "TableFlags")?;
    let size = c.args.opt_pair()?;
    let inner_width = c.args.opt_float(0.0)?;
    if !(1..=64).contains(&columns) {
        return Err(format!("a table has 1 to 64 columns, not {columns}"));
    }
    let sizing = flags & sys::ImGuiTableFlags_SizingMask_ as i32;
    if sizing > sys::ImGuiTableFlags_SizingStretchSame as i32 {
        return Err("ImGui.TableFlags takes one Sizing option at a time".into());
    }
    if inner_width < 0.0 {
        return Err("the inner width of a table is 0 or more".into());
    }
    let key = c.rec.key("BeginTable", &name);
    let open = c.rec.flag(key, true);
    let location = c.here();
    c.rec.open(
        key,
        Opener::Table {
            id,
            columns: columns as i32,
            flags,
            size,
            inner_width,
        },
        open,
        location,
        true,
        false,
        true,
    )?;
    c.ret(open)
}

fn end_table(c: &mut Call) -> Ret {
    c.rec.close(Scope::Table)?;
    none()
}

fn row_cmd(c: &mut Call, cmd: Cmd, item: bool) -> Ret {
    c.rec.ready(true, false)?;
    c.rec.table()?.locked = true;
    c.rec.push(cmd);
    if item {
        c.rec.mark_item(None);
    }
    none()
}

fn table_next_row(c: &mut Call) -> Ret {
    let flags = c.args.flags(1, "TableRowFlags")?;
    let height = c.args.opt_float(0.0)?;
    row_cmd(c, Cmd::TableNextRow(flags, height), false)
}

fn table_next_column(c: &mut Call) -> Ret {
    row_cmd(c, Cmd::TableNextColumn, false)?;
    c.ret(true)
}

fn table_set_column_index(c: &mut Call) -> Ret {
    let column = c.args.int()?;
    let columns = c.rec.table()?.columns;
    if !(0..i64::from(columns)).contains(&column) {
        return Err(format!(
            "column {column} is not in this table: its columns count from 0 to {}",
            columns - 1
        ));
    }
    row_cmd(c, Cmd::TableSetColumnIndex(column as i32), false)?;
    c.ret(true)
}

fn table_headers_row(c: &mut Call) -> Ret {
    row_cmd(c, Cmd::TableHeadersRow, true)
}

fn table_setup_column(c: &mut Call) -> Ret {
    let label = text(c.args.string()?);
    let flags = c.args.flags(COLUMN_FLAGS, "TableColumnFlags")?;
    let width = c.args.opt_float(0.0)?;
    one_of(
        flags,
        &[
            sys::ImGuiTableColumnFlags_WidthMask_ as i32,
            sys::ImGuiTableColumnFlags_IndentMask_ as i32,
        ],
        "TableColumnFlags",
    )?;
    c.rec.ready(true, false)?;
    let table = c.rec.table()?;
    if table.locked {
        return Err("columns are set up before the first row".into());
    }
    if table.declared >= table.columns {
        return Err(format!("this table has only {} columns", table.columns));
    }
    let sized = table.flags & sys::ImGuiTableFlags_SizingMask_ as i32 != 0
        || flags & sys::ImGuiTableColumnFlags_WidthMask_ as i32 != 0;
    if width > 0.0 && !sized {
        return Err(
            "a column width needs a sizing policy: a Sizing flag on the table or a Width flag on the column"
                .into(),
        );
    }
    table.declared += 1;
    c.rec.push(Cmd::TableSetupColumn(label, flags, width));
    none()
}

fn table_setup_scroll_freeze(c: &mut Call) -> Ret {
    let columns = c.args.int()?;
    let rows = c.args.int()?;
    if !(0..64).contains(&columns) || !(0..128).contains(&rows) {
        return Err("freezes 0 to 63 columns and 0 to 127 rows".into());
    }
    c.rec.ready(true, false)?;
    if c.rec.table()?.locked {
        return Err("the frozen rows and columns are set before the first row".into());
    }
    c.rec
        .push(Cmd::TableSetupScrollFreeze(columns as i32, rows as i32));
    none()
}

fn begin_menu_bar(c: &mut Call) -> Ret {
    if !c
        .rec
        .boundary()
        .is_some_and(|o| matches!(o.scope, Scope::Window | Scope::Child | Scope::Popup))
    {
        return Err(
            "a menu bar goes right inside a window made with ImGui.WindowFlags.MenuBar".into(),
        );
    }
    let key = hash(c.rec.seed(), "BeginMenuBar", b"");
    let open = c.rec.flag(key, true);
    let location = c.here();
    c.rec
        .open(key, Opener::MenuBar, open, location, true, false, false)?;
    c.ret(open)
}

fn end_menu_bar(c: &mut Call) -> Ret {
    c.rec.close(Scope::MenuBar)?;
    none()
}

fn begin_main_menu_bar(c: &mut Call) -> Ret {
    let key = hash(0, "BeginMainMenuBar", b"");
    let open = c.rec.flag(key, true);
    let location = c.here();
    c.rec.open(
        key,
        Opener::MainMenuBar,
        open,
        location,
        false,
        false,
        false,
    )?;
    c.ret(open)
}

fn end_main_menu_bar(c: &mut Call) -> Ret {
    c.rec.close(Scope::MainMenuBar)?;
    none()
}

fn begin_menu(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let enabled = c.args.opt_bool()?.unwrap_or(true);
    let key = c.rec.key("BeginMenu", &name);
    let open = c.rec.flag(key, false);
    let location = c.here();
    c.rec.open(
        key,
        Opener::Menu { label, enabled },
        open,
        location,
        true,
        false,
        true,
    )?;
    c.ret(open)
}

fn end_menu(c: &mut Call) -> Ret {
    c.rec.close(Scope::Menu)?;
    none()
}

fn menu_item(c: &mut Call) -> Ret {
    let (name, label) = c.args.label()?;
    let shortcut = c.args.opt_string()?.map(text);
    let selected = c.args.opt_bool()?;
    let enabled = c.args.opt_bool()?.unwrap_or(true);
    let key = c.rec.key("MenuItem", &name);
    c.rec.item(
        Some(key),
        Cmd::MenuItem {
            key,
            label,
            shortcut,
            selected: selected.unwrap_or(false),
            enabled,
        },
    )?;
    let fired = c.rec.event(key).fired;
    match selected {
        Some(selected) => c.ret((selected != fired, fired)),
        None => c.ret(fired),
    }
}

fn open_popup(c: &mut Call) -> Ret {
    let id = text(c.args.string()?);
    let flags = c.args.flags(POPUP_FLAGS, "PopupFlags")?;
    c.rec.plain(true, Cmd::OpenPopup(id, flags))?;
    none()
}

fn popup(c: &mut Call, name: &str, opener: Opener, window_begin: bool) -> Ret {
    let key = c.rec.key("Popup", name);
    let open = c.rec.flag(key, false);
    let location = c.here();
    c.rec
        .open(key, opener, open, location, true, window_begin, false)?;
    c.ret(open)
}

fn begin_popup(c: &mut Call) -> Ret {
    let (name, id) = c.args.label()?;
    let flags = c.args.flags(WINDOW_FLAGS, "WindowFlags")?;
    popup(c, &name, Opener::Popup { id, flags }, true)
}

fn begin_popup_modal(c: &mut Call) -> Ret {
    let (label, name) = c.args.label()?;
    let open = c.args.opt_bool()?;
    let flags = c.args.flags(WINDOW_FLAGS, "WindowFlags")?;
    if label.is_empty() {
        return Err("a modal popup needs a name".into());
    }
    let key = c.rec.key("Popup", &label);
    let open_key = hash(key, "open", b"");
    let visible = popup(c, &label, Opener::PopupModal { name, open, flags }, true)?;
    let open = match (open, c.rec.event(open_key).value) {
        (Some(_), Some(Answer::Bool(now))) => now,
        (Some(open), _) => open,
        (None, _) => true,
    };
    let mut out = visible;
    out.push_back(LuaValue::Boolean(open));
    Ok(out)
}

fn begin_popup_context_item(c: &mut Call) -> Ret {
    let (name, id) = c.args.label()?;
    let flags = c.args.flags(CONTEXT_FLAGS, "PopupFlags")?;
    popup(c, &name, Opener::PopupContextItem { id, flags }, false)
}

fn begin_popup_context_window(c: &mut Call) -> Ret {
    let name = c.args.opt_string()?;
    let flags = c.args.flags(CONTEXT_FLAGS, "PopupFlags")?;
    let shown = name.clone().unwrap_or_else(|| "window_context".into());
    popup(
        c,
        &shown,
        Opener::PopupContextWindow {
            id: name.map(text),
            flags,
        },
        false,
    )
}

fn end_popup(c: &mut Call) -> Ret {
    c.rec.close(Scope::Popup)?;
    none()
}

fn close_current_popup(c: &mut Call) -> Ret {
    c.rec.plain(true, Cmd::CloseCurrentPopup)?;
    none()
}

fn begin_tooltip(c: &mut Call) -> Ret {
    let seed = hash(c.rec.seed(), "BeginTooltip", b"");
    let location = c.here();
    c.rec
        .begin(Scope::Tooltip, seed, location, false, Cmd::Tooltip)?;
    none()
}

fn end_tooltip(c: &mut Call) -> Ret {
    c.rec.close(Scope::Tooltip)?;
    none()
}

fn set_tooltip(c: &mut Call) -> Ret {
    let shown = text(c.args.string()?);
    c.rec.plain(false, Cmd::SetTooltip(shown))?;
    none()
}

fn layout(c: &mut Call, cmd: Cmd) -> Ret {
    c.rec.plain(true, cmd)?;
    none()
}

fn separator(c: &mut Call) -> Ret {
    c.rec.item(None, Cmd::Separator)?;
    none()
}

fn same_line(c: &mut Call) -> Ret {
    let offset = c.args.opt_float(0.0)?;
    let spacing = c.args.opt_float(-1.0)?;
    layout(c, Cmd::SameLine(offset, spacing))
}

fn new_line(c: &mut Call) -> Ret {
    layout(c, Cmd::NewLine)
}

fn spacing(c: &mut Call) -> Ret {
    layout(c, Cmd::Spacing)
}

fn dummy(c: &mut Call) -> Ret {
    let size = c.args.pair()?;
    c.rec.item(None, Cmd::Dummy(size))?;
    none()
}

fn indent(c: &mut Call) -> Ret {
    let width = c.args.opt_float(0.0)?;
    layout(c, Cmd::Indent(width))
}

fn unindent(c: &mut Call) -> Ret {
    let width = c.args.opt_float(0.0)?;
    layout(c, Cmd::Unindent(width))
}

fn align_text_to_frame_padding(c: &mut Call) -> Ret {
    layout(c, Cmd::AlignTextToFramePadding)
}

fn set_cursor_pos(c: &mut Call) -> Ret {
    let at = c.args.pair()?;
    layout(c, Cmd::SetCursorPos(at))
}

fn begin_group(c: &mut Call) -> Ret {
    let seed = c.rec.seed();
    let location = c.here();
    c.rec
        .begin(Scope::Group, seed, location, true, Cmd::Group)?;
    none()
}

fn end_group(c: &mut Call) -> Ret {
    c.rec.close(Scope::Group)?;
    none()
}

fn begin_disabled(c: &mut Call) -> Ret {
    let disabled = c.args.opt_bool()?.unwrap_or(true);
    let seed = c.rec.seed();
    let location = c.here();
    c.rec.begin(
        Scope::Disabled,
        seed,
        location,
        false,
        Cmd::Disabled(disabled),
    )?;
    none()
}

fn end_disabled(c: &mut Call) -> Ret {
    c.rec.close(Scope::Disabled)?;
    none()
}

fn push_item_width(c: &mut Call) -> Ret {
    let width = c.args.float()?;
    c.rec.pushed(WIDTH, true, Cmd::PushItemWidth(width))?;
    none()
}

fn pop_item_width(c: &mut Call) -> Ret {
    c.rec.popped(WIDTH, 1, true, Cmd::PopItemWidth)?;
    none()
}

fn push_text_wrap_pos(c: &mut Call) -> Ret {
    let at = c.args.opt_float(0.0)?;
    c.rec.pushed(WRAP, true, Cmd::PushTextWrapPos(at))?;
    none()
}

fn pop_text_wrap_pos(c: &mut Call) -> Ret {
    c.rec.popped(WRAP, 1, true, Cmd::PopTextWrapPos)?;
    none()
}

fn push_style_color(c: &mut Call) -> Ret {
    let index = c.args.int()?;
    if !(0..i64::from(sys::ImGuiCol_COUNT)).contains(&index) {
        return Err(format!("{index} is not an ImGui.Col"));
    }
    let (color, _) = c.args.color()?;
    c.rec
        .pushed(COLOR, false, Cmd::PushStyleColor(index as i32, color))?;
    none()
}

fn count_arg(args: &mut Args) -> Result<u32, String> {
    let count = args.opt_int(1)?;
    u32::try_from(count)
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| format!("argument 1: pops 1 or more, not {count}"))
}

fn pop_style_color(c: &mut Call) -> Ret {
    let count = count_arg(&mut c.args)?;
    c.rec
        .popped(COLOR, count, false, Cmd::PopStyleColor(count as i32))?;
    none()
}

/// Which style variables hold two numbers.
const PAIRS: [i32; 10] = [2, 5, 6, 11, 14, 15, 17, 23, 24, -1];

fn push_style_var(c: &mut Call) -> Ret {
    let index = c.args.int()?;
    if !(0..i64::from(sys::ImGuiStyleVar_COUNT)).contains(&index) {
        return Err(format!("{index} is not an ImGui.StyleVar"));
    }
    let index = index as i32;
    let pair = PAIRS.contains(&index);
    let mut value = if pair {
        c.args.pair()?
    } else {
        [c.args.float()?, 0.0]
    };
    if index == sys::ImGuiStyleVar_Alpha as i32 || index == sys::ImGuiStyleVar_DisabledAlpha as i32
    {
        value[0] = value[0].clamp(0.0, 1.0);
    } else if index == sys::ImGuiStyleVar_WindowMinSize as i32 {
        value = value.map(|v| v.max(1.0));
    } else if !matches!(index, 6 | 23 | 24) {
        value = value.map(|v| v.max(0.0));
    }
    c.rec
        .pushed(VAR, false, Cmd::PushStyleVar(index, value, pair))?;
    none()
}

fn pop_style_var(c: &mut Call) -> Ret {
    let count = count_arg(&mut c.args)?;
    c.rec
        .popped(VAR, count, false, Cmd::PopStyleVar(count as i32))?;
    none()
}

fn push_id(c: &mut Call) -> Ret {
    let id = c.args.string()?;
    c.rec.pushed(ID, false, Cmd::PushId(text(id.as_str())))?;
    let seed = hash(c.rec.seed(), "PushID", id.as_bytes());
    c.rec.levels.push(Level { seed, items: 0 });
    none()
}

fn pop_id(c: &mut Call) -> Ret {
    c.rec.popped(ID, 1, false, Cmd::PopId)?;
    c.rec.levels.pop();
    none()
}

/// A query answered at the next frame: the last answer until then, `default` before any.
fn query(c: &mut Call, tag: &str, what: Query, default: Answer, needs_window: bool) -> Ret {
    let key = match &what {
        Query::ItemHovered(_)
        | Query::ItemActive
        | Query::ItemFocused
        | Query::ItemVisible
        | Query::ItemClicked(_)
        | Query::ItemRectMin
        | Query::ItemRectMax
        | Query::ItemRectSize => hash(c.rec.last_item, tag, b""),
        Query::PopupOpen(id) => hash(c.rec.seed(), tag, id.as_bytes()),
        Query::TextSize(shown, wrap) => {
            hash(hash(0, tag, shown.as_bytes()), "wrap", &wrap.to_le_bytes())
        }
        _ => {
            let items = c.rec.levels.last().map_or(0, |l| l.items);
            hash(c.rec.seed(), tag, &items.to_le_bytes())
        }
    };
    let edge = what.is_edge();
    c.rec.plain(needs_window, Cmd::Query(key, what))?;
    let answer = if edge {
        Answer::Bool(c.rec.event(key).fired)
    } else {
        c.rec.state.get(&key).cloned().unwrap_or(default)
    };
    match answer {
        Answer::Bool(b) => c.ret(b),
        Answer::Pair([x, y]) => c.ret((f64::from(x), f64::from(y))),
        Answer::Int(i) => c.ret(i),
        Answer::Float(f) => c.ret(f),
        Answer::Text(t) => c.ret(t),
        Answer::Color(color) => c.ret(color.map(f64::from).to_vec()),
    }
}

fn is_item_hovered(c: &mut Call) -> Ret {
    let flags = c.args.flags(ITEM_HOVERED_FLAGS, "HoveredFlags")?;
    query(
        c,
        "IsItemHovered",
        Query::ItemHovered(flags),
        Answer::Bool(false),
        true,
    )
}

fn is_item_active(c: &mut Call) -> Ret {
    query(
        c,
        "IsItemActive",
        Query::ItemActive,
        Answer::Bool(false),
        true,
    )
}

fn is_item_focused(c: &mut Call) -> Ret {
    query(
        c,
        "IsItemFocused",
        Query::ItemFocused,
        Answer::Bool(false),
        true,
    )
}

fn is_item_visible(c: &mut Call) -> Ret {
    query(
        c,
        "IsItemVisible",
        Query::ItemVisible,
        Answer::Bool(false),
        true,
    )
}

fn is_item_clicked(c: &mut Call) -> Ret {
    let button = mouse_button(&mut c.args)?;
    query(
        c,
        "IsItemClicked",
        Query::ItemClicked(button),
        Answer::Bool(false),
        true,
    )
}

fn get_item_rect_min(c: &mut Call) -> Ret {
    query(
        c,
        "GetItemRectMin",
        Query::ItemRectMin,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn get_item_rect_max(c: &mut Call) -> Ret {
    query(
        c,
        "GetItemRectMax",
        Query::ItemRectMax,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn get_item_rect_size(c: &mut Call) -> Ret {
    query(
        c,
        "GetItemRectSize",
        Query::ItemRectSize,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn is_window_hovered(c: &mut Call) -> Ret {
    let flags = c.args.flags(WINDOW_HOVERED_FLAGS, "HoveredFlags")?;
    query(
        c,
        "IsWindowHovered",
        Query::WindowHovered(flags),
        Answer::Bool(false),
        true,
    )
}

fn is_window_focused(c: &mut Call) -> Ret {
    let flags = c.args.flags(FOCUSED_FLAGS, "FocusedFlags")?;
    query(
        c,
        "IsWindowFocused",
        Query::WindowFocused(flags),
        Answer::Bool(false),
        true,
    )
}

fn get_window_pos(c: &mut Call) -> Ret {
    query(
        c,
        "GetWindowPos",
        Query::WindowPos,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn get_window_size(c: &mut Call) -> Ret {
    query(
        c,
        "GetWindowSize",
        Query::WindowSize,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn get_cursor_pos(c: &mut Call) -> Ret {
    query(
        c,
        "GetCursorPos",
        Query::CursorPos,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn get_cursor_screen_pos(c: &mut Call) -> Ret {
    query(
        c,
        "GetCursorScreenPos",
        Query::CursorScreenPos,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn get_content_region_avail(c: &mut Call) -> Ret {
    query(
        c,
        "GetContentRegionAvail",
        Query::ContentRegionAvail,
        Answer::Pair([0.0; 2]),
        true,
    )
}

fn is_popup_open(c: &mut Call) -> Ret {
    let id = text(c.args.string()?);
    query(
        c,
        "IsPopupOpen",
        Query::PopupOpen(id),
        Answer::Bool(false),
        true,
    )
}

fn calc_text_size(c: &mut Call) -> Ret {
    let shown = text(c.args.string()?);
    let wrap = c.args.opt_float(-1.0)?;
    query(
        c,
        "CalcTextSize",
        Query::TextSize(shown, wrap),
        Answer::Pair([0.0; 2]),
        false,
    )
}

fn get_display_size(c: &mut Call) -> Ret {
    let [w, h] = draw::metrics().display;
    c.ret((f64::from(w), f64::from(h)))
}

fn get_text_line_height(c: &mut Call) -> Ret {
    c.ret(f64::from(draw::metrics().line_height))
}

fn get_frame_height(c: &mut Call) -> Ret {
    c.ret(f64::from(draw::metrics().frame_height))
}

fn plot(c: &mut Call, histogram: bool) -> Ret {
    let label = text(c.args.string()?);
    let table = c.args.table()?;
    let overlay = c.args.opt_string()?.map(text);
    let min = c.args.opt_float(f32::MAX)?;
    let max = c.args.opt_float(f32::MAX)?;
    let size = c.args.opt_pair()?;
    let mut values = Vec::new();
    for value in table.sequence_values::<f64>() {
        let value = value.map_err(|e| format!("argument 2: {e}"))?;
        values.push(if value.is_finite() { value as f32 } else { 0.0 });
        if values.len() > MAX_PLOT {
            return Err(format!("more than {MAX_PLOT} values"));
        }
    }
    let scale = [
        if min.abs() >= LIMIT as f32 {
            f32::MAX
        } else {
            min
        },
        if max.abs() >= LIMIT as f32 {
            f32::MAX
        } else {
            max
        },
    ];
    c.rec.item(
        None,
        Cmd::Plot {
            label,
            values,
            overlay,
            scale,
            size,
            histogram,
        },
    )?;
    none()
}

fn plot_lines(c: &mut Call) -> Ret {
    plot(c, false)
}

fn plot_histogram(c: &mut Call) -> Ret {
    plot(c, true)
}

fn set_interactive(c: &mut Call) -> Ret {
    c.rec.interactive = c.args.boolean()?;
    none()
}

fn is_interactive(c: &mut Call) -> Ret {
    c.ret(c.rec.interactive)
}

fn draw_list(c: &mut Call, name: &str) -> Ret {
    if name == WINDOW_LIST && !c.rec.in_window() {
        return Err("needs a window: call it between ImGui.Begin and ImGui.End".into());
    }
    let handle: Table = c
        .lua
        .named_registry_value(name)
        .map_err(|e| e.to_string())?;
    c.ret(handle)
}

const FOREGROUND_LIST: &str = "vi.imgui.foreground";
const BACKGROUND_LIST: &str = "vi.imgui.background";
const WINDOW_LIST: &str = "vi.imgui.window";

fn get_foreground_draw_list(c: &mut Call) -> Ret {
    draw_list(c, FOREGROUND_LIST)
}

fn get_background_draw_list(c: &mut Call) -> Ret {
    draw_list(c, BACKGROUND_LIST)
}

fn get_window_draw_list(c: &mut Call) -> Ret {
    draw_list(c, WINDOW_LIST)
}

fn shape(c: &mut Call, color: [f32; 4], shape: Shape) -> Ret {
    let needs_window = c.target == Target::Window;
    c.rec
        .plain(needs_window, Cmd::Draw(c.target, packed(color), shape))?;
    none()
}

fn add_line(c: &mut Call) -> Ret {
    let a = c.args.pair()?;
    let b = c.args.pair()?;
    let (color, _) = c.args.color()?;
    let thickness = c.args.opt_float(1.0)?;
    shape(c, color, Shape::Line { a, b, thickness })
}

fn add_rect(c: &mut Call, filled: bool) -> Ret {
    let a = c.args.pair()?;
    let b = c.args.pair()?;
    let (color, _) = c.args.color()?;
    let rounding = c.args.opt_float(0.0)?.max(0.0);
    let thickness = if filled { 0.0 } else { c.args.opt_float(1.0)? };
    shape(
        c,
        color,
        Shape::Rect {
            a,
            b,
            rounding,
            thickness,
            filled,
        },
    )
}

fn add_rect_outline(c: &mut Call) -> Ret {
    add_rect(c, false)
}

fn add_rect_filled(c: &mut Call) -> Ret {
    add_rect(c, true)
}

fn add_circle(c: &mut Call, filled: bool) -> Ret {
    let center = c.args.pair()?;
    let radius = c.args.float()?;
    let (color, _) = c.args.color()?;
    let segments = c.args.opt_int(0)?.clamp(0, 512) as i32;
    let thickness = if filled { 0.0 } else { c.args.opt_float(1.0)? };
    shape(
        c,
        color,
        Shape::Circle {
            center,
            radius,
            segments,
            thickness,
            filled,
        },
    )
}

fn add_circle_outline(c: &mut Call) -> Ret {
    add_circle(c, false)
}

fn add_circle_filled(c: &mut Call) -> Ret {
    add_circle(c, true)
}

fn add_triangle(c: &mut Call, filled: bool) -> Ret {
    let a = c.args.pair()?;
    let b = c.args.pair()?;
    let cc = c.args.pair()?;
    let (color, _) = c.args.color()?;
    let thickness = if filled { 0.0 } else { c.args.opt_float(1.0)? };
    shape(
        c,
        color,
        Shape::Triangle {
            a,
            b,
            c: cc,
            thickness,
            filled,
        },
    )
}

fn add_triangle_outline(c: &mut Call) -> Ret {
    add_triangle(c, false)
}

fn add_triangle_filled(c: &mut Call) -> Ret {
    add_triangle(c, true)
}

fn add_text(c: &mut Call) -> Ret {
    let at = c.args.pair()?;
    let (color, _) = c.args.color()?;
    let shown = text(c.args.string()?);
    shape(
        c,
        color,
        Shape::Text {
            at,
            text: shown,
            size: 0.0,
            center: false,
            outline: false,
        },
    )
}

fn add_polyline(c: &mut Call) -> Ret {
    let table = c.args.table()?;
    let (color, _) = c.args.color()?;
    let closed = c.args.opt_bool()?.unwrap_or(false);
    let thickness = c.args.opt_float(1.0)?;
    let mut points = Vec::new();
    for point in table.sequence_values::<Table>() {
        let point = point.map_err(|e| format!("argument 1: {e}"))?;
        let coord = |i: i64, name: &str| -> Option<f32> {
            point
                .get::<Option<f64>>(i)
                .ok()
                .flatten()
                .or_else(|| point.get::<Option<f64>>(name).ok().flatten())
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(-LIMIT, LIMIT) as f32)
        };
        points.push([
            coord(1, "x").ok_or("argument 1: a point is {x, y}")?,
            coord(2, "y").ok_or("argument 1: a point is {x, y}")?,
        ]);
        if points.len() > MAX_PLOT {
            return Err(format!("more than {MAX_PLOT} points"));
        }
    }
    shape(
        c,
        color,
        Shape::Polyline {
            points,
            closed,
            thickness,
        },
    )
}

fn draw_line(c: &mut Call) -> Ret {
    add_line(c)
}

fn draw_rect(c: &mut Call, filled: bool) -> Ret {
    let a = c.args.pair()?;
    let size = c.args.pair()?;
    let (color, _) = c.args.color()?;
    let thickness = if filled { 0.0 } else { c.args.opt_float(1.0)? };
    shape(
        c,
        color,
        Shape::Rect {
            a,
            b: [a[0] + size[0], a[1] + size[1]],
            rounding: 0.0,
            thickness,
            filled,
        },
    )
}

fn draw_rect_outline(c: &mut Call) -> Ret {
    draw_rect(c, false)
}

fn draw_rect_filled(c: &mut Call) -> Ret {
    draw_rect(c, true)
}

fn draw_circle(c: &mut Call, filled: bool) -> Ret {
    let center = c.args.pair()?;
    let radius = c.args.float()?;
    let (color, _) = c.args.color()?;
    let thickness = if filled { 0.0 } else { c.args.opt_float(1.0)? };
    shape(
        c,
        color,
        Shape::Circle {
            center,
            radius,
            segments: 0,
            thickness,
            filled,
        },
    )
}

fn draw_circle_outline(c: &mut Call) -> Ret {
    draw_circle(c, false)
}

fn draw_circle_filled(c: &mut Call) -> Ret {
    draw_circle(c, true)
}

fn text_flags(args: &mut Args) -> Result<(bool, bool), String> {
    let flags = args.flags(TEXT_CENTER | TEXT_OUTLINE, "Draw.TextFlags")?;
    Ok((flags & TEXT_CENTER != 0, flags & TEXT_OUTLINE != 0))
}

fn draw_text(c: &mut Call) -> Ret {
    let at = c.args.pair()?;
    let shown = text(c.args.string()?);
    let (color, _) = c.args.color()?;
    let size = c.args.opt_float(0.0)?.clamp(0.0, 512.0);
    let (center, outline) = text_flags(&mut c.args)?;
    shape(
        c,
        color,
        Shape::Text {
            at,
            text: shown,
            size,
            center,
            outline,
        },
    )
}

fn screen_size(c: &mut Call) -> Ret {
    get_display_size(c)
}

fn draw_color(c: &mut Call) -> Ret {
    let channel = |args: &mut Args, default: Option<i64>| -> Result<i64, String> {
        let v = match default {
            Some(d) => args.opt_int(d)?,
            None => args.int()?,
        };
        if !(0..=255).contains(&v) {
            return Err(format!(
                "argument {}: a channel is 0 to 255, not {v}",
                args.at
            ));
        }
        Ok(v)
    };
    let r = channel(&mut c.args, None)?;
    let g = channel(&mut c.args, None)?;
    let b = channel(&mut c.args, None)?;
    let a = channel(&mut c.args, Some(255))?;
    c.ret(a << 24 | r << 16 | g << 8 | b)
}

fn world(c: &mut Call, color: [f32; 4], solid: Solid) -> Ret {
    c.rec.camera(c.shared)?;
    c.rec.plain(false, Cmd::World(packed(color), solid))?;
    none()
}

fn line_3d(c: &mut Call) -> Ret {
    let a = c.args.vector()?;
    let b = c.args.vector()?;
    let (color, _) = c.args.color()?;
    let thickness = c.args.opt_float(1.0)?;
    world(c, color, Solid::Line { a, b, thickness })
}

fn text_3d(c: &mut Call) -> Ret {
    let at = c.args.vector()?;
    let shown = text(c.args.string()?);
    let (color, _) = c.args.color()?;
    let size = c.args.opt_float(0.0)?.clamp(0.0, 512.0);
    world(
        c,
        color,
        Solid::Text {
            at,
            text: shown,
            size,
        },
    )
}

fn box_3d(c: &mut Call) -> Ret {
    let min = c.args.vector()?;
    let max = c.args.vector()?;
    let (color, _) = c.args.color()?;
    let thickness = c.args.opt_float(1.0)?;
    world(
        c,
        color,
        Solid::Box {
            corners: draw::corners(min, max),
            thickness,
        },
    )
}

/// A model's size, asked once per model.
fn dimensions(c: &mut Call, model: u32) -> Result<([f32; 3], [f32; 3]), String> {
    if let Some(found) = c.rec.models.get(&model) {
        return Ok(*found);
    }
    let mut min = [0f32; 8];
    let mut max = [0f32; 8];
    c.shared.count_native();
    draw::call(
        c.shared.registry.natives.as_ref(),
        "GET_MODEL_DIMENSIONS",
        &[
            u64::from(model),
            min.as_mut_ptr() as u64,
            max.as_mut_ptr() as u64,
        ],
        &mut [0],
    )?;
    let found = ([min[0], min[1], min[2]], [max[0], max[1], max[2]]);
    c.rec.models.insert(model, found);
    Ok(found)
}

fn bounding_box(c: &mut Call) -> Ret {
    let entity = c.args.entity()?;
    let (color, _) = c.args.color()?;
    let thickness = c.args.opt_float(1.0)?;
    let backend = c.shared.registry.natives.clone();
    let mut ret = [0u64; 2];
    c.shared.count_native();
    draw::call(
        backend.as_ref(),
        "GET_ENTITY_MODEL",
        &[entity.lo, entity.hi],
        &mut ret[..1],
    )?;
    let (min, max) = dimensions(c, ret[0] as u32)?;
    c.shared.count_native();
    draw::call(
        backend.as_ref(),
        "GET_ENTITY_COORDS",
        &[entity.lo, entity.hi, 0],
        &mut ret,
    )?;
    let position = crate::natives::cells_vec3(&ret);
    c.shared.count_native();
    draw::call(
        backend.as_ref(),
        "GET_ENTITY_ROTATION",
        &[entity.lo, entity.hi, 2],
        &mut ret,
    )?;
    let rotation = crate::natives::cells_vec3(&ret);
    world(
        c,
        color,
        Solid::Box {
            corners: draw::oriented(min, max, position, rotation),
            thickness,
        },
    )
}

fn world_to_screen(c: &mut Call) -> Ret {
    let at = c.args.vector()?;
    let display = draw::metrics().display;
    let view = match crate::game::camera::source() {
        Source::Tick => None,
        _ => draw::game_view(Source::Game, display),
    };
    let view = match view {
        Some(view) => Some(view),
        None => View::new(&c.rec.camera(c.shared)?, display, draw::fov()),
    };
    match view.and_then(|v| v.project(at)) {
        Some([x, y]) => c.ret((f64::from(x), f64::from(y))),
        None => c.ret(LuaValue::Nil),
    }
}

const IMGUI: &[(&str, Api)] = &[
    ("Begin", begin),
    ("End", end),
    ("BeginChild", begin_child),
    ("EndChild", end_child),
    ("SetNextWindowPos", set_next_window_pos),
    ("SetNextWindowSize", set_next_window_size),
    ("SetNextWindowBgAlpha", set_next_window_bg_alpha),
    ("Text", imgui_text),
    ("TextColored", text_colored),
    ("TextWrapped", text_wrapped),
    ("TextDisabled", text_disabled),
    ("LabelText", label_text),
    ("BulletText", bullet_text),
    ("Bullet", bullet),
    ("Button", button),
    ("SmallButton", small_button),
    ("InvisibleButton", invisible_button),
    ("ArrowButton", arrow_button),
    ("Checkbox", checkbox),
    ("RadioButton", radio_button),
    ("ProgressBar", progress_bar),
    ("Selectable", selectable),
    ("SliderFloat", slider_float),
    ("SliderInt", slider_int),
    ("DragFloat", drag_float),
    ("DragInt", drag_int),
    ("InputInt", input_int),
    ("InputFloat", input_float),
    ("InputText", input_text),
    ("InputTextMultiline", input_text_multiline),
    ("InputTextWithHint", input_text_with_hint),
    ("Combo", combo),
    ("BeginCombo", begin_combo),
    ("EndCombo", end_combo),
    ("ListBox", list_box),
    ("BeginListBox", begin_list_box),
    ("EndListBox", end_list_box),
    ("ColorEdit3", color_edit3),
    ("ColorEdit4", color_edit4),
    ("TreeNode", tree_node),
    ("TreePop", tree_pop),
    ("CollapsingHeader", collapsing_header),
    ("SetNextItemOpen", set_next_item_open),
    ("SetNextItemWidth", set_next_item_width),
    ("BeginTabBar", begin_tab_bar),
    ("EndTabBar", end_tab_bar),
    ("BeginTabItem", begin_tab_item),
    ("EndTabItem", end_tab_item),
    ("BeginTable", begin_table),
    ("EndTable", end_table),
    ("TableNextRow", table_next_row),
    ("TableNextColumn", table_next_column),
    ("TableSetColumnIndex", table_set_column_index),
    ("TableSetupColumn", table_setup_column),
    ("TableSetupScrollFreeze", table_setup_scroll_freeze),
    ("TableHeadersRow", table_headers_row),
    ("BeginMenuBar", begin_menu_bar),
    ("EndMenuBar", end_menu_bar),
    ("BeginMainMenuBar", begin_main_menu_bar),
    ("EndMainMenuBar", end_main_menu_bar),
    ("BeginMenu", begin_menu),
    ("EndMenu", end_menu),
    ("MenuItem", menu_item),
    ("OpenPopup", open_popup),
    ("BeginPopup", begin_popup),
    ("BeginPopupModal", begin_popup_modal),
    ("BeginPopupContextItem", begin_popup_context_item),
    ("BeginPopupContextWindow", begin_popup_context_window),
    ("EndPopup", end_popup),
    ("CloseCurrentPopup", close_current_popup),
    ("IsPopupOpen", is_popup_open),
    ("BeginTooltip", begin_tooltip),
    ("EndTooltip", end_tooltip),
    ("SetTooltip", set_tooltip),
    ("Separator", separator),
    ("SameLine", same_line),
    ("NewLine", new_line),
    ("Spacing", spacing),
    ("Dummy", dummy),
    ("Indent", indent),
    ("Unindent", unindent),
    ("AlignTextToFramePadding", align_text_to_frame_padding),
    ("SetCursorPos", set_cursor_pos),
    ("GetCursorPos", get_cursor_pos),
    ("GetCursorScreenPos", get_cursor_screen_pos),
    ("GetContentRegionAvail", get_content_region_avail),
    ("BeginGroup", begin_group),
    ("EndGroup", end_group),
    ("BeginDisabled", begin_disabled),
    ("EndDisabled", end_disabled),
    ("PushItemWidth", push_item_width),
    ("PopItemWidth", pop_item_width),
    ("PushTextWrapPos", push_text_wrap_pos),
    ("PopTextWrapPos", pop_text_wrap_pos),
    ("PushStyleColor", push_style_color),
    ("PopStyleColor", pop_style_color),
    ("PushStyleVar", push_style_var),
    ("PopStyleVar", pop_style_var),
    ("PushID", push_id),
    ("PopID", pop_id),
    ("IsItemHovered", is_item_hovered),
    ("IsItemActive", is_item_active),
    ("IsItemFocused", is_item_focused),
    ("IsItemVisible", is_item_visible),
    ("IsItemClicked", is_item_clicked),
    ("GetItemRectMin", get_item_rect_min),
    ("GetItemRectMax", get_item_rect_max),
    ("GetItemRectSize", get_item_rect_size),
    ("IsWindowHovered", is_window_hovered),
    ("IsWindowFocused", is_window_focused),
    ("GetWindowPos", get_window_pos),
    ("GetWindowSize", get_window_size),
    ("CalcTextSize", calc_text_size),
    ("GetDisplaySize", get_display_size),
    ("GetTextLineHeight", get_text_line_height),
    ("GetFrameHeight", get_frame_height),
    ("PlotLines", plot_lines),
    ("PlotHistogram", plot_histogram),
    ("GetForegroundDrawList", get_foreground_draw_list),
    ("GetBackgroundDrawList", get_background_draw_list),
    ("GetWindowDrawList", get_window_draw_list),
    ("SetInteractive", set_interactive),
    ("IsInteractive", is_interactive),
];

const DRAW_LIST: &[(&str, Api)] = &[
    ("AddLine", add_line),
    ("AddRect", add_rect_outline),
    ("AddRectFilled", add_rect_filled),
    ("AddCircle", add_circle_outline),
    ("AddCircleFilled", add_circle_filled),
    ("AddTriangle", add_triangle_outline),
    ("AddTriangleFilled", add_triangle_filled),
    ("AddText", add_text),
    ("AddPolyline", add_polyline),
];

const DRAW: &[(&str, Api)] = &[
    ("Line", draw_line),
    ("Rect", draw_rect_outline),
    ("RectFilled", draw_rect_filled),
    ("Circle", draw_circle_outline),
    ("CircleFilled", draw_circle_filled),
    ("Text", draw_text),
    ("ScreenSize", screen_size),
    ("Color", draw_color),
    ("Line3D", line_3d),
    ("Text3D", text_3d),
    ("Box3D", box_3d),
    ("BoundingBox", bounding_box),
    ("WorldToScreen", world_to_screen),
];

type Enum = (&'static str, &'static [(&'static str, i64)]);

const ENUMS: &[Enum] = &[
    (
        "WindowFlags",
        &[
            ("None", 0),
            ("NoTitleBar", 1),
            ("NoResize", 2),
            ("NoMove", 4),
            ("NoScrollbar", 8),
            ("NoScrollWithMouse", 16),
            ("NoCollapse", 32),
            ("AlwaysAutoResize", 64),
            ("NoBackground", 128),
            ("NoSavedSettings", 256),
            ("NoMouseInputs", 512),
            ("MenuBar", 1024),
            ("HorizontalScrollbar", 2048),
            ("NoFocusOnAppearing", 4096),
            ("NoBringToFrontOnFocus", 8192),
            ("AlwaysVerticalScrollbar", 16384),
            ("AlwaysHorizontalScrollbar", 32768),
            ("AlwaysUseWindowPadding", 65536),
            ("NoNavInputs", 262144),
            ("NoNavFocus", 524288),
            ("UnsavedDocument", 1048576),
            ("NoNav", 786432),
            ("NoDecoration", 43),
            ("NoInputs", 786944),
        ],
    ),
    (
        "InputTextFlags",
        &[
            ("None", 0),
            ("CharsDecimal", 1),
            ("CharsHexadecimal", 2),
            ("CharsUppercase", 4),
            ("CharsNoBlank", 8),
            ("AutoSelectAll", 16),
            ("EnterReturnsTrue", 32),
            ("AllowTabInput", 1024),
            ("CtrlEnterForNewLine", 2048),
            ("NoHorizontalScroll", 4096),
            ("AlwaysOverwrite", 8192),
            ("ReadOnly", 16384),
            ("Password", 32768),
            ("NoUndoRedo", 65536),
            ("CharsScientific", 131072),
            ("EscapeClearsAll", 1048576),
        ],
    ),
    (
        "TreeNodeFlags",
        &[
            ("None", 0),
            ("Selected", 1),
            ("Framed", 2),
            ("AllowItemOverlap", 4),
            ("NoTreePushOnOpen", 8),
            ("NoAutoOpenOnLog", 16),
            ("DefaultOpen", 32),
            ("OpenOnDoubleClick", 64),
            ("OpenOnArrow", 128),
            ("Leaf", 256),
            ("Bullet", 512),
            ("FramePadding", 1024),
            ("SpanAvailWidth", 2048),
            ("SpanFullWidth", 4096),
            ("NavLeftJumpsBackHere", 8192),
            ("CollapsingHeader", 26),
        ],
    ),
    (
        "SelectableFlags",
        &[
            ("None", 0),
            ("DontClosePopups", 1),
            ("SpanAllColumns", 2),
            ("AllowDoubleClick", 4),
            ("Disabled", 8),
            ("AllowItemOverlap", 16),
        ],
    ),
    (
        "ComboFlags",
        &[
            ("None", 0),
            ("PopupAlignLeft", 1),
            ("HeightSmall", 2),
            ("HeightRegular", 4),
            ("HeightLarge", 8),
            ("HeightLargest", 16),
            ("NoArrowButton", 32),
            ("NoPreview", 64),
        ],
    ),
    (
        "TabBarFlags",
        &[
            ("None", 0),
            ("Reorderable", 1),
            ("AutoSelectNewTabs", 2),
            ("TabListPopupButton", 4),
            ("NoCloseWithMiddleMouseButton", 8),
            ("NoTabListScrollingButtons", 16),
            ("NoTooltip", 32),
            ("FittingPolicyResizeDown", 64),
            ("FittingPolicyScroll", 128),
        ],
    ),
    (
        "TabItemFlags",
        &[
            ("None", 0),
            ("UnsavedDocument", 1),
            ("SetSelected", 2),
            ("NoCloseWithMiddleMouseButton", 4),
            ("NoTooltip", 16),
            ("NoReorder", 32),
            ("Leading", 64),
            ("Trailing", 128),
        ],
    ),
    (
        "TableFlags",
        &[
            ("None", 0),
            ("Resizable", 1),
            ("Reorderable", 2),
            ("Hideable", 4),
            ("Sortable", 8),
            ("NoSavedSettings", 16),
            ("ContextMenuInBody", 32),
            ("RowBg", 64),
            ("BordersInnerH", 128),
            ("BordersOuterH", 256),
            ("BordersInnerV", 512),
            ("BordersOuterV", 1024),
            ("BordersH", 384),
            ("BordersV", 1536),
            ("BordersInner", 640),
            ("BordersOuter", 1280),
            ("Borders", 1920),
            ("NoBordersInBody", 2048),
            ("NoBordersInBodyUntilResize", 4096),
            ("SizingFixedFit", 8192),
            ("SizingFixedSame", 16384),
            ("SizingStretchProp", 24576),
            ("SizingStretchSame", 32768),
            ("NoHostExtendX", 65536),
            ("NoHostExtendY", 131072),
            ("NoKeepColumnsVisible", 262144),
            ("PreciseWidths", 524288),
            ("NoClip", 1048576),
            ("PadOuterX", 2097152),
            ("NoPadOuterX", 4194304),
            ("NoPadInnerX", 8388608),
            ("ScrollX", 16777216),
            ("ScrollY", 33554432),
            ("SortMulti", 67108864),
            ("SortTristate", 134217728),
        ],
    ),
    (
        "TableColumnFlags",
        &[
            ("None", 0),
            ("Disabled", 1),
            ("DefaultHide", 2),
            ("DefaultSort", 4),
            ("WidthStretch", 8),
            ("WidthFixed", 16),
            ("NoResize", 32),
            ("NoReorder", 64),
            ("NoHide", 128),
            ("NoClip", 256),
            ("NoSort", 512),
            ("NoSortAscending", 1024),
            ("NoSortDescending", 2048),
            ("NoHeaderLabel", 4096),
            ("NoHeaderWidth", 8192),
            ("PreferSortAscending", 16384),
            ("PreferSortDescending", 32768),
            ("IndentEnable", 65536),
            ("IndentDisable", 131072),
        ],
    ),
    ("TableRowFlags", &[("None", 0), ("Headers", 1)]),
    (
        "SliderFlags",
        &[
            ("None", 0),
            ("AlwaysClamp", 16),
            ("Logarithmic", 32),
            ("NoRoundToFormat", 64),
            ("NoInput", 128),
        ],
    ),
    (
        "ColorEditFlags",
        &[
            ("None", 0),
            ("NoAlpha", 2),
            ("NoPicker", 4),
            ("NoOptions", 8),
            ("NoSmallPreview", 16),
            ("NoInputs", 32),
            ("NoTooltip", 64),
            ("NoLabel", 128),
            ("NoSidePreview", 256),
            ("NoDragDrop", 512),
            ("NoBorder", 1024),
            ("AlphaBar", 65536),
            ("AlphaPreview", 131072),
            ("AlphaPreviewHalf", 262144),
            ("HDR", 524288),
            ("DisplayRGB", 1048576),
            ("DisplayHSV", 2097152),
            ("DisplayHex", 4194304),
            ("Uint8", 8388608),
            ("Float", 16777216),
            ("PickerHueBar", 33554432),
            ("PickerHueWheel", 67108864),
            ("InputRGB", 134217728),
            ("InputHSV", 268435456),
        ],
    ),
    (
        "HoveredFlags",
        &[
            ("None", 0),
            ("ChildWindows", 1),
            ("RootWindow", 2),
            ("AnyWindow", 4),
            ("NoPopupHierarchy", 8),
            ("AllowWhenBlockedByPopup", 32),
            ("AllowWhenBlockedByActiveItem", 128),
            ("AllowWhenOverlapped", 256),
            ("AllowWhenDisabled", 512),
            ("NoNavOverride", 1024),
            ("RectOnly", 416),
            ("RootAndChildWindows", 3),
            ("DelayNormal", 2048),
            ("DelayShort", 4096),
            ("NoSharedDelay", 8192),
        ],
    ),
    (
        "FocusedFlags",
        &[
            ("None", 0),
            ("ChildWindows", 1),
            ("RootWindow", 2),
            ("AnyWindow", 4),
            ("NoPopupHierarchy", 8),
            ("RootAndChildWindows", 3),
        ],
    ),
    (
        "PopupFlags",
        &[
            ("None", 0),
            ("MouseButtonLeft", 0),
            ("MouseButtonRight", 1),
            ("MouseButtonMiddle", 2),
            ("NoOpenOverExistingPopup", 32),
            ("NoOpenOverItems", 64),
        ],
    ),
    (
        "Cond",
        &[
            ("None", 0),
            ("Always", 1),
            ("Once", 2),
            ("FirstUseEver", 4),
            ("Appearing", 8),
        ],
    ),
    (
        "Col",
        &[
            ("Text", 0),
            ("TextDisabled", 1),
            ("WindowBg", 2),
            ("ChildBg", 3),
            ("PopupBg", 4),
            ("Border", 5),
            ("BorderShadow", 6),
            ("FrameBg", 7),
            ("FrameBgHovered", 8),
            ("FrameBgActive", 9),
            ("TitleBg", 10),
            ("TitleBgActive", 11),
            ("TitleBgCollapsed", 12),
            ("MenuBarBg", 13),
            ("ScrollbarBg", 14),
            ("ScrollbarGrab", 15),
            ("ScrollbarGrabHovered", 16),
            ("ScrollbarGrabActive", 17),
            ("CheckMark", 18),
            ("SliderGrab", 19),
            ("SliderGrabActive", 20),
            ("Button", 21),
            ("ButtonHovered", 22),
            ("ButtonActive", 23),
            ("Header", 24),
            ("HeaderHovered", 25),
            ("HeaderActive", 26),
            ("Separator", 27),
            ("SeparatorHovered", 28),
            ("SeparatorActive", 29),
            ("ResizeGrip", 30),
            ("ResizeGripHovered", 31),
            ("ResizeGripActive", 32),
            ("Tab", 33),
            ("TabHovered", 34),
            ("TabActive", 35),
            ("TabUnfocused", 36),
            ("TabUnfocusedActive", 37),
            ("PlotLines", 38),
            ("PlotLinesHovered", 39),
            ("PlotHistogram", 40),
            ("PlotHistogramHovered", 41),
            ("TableHeaderBg", 42),
            ("TableBorderStrong", 43),
            ("TableBorderLight", 44),
            ("TableRowBg", 45),
            ("TableRowBgAlt", 46),
            ("TextSelectedBg", 47),
            ("DragDropTarget", 48),
            ("NavHighlight", 49),
            ("NavWindowingHighlight", 50),
            ("NavWindowingDimBg", 51),
            ("ModalWindowDimBg", 52),
        ],
    ),
    (
        "StyleVar",
        &[
            ("Alpha", 0),
            ("DisabledAlpha", 1),
            ("WindowPadding", 2),
            ("WindowRounding", 3),
            ("WindowBorderSize", 4),
            ("WindowMinSize", 5),
            ("WindowTitleAlign", 6),
            ("ChildRounding", 7),
            ("ChildBorderSize", 8),
            ("PopupRounding", 9),
            ("PopupBorderSize", 10),
            ("FramePadding", 11),
            ("FrameRounding", 12),
            ("FrameBorderSize", 13),
            ("ItemSpacing", 14),
            ("ItemInnerSpacing", 15),
            ("IndentSpacing", 16),
            ("CellPadding", 17),
            ("ScrollbarSize", 18),
            ("ScrollbarRounding", 19),
            ("GrabMinSize", 20),
            ("GrabRounding", 21),
            ("TabRounding", 22),
            ("ButtonTextAlign", 23),
            ("SelectableTextAlign", 24),
        ],
    ),
    (
        "Dir",
        &[
            ("None", -1),
            ("Left", 0),
            ("Right", 1),
            ("Up", 2),
            ("Down", 3),
        ],
    ),
    ("MouseButton", &[("Left", 0), ("Right", 1), ("Middle", 2)]),
];

fn function(
    lua: &Lua,
    shared: &Arc<Shared>,
    wrap: &Function,
    name: String,
    api: Api,
    target: Target,
    method: bool,
) -> mlua::Result<Function> {
    let shared = shared.clone();
    let raw = lua.create_function(move |lua, args: MultiValue| {
        let mut values: Vec<LuaValue> = args.into_iter().collect();
        if method && matches!(values.first(), Some(LuaValue::Table(_))) {
            values.remove(0);
        }
        let mut rec = lock(&shared.ui);
        if rec.cmds.len() >= MAX_COMMANDS {
            return failed(
                lua,
                &format!("{name}: more than {MAX_COMMANDS} drawing calls in one tick"),
            );
        }
        rec.used = true;
        let mut call = Call {
            lua,
            shared: &shared,
            rec: &mut rec,
            args: Args { values, at: 0 },
            target,
        };
        match api(&mut call) {
            Ok(values) => ok(values),
            Err(e) => failed(lua, &format!("{name}: {e}")),
        }
    })?;
    wrap.call(raw)
}

const TEXT_FLAGS: Enum = (
    "TextFlags",
    &[
        ("None", 0),
        ("Center", TEXT_CENTER as i64),
        ("Outline", TEXT_OUTLINE as i64),
    ],
);

/// The flag tables as Lua language server annotations, from the values scripts get.
pub fn annotations() -> String {
    let mut text = String::new();
    let tables = ENUMS
        .iter()
        .map(|e| ("ImGui", e))
        .chain([("Draw", &TEXT_FLAGS)]);
    for (owner, (name, values)) in tables {
        text.push_str(&format!("
{owner}.{name} = {{
"));
        for (field, value) in *values {
            text.push_str(&format!("    {field} = {value},
"));
        }
        text.push_str("}
");
    }
    text
}

fn enum_table(lua: &Lua, values: &[(&str, i64)]) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    for (name, value) in values {
        t.raw_set(*name, *value)?;
    }
    Ok(t)
}

pub fn install(lua: &Lua, shared: &Arc<Shared>, wrap: &Function) -> mlua::Result<()> {
    let imgui = lua.create_table()?;
    for &(name, api) in IMGUI {
        imgui.raw_set(
            name,
            function(
                lua,
                shared,
                wrap,
                format!("ImGui.{name}"),
                api,
                Target::Foreground,
                false,
            )?,
        )?;
    }
    for (slot, target) in [
        (FOREGROUND_LIST, Target::Foreground),
        (BACKGROUND_LIST, Target::Background),
        (WINDOW_LIST, Target::Window),
    ] {
        let handle = lua.create_table()?;
        for &(name, api) in DRAW_LIST {
            handle.raw_set(
                name,
                function(
                    lua,
                    shared,
                    wrap,
                    format!("DrawList:{name}"),
                    api,
                    target,
                    true,
                )?,
            )?;
        }
        lua.set_named_registry_value(slot, handle)?;
    }
    for (name, values) in ENUMS {
        imgui.raw_set(*name, enum_table(lua, values)?)?;
    }
    let draw = lua.create_table()?;
    for &(name, api) in DRAW {
        draw.raw_set(
            name,
            function(
                lua,
                shared,
                wrap,
                format!("Draw.{name}"),
                api,
                Target::Foreground,
                false,
            )?,
        )?;
    }
    draw.raw_set("TextFlags", enum_table(lua, TEXT_FLAGS.1)?)?;
    let g = lua.globals();
    g.raw_set("ImGui", imgui)?;
    g.raw_set("Draw", draw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::scripts::Replay;
    use crate::game::input;
    use crate::scripting::tests::Harness;

    #[test]
    fn the_editor_annotations_cover_every_function_and_compile() {
        let stubs = include_str!("../../../assets/types/imgui.lua");
        let tables = [("ImGui.", IMGUI), ("DrawList:", DRAW_LIST), ("Draw.", DRAW)];
        for (owner, functions) in tables {
            for (name, _) in functions {
                assert!(
                    stubs.contains(&format!("function {owner}{name}(")),
                    "{owner}{name} has no annotation"
                );
            }
        }
        let lua = Lua::new();
        for chunk in [
            format!("{stubs}{}", annotations()),
            include_str!("../../../assets/types/scripting.lua").to_owned(),
        ] {
            lua.load(chunk).exec().expect("the annotations run as Lua");
        }
    }

    fn drawn(resource: &str) -> bool {
        draw::lists()
            .iter()
            .any(|p| p.resource == resource && !p.list.cmds.is_empty())
    }

    /// Dear ImGui without a screen: the replay draws the published list of one resource, the mouse given.
    struct Screen {
        ctx: ::imgui::Context,
        replay: Replay,
    }

    impl Screen {
        fn new() -> Self {
            let mut ctx = ::imgui::Context::create();
            ctx.set_ini_filename(None);
            ctx.fonts()
                .add_font(&[::imgui::FontSource::DefaultFontData { config: None }]);
            ctx.fonts().build_rgba32_texture();
            ctx.io_mut().display_size = [800.0, 600.0];
            ctx.io_mut().delta_time = 1.0 / 60.0;
            Self {
                ctx,
                replay: Replay::default(),
            }
        }

        fn frame(&mut self, resource: &str, mouse: [f32; 2], down: bool) {
            let io = self.ctx.io_mut();
            io.add_mouse_pos_event(mouse);
            io.add_mouse_button_event(::imgui::MouseButton::Left, down);
            let lists: Vec<_> = draw::lists()
                .into_iter()
                .filter(|p| p.resource == resource)
                .collect();
            self.ctx.new_frame();
            self.replay.draw(&lists);
            self.ctx.render();
        }
    }

    #[test]
    fn colors_read_as_0xaarrggbb_or_a_table_of_bytes() {
        let ([r, g, b, a], table) = color_of(&LuaValue::Integer(0x80FF_8000)).unwrap();
        assert!(!table && r == 1.0 && (g - 128.0 / 255.0).abs() < 1e-6 && b == 0.0);
        assert!((a - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(packed([1.0, 0.0, 0.0, 1.0]), 0xFF00_00FF);
        assert!(color_of(&LuaValue::Integer(-1)).is_none());
        let lua = Lua::new();
        let t: LuaValue = lua.load("{255, 0, 128}").eval().unwrap();
        let (color, table) = color_of(&t).unwrap();
        assert!(table && color[3] == 1.0 && color[0] == 1.0);
        let back = color_back(&lua, color, false).unwrap();
        assert_eq!(back, LuaValue::Integer(0xFFFF_0080));
    }

    #[test]
    fn formats_take_one_conversion_of_their_type() {
        assert!(format_of(Some("%.2f m/s".into()), false).is_ok());
        assert!(format_of(Some("%d%%".into()), true).is_ok());
        assert!(format_of(Some("speed".into()), false).is_ok());
        for bad in ["%s", "%n", "%f %f", "%lld", "%*d"] {
            assert!(
                format_of(Some(bad.into()), bad.contains('d')).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn misuse_is_an_error_at_the_scripts_line_and_records_nothing() {
        let main = "local function try(f) local ok, e = pcall(f) print(e) end\n\
                    try(function() ImGui.End() end)\n\
                    ImGui.Begin('W')\n\
                    try(function() ImGui.TreePop() end)\n\
                    ImGui.PushStyleColor(ImGui.Col.Text, 0xFFFF0000)\n\
                    try(function() ImGui.End() end)\n\
                    ImGui.PopStyleColor()\n\
                    try(function() ImGui.PopStyleColor() end)\n\
                    try(function() ImGui.TableNextRow() end)\n\
                    try(function() ImGui.SliderFloat('s', 1, 0, 2, '%s') end)\n\
                    try(function() ImGui.BeginTabItem('t') end)\n\
                    ImGui.End()\n\
                    try(function() ImGui.Button('x') end)\n\
                    ImGui.SetNextWindowPos(1, 1)\n\
                    try(function() ImGui.Text('x') end)\n\
                    ImGui.Begin('W2') ImGui.End()\n\
                    print(pcall(Draw.Line, 0, 0, 1, 1, 'red'))";
        let mut h = Harness::new("imgui-misuse", &[("imgui_misuse/main.lua", main)]);
        h.scripting.start("imgui_misuse").unwrap();
        let out = h.take().join("\n");
        for wanted in [
            "imgui_misuse/main.lua:2: ImGui.End: no ImGui.Begin is open",
            "main.lua:4: ImGui.TreePop: the innermost open scope is ImGui.Begin at imgui_misuse/main.lua:3",
            "main.lua:6: ImGui.End: a PushStyleColor made since ImGui.Begin at imgui_misuse/main.lua:3 is not popped",
            "main.lua:8: ImGui.PopStyleColor: pops 1 but only 0 PushStyleColor",
            "main.lua:9: ImGui.TableNextRow: needs a table",
            "main.lua:10: ImGui.SliderFloat: format \"%s\"",
            "main.lua:11: ImGui.BeginTabItem: needs a tab bar",
            "main.lua:13: ImGui.Button: needs a window",
            "main.lua:15: ImGui.Text: SetNextWindowPos",
            "Draw.Line: argument 5: expected a color",
        ] {
            assert!(out.contains(wanted), "{wanted}\n---\n{out}");
        }
        h.tick(16);
        let list = draw::lists()
            .into_iter()
            .find(|p| p.resource == "imgui_misuse")
            .expect("the balanced calls are published");
        let windows = list
            .list
            .cmds
            .iter()
            .filter(|c| matches!(c, Cmd::Window { .. }))
            .count();
        assert_eq!(windows, 2);
        assert!(
            !list
                .list
                .cmds
                .iter()
                .any(|c| matches!(c, Cmd::Button { .. } | Cmd::Text(_)))
        );
        h.scripting.stop("imgui_misuse").unwrap();
    }

    #[test]
    fn a_scope_left_open_across_wait_is_reported_once_and_nothing_is_drawn() {
        let main = "CreateThread(function()\n\
                    while true do\n\
                    ImGui.Begin('Open')\n\
                    Wait(0)\n\
                    end\n\
                    end)";
        let mut h = Harness::new("imgui-wait", &[("imgui_wait/main.lua", main)]);
        h.scripting.start("imgui_wait").unwrap();
        h.take();
        for _ in 0..3 {
            h.tick(16);
        }
        let out = h.take().join("\n");
        let wanted = "ImGui.Begin at imgui_wait/main.lua:3 has no ImGui.End before Wait() or the end of its thread";
        assert_eq!(out.matches(wanted).count(), 1, "{out}");
        assert!(!drawn("imgui_wait"));
        h.scripting.stop("imgui_wait").unwrap();
    }

    #[test]
    fn a_stopped_or_failing_resource_loses_its_list_and_its_input_at_once() {
        let draws = "ImGui.SetInteractive(true)\n\
                     CreateThread(function() while true do ImGui.Begin('S') ImGui.Text('up') ImGui.End() Wait(0) end end)";
        let fails = "local n = 0\n\
                     CreateThread(function()\n\
                     while true do\n\
                     n = n + 1\n\
                     ImGui.Begin('F')\n\
                     if n == 2 then error('boom') end\n\
                     ImGui.End()\n\
                     Wait(0)\n\
                     end\n\
                     end)";
        let mut h = Harness::new(
            "imgui-stop",
            &[
                ("imgui_stop/main.lua", draws),
                ("imgui_fail/main.lua", fails),
            ],
        );
        h.scripting.start("imgui_stop").unwrap();
        h.scripting.start("imgui_fail").unwrap();
        h.tick(16);
        assert!(drawn("imgui_stop") && drawn("imgui_fail"));
        assert!(draw::interactive() && input::taken(input::Purpose::Ui));
        h.tick(16);
        assert!(!drawn("imgui_fail"), "the failed tick withdraws the list");
        assert!(h.printed("boom"));
        h.scripting.stop("imgui_stop").unwrap();
        assert!(!draw::lists().iter().any(|p| p.resource == "imgui_stop"));
        assert!(!input::taken(input::Purpose::Ui));
        h.scripting.stop("imgui_fail").unwrap();
    }

    #[test]
    fn clicks_and_values_come_back_at_the_next_tick() {
        let main = "local v = 50.0\n\
                    local clicks = 0\n\
                    CreateThread(function()\n\
                    while true do\n\
                    ImGui.SetNextWindowPos(0, 0)\n\
                    ImGui.SetNextWindowSize(300, 200)\n\
                    ImGui.Begin('Round', nil, ImGui.WindowFlags.NoTitleBar)\n\
                    if ImGui.Button('Go') then clicks = clicks + 1 print('clicked', clicks) end\n\
                    if ImGui.IsItemHovered() then print('hovered') end\n\
                    local changed\n\
                    v, changed = ImGui.SliderFloat('Value', v, 0, 100)\n\
                    if changed then print(('value %.1f'):format(v)) end\n\
                    ImGui.End()\n\
                    Wait(0)\n\
                    end\n\
                    end)";
        let mut h = Harness::new("imgui-round", &[("imgui_round/main.lua", main)]);
        h.scripting.start("imgui_round").unwrap();
        h.tick(16);
        h.take();
        let mut screen = Screen::new();
        for down in [false, true, false] {
            screen.frame("imgui_round", [15.0, 15.0], down);
        }
        h.tick(16);
        assert_eq!(h.take(), ["clicked    1", "hovered"]);
        for down in [false, true, true] {
            screen.frame("imgui_round", [12.0, 40.0], down);
        }
        h.tick(16);
        let out = h.take();
        let value: f32 = out
            .iter()
            .find_map(|l| l.strip_prefix("value "))
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{out:?}"));
        assert!(value < 10.0, "{value}");
        h.tick(16);
        assert!(
            !h.take()
                .iter()
                .any(|l| l.starts_with("value") || l.starts_with("clicked"))
        );
        h.scripting.stop("imgui_round").unwrap();
    }

    #[test]
    fn world_shapes_read_the_camera_once_a_tick_and_model_sizes_once() {
        let main = "print(Draw.Color(255, 0, 0) == 0xFFFF0000, Draw.Color(1, 2, 3, 4) == 0x04010203)\n\
                    Draw.Line(0, 0, 10, 10, 0xFFFFFFFF, 2)\n\
                    Draw.Text(5, 5, 'hi', {255, 255, 255}, 20, Draw.TextFlags.Center | Draw.TextFlags.Outline)\n\
                    print(Draw.WorldToScreen(vector3(0, 10, 0)))\n\
                    local ped = PlayerPedId()\n\
                    Draw.BoundingBox(ped, 0xFF00FF00)\n\
                    Draw.BoundingBox(ped, 0xFF00FF00, 2)\n\
                    Draw.Box3D(vector3(0, 0, 0), {x = 1, y = 1, z = 1}, 0xFFFFFFFF)";
        let mut h = Harness::new("imgui-world", &[("imgui_world/main.lua", main)]);
        h.scripting.start("imgui_world").unwrap();
        let out = h.take().join("\n");
        assert!(out.contains("true    true"), "{out}");
        assert!(
            out.contains("nil"),
            "a camera with no field of view sees nothing: {out}"
        );
        let calls = h.fake.calls.lock().unwrap().clone();
        let count = |name: &str| calls.iter().filter(|(n, _)| *n == name).count();
        assert_eq!(count("GET_FINAL_RENDERED_CAM_COORD"), 1);
        assert_eq!(count("GET_MODEL_DIMENSIONS"), 1);
        assert_eq!(count("GET_ENTITY_MODEL"), 2);
        assert!(calls.contains(&("GET_ENTITY_ROTATION", vec![0x10, 0x20, 2])));
        h.tick(16);
        let list = draw::lists()
            .into_iter()
            .find(|p| p.resource == "imgui_world")
            .unwrap();
        assert!(list.list.camera.is_some());
        let boxes = list
            .list
            .cmds
            .iter()
            .filter(|c| matches!(c, Cmd::World(_, Solid::Box { .. })))
            .count();
        assert_eq!(boxes, 3);
        h.scripting.stop("imgui_world").unwrap();
    }

    #[test]
    fn the_imgui_and_esp_examples_draw_without_errors() {
        let mut h = Harness::new(
            "imgui-examples",
            &[
                (
                    "imgui/manifest.lua",
                    include_str!("../../../assets/resources/[examples]/imgui/manifest.lua"),
                ),
                (
                    "imgui/main.lua",
                    include_str!("../../../assets/resources/[examples]/imgui/main.lua"),
                ),
                (
                    "esp/manifest.lua",
                    include_str!("../../../assets/resources/[examples]/esp/manifest.lua"),
                ),
                (
                    "esp/main.lua",
                    include_str!("../../../assets/resources/[examples]/esp/main.lua"),
                ),
            ],
        );
        h.scripting.start("imgui").unwrap();
        h.scripting.start("esp").unwrap();
        h.tick(16);
        assert!(h.scripting.command("imgui", &[], "imgui"));
        assert!(h.scripting.command("esp", &[], "esp"));
        h.tick(16);
        h.tick(16);
        assert!(!h.printed("SCRIPT ERROR"), "{:?}", h.take());
        let lists = draw::lists();
        let cmds = |name: &str| {
            lists
                .iter()
                .find(|p| p.resource == name)
                .map(|p| p.list.cmds.len())
                .unwrap_or(0)
        };
        let windows = lists.iter().find(|p| p.resource == "imgui").map_or(0, |p| {
            p.list
                .cmds
                .iter()
                .filter(|c| matches!(c, Cmd::Window { .. }))
                .count()
        });
        assert_eq!(windows, 2, "the clock and the window");
        assert!(cmds("esp") > 0);
        h.scripting.stop("imgui").unwrap();
        h.scripting.stop("esp").unwrap();
    }
}
