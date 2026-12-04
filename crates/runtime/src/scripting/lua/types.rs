use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::ptr::NonNull;

use mlua::{
    AnyUserData, FromLua, Lua, MetaMethod, Table, UserData, UserDataFields, UserDataMethods,
    Value as LuaValue,
};

use crate::scripting::value::number;

const ENTITIES: &str = "vi.entities";
pub const MAX_BUFFER: usize = 1 << 20;

/// A game entity: 128 bits the game hands out and takes back, never a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entity {
    pub lo: u64,
    pub hi: u64,
}

impl UserData for Entity {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("lo", |_, this| Ok(this.lo as i64));
        fields.add_field_method_get("hi", |_, this| Ok(this.hi as i64));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("IsNull", |_, this, ()| Ok(this.lo == 0 && this.hi == 0));
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("Entity({:#x}:{:#x})", this.lo, this.hi))
        });
        methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
            Ok(other.borrow::<Entity>().is_ok_and(|o| *o == *this))
        });
    }
}

/// One userdata per entity in a state, so `==` and table keys work as with numbers.
pub fn entity(lua: &Lua, lo: u64, hi: u64) -> mlua::Result<LuaValue> {
    let cache = match lua.named_registry_value::<Option<Table>>(ENTITIES)? {
        Some(cache) => cache,
        None => {
            let cache = lua.create_table()?;
            let meta = lua.create_table()?;
            meta.set("__mode", "v")?;
            cache.set_metatable(Some(meta));
            lua.set_named_registry_value(ENTITIES, cache.clone())?;
            cache
        }
    };
    let key = format!("{lo:x}:{hi:x}");
    if let Some(found) = cache.raw_get::<Option<AnyUserData>>(key.as_str())? {
        return Ok(LuaValue::UserData(found));
    }
    let made = lua.create_userdata(Entity { lo, hi })?;
    cache.raw_set(key, made.clone())?;
    Ok(LuaValue::UserData(made))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vector3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vector3 {
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    pub fn length(&self) -> f64 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }

    fn map(self, f: impl Fn(f64) -> f64) -> Self {
        Self::new(f(self.x), f(self.y), f(self.z))
    }

    fn with(self, other: Self, f: impl Fn(f64, f64) -> f64) -> Self {
        Self::new(f(self.x, other.x), f(self.y, other.y), f(self.z, other.z))
    }
}

impl FromLua for Vector3 {
    fn from_lua(value: LuaValue, _: &Lua) -> mlua::Result<Self> {
        match &value {
            LuaValue::UserData(ud) => ud
                .borrow::<Self>()
                .map(|v| *v)
                .map_err(|_| mlua::Error::runtime("expected a vector3")),
            other => Err(mlua::Error::runtime(format!(
                "expected a vector3, got {}",
                other.type_name()
            ))),
        }
    }
}

enum Operand {
    Vector(Vector3),
    Scalar(f64),
}

fn operand(value: &LuaValue) -> mlua::Result<Operand> {
    match value {
        LuaValue::Integer(i) => Ok(Operand::Scalar(*i as f64)),
        LuaValue::Number(n) => Ok(Operand::Scalar(*n)),
        LuaValue::UserData(ud) => ud
            .borrow::<Vector3>()
            .map(|v| Operand::Vector(*v))
            .map_err(|_| mlua::Error::runtime("vector3 arithmetic takes vectors and numbers")),
        other => Err(mlua::Error::runtime(format!(
            "vector3 arithmetic takes vectors and numbers, not a {}",
            other.type_name()
        ))),
    }
}

fn arithmetic(a: &LuaValue, b: &LuaValue, f: impl Fn(f64, f64) -> f64) -> mlua::Result<Vector3> {
    Ok(match (operand(a)?, operand(b)?) {
        (Operand::Vector(a), Operand::Vector(b)) => a.with(b, f),
        (Operand::Vector(a), Operand::Scalar(s)) => a.map(|v| f(v, s)),
        (Operand::Scalar(s), Operand::Vector(b)) => b.map(|v| f(s, v)),
        (Operand::Scalar(_), Operand::Scalar(_)) => {
            return Err(mlua::Error::runtime("no vector3 in this arithmetic"));
        }
    })
}

