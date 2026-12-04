use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration;

use mlua::{Function, Lua, MultiValue, Table, Value as LuaValue};

use super::types::{Buffer, MAX_BUFFER, Vector3};
use super::{Outcome, Shared, convert, describe, natives};
use crate::keys;
use crate::log::Level;
use crate::natives::{Native, db, joaat};
use crate::scripting::{Callable, Value};

/// `finish` turns the Rust side's `(false, message)` into a Lua error at the caller's line, so `pcall` and
/// the console see `main.lua:12: message` as from any Lua function.
const PRELUDE: &str = r#"
local function finish(ok, ...)
    if ok then
        return ...
    end
    error((...), 2)
end

do
    local raw_invoke = InvokeNative
    function InvokeNative(...)
        return finish(raw_invoke(...))
    end
end

function Wait(ms)
    coroutine.yield(ms or 0)
end

Scripting = {
    Wait = Wait,
    CreateThread = CreateThread,
    CreateThreadNow = CreateThreadNow,
    SetTimeout = SetTimeout,
    InvokeNative = InvokeNative,
    Trace = function(...) print(...) end,
}

do
    local raw_load = load
    load = function(chunk, name, mode, ...)
        return raw_load(chunk, name, 't', ...)
    end
end

do
    local export, call = __vi_export, __vi_call_export
    __vi_export, __vi_call_export = nil, nil
    exports = setmetatable({}, {
        __call = function(_, name, fn)
            export(name, fn)
        end,
        __index = function(_, resource)
            local proxy = {}
            return setmetatable(proxy, {
                __index = function(_, name)
                    return function(first, ...)
                        if first == proxy then
                            return finish(call(resource, name, ...))
                        end
                        return finish(call(resource, name, first, ...))
                    end
                end,
            })
        end,
    })
end

return function(raw)
    return function(...)
        return finish(raw(...))
    end
end
"#;

const WRAP: &str = "vi.wrap";

pub(super) fn ok(mut values: MultiValue) -> mlua::Result<MultiValue> {
    values.push_front(LuaValue::Boolean(true));
    Ok(values)
}

pub(super) fn failed(lua: &Lua, message: &str) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![
        LuaValue::Boolean(false),
        LuaValue::String(lua.create_string(message)?),
    ]))
}

fn stopped() -> String {
    "the resource stopped".to_owned()
}

/// A native as scripts call it: checked, converted, and failing like a Lua function.
fn native_function(
    lua: &Lua,
    native: &'static Native,
    shared: &Arc<Shared>,
) -> mlua::Result<Function> {
    let registry = shared.registry.clone();
    let resource = shared.resource.clone();
    let counter = Arc::downgrade(shared);
    let raw = lua.create_function(move |lua, args: MultiValue| {
        if let Some(shared) = counter.upgrade() {
            shared.count_native();
        }
        match natives::call(lua, native, registry.natives.as_ref(), args) {
            Ok(values) => ok(values),
            Err(failure) => failed(
                lua,
                &natives::message(&registry, &resource, native.name, failure),
            ),
        }
    })?;
    let wrap: Function = lua.named_registry_value(WRAP)?;
    wrap.call(raw)
}

/// An event handler or a command: a new script thread, so it may `Wait`.
fn handler(shared: &Arc<Shared>, func: Function) -> Callable {
    let weak = Arc::downgrade(shared);
    Arc::new(move |args: Vec<Value>| {
        let shared = weak.upgrade().ok_or_else(stopped)?;
        let lua = shared.lua().ok_or_else(stopped)?;
        let args = convert::to_lua_multi(&lua, &args).map_err(|e| describe(&e))?;
        shared
            .spawn(&lua, func.clone(), args, None)
            .map(|_| Vec::new())
    })
}

/// An export: runs to its end and returns its values to the caller.
fn export(shared: &Arc<Shared>, func: Function) -> Callable {
    let weak = Arc::downgrade(shared);
    Arc::new(move |args: Vec<Value>| {
        let shared = weak.upgrade().ok_or_else(stopped)?;
        let lua = shared.lua().ok_or_else(stopped)?;
        let args = convert::to_lua_multi(&lua, &args).map_err(|e| describe(&e))?;
        let thread = lua.create_thread(func.clone()).map_err(|e| describe(&e))?;
        match shared.resume(&thread, args)? {
            Outcome::Done(values) => convert::from_lua_multi(&values),
            Outcome::Waiting(_) => Err("an export must return without Wait()".into()),
        }
    })
}

fn read_inside(dir: &Path, file: &str) -> Option<String> {
    let path = Path::new(file);
    let escapes = path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    if escapes {
        return None;
    }
    std::fs::read_to_string(dir.join(path)).ok()
}

