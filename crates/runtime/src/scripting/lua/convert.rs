use mlua::{Lua, MultiValue, Table, Value as LuaValue};

use super::types::{Buffer, Entity, Vector3, entity, vector};
use crate::scripting::Value;

const MAX_DEPTH: usize = 32;

pub fn from_lua(value: &LuaValue) -> Result<Value, String> {
    from(value, 0)
}

fn from(value: &LuaValue, depth: usize) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err(format!(
            "tables nest more than {MAX_DEPTH} deep (a table that holds itself?)"
        ));
    }
    Ok(match value {
        LuaValue::Nil => Value::Nil,
        LuaValue::Boolean(b) => Value::Bool(*b),
        LuaValue::Integer(i) => Value::Int(*i),
        LuaValue::Number(n) => Value::Float(*n),
        LuaValue::String(s) => Value::Str(s.to_string_lossy()),
        LuaValue::Table(t) => table(t, depth)?,
        LuaValue::UserData(ud) => {
            if let Ok(v) = ud.borrow::<Vector3>() {
                Value::Vector3([v.x, v.y, v.z])
            } else if let Ok(e) = ud.borrow::<Entity>() {
                Value::Entity(e.lo, e.hi)
            } else if let Ok(b) = ud.borrow::<Buffer>() {
                Value::Int(b.address() as i64)
            } else {
                return Err("this userdata cannot leave its resource".into());
            }
        }
        LuaValue::LightUserData(p) => Value::Int(p.0 as i64),
        other => {
            return Err(format!(
                "a {} cannot be passed to another resource",
                other.type_name()
            ));
        }
    })
}

fn table(t: &Table, depth: usize) -> Result<Value, String> {
    let len = t.raw_len();
    let mut pairs = Vec::new();
    for pair in t.pairs::<LuaValue, LuaValue>() {
        let (k, v) = pair.map_err(|e| e.to_string())?;
        pairs.push((from(&k, depth + 1)?, from(&v, depth + 1)?));
    }
    let list = pairs.len() == len
        && pairs
            .iter()
            .all(|(k, _)| matches!(k, Value::Int(i) if *i >= 1 && *i as usize <= len));
    if !list {
        return Ok(Value::Map(pairs));
    }
    let mut items = vec![Value::Nil; len];
    for (k, v) in pairs {
        if let Value::Int(i) = k {
            items[i as usize - 1] = v;
        }
    }
    Ok(Value::List(items))
}

pub fn to_lua(lua: &Lua, value: &Value) -> mlua::Result<LuaValue> {
    Ok(match value {
        Value::Nil => LuaValue::Nil,
        Value::Bool(b) => LuaValue::Boolean(*b),
        Value::Int(i) => LuaValue::Integer(*i),
        Value::Float(n) => LuaValue::Number(*n),
        Value::Str(s) => LuaValue::String(lua.create_string(s)?),
        Value::Vector3(v) => vector(lua, *v)?,
        Value::Entity(lo, hi) => entity(lua, *lo, *hi)?,
        Value::List(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for (i, item) in items.iter().enumerate() {
                t.raw_set(i + 1, to_lua(lua, item)?)?;
            }
            LuaValue::Table(t)
        }
        Value::Map(pairs) => {
            let t = lua.create_table_with_capacity(0, pairs.len())?;
            for (k, v) in pairs {
                t.raw_set(to_lua(lua, k)?, to_lua(lua, v)?)?;
            }
            LuaValue::Table(t)
        }
    })
}

pub fn from_lua_multi(values: &MultiValue) -> Result<Vec<Value>, String> {
    values.iter().map(from_lua).collect()
}

pub fn to_lua_multi(lua: &Lua, values: &[Value]) -> mlua::Result<MultiValue> {
    values
        .iter()
        .map(|v| to_lua(lua, v))
        .collect::<mlua::Result<Vec<_>>>()
        .map(MultiValue::from_vec)
}
