//! `Script`: the game's script VM for natives that take or hand back its objects. Type handles by name, the tasks
//! asynchronous natives return (waited with `task:Await()`), and arrays natives fill through a `ref`. Every object
//! a script holds is a root of the game's collector, so it outlives `Wait` and follows the object when the
//! collector moves it.

use std::sync::Arc;

use mlua::{
    Function, Lua, MetaMethod, MultiValue, UserData, UserDataFields, UserDataMethods,
    Value as LuaValue,
};

use super::Shared;
use super::types::Buffer;
use crate::memory;
use crate::natives::{Root, ScriptTask, ScriptVm};

const AWAIT: &str = "vi.await";
const TASK: &str = "System.Threading.Tasks.Task";

/// `task:Await(timeout)`: a Lua function, so it may yield between ticks.
const AWAIT_CODE: &str = r#"
local clock = ...
local yield = coroutine.yield
return function(task, timeout)
    local deadline = timeout and clock() + timeout
    while not task:IsCompleted() do
        if deadline and clock() >= deadline then
            break
        end
        yield(0)
    end
    return task:Status()
end
"#;

/// An object of the game's scripts a Lua script holds.
pub struct ScriptObject {
    root: Option<Root>,
    vm: Arc<dyn ScriptVm>,
}

impl ScriptObject {
    pub fn new(root: Root, vm: Arc<dyn ScriptVm>) -> Self {
        Self {
            root: Some(root),
            vm,
        }
    }

    fn root(&self) -> mlua::Result<&Root> {
        self.root
            .as_ref()
            .ok_or_else(|| mlua::Error::runtime("this script object was released"))
    }

    /// Where the object is now, as a native takes it by value.
    pub fn object(&self) -> mlua::Result<u64> {
        Ok(self.root()?.object())
    }

    /// The cell that holds it, as a native takes it by `ref`.
    pub fn cell(&self) -> mlua::Result<u64> {
        Ok(self.root()?.cell())
    }

    fn task(&self) -> mlua::Result<ScriptTask> {
        let object = self.object()?;
        self.vm
            .task(object)
            .ok_or_else(|| mlua::Error::runtime("this script object is not a task"))
    }
}

fn cells(bytes: &[u8]) -> MultiValue {
    bytes
        .chunks(8)
        .map(|chunk| {
            let mut cell = [0u8; 8];
            cell[..chunk.len()].copy_from_slice(chunk);
            LuaValue::Integer(i64::from_le_bytes(cell))
        })
        .collect()
}

impl UserData for ScriptObject {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("address", |_, this| {
            Ok(this.root.as_ref().map(|r| r.object() as i64))
        });
        fields.add_field_method_get("cell", |_, this| {
            Ok(this.root.as_ref().map(|r| r.cell() as i64))
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("IsCompleted", |_, this, ()| Ok(this.task()?.done()));
        methods.add_method("Status", |_, this, ()| Ok(this.task()?.status_name()));
        methods.add_method("Result", |lua, this, ()| {
            let task = this.task()?;
            if task.status != ScriptTask::COMPLETED {
                return Ok(LuaValue::Nil);
            }
            let buffer = Buffer::new(task.result.len());
            for (at, &byte) in task.result.iter().enumerate() {
                buffer.write(at as i64, byte)?;
            }
            lua.create_userdata(buffer).map(LuaValue::UserData)
        });
        methods.add_method("Cells", |_, this, ()| {
            let task = this.task()?;
            Ok(if task.status == ScriptTask::COMPLETED {
                cells(&task.result)
            } else {
                MultiValue::new()
            })
        });
        methods.add_method("Read", |_, this, ()| {
            Ok(match memory::script_array(this.object()?) {
                Some(a) => (
                    Some(a.count as i64),
                    Some(a.first as i64),
                    Some(a.size as i64),
                ),
                None => (None, None, None),
            })
        });
        methods.add_method_mut("Release", |_, this, ()| {
            this.root = None;
            Ok(())
        });
        methods.add_meta_method(MetaMethod::Index, |lua, _, key: String| {
            match key.as_str() {
                "Await" => lua
                    .named_registry_value::<Function>(AWAIT)
                    .map(LuaValue::Function),
                _ => Ok(LuaValue::Nil),
            }
        });
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            let Some(root) = &this.root else {
                return Ok("ScriptObject(released)".to_owned());
            };
            let object = root.object();
            Ok(match this.vm.task(object) {
                Some(task) => format!("Task({}, {object:#x})", task.status_name()),
                None => format!("ScriptObject({object:#x})"),
            })
        });
    }
}

