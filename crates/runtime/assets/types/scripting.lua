---@meta
-- The vi-scripting API, written by the runtime at each start. Do not edit: it is rewritten.

---@class Entity
---@field lo integer
---@field hi integer
local Entity = {}

---@return boolean
function Entity:IsNull() end

---@class vector3
---@field x number
---@field y number
---@field z number
---@operator add(vector3): vector3
---@operator sub(vector3): vector3
---@operator mul(number|vector3): vector3
---@operator div(number|vector3): vector3
---@operator unm: vector3
---@operator len: number
local vector3_methods = {}

---@return number
function vector3_methods:Length() end

---@return vector3
function vector3_methods:Normalized() end

---@param x? number
---@param y? number
---@param z? number
---@return vector3
function vector3(x, y, z) end

---@param x? number
---@param y? number
---@param z? number
---@return vector3
function vec3(x, y, z) end

---@class NativeBuffer
---@field size integer
---@field address integer
local NativeBuffer_methods = {}

---@param offset integer
---@return integer
function NativeBuffer_methods:ReadInt(offset) end

---@param offset integer
---@return integer
function NativeBuffer_methods:ReadUInt(offset) end

---@param offset integer
---@return integer
function NativeBuffer_methods:ReadInt64(offset) end

---@param offset integer
---@return number
function NativeBuffer_methods:ReadFloat(offset) end

---@param offset integer
---@return boolean
function NativeBuffer_methods:ReadBool(offset) end

---@param offset integer
---@return vector3
function NativeBuffer_methods:ReadVector3(offset) end

---The entity whose 16 bytes a native wrote at `offset`.
---@param offset integer
---@return Entity
function NativeBuffer_methods:ReadEntity(offset) end

---@param offset integer
---@param value integer
function NativeBuffer_methods:WriteInt(offset, value) end

---@param offset integer
---@param value integer
function NativeBuffer_methods:WriteInt64(offset, value) end

---@param offset integer
---@param value number
function NativeBuffer_methods:WriteFloat(offset, value) end

---Reads of the game's memory: nil where it is not readable, never a fault. No writes.
---@class MemoryApi
Memory = {}

---@alias Address integer|NativeBuffer

---@param address Address
---@return integer?
function Memory.ReadInt(address) end

---@param address Address
---@return integer?
function Memory.ReadUInt(address) end

---@param address Address
---@return integer?
function Memory.ReadInt64(address) end

---@param address Address
---@return integer?
function Memory.ReadPointer(address) end

---@param address Address
---@return number?
function Memory.ReadFloat(address) end

---@param address Address
---@return integer?
function Memory.ReadByte(address) end

---@param address Address
---@return boolean?
function Memory.ReadBool(address) end

---@param address Address
---@return vector3?
function Memory.ReadVector3(address) end

---@param address Address
---@return Entity?
function Memory.ReadEntity(address) end

---A script array: its count, the address of its first element and the size of one. Read it before any Wait.
---@param address Address
---@return integer? count
---@return integer? first
---@return integer? size
function Memory.ReadScriptArray(address) end

---Text up to its first zero byte, at most `max` bytes (256 by default), as far as it is readable.
---@param address Address
---@param max? integer
---@return string?
function Memory.ReadString(address, max) end

---`n` bytes, 1 to 1 MiB, as a Lua string.
---@param address Address
---@param n integer
---@return string?
function Memory.ReadBytes(address, n) end

---@param address Address
---@param n? integer
---@return boolean
function Memory.IsReadable(address, n) end

---The engine object behind an entity, or nil. Only inside the script tick.
---@param entity Entity
---@return integer?
function Memory.GetEntityAddress(entity) end

---Where the game's image is mapped.
---@return integer?
function Memory.GetGameBase() end

---An object of the game's scripts a script holds: a task an asynchronous native returned, or an array. The game's
---collector keeps it, and moves it as it likes, until `Release` or until the script drops it.
---@class ScriptObject
---@field address integer? Where the object is now; nil once released
---@field cell integer? The cell that holds it: natives that take a pointer get this `ref`
local ScriptObject = {}

---Whether the task is done: completed, canceled or faulted.
---@return boolean
function ScriptObject:IsCompleted() end

---@return 'running'|'completed'|'canceled'|'faulted'
function ScriptObject:Status() end

---Wait a tick at a time until the task is done, at most `timeout` milliseconds; its status then.
---@param timeout? integer
---@return 'running'|'completed'|'canceled'|'faulted'
function ScriptObject:Await(timeout) end