impl UserData for Vector3 {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("x", |_, v| Ok(v.x));
        fields.add_field_method_get("y", |_, v| Ok(v.y));
        fields.add_field_method_get("z", |_, v| Ok(v.z));
        fields.add_field_method_set("x", |_, v, n: f64| {
            v.x = n;
            Ok(())
        });
        fields.add_field_method_set("y", |_, v, n: f64| {
            v.y = n;
            Ok(())
        });
        fields.add_field_method_set("z", |_, v, n: f64| {
            v.z = n;
            Ok(())
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_function(MetaMethod::Add, |_, (a, b): (LuaValue, LuaValue)| {
            arithmetic(&a, &b, |x, y| x + y)
        });
        methods.add_meta_function(MetaMethod::Sub, |_, (a, b): (LuaValue, LuaValue)| {
            arithmetic(&a, &b, |x, y| x - y)
        });
        methods.add_meta_function(MetaMethod::Mul, |_, (a, b): (LuaValue, LuaValue)| {
            arithmetic(&a, &b, |x, y| x * y)
        });
        methods.add_meta_function(MetaMethod::Div, |_, (a, b): (LuaValue, LuaValue)| {
            arithmetic(&a, &b, |x, y| x / y)
        });
        methods.add_meta_method(MetaMethod::Unm, |_, v, ()| Ok(v.map(|c| -c)));
        methods.add_meta_method(MetaMethod::Len, |_, v, ()| Ok(v.length()));
        methods.add_meta_method(MetaMethod::Eq, |_, v, other: AnyUserData| {
            Ok(other.borrow::<Vector3>().is_ok_and(|o| *o == *v))
        });
        methods.add_meta_method(MetaMethod::ToString, |_, v, ()| {
            Ok(format!(
                "vector3({}, {}, {})",
                number(v.x),
                number(v.y),
                number(v.z)
            ))
        });
        methods.add_method("Length", |_, v, ()| Ok(v.length()));
        methods.add_method("Normalized", |_, v, ()| {
            let length = v.length();
            Ok(if length > 0.0 {
                v.map(|c| c / length)
            } else {
                *v
            })
        });
    }
}

pub fn vector(lua: &Lua, [x, y, z]: [f64; 3]) -> mlua::Result<LuaValue> {
    lua.create_userdata(Vector3::new(x, y, z))
        .map(LuaValue::UserData)
}

/// Memory a script hands to natives that take a pointer; it lives as long as the script keeps it.
pub struct Buffer {
    ptr: NonNull<u8>,
    size: usize,
}

// SAFETY: the buffer owns its allocation; reads and writes go through raw pointers, never references.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Buffer {
    pub fn new(size: usize) -> Self {
        let size = size.clamp(8, MAX_BUFFER);
        let layout = Self::layout(size);
        let ptr = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(ptr).unwrap_or_else(|| handle_alloc_error(layout));
        Self { ptr, size }
    }

    fn layout(size: usize) -> Layout {
        Layout::from_size_align(size, 16).expect("a buffer size under 1 MiB has a layout")
    }

    pub fn address(&self) -> u64 {
        self.ptr.as_ptr() as u64
    }

    fn at(&self, offset: i64, len: usize) -> mlua::Result<*mut u8> {
        let fits = usize::try_from(offset)
            .ok()
            .filter(|&o| o.checked_add(len).is_some_and(|end| end <= self.size));
        match fits {
            Some(o) => Ok(unsafe { self.ptr.as_ptr().add(o) }),
            None => Err(mlua::Error::runtime(format!(
                "offset {offset} (+{len}) is outside this {}-byte buffer",
                self.size
            ))),
        }
    }

    pub fn read<T: Copy>(&self, offset: i64) -> mlua::Result<T> {
        let at = self.at(offset, size_of::<T>())?;
        Ok(unsafe { at.cast::<T>().read_unaligned() })
    }

    pub fn write<T: Copy>(&self, offset: i64, value: T) -> mlua::Result<()> {
        let at = self.at(offset, size_of::<T>())?;
        unsafe { at.cast::<T>().write_unaligned(value) };
        Ok(())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr.as_ptr(), Self::layout(self.size)) };
    }
}

impl UserData for Buffer {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("size", |_, b| Ok(b.size as i64));
        fields.add_field_method_get("address", |_, b| Ok(b.address() as i64));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("ReadInt", |_, b, at: i64| Ok(i64::from(b.read::<i32>(at)?)));
        methods.add_method("ReadUInt", |_, b, at: i64| {
            Ok(i64::from(b.read::<u32>(at)?))
        });
        methods.add_method("ReadInt64", |_, b, at: i64| b.read::<i64>(at));
        methods.add_method("ReadFloat", |_, b, at: i64| {
            Ok(f64::from(b.read::<f32>(at)?))
        });
        methods.add_method("ReadBool", |_, b, at: i64| Ok(b.read::<u8>(at)? != 0));
        methods.add_method("ReadVector3", |_, b, at: i64| {
            let [x, y, z] = b.read::<[f32; 3]>(at)?;
            Ok(Vector3::new(f64::from(x), f64::from(y), f64::from(z)))
        });
        methods.add_method("ReadEntity", |lua, b, at: i64| {
            let [lo, hi] = b.read::<[u64; 2]>(at)?;
            entity(lua, lo, hi)
        });
        methods.add_method("WriteInt", |_, b, (at, v): (i64, i64)| {
            b.write(at, v as i32)
        });
        methods.add_method("WriteInt64", |_, b, (at, v): (i64, i64)| b.write(at, v));
        methods.add_method("WriteFloat", |_, b, (at, v): (i64, f64)| {
            b.write(at, v as f32)
        });
        methods.add_meta_method(MetaMethod::ToString, |_, b, ()| {
            Ok(format!(
                "NativeBuffer({} bytes at {:#x})",
                b.size,
                b.address()
            ))
        });
    }
}