/// The script object behind a value, if it is one.
pub fn script_object(value: &LuaValue) -> Option<mlua::UserDataRef<ScriptObject>> {
    match value {
        LuaValue::UserData(ud) => ud.borrow::<ScriptObject>().ok(),
        _ => None,
    }
}

fn vm(shared: &Shared) -> mlua::Result<Arc<dyn ScriptVm>> {
    shared
        .registry
        .natives
        .vm()
        .ok_or_else(|| mlua::Error::runtime("the game's script VM is not available"))
}

fn handle(vm: &dyn ScriptVm, name: &str) -> mlua::Result<u32> {
    vm.type_handle(name)
        .map_err(mlua::Error::runtime)?
        .ok_or_else(|| {
            mlua::Error::runtime(format!("no type {name} in the game script natives run as"))
        })
}

pub fn install(lua: &Lua, shared: &Arc<Shared>) -> mlua::Result<()> {
    let t = lua.create_table()?;
    let s = shared.clone();
    t.set(
        "TypeHandle",
        lua.create_function(move |_, name: String| {
            vm(&s)?
                .type_handle(&name)
                .map(|found| found.map(i64::from))
                .map_err(mlua::Error::runtime)
        })?,
    )?;
    let s = shared.clone();
    t.set(
        "TaskType",
        lua.create_function(move |_, result: Option<String>| {
            let name =
                result.map_or_else(|| TASK.to_owned(), |r| format!("{TASK}`1<{}>", r.trim()));
            Ok(i64::from(handle(vm(&s)?.as_ref(), &name)?))
        })?,
    )?;
    let s = shared.clone();
    t.set(
        "NewArray",
        lua.create_function(move |_, (element, capacity): (LuaValue, Option<u32>)| {
            let vm = vm(&s)?;
            let element = match &element {
                LuaValue::String(name) => handle(vm.as_ref(), &name.to_string_lossy())?,
                LuaValue::Integer(h) => *h as u32,
                other => {
                    return Err(mlua::Error::runtime(format!(
                        "expected a type name or handle, got {}",
                        other.type_name()
                    )));
                }
            };
            let root = vm
                .new_array(element, capacity.unwrap_or(0))
                .map_err(mlua::Error::runtime)?;
            Ok(ScriptObject::new(root, vm))
        })?,
    )?;
    let s = shared.clone();
    t.set(
        "Hold",
        lua.create_function(move |_, address: i64| {
            let vm = vm(&s)?;
            let root = vm.root(address as u64).map_err(mlua::Error::runtime)?;
            Ok(ScriptObject::new(root, vm))
        })?,
    )?;
    lua.globals().set("Script", t)?;
    let clock = lua.create_function(|_, ()| Ok(super::now_ms() as i64))?;
    let await_fn: Function = lua.load(AWAIT_CODE).set_name("=script").call(clock)?;
    lua.set_named_registry_value(AWAIT, await_fn)
}

/// A task handed back by a native, kept as a script object; anything else stays the integer it is.
pub fn wrap_task(lua: &Lua, vm: Option<Arc<dyn ScriptVm>>, cell: u64) -> mlua::Result<LuaValue> {
    let Some(vm) = vm else {
        return Ok(LuaValue::Integer(cell as i64));
    };
    if vm.task(cell).is_none() {
        return Ok(LuaValue::Integer(cell as i64));
    }
    let root = vm.root(cell).map_err(mlua::Error::runtime)?;
    lua.create_userdata(ScriptObject::new(root, vm))
        .map(LuaValue::UserData)
}
