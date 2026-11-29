use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

const TABLE: &str = include_str!("../../data/natives.tsv");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    UInt,
    Bool,
    Float,
    Any,
    Pointer,
    Entity,
    Vector3,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "int" => Self::Int,
            "unsigned int" => Self::UInt,
            "BOOL" => Self::Bool,
            "float" => Self::Float,
            "Any" => Self::Any,
            "Any*" => Self::Pointer,
            "Entity" => Self::Entity,
            "Vector3" => Self::Vector3,
            _ => return None,
        })
    }

    pub fn cells(self) -> usize {
        match self {
            Self::Entity | Self::Vector3 => 2,
            _ => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::UInt => "unsigned int",
            Self::Bool => "BOOL",
            Self::Float => "float",
            Self::Any => "Any",
            Self::Pointer => "Any*",
            Self::Entity => "Entity",
            Self::Vector3 => "Vector3",
        }
    }
}

#[derive(Debug)]
pub struct Native {
    pub id: u64,
    pub namespace: &'static str,
    pub name: &'static str,
    pub ret: Option<Kind>,
    pub ret_cells: usize,
    pub arg_cells: usize,
    pub params: Vec<Kind>,
    pub rva: Option<u32>,
    pub confidence: &'static str,
}

impl Native {
    pub fn pascal(&self) -> String {
        pascal(self.name)
    }
}

impl fmt::Display for Native {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let params: Vec<&str> = self.params.iter().map(|k| k.label()).collect();
        write!(
            f,
            "{} {}({})",
            self.ret.map_or("void", Kind::label),
            self.name,
            params.join(", ")
        )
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

impl Db {
    pub fn parse(text: &'static str) -> Result<Self, String> {
        let mut natives = Vec::new();
        for (number, line) in text.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = |what: &str| format!("natives.tsv line {}: {what}", number + 1);
            let f: Vec<&'static str> = line.split('\t').collect();
            if f.len() != 9 {
                return Err(bad("expected 9 fields"));
            }
            let params = if f[6].is_empty() {
                Vec::new()
            } else {
                f[6].split(',')
                    .map(|p| Kind::parse(p).ok_or_else(|| bad(&format!("unknown type {p}"))))
                    .collect::<Result<Vec<_>, _>>()?
            };
            let native = Native {
                id: u64::from_str_radix(f[0], 16).map_err(|_| bad("bad id"))?,
                namespace: f[1],
                name: f[2],
                ret: match f[3] {
                    "void" => None,
                    other => Some(Kind::parse(other).ok_or_else(|| bad("unknown return type"))?),
                },
                ret_cells: f[4].parse().map_err(|_| bad("bad return cells"))?,
                arg_cells: f[5].parse().map_err(|_| bad("bad argument cells"))?,
                params,
                rva: u32::from_str_radix(f[7], 16).ok(),
                confidence: f[8],
            };
            if native.params.iter().map(|k| k.cells()).sum::<usize>() != native.arg_cells {
                return Err(bad("the parameters do not fill the argument cells"));
            }
            natives.push(native);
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

/// Where native calls go: the game's handlers in game, a stand-in in tests and previews.
pub trait Backend: Send + Sync {
    fn bound(&self, id: u64) -> bool;
    fn invoke(&self, id: u64, args: &[u64], ret: &mut [u64]) -> Result<(), Failure>;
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
        assert_eq!(coords.params, [Kind::Entity, Kind::Bool]);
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