fn sandbox(lua: &Lua, g: &Table) -> mlua::Result<()> {
    for name in ["dofile", "loadfile"] {
        g.raw_set(name, LuaValue::Nil)?;
    }
    let os: Table = g.get("os")?;
    let kept = lua.create_table()?;
    for name in ["clock", "date", "difftime", "time"] {
        kept.set(name, os.get::<LuaValue>(name)?)?;
    }
    g.set("os", kept)
}

fn invoke(lua: &Lua, shared: &Shared, args: MultiValue) -> Result<MultiValue, String> {
    shared.count_native();
    let mut args = args.into_iter();
    let first = args.next().unwrap_or(LuaValue::Nil);
    let rest = MultiValue::from_vec(args.collect());
    let backend = shared.registry.natives.as_ref();
    let message = |name: &str, f| natives::message(&shared.registry, &shared.resource, name, f);
    match &first {
        LuaValue::Integer(id) => match db().by_id(*id as u64) {
            Some(native) => {
                natives::call(lua, native, backend, rest).map_err(|f| message(native.name, f))
            }
            None => natives::call_raw(*id as u64, backend, rest)
                .map_err(|f| message(&format!("{id:#018X}"), f)),
        },
        LuaValue::String(name) => {
            let name = name.to_string_lossy();
            let native = db()
                .find(&name)
                .ok_or_else(|| format!("no native named {name}"))?;
            natives::call(lua, native, backend, rest).map_err(|f| message(native.name, f))
        }
        _ => Err("InvokeNative takes a native's hash or name first".into()),
    }
}

