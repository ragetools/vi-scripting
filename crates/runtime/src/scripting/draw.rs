//! What scripts draw with Dear ImGui. A resource records commands during its script tick; at the end of the tick
//! the list is published, and the presenting thread replays it at every frame until a newer one comes. What the
//! player does with it (a click, a new value, a node opened, an item hovered) is delivered back, keyed by widget,
//! for the resource's next tick.

use crate::game::camera::{self, Source};
use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::game::input;
use crate::natives::{Backend, Failure, cell_f32, cells_vec3, db};

/// The scopes a list opens and closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Window,
    Child,
    Group,
    Disabled,
    Tooltip,
    TreeNode,
    TabBar,
    TabItem,
    Table,
    MenuBar,
    MainMenuBar,
    Menu,
    Popup,
    Combo,
    ListBox,
}

/// The scopes that open only when Dear ImGui says so: their body is skipped when it says no.
#[derive(Debug)]
pub enum Opener {
    TreeNode {
        label: CString,
        flags: i32,
    },
    TabBar {
        id: CString,
        flags: i32,
    },
    TabItem {
        label: CString,
        open: Option<bool>,
        flags: i32,
    },
    Table {
        id: CString,
        columns: i32,
        flags: i32,
        size: [f32; 2],
        inner_width: f32,
    },
    MenuBar,
    MainMenuBar,
    Menu {
        label: CString,
        enabled: bool,
    },
    Popup {
        id: CString,
        flags: i32,
    },
    PopupModal {
        name: CString,
        open: Option<bool>,
        flags: i32,
    },
    PopupContextItem {
        id: CString,
        flags: i32,
    },
    PopupContextWindow {
        id: Option<CString>,
        flags: i32,
    },
    Combo {
        label: CString,
        preview: CString,
        flags: i32,
    },
    ListBox {
        label: CString,
        size: [f32; 2],
    },
}

