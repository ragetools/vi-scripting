//! Natives as Lua functions: arguments checked and converted against the native table before anything reaches
//! the game, and the results converted back. `nil` where a native takes a pointer gives it a zeroed scratch
//! buffer, returned after its results.

use std::collections::VecDeque;

use mlua::{AnyUserData, Lua, MultiValue, Table, Value as LuaValue};

use super::types::{Buffer, Entity, Vector3, entity, vector};
use crate::log::Level;
use crate::natives::{
    Backend, Failure, Kind, Native, cell_f32, cells_vec3, float_cell, joaat, vec3_cells,
};
use crate::scripting::Registry;

const SCRATCH: usize = 4096;
const MAX_RET: usize = 32;

/// What the script is told; a fault is also logged, it says something about the game.
pub fn message(registry: &Registry, resource: &str, name: &str, failure: Failure) -> String {
    match failure {
        Failure::Refused(text) => text,
        Failure::Fault(text) => {
            registry.log(
                Level::Warn,
                "natives",
                format!("{name} faulted in {resource}: {text}; the game keeps running"),
            );
            format!("{name} faulted: {text}")
        }
    }
}

fn number(value: &LuaValue) -> Option<f64> {
    match value {
        LuaValue::Integer(i) => Some(*i as f64),
        LuaValue::Number(n) => Some(*n),
        _ => None,
    }
}

/// One cell from a Lua value: integers as they are, booleans 0 or 1, strings hashed, buffers by address.
fn scalar(value: &LuaValue) -> Option<u64> {
    match value {
        LuaValue::Nil => Some(0),
        LuaValue::Boolean(b) => Some(u64::from(*b)),
        LuaValue::Integer(i) => Some(*i as u64),
        LuaValue::Number(n) if n.fract() == 0.0 && n.abs() < 9.0e15 => Some(*n as i64 as u64),
        LuaValue::Number(n) => Some(float_cell(*n as f32)),
        LuaValue::String(s) => Some(u64::from(joaat(&s.to_string_lossy()))),
        LuaValue::UserData(ud) => ud.borrow::<Buffer>().ok().map(|b| b.address()),
        LuaValue::LightUserData(p) => Some(p.0 as u64),
        _ => None,
    }
}

fn entity_of(value: &LuaValue) -> Option<(u64, u64)> {
    match value {
        LuaValue::Nil | LuaValue::Integer(0) => Some((0, 0)),
        LuaValue::UserData(ud) => ud.borrow::<Entity>().ok().map(|e| (e.lo, e.hi)),
        _ => None,
    }
}

fn vector_of(value: &LuaValue, rest: &mut VecDeque<LuaValue>) -> Option<[f32; 3]> {
    let field = |t: &Table, key: &str, index: i64| {
        t.get::<Option<f64>>(key)
            .ok()
            .flatten()
            .or_else(|| t.get::<Option<f64>>(index).ok().flatten())
    };
    match value {
        LuaValue::UserData(ud) => ud
            .borrow::<Vector3>()
            .ok()
            .map(|v| [v.x as f32, v.y as f32, v.z as f32]),
        LuaValue::Table(t) => Some([
            field(t, "x", 1)? as f32,
            field(t, "y", 2)? as f32,
            field(t, "z", 3)? as f32,
        ]),
        LuaValue::Integer(_) | LuaValue::Number(_) => {
            let x = number(value)?;
            let y = number(&rest.pop_front()?)?;
            let z = number(&rest.pop_front()?)?;
            Some([x as f32, y as f32, z as f32])
        }
        _ => None,
    }
}

fn push(
    lua: &Lua,
    native: &Native,
    index: usize,
    kind: Kind,
    args: &mut VecDeque<LuaValue>,
    cells: &mut Vec<u64>,
    scratch: &mut Vec<AnyUserData>,
) -> Result<(), String> {
    let value = args.pop_front().unwrap_or(LuaValue::Nil);
    let wrong = |what: &str| {
        format!(
            "{} argument {} ({}): {what}, got {}",
            native.name,
            index + 1,
            kind.label(),
            value.type_name()
        )
    };
    match kind {
        Kind::Float => {
            let n = number(&value).ok_or_else(|| wrong("expected a number"))?;
            cells.push(float_cell(n as f32));
        }
        Kind::Entity => {
            let (lo, hi) = entity_of(&value).ok_or_else(|| wrong("expected an entity"))?;
            cells.extend([lo, hi]);
        }
        Kind::Vector3 => {
            let v = vector_of(&value, args)
                .ok_or_else(|| wrong("expected a vector3, an {x, y, z} table or three numbers"))?;
            cells.extend(vec3_cells(v));
        }
        Kind::Pointer if value.is_nil() => {
            let buffer = lua
                .create_userdata(Buffer::new(SCRATCH))
                .map_err(|e| e.to_string())?;
            let address = buffer
                .borrow::<Buffer>()
                .map_err(|e| e.to_string())?
                .address();
            cells.push(address);
            scratch.push(buffer);
        }
        Kind::Int | Kind::UInt | Kind::Bool | Kind::Any | Kind::Pointer => {
            cells.push(scalar(&value).ok_or_else(|| wrong("cannot pass this"))?);
        }
    }
    Ok(())
}

