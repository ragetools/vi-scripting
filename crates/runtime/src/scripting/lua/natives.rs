//! Natives as Lua functions: arguments checked and converted against the native table before anything reaches
//! the game, and the results converted back. `nil` where a native takes a pointer gives it a zeroed scratch
//! buffer: what a typed pointer (`int*`, `Vector3*`...) holds afterwards, or the buffer itself for `Any*`, comes
//! after the native's results.

use std::collections::VecDeque;

use mlua::{AnyUserData, Lua, MultiValue, Table, Value as LuaValue};

use super::script::{script_object, wrap_task};
use super::types::{Buffer, Entity, Vector3, entity, vector};
use crate::log::Level;
use crate::natives::{
    Backend, Failure, Kind, Native, Out, cell_f32, cells_vec3, float_cell, hash_value, joaat,
    vec3_cells,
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
        LuaValue::UserData(ud) => ud
            .borrow::<Buffer>()
            .ok()
            .map(|b| b.address())
            .or_else(|| script_object(value).and_then(|o| o.object().ok())),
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

fn vector2_of(value: &LuaValue, rest: &mut VecDeque<LuaValue>) -> Option<[f32; 2]> {
    match value {
        LuaValue::Integer(_) | LuaValue::Number(_) => {
            let x = number(value)?;
            let y = number(&rest.pop_front()?)?;
            Some([x as f32, y as f32])
        }
        LuaValue::Table(t) => {
            let field = |key: &str, index: i64| {
                t.get::<Option<f64>>(key)
                    .ok()
                    .flatten()
                    .or_else(|| t.get::<Option<f64>>(index).ok().flatten())
            };
            Some([field("x", 1)? as f32, field("y", 2)? as f32])
        }
        other => vector_of(other, &mut VecDeque::new()).map(|[x, y, _]| [x, y]),
    }
}

/// A scratch buffer a pointer argument points at, and what to hand back from it once the native returns.
enum Scratch {
    Buffer(AnyUserData),
    Out(Out, AnyUserData),
}

fn scratch_buffer(lua: &Lua) -> Result<(AnyUserData, u64), String> {
    let buffer = lua
        .create_userdata(Buffer::new(SCRATCH))
        .map_err(|e| e.to_string())?;
    let address = buffer
        .borrow::<Buffer>()
        .map_err(|e| e.to_string())?
        .address();
    Ok((buffer, address))
}

fn push(
    lua: &Lua,
    native: &Native,
    index: usize,
    args: &mut VecDeque<LuaValue>,
    cells: &mut Vec<u64>,
    scratch: &mut Vec<Scratch>,
) -> Result<(), String> {
    let param = &native.params[index];
    let value = args.pop_front().unwrap_or(LuaValue::Nil);
    let wrong = |what: &str| {
        format!(
            "{} argument {} ({}): {what}, got {}",
            native.name,
            index + 1,
            param.label(),
            value.type_name()
        )
    };
    if let Some(object) = script_object(&value) {
        let address = match param.kind {
            Kind::Pointer | Kind::Out(_) => object.cell(),
            Kind::Int | Kind::UInt | Kind::Int64 | Kind::Any | Kind::Handle => object.object(),
            _ => return Err(wrong("a script object passes only as a pointer or an integer")),
        };
        cells.push(address.map_err(|e| wrong(&e.to_string()))?);
        return Ok(());
    }
    match param.kind {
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
        Kind::Vector2 => {
            let [x, y] = vector2_of(&value, args)
                .ok_or_else(|| wrong("expected a vector, an {x, y} table or two numbers"))?;
            cells.push(float_cell(x) | (float_cell(y) << 32));
        }
        Kind::Pointer if value.is_nil() => {
            let (buffer, address) = scratch_buffer(lua)?;
            cells.push(address);
            scratch.push(Scratch::Buffer(buffer));
        }
        Kind::Out(out) if value.is_nil() => {
            let (buffer, address) = scratch_buffer(lua)?;
            cells.push(address);
            scratch.push(Scratch::Out(out, buffer));
        }
        Kind::String if matches!(value, LuaValue::String(_)) => {
            return Err(wrong(
                "the game takes a script String object here, Lua text is not converted yet",
            ));
        }
        Kind::Int
        | Kind::UInt
        | Kind::Int64
        | Kind::Hash
        | Kind::Bool
        | Kind::Any
        | Kind::Pointer
        | Kind::Handle
        | Kind::String
        | Kind::Out(_) => {
            cells.push(scalar(&value).ok_or_else(|| wrong("cannot pass this"))?);
        }
    }
    Ok(())
}

fn read_out(lua: &Lua, out: Out, buffer: &AnyUserData) -> mlua::Result<LuaValue> {
    let b = buffer.borrow::<Buffer>()?;
    Ok(match out {
        Out::Int => LuaValue::Integer(i64::from(b.read::<i32>(0)?)),
        Out::Hash => LuaValue::Integer(hash_value(b.read::<u64>(0)?)),
        Out::Bool => LuaValue::Boolean(b.read::<u32>(0)? != 0),
        Out::Float => LuaValue::Number(f64::from(b.read::<f32>(0)?)),
        Out::Vector3 => vector(lua, b.read::<[f32; 3]>(0)?.map(f64::from))?,
        Out::Handle => LuaValue::Integer(b.read::<i64>(0)?),
    })
}

fn decode(
    lua: &Lua,
    native: &Native,
    backend: &dyn Backend,
    ret: &[u64],
) -> mlua::Result<MultiValue> {
    let mut out = MultiValue::new();
    match native.ret {
        None => {}
        Some(Kind::Bool) => out.push_back(LuaValue::Boolean(ret[0] & 0xFF != 0)),
        Some(Kind::Int) => out.push_back(LuaValue::Integer(i64::from(ret[0] as u32 as i32))),
        Some(Kind::UInt) => out.push_back(LuaValue::Integer(i64::from(ret[0] as u32))),
        Some(Kind::Hash) => out.push_back(LuaValue::Integer(hash_value(ret[0]))),
        Some(Kind::Int64 | Kind::Handle | Kind::String | Kind::Out(_)) => {
            out.push_back(LuaValue::Integer(ret[0] as i64))
        }
        Some(Kind::Float) => out.push_back(LuaValue::Number(f64::from(cell_f32(ret[0])))),
        Some(Kind::Entity) => out.push_back(entity(lua, ret[0], ret[1])?),
        Some(Kind::Vector2) => {
            let t = lua.create_table()?;
            t.set("x", f64::from(cell_f32(ret[0])))?;
            t.set("y", f64::from(cell_f32(ret[0] >> 32)))?;
            out.push_back(LuaValue::Table(t));
        }
        Some(Kind::Vector3) => out.push_back(vector(lua, cells_vec3(ret).map(f64::from))?),
        Some(Kind::Any | Kind::Pointer) if native.ret_cells <= 1 => {
            out.push_back(wrap_task(lua, backend.vm(), ret[0])?)
        }
        Some(Kind::Any | Kind::Pointer) => {
            for &cell in &ret[..native.ret_cells.min(MAX_RET)] {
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
    for index in 0..native.params.len() {
        push(lua, native, index, &mut args, &mut cells, &mut scratch).map_err(Failure::Refused)?;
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
    let refused = |e: mlua::Error| Failure::Refused(e.to_string());
    let mut out = decode(lua, native, backend, &ret).map_err(refused)?;
    for extra in scratch {
        out.push_back(match extra {
            Scratch::Buffer(buffer) => LuaValue::UserData(buffer),
            Scratch::Out(kind, buffer) => read_out(lua, kind, &buffer).map_err(refused)?,
        });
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
    let params = lua.create_table()?;
    for (i, p) in native.params.iter().enumerate() {
        let param = lua.create_table()?;
        param.set("name", p.name)?;
        param.set("type", p.ty)?;
        params.set(i + 1, param)?;
    }
    t.set("params", params)?;
    t.set("returns", native.ret_ty)?;
    t.set("bound", bound)?;
    t.set("confidence", native.confidence)?;
    Ok(t)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::natives::db;

    struct Fake(Mutex<Vec<Vec<u64>>>);

    impl Backend for Fake {
        fn bound(&self, _: u64) -> bool {
            true
        }

        fn invoke(&self, id: u64, args: &[u64], ret: &mut [u64]) -> Result<(), Failure> {
            self.0.lock().unwrap().push(args.to_vec());
            let name = db().by_id(id).map_or("", |n| n.name);
            unsafe {
                match name {
                    "GET_SCREEN_COORD_FROM_WORLD_COORD" => {
                        (args[2] as *mut f32).write(0.25);
                        (args[3] as *mut f32).write(0.75);
                        ret[0] = 1;
                    }
                    "_PARSEDDATA_TRY_GET_VECTOR" => {
                        (args[2] as *mut [f32; 3]).write([1.0, 2.0, 3.0]);
                        ret[0] = 1;
                    }
                    "OPEN_SEQUENCE_TASK" => (args[0] as *mut i32).write(-7),
                    _ => {}
                }
            }
            Ok(())
        }
    }

    fn run(name: &str, args: &str) -> (Result<Vec<String>, String>, Vec<Vec<u64>>) {
        let lua = Lua::new();
        let fake = Fake(Mutex::new(Vec::new()));
        let native = db().find(name).unwrap();
        let args: MultiValue = lua.load(format!("return {args}")).eval().unwrap();
        let tostring: mlua::Function = lua.globals().get("tostring").unwrap();
        let result = call(&lua, native, &fake, args)
            .map(|out| {
                out.into_iter()
                    .map(|v| tostring.call::<String>(v).unwrap())
                    .collect()
            })
            .map_err(|f| format!("{f:?}"));
        (result, fake.0.into_inner().unwrap())
    }

    #[test]
    fn typed_pointers_come_back_after_the_result() {
        let (out, _) = run("GET_SCREEN_COORD_FROM_WORLD_COORD", "{1, 2, 3}");
        assert_eq!(out.unwrap(), ["true", "0.25", "0.75"]);
        let (out, _) = run("OPEN_SEQUENCE_TASK", "nil");
        assert_eq!(out.unwrap(), ["-7"]);
    }

    #[test]
    fn vector_pointers_read_three_floats() {
        let (out, calls) = run("_PARSEDDATA_TRY_GET_VECTOR", "1, 'key', nil, 0");
        assert_eq!(out.unwrap(), ["true", "vector3(1, 2, 3)"]);
        assert_eq!(calls[0][1], u64::from(joaat("key")));
    }

    #[test]
    fn vector2_packs_two_floats_in_one_cell() {
        let (_, calls) = run("_SET_POOL_CUE_STRIKE_OFFSET", "0, 1.5, -2");
        assert_eq!(calls[0][1], float_cell(1.5) | (float_cell(-2.0) << 32));
        let (_, calls) = run("_SET_POOL_CUE_STRIKE_OFFSET", "0, {x = 1.5, y = -2}");
        assert_eq!(calls[0][1], float_cell(1.5) | (float_cell(-2.0) << 32));
    }

    #[test]
    fn lua_text_is_refused_where_the_game_takes_a_string_object() {
        let (out, calls) = run("_PRINT_LINE", "'hello'");
        assert!(out.unwrap_err().contains("script String object"));
        assert!(calls.is_empty());
    }
}
