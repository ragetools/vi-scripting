pub mod luals;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

use serde::Deserialize;

const TABLE: &str = include_str!("../../data/natives.json");
const MAX_RET_CELLS: usize = 32;

/// How a value crosses into a native, whatever its declared type says it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    UInt,
    Int64,
    Hash,
    Bool,
    Float,
    Any,
    Pointer,
    Handle,
    Entity,
    Vector2,
    Vector3,
    String,
    Out(Out),
}

/// What a native writes behind a pointer it takes, read back once it returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    Int,
    Hash,
    Bool,
    Float,
    Vector3,
    Handle,
}

const HANDLES: [&str; 11] = [
    "AnimScene",
    "Blip",
    "Cam",
    "FireId",
    "Interior",
    "ItemSet",
    "Pickup",
    "Player",
    "Prompt",
    "ScrHandle",
    "Volume",
];

impl Kind {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "int" => Self::Int,
            "unsigned int" => Self::UInt,
            "int64" => Self::Int64,
            "Hash" => Self::Hash,
            "BOOL" => Self::Bool,
            "float" => Self::Float,
            "Any" => Self::Any,
            "Any*" => Self::Pointer,
            "Entity" | "Ped" | "Vehicle" | "Object" => Self::Entity,
            "Vector2" => Self::Vector2,
            "Vector3" => Self::Vector3,
            "const char*" => Self::String,
            "int*" => Self::Out(Out::Int),
            "Hash*" => Self::Out(Out::Hash),
            "BOOL*" => Self::Out(Out::Bool),
            "float*" => Self::Out(Out::Float),
            "Vector3*" => Self::Out(Out::Vector3),
            "Blip*" => Self::Out(Out::Handle),
            handle if HANDLES.contains(&handle) => Self::Handle,
            _ => return None,
        })
    }

    pub fn cells(self) -> usize {
        match self {
            Self::Entity | Self::Vector3 => 2,
            _ => 1,
        }
    }
}

#[derive(Debug)]
pub struct Param {
    pub name: &'static str,
    pub ty: &'static str,
    pub kind: Kind,
}

#[derive(Debug)]
pub struct Native {
    pub id: u64,
    pub namespace: &'static str,
    pub name: &'static str,
    pub ret: Option<Kind>,
    pub ret_ty: &'static str,
    pub ret_cells: usize,
    pub arg_cells: usize,
    pub params: Vec<Param>,
    pub rva: Option<u32>,
    pub confidence: &'static str,
}

impl Param {
    /// `p0`, `p1`... stand for a name nobody has found yet.
    pub fn named(&self) -> bool {
        !(self.name.starts_with('p') && self.name[1..].bytes().all(|b| b.is_ascii_digit()))
    }

    /// Its type, and its name when it has one: `Entity`, `Ped ped`.
    pub fn label(&self) -> String {
        if self.named() {
            format!("{} {}", self.ty, self.name)
        } else {
            self.ty.to_owned()
        }
    }
}

impl Native {
    pub fn pascal(&self) -> String {
        pascal(self.name)
    }
}

impl fmt::Display for Native {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<String> = self.params.iter().map(Param::label).collect();
        write!(f, "{} {}({})", self.ret_ty, self.name, params.join(", "))
    }
}

pub struct Db {
    natives: Vec<Native>,
    by_id: HashMap<u64, usize>,
    by_name: HashMap<&'static str, usize>,
    by_key: HashMap<String, Vec<usize>>,
}

pub fn db() -> &'static Db {
    static DB: OnceLock<Db> = OnceLock::new();
    DB.get_or_init(|| Db::parse(TABLE).unwrap_or_else(|_| Db::from(Vec::new())))
}

/// The lookup key shared by `GET_ENTITY_COORDS`, `GetEntityCoords` and `getEntityCoords`.
fn key(name: &str) -> String {
    name.chars()
        .filter(|&c| c != '_')
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn id_of(text: &str) -> Option<u64> {
    let hex = ["N_0x", "n_0x", "0x", "0X", "_0x"]
        .iter()
        .find_map(|p| text.strip_prefix(p))?;
    u64::from_str_radix(hex, 16).ok()
}

/// The name scripts call a native by: `GET_ENTITY_COORDS` is `GetEntityCoords`, a part starting with a digit
/// keeps its underscore (`GetGroundZFor_3dCoord`), an unnamed `_0x...` native is `N_0x...`.
pub fn pascal(name: &str) -> String {
    let trimmed = name.trim_start_matches('_');
    if let Some(hex) = trimmed.strip_prefix("0x") {
        return format!("N_0x{hex}");
    }
    let mut out = String::with_capacity(name.len());
    for part in trimmed.split('_').filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        if first.is_ascii_digit() {
            out.push('_');
            out.push(first);
        } else {
            out.push(first.to_ascii_uppercase());
        }
        out.extend(chars.map(|c| c.to_ascii_lowercase()));
    }
    out
}