fn decode(lua: &Lua, native: &Native, ret: &[u64]) -> mlua::Result<MultiValue> {
    let mut out = MultiValue::new();
    match native.ret {
        None => {}
        Some(Kind::Bool) => out.push_back(LuaValue::Boolean(ret[0] & 0xFF != 0)),
        Some(Kind::Int) => out.push_back(LuaValue::Integer(i64::from(ret[0] as u32 as i32))),
        Some(Kind::UInt) => out.push_back(LuaValue::Integer(i64::from(ret[0] as u32))),
        Some(Kind::Float) => out.push_back(LuaValue::Number(f64::from(cell_f32(ret[0])))),
        Some(Kind::Entity) => out.push_back(entity(lua, ret[0], ret[1])?),
        Some(Kind::Vector3) => out.push_back(vector(lua, cells_vec3(ret).map(f64::from))?),
        Some(Kind::Any | Kind::Pointer) => {
            for &cell in &ret[..native.ret_cells.clamp(1, MAX_RET)] {
                out.push_back(LuaValue::Integer(cell as i64));
            }
        }
    }
    Ok(out)
}

pub fn call(
    lua: &Lua,
    native: &Native,
    backend: &dyn Backend,
    args: MultiValue,
) -> Result<MultiValue, Failure> {
    if !backend.bound(native.id) {
        return Err(Failure::Refused(format!(
            "{} has no handler in this game build",
            native.name
        )));
    }
    let given = args.len();
    let mut args: VecDeque<LuaValue> = args.into_iter().collect();
    let mut cells = Vec::with_capacity(native.arg_cells);
    let mut scratch = Vec::new();
    for (index, &kind) in native.params.iter().enumerate() {
        push(
            lua,
            native,
            index,
            kind,
            &mut args,
            &mut cells,
            &mut scratch,
        )
        .map_err(Failure::Refused)?;
    }
    if !args.is_empty() {
        return Err(Failure::Refused(format!(
            "{} takes {} argument(s), {given} given: {native}",
            native.name,
            native.params.len()
        )));
    }
    let mut ret = [0u64; MAX_RET];
    let back = native.ret_cells.clamp(1, MAX_RET);
    backend.invoke(native.id, &cells, &mut ret[..back])?;
    let mut out = decode(lua, native, &ret).map_err(|e| Failure::Refused(e.to_string()))?;
    for buffer in scratch {
        out.push_back(LuaValue::UserData(buffer));
    }
    Ok(out)
}

/// A native the table does not know: each argument by its Lua type, the first result cell as an integer.
pub fn call_raw(id: u64, backend: &dyn Backend, args: MultiValue) -> Result<MultiValue, Failure> {
    if !backend.bound(id) {
        return Err(Failure::Refused(format!(
            "no native {id:#018X} in this game build"
        )));
    }
    let mut cells = Vec::new();
    for (i, value) in args.iter().enumerate() {
        if let LuaValue::UserData(ud) = value {
            if let Ok(e) = ud.borrow::<Entity>() {
                cells.extend([e.lo, e.hi]);
                continue;
            }
            if let Ok(v) = ud.borrow::<Vector3>() {
                cells.extend(vec3_cells([v.x as f32, v.y as f32, v.z as f32]));
                continue;
            }
        }
        cells.push(scalar(value).ok_or_else(|| {
            Failure::Refused(format!(
                "argument {}: cannot pass a {}",
                i + 1,
                value.type_name()
            ))
        })?);
    }
    let mut ret = [0u64; 4];
    backend.invoke(id, &cells, &mut ret)?;
    Ok(MultiValue::from_vec(vec![LuaValue::Integer(ret[0] as i64)]))
}

pub fn info(lua: &Lua, native: &Native, bound: bool) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("name", native.name)?;
    t.set("namespace", native.namespace)?;
    t.set("call", native.pascal())?;
    t.set("id", format!("{:#018X}", native.id))?;
    t.set(
        "params",
        lua.create_sequence_from(native.params.iter().map(|k| k.label()))?,
    )?;
    t.set("returns", native.ret.map_or("void", Kind::label))?;
    t.set("bound", bound)?;
    t.set("confidence", native.confidence)?;
    Ok(t)
}