impl Opener {
    pub fn scope(&self) -> Scope {
        match self {
            Self::TreeNode { .. } => Scope::TreeNode,
            Self::TabBar { .. } => Scope::TabBar,
            Self::TabItem { .. } => Scope::TabItem,
            Self::Table { .. } => Scope::Table,
            Self::MenuBar => Scope::MenuBar,
            Self::MainMenuBar => Scope::MainMenuBar,
            Self::Menu { .. } => Scope::Menu,
            Self::Popup { .. }
            | Self::PopupModal { .. }
            | Self::PopupContextItem { .. }
            | Self::PopupContextWindow { .. } => Scope::Popup,
            Self::Combo { .. } => Scope::Combo,
            Self::ListBox { .. } => Scope::ListBox,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    Float(f32),
    Int(i32),
}

#[derive(Debug)]
pub enum Field {
    Slider {
        min: Number,
        max: Number,
    },
    Drag {
        speed: f32,
        min: Number,
        max: Number,
    },
    Input {
        step: Number,
        step_fast: Number,
    },
}

#[derive(Debug)]
pub enum Query {
    ItemHovered(i32),
    ItemActive,
    ItemFocused,
    ItemVisible,
    ItemClicked(i32),
    ItemRectMin,
    ItemRectMax,
    ItemRectSize,
    WindowPos,
    WindowSize,
    WindowHovered(i32),
    WindowFocused(i32),
    CursorPos,
    CursorScreenPos,
    ContentRegionAvail,
    PopupOpen(CString),
    TextSize(CString, f32),
}

impl Query {
    /// True for what lasts a single frame: it is delivered once, not kept.
    pub fn is_edge(&self) -> bool {
        matches!(self, Self::ItemClicked(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Foreground,
    Background,
    Window,
}

#[derive(Debug)]
pub enum Shape {
    Line {
        a: [f32; 2],
        b: [f32; 2],
        thickness: f32,
    },
    Rect {
        a: [f32; 2],
        b: [f32; 2],
        rounding: f32,
        thickness: f32,
        filled: bool,
    },
    Circle {
        center: [f32; 2],
        radius: f32,
        segments: i32,
        thickness: f32,
        filled: bool,
    },
    Triangle {
        a: [f32; 2],
        b: [f32; 2],
        c: [f32; 2],
        thickness: f32,
        filled: bool,
    },
    Text {
        at: [f32; 2],
        text: CString,
        size: f32,
        center: bool,
        outline: bool,
    },
    Polyline {
        points: Vec<[f32; 2]>,
        closed: bool,
        thickness: f32,
    },
}

/// A shape in the world, projected with the camera of its list at each frame.
#[derive(Debug)]
pub enum Solid {
    Line {
        a: [f32; 3],
        b: [f32; 3],
        thickness: f32,
    },
    Box {
        corners: [[f32; 3]; 8],
        thickness: f32,
    },
    Text {
        at: [f32; 3],
        text: CString,
        size: f32,
    },
}

/// One recorded call. `key` names a widget across ticks; `end` is the index of the `Close` of an `Open` whose body
/// the script recorded, `None` when the script was told the scope is closed.
#[derive(Debug)]
pub enum Cmd {
    Nop,
    Window {
        key: u64,
        name: CString,
        open: Option<bool>,
        flags: i32,
    },
    Child {
        key: u64,
        id: CString,
        size: [f32; 2],
        border: bool,
        flags: i32,
    },
    Group,
    Disabled(bool),
    Tooltip,
    Open {
        key: u64,
        opener: Opener,
        end: Option<usize>,
    },
    Close(Scope),
    NextWindowPos {
        at: [f32; 2],
        cond: i32,
        pivot: [f32; 2],
    },
    NextWindowSize {
        size: [f32; 2],
        cond: i32,
    },
    NextWindowBgAlpha(f32),
    NextItemWidth(f32),
    NextItemOpen {
        open: bool,
        cond: i32,
    },
    PushStyleColor(i32, [f32; 4]),
    PopStyleColor(i32),
    PushStyleVar(i32, [f32; 2], bool),
    PopStyleVar(i32),
    PushId(CString),
    PopId,
    PushItemWidth(f32),
    PopItemWidth,
    PushTextWrapPos(f32),
    PopTextWrapPos,
    Text(CString),
    TextColored([f32; 4], CString),
    TextWrapped(CString),
    TextDisabled(CString),
    LabelText(CString, CString),
    BulletText(CString),
    Bullet,
    Button {
        key: u64,
        label: CString,
        size: [f32; 2],
    },
    SmallButton {
        key: u64,
        label: CString,
    },
    InvisibleButton {
        key: u64,
        id: CString,
        size: [f32; 2],
    },
    ArrowButton {
        key: u64,
        id: CString,
        dir: i32,
    },
    Checkbox {
        key: u64,
        label: CString,
        value: bool,
    },
    RadioButton {
        key: u64,
        label: CString,
        active: bool,
    },
    Selectable {
        key: u64,
        label: CString,
        selected: bool,
        flags: i32,
        size: [f32; 2],
    },
    MenuItem {
        key: u64,
        label: CString,
        shortcut: Option<CString>,
        selected: bool,
        enabled: bool,
    },
    Header {
        key: u64,
        label: CString,
        flags: i32,
        collapsing: bool,
    },
    Number {
        key: u64,
        label: CString,
        value: Number,
        field: Field,
        format: Option<CString>,
        flags: i32,
    },
    InputText {
        key: u64,
        label: CString,
        hint: Option<CString>,
        text: String,
        multiline: Option<[f32; 2]>,
        flags: i32,
    },
    Combo {
        key: u64,
        label: CString,
        current: i32,
        items: Vec<CString>,
        height: i32,
    },
    ListBox {
        key: u64,
        label: CString,
        current: i32,
        items: Vec<CString>,
        height: i32,
    },
    ColorEdit {
        key: u64,
        label: CString,
        color: [f32; 4],
        alpha: bool,
        flags: i32,
    },
    ProgressBar {
        fraction: f32,
        size: [f32; 2],
        overlay: Option<CString>,
    },
    Plot {
        label: CString,
        values: Vec<f32>,
        overlay: Option<CString>,
        scale: [f32; 2],
        size: [f32; 2],
        histogram: bool,
    },
    Separator,
    SameLine(f32, f32),
    NewLine,
    Spacing,
    Dummy([f32; 2]),
    Indent(f32),
    Unindent(f32),
    AlignTextToFramePadding,
    SetCursorPos([f32; 2]),
    TableNextRow(i32, f32),
    TableNextColumn,
    TableSetColumnIndex(i32),
    TableSetupColumn(CString, i32, f32),
    TableSetupScrollFreeze(i32, i32),
    TableHeadersRow,
    OpenPopup(CString, i32),
    CloseCurrentPopup,
    SetTooltip(CString),
    Query(u64, Query),
    Draw(Target, u32, Shape),
    World(u32, Solid),
}

#[derive(Debug, Default)]
pub struct List {
    pub cmds: Vec<Cmd>,
    /// The last delivery the script had read when it recorded the list: a value the player changed after it
    /// is newer than the one recorded.
    pub seen: u64,
    /// The game's camera at the tick the list was recorded, when the list draws in the world.
    pub camera: Option<Camera>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Color([f32; 4]),
    Pair([f32; 2]),
}

/// Something the player did to a widget: its new value, and whether Dear ImGui returned true for it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub value: Option<Answer>,
    pub fired: bool,
}

impl Event {
    fn merge(&mut self, newer: Event) {
        if newer.value.is_some() {
            self.value = newer.value;
        }
        self.fired |= newer.fired;
    }
}

/// What one frame of a resource's list gave: every state that lasts (open, hovered, sizes), and events read once.
#[derive(Default)]
pub struct Delivery {
    pub seq: u64,
    pub state: Vec<(u64, Answer)>,
    pub events: Vec<(u64, Event)>,
}

/// What the script reads at the start of its tick. `state` is the last frame's whole answer when `delivered`.
#[derive(Default)]
pub struct Taken {
    pub state: HashMap<u64, Answer>,
    pub events: HashMap<u64, Event>,
    pub seq: u64,
    pub delivered: bool,
}

pub struct Published {
    pub resource: String,
    /// Changes when the resource starts again: what the presenting thread kept for it is thrown away.
    pub epoch: u64,
    pub list: Arc<List>,
}

struct Mailbox {
    epoch: u64,
    list: Arc<List>,
    seq: u64,
    state: HashMap<u64, Answer>,
    events: HashMap<u64, Event>,
    delivered: bool,
    interactive: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Metrics {
    pub display: [f32; 2],
    pub line_height: f32,
    pub frame_height: f32,
}

static BOXES: Mutex<BTreeMap<String, Mailbox>> = Mutex::new(BTreeMap::new());
static EPOCH: AtomicU64 = AtomicU64::new(1);
static METRICS: Mutex<Metrics> = Mutex::new(Metrics {
    display: [0.0; 2],
    line_height: 0.0,
    frame_height: 0.0,
});

const INTERACTIVE: u32 = input::CAPTURE_KEYBOARD | input::CAPTURE_MOUSE;

/// A widget's name across ticks, from the scope it is in and its label.
pub fn key(seed: u64, tag: &str, bytes: &[u8]) -> u64 {
    let mut h = seed ^ 0xCBF2_9CE4_8422_2325;
    for b in tag.bytes().chain([0xFF]).chain(bytes.iter().copied()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn grab(resource: &str, interactive: bool) {
    let devices = if interactive { INTERACTIVE } else { 0 };
    input::take(resource, input::Purpose::Ui, devices);
}

/// The list drawn from now on for `resource`. It takes the player's input while `interactive` and not empty.
pub fn publish(resource: &str, list: List, interactive: bool) {
    let interactive = interactive && !list.cmds.is_empty();
    let mut boxes = lock(&BOXES);
    let mailbox = boxes.entry(resource.to_owned()).or_insert_with(|| Mailbox {
        epoch: EPOCH.fetch_add(1, Ordering::Relaxed),
        list: Arc::default(),
        seq: 0,
        state: HashMap::new(),
        events: HashMap::new(),
        delivered: false,
        interactive: false,
    });
    mailbox.list = Arc::new(list);
    let changed = std::mem::replace(&mut mailbox.interactive, interactive) != interactive;
    drop(boxes);
    if changed {
        grab(resource, interactive);
    }
}

/// Nothing drawn for `resource` until it publishes again; what the player changed is kept.
pub fn withdraw(resource: &str) {
    let mut boxes = lock(&BOXES);
    let Some(mailbox) = boxes.get_mut(resource) else {
        return;
    };
    mailbox.list = Arc::default();
    let was = std::mem::replace(&mut mailbox.interactive, false);
    drop(boxes);
    if was {
        grab(resource, false);
    }
}

/// The resource stopped: its list, its state and its hold on the input go.
pub fn forget(resource: &str) {
    let gone = lock(&BOXES).remove(resource);
    if gone.is_some_and(|m| m.interactive) {
        grab(resource, false);
    }
}

pub fn take(resource: &str) -> Taken {
    let mut boxes = lock(&BOXES);
    let Some(mailbox) = boxes.get_mut(resource) else {
        return Taken::default();
    };
    Taken {
        state: std::mem::take(&mut mailbox.state),
        events: std::mem::take(&mut mailbox.events),
        seq: mailbox.seq,
        delivered: std::mem::take(&mut mailbox.delivered),
    }
}

/// Every published list, by resource name.
pub fn lists() -> Vec<Published> {
    lock(&BOXES)
        .iter()
        .map(|(resource, m)| Published {
            resource: resource.clone(),
            epoch: m.epoch,
            list: m.list.clone(),
        })
        .collect()
}

pub fn deliver(resource: &str, epoch: u64, delivery: Delivery) {
    let mut boxes = lock(&BOXES);
    let Some(mailbox) = boxes.get_mut(resource).filter(|m| m.epoch == epoch) else {
        return;
    };
    mailbox.seq = mailbox.seq.max(delivery.seq);
    mailbox.state = delivery.state.into_iter().collect();
    mailbox.delivered = true;
    for (key, event) in delivery.events {
        mailbox.events.entry(key).or_default().merge(event);
    }
}

/// True while a resource drawing something asked for the player's input.
pub fn interactive() -> bool {
    lock(&BOXES).values().any(|m| m.interactive)
}

pub fn set_metrics(metrics: Metrics) {
    *lock(&METRICS) = metrics;
}

/// The screen's size, known at every present even when nothing is drawn.
pub fn set_display(display: [f32; 2]) {
    lock(&METRICS).display = display;
}

/// The screen and font sizes of the last frame drawn.
pub fn metrics() -> Metrics {
    *lock(&METRICS)
}

/// The game's rendered camera: where it is, its rotation in radians (x pitch, y roll, z heading) and its field
/// of view as the game gives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub fov: f32,
}

/// How the game's field of view reads. Unconfirmed in game: `drawcheck` measures each against the game's own
/// projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fov {
    VerticalDegrees,
    HorizontalDegrees,
    VerticalRadians,
    HorizontalRadians,
}

impl Fov {
    pub const ALL: [Fov; 4] = [
        Fov::VerticalDegrees,
        Fov::HorizontalDegrees,
        Fov::VerticalRadians,
        Fov::HorizontalRadians,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::VerticalDegrees => "vertical-degrees",
            Self::HorizontalDegrees => "horizontal-degrees",
            Self::VerticalRadians => "vertical-radians",
            Self::HorizontalRadians => "horizontal-radians",
        }
    }
}

static FOV: AtomicU8 = AtomicU8::new(0);

pub fn fov() -> Fov {
    Fov::ALL[usize::from(FOV.load(Ordering::Relaxed)).min(Fov::ALL.len() - 1)]
}

pub fn set_fov(fov: Fov) {
    let index = Fov::ALL.iter().position(|f| *f == fov).unwrap_or(0);
    FOV.store(index as u8, Ordering::Relaxed);
}

/// Points closer to the camera than this, in metres along its view, are behind it.
pub const NEAR: f32 = 0.05;

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

/// The rotation's right, forward and up axes: heading about z, then pitch about x, then roll about y, so that
/// forward is (-sin z cos x, cos z cos x, sin x) as the game's cameras have it.
pub fn axes([x, y, z]: [f32; 3]) -> [[f32; 3]; 3] {
    let (sx, cx) = x.sin_cos();
    let (sy, cy) = y.sin_cos();
    let (sz, cz) = z.sin_cos();
    [
        [cz * cy - sz * sx * sy, sz * cy + cz * sx * sy, -cx * sy],
        [-sz * cx, cz * cx, sx],
        [cz * sy + sz * sx * cy, sz * sy - cz * sx * cy, cx * cy],
    ]
}

/// The eight corners of the box between `min` and `max`: bit 0 of the index picks x, bit 1 y, bit 2 z.
pub fn corners(min: [f32; 3], max: [f32; 3]) -> [[f32; 3]; 8] {
    std::array::from_fn(|i| std::array::from_fn(|k| if i >> k & 1 == 0 { min[k] } else { max[k] }))
}

/// A model's box from `min` to `max`, around an entity at `position` turned by `rotation`.
pub fn oriented(
    min: [f32; 3],
    max: [f32; 3],
    position: [f32; 3],
    rotation: [f32; 3],
) -> [[f32; 3]; 8] {
    let [right, forward, up] = axes(rotation);
    corners(min, max).map(|[x, y, z]| {
        std::array::from_fn(|k| position[k] + right[k] * x + forward[k] * y + up[k] * z)
    })
}

/// The twelve edges of [`corners`].
pub const EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

/// How a point of the world reaches the screen: a camera and its field of view, or the game's own matrix.
#[derive(Clone, Copy, Debug)]
enum Lens {
    Camera {
        origin: [f32; 3],
        axes: [[f32; 3]; 3],
        scale: [f32; 2],
        center: [f32; 2],
    },
    Matrix {
        matrix: [[f32; 4]; 4],
        scale: [f32; 2],
    },
}

/// The camera seen on a screen of a given size.
#[derive(Clone, Copy, Debug)]
pub struct View {
    lens: Lens,
}

impl View {
    pub fn new(camera: &Camera, display: [f32; 2], fov: Fov) -> Option<Self> {
        let [w, h] = display;
        let angle = match fov {
            Fov::VerticalDegrees | Fov::HorizontalDegrees => camera.fov.to_radians(),
            Fov::VerticalRadians | Fov::HorizontalRadians => camera.fov,
        };
        if !(w > 0.0 && h > 0.0 && angle > 0.0 && angle < std::f32::consts::PI) {
            return None;
        }
        let half = (angle / 2.0).tan();
        let (tx, ty) = match fov {
            Fov::VerticalDegrees | Fov::VerticalRadians => (half * w / h, half),
            Fov::HorizontalDegrees | Fov::HorizontalRadians => (half, half * h / w),
        };
        Some(Self {
            lens: Lens::Camera {
                origin: camera.position,
                axes: axes(camera.rotation),
                scale: [w / 2.0 / tx, h / 2.0 / ty],
                center: [w / 2.0, h / 2.0],
            },
        })
    }

    /// The game's projection: `[x, y, z, 1] * matrix` over its w lands in pixels of a `size` screen.
    pub fn from_matrix(matrix: [[f32; 4]; 4], size: [f32; 2], display: [f32; 2]) -> Option<Self> {
        let ok = size.iter().chain(&display).all(|&v| v > 0.0);
        ok.then(|| Self {
            lens: Lens::Matrix {
                matrix,
                scale: [display[0] / size[0], display[1] / size[1]],
            },
        })
    }

    /// The point before the divide: across, down or up, and its depth in front of the camera.
    fn homogeneous(&self, p: [f32; 3]) -> [f32; 3] {
        match &self.lens {
            Lens::Camera { origin, axes, .. } => {
                let d: [f32; 3] = std::array::from_fn(|k| p[k] - origin[k]);
                let [x, depth, z] = axes.map(|axis| dot(d, axis));
                [x, z, depth]
            }
            Lens::Matrix { matrix, .. } => {
                let row = |c: usize| p[0] * matrix[0][c] + p[1] * matrix[1][c] + p[2] * matrix[2][c] + matrix[3][c];
                [row(0), row(1), row(3)]
            }
        }
    }

    fn screen(&self, [x, y, w]: [f32; 3]) -> [f32; 2] {
        match &self.lens {
            Lens::Camera { scale, center, .. } => [
                center[0] + x / w * scale[0],
                center[1] - y / w * scale[1],
            ],
            Lens::Matrix { scale, .. } => [x / w * scale[0], y / w * scale[1]],
        }
    }

    /// Where `p` shows on screen, in pixels; `None` behind the camera.
    pub fn project(&self, p: [f32; 3]) -> Option<[f32; 2]> {
        let h = self.homogeneous(p);
        (h[2] >= NEAR).then(|| self.screen(h))
    }

    /// The part of the segment in front of the camera, on screen.
    pub fn segment(&self, a: [f32; 3], b: [f32; 3]) -> Option<([f32; 2], [f32; 2])> {
        let (mut a, mut b) = (self.homogeneous(a), self.homogeneous(b));
        if a[2] < NEAR && b[2] < NEAR {
            return None;
        }
        if a[2] < NEAR {
            a = lerp(a, b, (NEAR - a[2]) / (b[2] - a[2]));
        } else if b[2] < NEAR {
            b = lerp(b, a, (NEAR - b[2]) / (a[2] - b[2]));
        }
        Some((self.screen(a), self.screen(b)))
    }
}

/// The game's own projection from `source`, read now, on a `display` screen.
pub fn game_view(source: Source, display: [f32; 2]) -> Option<View> {
    let projection = camera::projection(source)?;
    View::from_matrix(projection.matrix, projection.size, display)
}

/// A native called from Rust by name; what it returns lands in `ret`.
pub fn call(
    backend: &dyn Backend,
    name: &str,
    args: &[u64],
    ret: &mut [u64],
) -> Result<(), String> {
    let native = db()
        .find(name)
        .ok_or_else(|| format!("{name} is not in the natives table"))?;
    if !backend.bound(native.id) {
        return Err(format!("{name} has no handler in this game build"));
    }
    backend
        .invoke(native.id, args, ret)
        .map_err(|failure| match failure {
            Failure::Refused(why) | Failure::Fault(why) => format!("{name}: {why}"),
        })
}

/// The camera the game rendered last: three natives.
pub fn read_camera(backend: &dyn Backend) -> Result<Camera, String> {
    let mut ret = [0u64; 2];
    call(backend, "GET_FINAL_RENDERED_CAM_COORD", &[], &mut ret)?;
    let position = cells_vec3(&ret);
    call(backend, "GET_FINAL_RENDERED_CAM_ROT", &[2], &mut ret)?;
    let rotation = cells_vec3(&ret);
    call(backend, "GET_FINAL_RENDERED_CAM_FOV", &[], &mut ret[..1])?;
    Ok(Camera {
        position,
        rotation,
        fov: cell_f32(ret[0]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01
    }

    fn camera(rotation: [f32; 3]) -> Camera {
        Camera {
            position: [0.0; 3],
            rotation,
            fov: 90.0,
        }
    }

    #[test]
    fn the_axes_follow_the_game_cameras() {
        let [right, forward, up] = axes([0.0; 3]);
        assert_eq!(
            (right, forward, up),
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0])
        );
        let (x, z) = (0.3_f32, 1.1_f32);
        let [_, forward, _] = axes([x, 0.0, z]);
        let expected = [-z.sin() * x.cos(), z.cos() * x.cos(), x.sin()];
        assert!(
            (0..3).all(|k| (forward[k] - expected[k]).abs() < 1e-6),
            "{forward:?}"
        );
        let [right, forward, up] = axes([0.4, 0.2, -0.7]);
        assert!(
            dot(right, forward).abs() < 1e-6
                && dot(right, up).abs() < 1e-6
                && dot(forward, up).abs() < 1e-6
        );
    }

    #[test]
    fn points_ahead_land_where_the_field_of_view_says() {
        let view = View::new(&camera([0.0; 3]), [200.0, 100.0], Fov::VerticalDegrees).unwrap();
        assert!(close(
            view.project([0.0, 10.0, 0.0]).unwrap(),
            [100.0, 50.0]
        ));
        assert!(close(
            view.project([0.0, 10.0, 10.0]).unwrap(),
            [100.0, 0.0]
        ));
        assert!(close(
            view.project([10.0, 10.0, 0.0]).unwrap(),
            [150.0, 50.0]
        ));
        let wide = View::new(&camera([0.0; 3]), [200.0, 100.0], Fov::HorizontalDegrees).unwrap();
        assert!(close(
            wide.project([10.0, 10.0, 0.0]).unwrap(),
            [200.0, 50.0]
        ));
        assert!(close(
            wide.project([0.0, 10.0, 10.0]).unwrap(),
            [100.0, -50.0]
        ));
        let turned = View::new(
            &camera([0.0, 0.0, std::f32::consts::FRAC_PI_2]),
            [200.0, 100.0],
            Fov::VerticalDegrees,
        )
        .unwrap();
        assert!(close(
            turned.project([-10.0, 0.0, 0.0]).unwrap(),
            [100.0, 50.0]
        ));
        assert_eq!(view.project([0.0, -10.0, 0.0]), None);
        assert!(
            View::new(
                &Camera {
                    fov: 0.0,
                    ..camera([0.0; 3])
                },
                [200.0, 100.0],
                Fov::VerticalDegrees
            )
            .is_none()
        );
    }

    #[test]
    fn segments_are_cut_at_the_near_plane_not_dropped() {
        let view = View::new(&camera([0.0; 3]), [200.0, 100.0], Fov::VerticalDegrees).unwrap();
        let (a, b) = view.segment([1.0, -10.0, 0.0], [1.0, 10.0, 0.0]).unwrap();
        assert!(close(a, [100.0 + 1.0 / NEAR * 50.0, 50.0]), "{a:?}");
        assert!(close(b, [105.0, 50.0]), "{b:?}");
        let (a, b) = view.segment([1.0, 10.0, 0.0], [1.0, -10.0, 0.0]).unwrap();
        assert!(close(a, [105.0, 50.0]) && close(b, [100.0 + 1.0 / NEAR * 50.0, 50.0]));
        assert_eq!(view.segment([0.0, -1.0, 0.0], [5.0, -2.0, 1.0]), None);
    }

    #[test]
    fn boxes_have_every_corner_and_turn_with_the_entity() {
        let all = corners([0.0, 0.0, 0.0], [1.0, 2.0, 3.0]);
        for x in [0.0, 1.0] {
            for y in [0.0, 2.0] {
                for z in [0.0, 3.0] {
                    assert!(all.contains(&[x, y, z]));
                }
            }
        }
        for (i, j) in EDGES {
            let differ = (0..3).filter(|k| all[i][*k] != all[j][*k]).count();
            assert_eq!(differ, 1, "edge {i}-{j}");
        }
        let turned = oriented(
            [-1.0, -2.0, 0.0],
            [1.0, 2.0, 1.0],
            [10.0, 20.0, 30.0],
            [0.0, 0.0, std::f32::consts::FRAC_PI_2],
        );
        let front = turned[2 | 4];
        assert!(
            (front[0] - 8.0).abs() < 1e-5
                && (front[1] - 19.0).abs() < 1e-5
                && (front[2] - 31.0).abs() < 1e-5,
            "{front:?}"
        );
    }

    #[test]
    fn a_withdrawn_list_keeps_its_mailbox_and_a_forgotten_one_goes() {
        let cmds = vec![Cmd::Separator];
        publish(
            "draw-test-mailbox",
            List {
                cmds,
                ..List::default()
            },
            true,
        );
        assert!(
            lists()
                .iter()
                .any(|p| p.resource == "draw-test-mailbox" && !p.list.cmds.is_empty())
        );
        withdraw("draw-test-mailbox");
        assert!(
            lists()
                .iter()
                .any(|p| p.resource == "draw-test-mailbox" && p.list.cmds.is_empty())
        );
        forget("draw-test-mailbox");
        assert!(!lists().iter().any(|p| p.resource == "draw-test-mailbox"));
    }
}