impl From<Vec<Native>> for Db {
    fn from(natives: Vec<Native>) -> Self {
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, n) in natives.iter().enumerate() {
            by_key.entry(key(n.name)).or_default().push(i);
        }
        Self {
            by_id: natives.iter().enumerate().map(|(i, n)| (n.id, i)).collect(),
            by_name: natives
                .iter()
                .enumerate()
                .map(|(i, n)| (n.name, i))
                .collect(),
            by_key,
            natives,
        }
    }
}

#[derive(Deserialize)]
struct RawNative<'a> {
    #[serde(borrow)]
    name: &'a str,
    #[serde(borrow, default)]
    confidence: Option<&'a str>,
    #[serde(borrow)]
    return_type: &'a str,
    #[serde(borrow)]
    params: Vec<RawParam<'a>>,
    #[serde(borrow, default)]
    research: Research<'a>,
}

#[derive(Deserialize)]
struct RawParam<'a> {
    #[serde(borrow, rename = "type")]
    ty: &'a str,
    #[serde(borrow)]
    name: &'a str,
}

#[derive(Deserialize, Default)]
struct Research<'a> {
    #[serde(borrow, default)]
    rva: Option<&'a str>,
    arg_cells: Option<usize>,
    return_cells: Option<usize>,
}

fn hex(text: &str) -> Option<u64> {
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

fn native(namespace: &'static str, id: &str, raw: RawNative<'static>) -> Result<Native, String> {
    let bad = |what: String| format!("natives.json {namespace} {id} {}: {what}", raw.name);
    let id = hex(id).ok_or_else(|| bad("bad id".into()))?;
    if raw.name.is_empty() || !raw.name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(bad("unexpected name".into()));
    }
    let params = raw
        .params
        .iter()
        .map(|p| {
            Kind::parse(p.ty)
                .map(|kind| Param { name: p.name, ty: p.ty, kind })
                .ok_or_else(|| bad(format!("unknown parameter type {}", p.ty)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ret = match raw.return_type {
        "void" => None,
        other => Some(Kind::parse(other).ok_or_else(|| bad(format!("unknown return type {other}")))?),
    };
    let filled: usize = params.iter().map(|p| p.kind.cells()).sum();
    let arg_cells = raw.research.arg_cells.unwrap_or(filled);
    if arg_cells != filled {
        return Err(bad(format!(
            "its parameters fill {filled} cells, the game reads {arg_cells}"
        )));
    }
    let ret_cells = raw
        .research
        .return_cells
        .unwrap_or_else(|| ret.map_or(0, Kind::cells));
    if ret_cells > MAX_RET_CELLS {
        return Err(bad(format!("{ret_cells} return cells")));
    }
    Ok(Native {
        id,
        namespace,
        name: raw.name,
        ret,
        ret_ty: raw.return_type,
        ret_cells,
        arg_cells,
        params,
        rva: raw.research.rva.and_then(hex).and_then(|v| u32::try_from(v).ok()),
        confidence: raw.confidence.unwrap_or("unknown"),
    })
}

impl Db {
    /// The table as ragetools/vi-natives publishes it: `{NAMESPACE: {"0x<id>": native}}`.
    pub fn parse(text: &'static str) -> Result<Self, String> {
        let raw: BTreeMap<&'static str, BTreeMap<&'static str, RawNative<'static>>> =
            serde_json::from_str(text).map_err(|e| format!("natives.json: {e}"))?;
        let mut natives = Vec::new();
        for (namespace, entries) in raw {
            for (id, entry) in entries {
                natives.push(native(namespace, id, entry)?);
            }
        }
        natives.sort_by(|a, b| (a.namespace, a.name).cmp(&(b.namespace, b.name)));
        let mut names = HashSet::new();
        let duplicates: Vec<&str> = natives
            .iter()
            .filter(|n| !names.insert(n.name))
            .map(|n| n.name)
            .collect();
        if !duplicates.is_empty() {
            return Err(format!("natives.json: duplicate names {}", duplicates.join(", ")));
        }
        Ok(Self::from(natives))
    }

    pub fn len(&self) -> usize {
        self.natives.len()
    }

    pub fn is_empty(&self) -> bool {
        self.natives.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Native> {
        self.natives.iter()
    }

    pub fn by_id(&self, id: u64) -> Option<&Native> {
        self.by_id.get(&id).map(|&i| &self.natives[i])
    }

    /// By name in any of its spellings (`GET_ENTITY_COORDS`, `GetEntityCoords`) or by id (`N_0x6C66...`, `0x6C66...`).
    pub fn find(&self, name: &str) -> Option<&Native> {
        let name = name.trim();
        if let Some(id) = id_of(name) {
            return self.by_id(id);
        }
        if let Some(&i) = self.by_name.get(name) {
            return Some(&self.natives[i]);
        }
        match self.by_key.get(&key(name)).map(Vec::as_slice) {
            Some(&[i]) => Some(&self.natives[i]),
            Some(many) => many
                .iter()
                .map(|&i| &self.natives[i])
                .find(|n| n.pascal() == name),
            None => None,
        }
    }

    pub fn search<'a>(&'a self, filter: &str) -> impl Iterator<Item = &'a Native> + 'a {
        let wanted = key(filter);
        let namespace = filter.trim().to_owned();
        self.natives.iter().filter(move |n| {
            key(n.name).contains(&wanted) || n.namespace.eq_ignore_ascii_case(&namespace)
        })
    }
}

/// The engine's string hash (joaat): case-insensitive, `\` read as `/`, a leading quote ends at the next one.
pub fn joaat(text: &str) -> u32 {
    let bytes = text.as_bytes();
    let (quoted, body) = match bytes.first() {
        Some(b'"') => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut h: u32 = 0;
    for &b in body {
        if quoted && b == b'"' {
            break;
        }
        let c = match b {
            b'A'..=b'Z' => b + 32,
            b'\\' => b'/',
            _ => b,
        };
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

pub fn float_cell(v: f32) -> u64 {
    u64::from(v.to_bits())
}

pub fn cell_f32(cell: u64) -> f32 {
    f32::from_bits(cell as u32)
}

pub fn vec3_cells([x, y, z]: [f32; 3]) -> [u64; 2] {
    [float_cell(x) | (float_cell(y) << 32), float_cell(z)]
}

pub fn cells_vec3(cells: &[u64]) -> [f32; 3] {
    let at = |i: usize| cells.get(i).copied().unwrap_or(0);
    [cell_f32(at(0)), cell_f32(at(0) >> 32), cell_f32(at(1))]
}

#[derive(Debug)]
pub enum Failure {
    /// Not called: no handler, or not on the game's script thread.
    Refused(String),
    /// Called, and its fault caught.
    Fault(String),
}

/// A `Hash` result as the game wrote it: a 32-bit hash whole, a 64-bit one (model names) too. The result cells
/// start zeroed, so a hash written in 32 bits leaves the high half at 0.
pub fn hash_value(cell: u64) -> i64 {
    if cell >> 32 == 0 {
        i64::from(cell as u32)
    } else {
        cell as i64
    }
}

/// An object of the game's scripts kept from their collector: the collector reads the cell, keeps what it holds
/// alive and updates the cell when it moves the object. Dropping the root gives the cell back.
pub struct Root {
    cell: u64,
    release: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl Root {
    pub fn new(cell: u64, release: Box<dyn FnOnce() + Send + Sync>) -> Self {
        Self {
            cell,
            release: Some(release),
        }
    }

    /// The cell: a `ref` to the object, where a native may leave another object in its place.
    pub fn cell(&self) -> u64 {
        self.cell
    }

    /// The object where the collector keeps it now, 0 once the cell holds none.
    pub fn object(&self) -> u64 {
        crate::memory::read_array::<8>(self.cell).map_or(0, u64::from_le_bytes)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

/// A task of the game's scripts as it stands: its status as .NET numbers them (5 ran to completion, 6 canceled,
/// 7 faulted, below 5 not done) and the bytes of its result, final once it ran to completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptTask {
    pub status: u8,
    pub result: Vec<u8>,
}

impl ScriptTask {
    pub const COMPLETED: u8 = 5;
    pub const CANCELED: u8 = 6;
    pub const FAULTED: u8 = 7;

    pub fn done(&self) -> bool {
        (Self::COMPLETED..=Self::FAULTED).contains(&self.status)
    }

    pub fn status_name(&self) -> &'static str {
        match self.status {
            Self::COMPLETED => "completed",
            Self::CANCELED => "canceled",
            Self::FAULTED => "faulted",
            _ => "running",
        }
    }
}

/// The game's script VM, for natives that take or hand back its objects: type handles, tasks, arrays.
pub trait ScriptVm: Send + Sync {
    /// The handle natives take for a type of the game script natives run as, by its full name
    /// (``System.Threading.Tasks.Task`1<PedMethods+CharacterAppearanceHandle>``) or its 64-bit hash (`0x46D5...`).
    fn type_handle(&self, name: &str) -> Result<Option<u32>, String>;
    /// Keeps `object` from the collector.
    fn root(&self, object: u64) -> Result<Root, String>;
    /// A new array of the type `element` (a handle) with no element, kept from the collector.
    fn new_array(&self, element: u32, capacity: u32) -> Result<Root, String>;
    /// `None` when `object` is not a task.
    fn task(&self, object: u64) -> Option<ScriptTask>;
}

/// Where native calls go: the game's handlers in game, a stand-in in tests and previews.
pub trait Backend: Send + Sync {
    fn bound(&self, id: u64) -> bool;
    fn invoke(&self, id: u64, args: &[u64], ret: &mut [u64]) -> Result<(), Failure>;

    /// The engine object behind an entity, or `None` when it has none.
    fn entity_address(&self, _lo: u64, _hi: u64) -> Result<Option<u64>, Failure> {
        Err(Failure::Refused("the game is not available".into()))
    }

    /// Where the game's image is mapped.
    fn game_base(&self) -> Option<u64> {
        None
    }

    fn vm(&self) -> Option<Arc<dyn ScriptVm>> {
        None
    }
}

pub struct Unbound;

impl Backend for Unbound {
    fn bound(&self, _: u64) -> bool {
        false
    }

    fn invoke(&self, _: u64, _: &[u64], _: &mut [u64]) -> Result<(), Failure> {
        Err(Failure::Refused(
            "the game's natives are not available".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_table_parses_and_fills_its_cells() {
        let db = db();
        assert!(db.len() > 6000, "{} natives", db.len());
        let coords = db.find("GET_ENTITY_COORDS").unwrap();
        assert_eq!(coords.id, 0x6C66_0BB2_5792_A0F9);
        let kinds: Vec<Kind> = coords.params.iter().map(|p| p.kind).collect();
        assert_eq!(kinds, [Kind::Entity, Kind::Bool]);
        assert_eq!(
            (coords.arg_cells, coords.ret, coords.ret_cells),
            (3, Some(Kind::Vector3), 2)
        );
        assert_eq!(coords.rva, Some(0x3C0_9D00));
        assert_eq!(
            coords.to_string(),
            "Vector3 GET_ENTITY_COORDS(Entity, BOOL)"
        );
    }

    #[test]
    fn typed_handles_pointers_and_strings_have_a_kind() {
        let db = db();
        let ped = db.find("PLAYER_PED_ID").unwrap();
        assert_eq!((ped.ret, ped.ret_ty, ped.ret_cells), (Some(Kind::Entity), "Ped", 2));
        let kinds = |name: &str| -> Vec<Kind> {
            db.find(name).unwrap().params.iter().map(|p| p.kind).collect()
        };
        assert_eq!(
            kinds("_PARSEDDATA_TRY_GET_VECTOR"),
            [Kind::Int, Kind::Hash, Kind::Out(Out::Vector3), Kind::Int]
        );
        assert_eq!(kinds("_PRINT_LINE"), [Kind::String]);
        assert_eq!(Kind::parse("NotAType"), None);
    }

    #[test]
    fn every_spelling_finds_the_native() {
        let db = db();
        for name in [
            "GET_ENTITY_COORDS",
            "GetEntityCoords",
            "getEntityCoords",
            "N_0x6C660BB25792A0F9",
            "0x6c660bb25792a0f9",
        ] {
            assert_eq!(
                db.find(name).map(|n| n.name),
                Some("GET_ENTITY_COORDS"),
                "{name}"
            );
        }
        assert!(db.find("NOT_A_NATIVE_AT_ALL").is_none());
        assert_eq!(
            db.find("PlayerPedId").map(|n| n.ret),
            Some(Some(Kind::Entity))
        );
    }

    #[test]
    fn pascal_names_follow_the_usual_convention() {
        assert_eq!(pascal("GET_ENTITY_COORDS"), "GetEntityCoords");
        assert_eq!(pascal("GET_GROUND_Z_FOR_3D_COORD"), "GetGroundZFor_3dCoord");
        assert_eq!(pascal("_GET_TYPE_HANDLE"), "GetTypeHandle");
        assert_eq!(pascal("_0x5192505EB68D5FDD"), "N_0x5192505EB68D5FDD");
    }

    #[test]
    fn joaat_folds_case_and_slashes() {
        assert_eq!(joaat(""), 0);
        assert_eq!(joaat("PLAYER_PED_ID"), joaat("player_ped_id"));
        assert_eq!(joaat("a\\b"), joaat("a/b"));
        assert_eq!(joaat("\"ab\"cd"), joaat("ab"));
    }

    #[test]
    fn vectors_pack_into_two_cells() {
        let cells = vec3_cells([1.5, -2.0, 3.25]);
        assert_eq!(cells_vec3(&cells), [1.5, -2.0, 3.25]);
    }
}