pub fn install(lua: &Lua, shared: &Arc<Shared>) -> mlua::Result<()> {
    let g = lua.globals();
    sandbox(lua, &g)?;

    let channel = if shared.dir.is_some() {
        format!("script:{}", shared.resource)
    } else {
        "lua".to_owned()
    };
    let s = shared.clone();
    g.set(
        "print",
        lua.create_function(move |lua, args: MultiValue| {
            let tostring: Function = lua.globals().raw_get("tostring")?;
            let parts = args
                .into_iter()
                .map(|v| tostring.call::<String>(v))
                .collect::<mlua::Result<Vec<_>>>()?;
            s.registry.log(Level::Info, &channel, parts.join("    "));
            Ok(())
        })?,
    )?;

    let s = shared.clone();
    g.set(
        "CreateThread",
        lua.create_function(move |lua, func: Function| {
            s.spawn(lua, func, MultiValue::new(), Some(Duration::ZERO))
                .map(drop)
                .map_err(mlua::Error::runtime)
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "CreateThreadNow",
        lua.create_function(move |lua, func: Function| {
            if let Err(e) = s.spawn(lua, func, MultiValue::new(), None) {
                s.report(&e);
            }
            Ok(())
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "SetTimeout",
        lua.create_function(move |lua, (ms, func): (i64, Function)| {
            let delay = Duration::from_millis(ms.max(0) as u64);
            s.spawn(lua, func, MultiValue::new(), Some(delay))
                .map(drop)
                .map_err(mlua::Error::runtime)
        })?,
    )?;

    let s = shared.clone();
    g.set(
        "AddEventHandler",
        lua.create_function(move |lua, (event, func): (String, Function)| {
            let id = s
                .registry
                .add_handler(&s.resource, &event, handler(&s, func));
            let data = lua.create_table()?;
            data.set("key", id)?;
            data.set("name", event)?;
            Ok(data)
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "RemoveEventHandler",
        lua.create_function(move |_, data: Table| Ok(s.registry.remove_handler(data.get("key")?)))?,
    )?;
    let s = shared.clone();
    g.set(
        "TriggerEvent",
        lua.create_function(move |_, (event, args): (String, MultiValue)| {
            let values = convert::from_lua_multi(&args).map_err(mlua::Error::runtime)?;
            s.registry.trigger(&event, &values);
            Ok(())
        })?,
    )?;

    let s = shared.clone();
    g.set(
        "RegisterCommand",
        lua.create_function(
            move |_, (name, func, _restricted): (String, Function, Option<bool>)| {
                s.registry
                    .add_command(&s.resource, &name, handler(&s, func))
                    .map_err(mlua::Error::runtime)
            },
        )?,
    )?;
    let s = shared.clone();
    g.set(
        "ExecuteCommand",
        lua.create_function(move |_, line: String| {
            s.registry.queue(line);
            Ok(())
        })?,
    )?;

    let s = shared.clone();
    g.set(
        "__vi_export",
        lua.create_function(move |_, (name, func): (String, Function)| {
            s.registry.export(&s.resource, &name, export(&s, func));
            Ok(())
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "__vi_call_export",
        lua.create_function(
            move |lua, (resource, name, args): (String, String, MultiValue)| {
                let result = convert::from_lua_multi(&args)
                    .and_then(|values| s.registry.call_export(&resource, &name, values));
                match result {
                    Ok(out) => ok(convert::to_lua_multi(lua, &out)?),
                    Err(e) => failed(lua, &e),
                }
            },
        )?,
    )?;

    let s = shared.clone();
    g.set(
        "GetCurrentResourceName",
        lua.create_function(move |_, ()| Ok(s.resource.clone()))?,
    )?;
    let s = shared.clone();
    g.set(
        "GetResourceState",
        lua.create_function(move |_, name: String| Ok(s.registry.state(&name)))?,
    )?;
    let s = shared.clone();
    g.set(
        "LoadResourceFile",
        lua.create_function(move |_, (resource, file): (String, String)| {
            Ok(s.registry
                .folder(&resource)
                .and_then(|dir| read_inside(&dir, &file)))
        })?,
    )?;

    g.set(
        "IsKeyDown",
        lua.create_function(|_, key: LuaValue| {
            let code = match &key {
                LuaValue::Integer(vk) => u8::try_from(*vk).ok(),
                LuaValue::String(name) => keys::code(&name.to_string_lossy()),
                _ => None,
            };
            let code = code.ok_or_else(|| mlua::Error::runtime(format!("{key:?} is not a key")))?;
            Ok(keys::is_down(code))
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "RegisterKeyMapping",
        lua.create_function(
            move |_, (command, description, device, key): (String, String, String, Option<String>)| {
                let key = match key {
                    Some(key) if device.eq_ignore_ascii_case("keyboard") => key,
                    Some(_) => {
                        return Err(mlua::Error::runtime(format!(
                            "{device}: only the keyboard can be mapped"
                        )));
                    }
                    None => device,
                };
                keys::bind(&s.resource, &command, &description, &key).map_err(mlua::Error::runtime)
            },
        )?,
    )?;
    let s = shared.clone();
    g.set(
        "Notify",
        lua.create_function(move |_, (text, seconds): (String, Option<f32>)| {
            crate::console::toast(
                Level::Info,
                &s.resource,
                &text,
                seconds.unwrap_or(4.0).clamp(0.5, 30.0),
            );
            Ok(())
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "BlockGameKeyboard",
        lua.create_function(move |_, on: bool| {
            keys::block(&s.resource, on);
            Ok(())
        })?,
    )?;

    g.set(
        "joaat",
        lua.create_function(|_, text: String| Ok(i64::from(joaat(&text))))?,
    )?;
    let make = lua.create_function(|_, (x, y, z): (Option<f64>, Option<f64>, Option<f64>)| {
        Ok(Vector3::new(
            x.unwrap_or(0.0),
            y.unwrap_or(0.0),
            z.unwrap_or(0.0),
        ))
    })?;
    g.set("vector3", make.clone())?;
    g.set("vec3", make)?;
    g.set(
        "NativeBuffer",
        lua.create_function(|_, size: i64| {
            if size <= 0 || size as usize > MAX_BUFFER {
                return Err(mlua::Error::runtime(format!(
                    "a buffer takes 1 to {MAX_BUFFER} bytes"
                )));
            }
            Ok(Buffer::new(size as usize))
        })?,
    )?;

    let s = shared.clone();
    g.set(
        "InvokeNative",
        lua.create_function(move |lua, args: MultiValue| match invoke(lua, &s, args) {
            Ok(values) => ok(values),
            Err(e) => failed(lua, &e),
        })?,
    )?;
    let s = shared.clone();
    g.set(
        "GetNativeInfo",
        lua.create_function(move |lua, name: String| match db().find(&name) {
            Some(native) => {
                natives::info(lua, native, s.registry.natives.bound(native.id)).map(Some)
            }
            None => Ok(None),
        })?,
    )?;

    let s = shared.clone();
    let lookup = lua.create_function(move |lua, (globals, key): (Table, LuaValue)| {
        let LuaValue::String(key) = key else {
            return Ok(LuaValue::Nil);
        };
        let Some(native) = db().find(&key.to_string_lossy()) else {
            return Ok(LuaValue::Nil);
        };
        let function = native_function(lua, native, &s)?;
        globals.raw_set(key, function.clone())?;
        Ok(LuaValue::Function(function))
    })?;
    let meta = lua.create_table()?;
    meta.set("__index", lookup)?;
    g.set_metatable(Some(meta));

    super::memory::install(lua, shared)?;
    super::script::install(lua, shared)?;

    let wrap: Function = lua.load(PRELUDE).set_name("=prelude").call(())?;
    lua.set_named_registry_value(WRAP, wrap.clone())?;
    super::imgui::install(lua, shared, &wrap)
}
