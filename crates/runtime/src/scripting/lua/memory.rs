//! `Memory`: reads of the game's memory that return nil where nothing is readable, and the addresses to start
//! from. No writes.

use std::sync::Arc;

use mlua::{Lua, Table, Value as LuaValue};

use super::Shared;
use super::types::{Buffer, Entity, Vector3, entity};
use crate::memory::{self, MAX_READ};
use crate::natives::Failure;

const STRING_MAX: usize = 256;

fn address(value: &LuaValue) -> mlua::Result<u64> {
    match value {
        LuaValue::Integer(i) => Ok(*i as u64),
        LuaValue::Number(n) if n.fract() == 0.0 && *n >= 0.0 && *n < 1.8e19 => Ok(*n as u64),
        LuaValue::UserData(ud) => ud
            .borrow::<Buffer>()
            .map(|b| b.address())
            .map_err(|_| mlua::Error::runtime("expected an address")),
        other => Err(mlua::Error::runtime(format!(
            "expected an address, got {}",
            other.type_name()
        ))),
    }
}

fn reader<const N: usize, R: mlua::IntoLua + 'static>(
    lua: &Lua,
    table: &Table,
    name: &str,
    convert: fn([u8; N]) -> R,
) -> mlua::Result<()> {
    table.set(
        name,
        lua.create_function(move |_, at: LuaValue| {
            Ok(memory::read_array::<N>(address(&at)?).map(convert))
        })?,
    )
}

fn length(n: Option<i64>, default: usize) -> mlua::Result<usize> {
    match n {
        None => Ok(default),
        Some(n) if n >= 1 && n as usize <= MAX_READ => Ok(n as usize),
        Some(_) => Err(mlua::Error::runtime(format!(
            "a read takes 1 to {MAX_READ} bytes"
        ))),
    }
}

fn f32_at(b: &[u8], at: usize) -> f64 {
    f64::from(f32::from_le_bytes(b[at..at + 4].try_into().unwrap()))
}

pub fn install(lua: &Lua, shared: &Arc<Shared>) -> mlua::Result<()> {
    let t = lua.create_table()?;
    reader(lua, &t, "ReadInt", |b: [u8; 4]| {
        i64::from(i32::from_le_bytes(b))
    })?;
    reader(lua, &t, "ReadUInt", |b: [u8; 4]| {
        i64::from(u32::from_le_bytes(b))
    })?;
    reader(lua, &t, "ReadInt64", i64::from_le_bytes)?;
    reader(lua, &t, "ReadPointer", i64::from_le_bytes)?;
    reader(lua, &t, "ReadFloat", |b: [u8; 4]| f32_at(&b, 0))?;
    reader(lua, &t, "ReadByte", |b: [u8; 1]| i64::from(b[0]))?;
    reader(lua, &t, "ReadBool", |b: [u8; 1]| b[0] != 0)?;
    reader(lua, &t, "ReadVector3", |b: [u8; 12]| {
        Vector3::new(f32_at(&b, 0), f32_at(&b, 4), f32_at(&b, 8))
    })?;
    t.set(
        "ReadEntity",
        lua.create_function(|lua, at: LuaValue| {
            memory::read_array::<16>(address(&at)?)
                .map(|b| {
                    let [lo, hi] =
                        [&b[..8], &b[8..]].map(|h| u64::from_le_bytes(h.try_into().unwrap()));
                    entity(lua, lo, hi)
                })
                .transpose()
        })?,
    )?;
    t.set(
        "ReadScriptArray",
        lua.create_function(|_, at: LuaValue| {
            Ok(match memory::script_array(address(&at)?) {
                Some(a) => (
                    Some(a.count as i64),
                    Some(a.first as i64),
                    Some(a.size as i64),
                ),
                None => (None, None, None),
            })
        })?,
    )?;
    t.set(
        "ReadString",
        lua.create_function(|lua, (at, max): (LuaValue, Option<i64>)| {
            memory::read_c_string(address(&at)?, length(max, STRING_MAX)?)
                .map(|text| lua.create_string(text))
                .transpose()
        })?,
    )?;
    t.set(
        "ReadBytes",
        lua.create_function(|lua, (at, n): (LuaValue, i64)| {
            memory::read_bytes(address(&at)?, length(Some(n), 0)?)
                .map(|bytes| lua.create_string(bytes))
                .transpose()
        })?,
    )?;
    t.set(
        "IsReadable",
        lua.create_function(|_, (at, n): (LuaValue, Option<i64>)| {
            let n = length(n, 1)?;
            Ok(memory::readable_len(address(&at)?, n) == n)
        })?,
    )?;
    let s = shared.clone();
    t.set(
        "GetEntityAddress",
        lua.create_function(move |_, entity: LuaValue| {
            let LuaValue::UserData(ud) = &entity else {
                return Err(mlua::Error::runtime("expected an entity"));
            };
            let e = *ud
                .borrow::<Entity>()
                .map_err(|_| mlua::Error::runtime("expected an entity"))?;
            match s.registry.natives.entity_address(e.lo, e.hi) {
                Ok(found) => Ok(found.map(|a| a as i64)),
                Err(Failure::Refused(why) | Failure::Fault(why)) => Err(mlua::Error::runtime(why)),
            }
        })?,
    )?;
    let s = shared.clone();
    t.set(
        "GetGameBase",
        lua.create_function(move |_, ()| Ok(s.registry.natives.game_base().map(|b| b as i64)))?,
    )?;
    lua.globals().set("Memory", t)
}