---The task's result, copied, once it completed; nil before.
---@return NativeBuffer?
function ScriptObject:Result() end

---The task's result as 64-bit integers, as natives take it, once it completed.
---@return integer ...
function ScriptObject:Cells() end

---The array's count, the address of its first element and the size of one.
---@return integer? count
---@return integer? first
---@return integer? size
function ScriptObject:Read() end

---Let the game's collector have it now.
function ScriptObject:Release() end

---@class ScriptApi
Script = {}

---The handle natives take for a type of the game script natives run as, by its full name or its 64-bit hash
---(`'0x46D5B7AE6999B6B4'`); nil when it has none.
---@param name string
---@return integer?
function Script.TypeHandle(name) end

---The handle of ``System.Threading.Tasks.Task`1<result>``, or of `System.Threading.Tasks.Task` without `result`:
---the last argument of `_REQUEST_OUTFIT_*` and of the `*_ASYNC` natives.
---@param result? string
---@return integer
function Script.TaskType(result) end

---An empty array of the element type (a name or a handle), for natives that fill one through a pointer.
---@param element string|integer
---@param capacity? integer
---@return ScriptObject
function Script.NewArray(element, capacity) end

---Keep an object a native returned (its address) past this tick.
---@param address integer
---@return ScriptObject
function Script.Hold(address) end

---Zeroed memory, 1 byte to 1 MiB, for natives that take a pointer.
---@param size integer
---@return NativeBuffer
function NativeBuffer(size) end

---Let the game run and come back in `ms` milliseconds; 0 comes back at the next script tick.
---@param ms? integer
function Wait(ms) end

---Run `fn` as a thread from the next tick.
---@param fn fun()
function CreateThread(fn) end

---Run `fn` as a thread at once, until its first `Wait`.
---@param fn fun()
function CreateThreadNow(fn) end

---Run `fn` as a thread in `ms` milliseconds.
---@param ms integer
---@param fn fun()
function SetTimeout(ms, fn) end

---@class EventHandle
---@field key integer
---@field name string

---Call `fn` whenever `name` is triggered, in any resource.
---@param name string
---@param fn fun(...: any)
---@return EventHandle
function AddEventHandler(name, fn) end

---@param handle EventHandle
---@return boolean
function RemoveEventHandler(handle) end

---Call every handler of `name`, in every resource.
---@param name string
---@param ... any
function TriggerEvent(name, ...) end

---`exports('name', fn)` exports a function; `exports.resource:name(...)` calls one.
---@type table<string, table<string, fun(...: any): any>>|fun(name: string, fn: function)
exports = {}

---A console command: `fn(source, args, raw)`.
---@param name string
---@param fn fun(source: integer, args: string[], raw: string)
---@param restricted? boolean
function RegisterCommand(name, fn, restricted) end

---Run a console line at the next script tick.
---@param line string
function ExecuteCommand(line) end

---@return string
function GetCurrentResourceName() end

---@param name string
---@return 'started'|'starting'|'stopping'|'stopped'|'missing'
function GetResourceState(name) end

---The text of a file inside a resource's folder.
---@param resource string
---@param path string
---@return string?
function LoadResourceFile(resource, path) end

---Whether a key is held: a name (`'W'`, `'F9'`, `'SPACE'`...) or a virtual-key code. False while the console is open.
---@param key string|integer
---@return boolean
function IsKeyDown(key) end

---A key that runs a command; `+command` runs on press and `-command` on release.
---@param command string
---@param description string
---@param device 'keyboard'
---@param key string
function RegisterKeyMapping(command, description, device, key) end

---The game gets no keyboard while any resource asks for it.
---@param on boolean
function BlockGameKeyboard(on) end

---A note in the corner of the screen.
---@param text string
---@param seconds? number
function Notify(text, seconds) end

---The engine's string hash.
---@param text string
---@return integer
function joaat(text) end

---Call a native by its 64-bit hash or any of its names.
---@param native integer|string
---@param ... any
---@return any ...
function InvokeNative(native, ...) end

---@class NativeParam
---@field name string
---@field type string

---@class NativeInfo
---@field name string
---@field namespace string
---@field call string
---@field id string
---@field params NativeParam[]
---@field returns string
---@field bound boolean
---@field confidence string

---@param name string
---@return NativeInfo?
function GetNativeInfo(name) end

Scripting = {
    Wait = Wait,
    CreateThread = CreateThread,
    CreateThreadNow = CreateThreadNow,
    SetTimeout = SetTimeout,
    InvokeNative = InvokeNative,
    Trace = print,
}
