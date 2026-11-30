//! The natives as Lua language server annotations, so an editor completes and checks the calls scripts make.

use std::fmt::Write as _;

use super::{Db, Kind, Native, Out};

fn param_type(kind: Kind) -> &'static str {
    match kind {
        Kind::Int | Kind::UInt | Kind::Int64 | Kind::Handle => "integer",
        Kind::Hash => "integer|string",
        Kind::Bool => "boolean",
        Kind::Float => "number",
        Kind::Any => "any",
        Kind::Pointer | Kind::String | Kind::Out(_) => "NativeBuffer|integer",
        Kind::Entity => "Entity",
        Kind::Vector2 => "vector3|{x: number, y: number}",
        Kind::Vector3 => "vector3|{x: number, y: number, z: number}",
    }
}

fn result_type(kind: Kind) -> &'static str {
    match kind {
        Kind::Bool => "boolean",
        Kind::Float => "number",
        Kind::Entity => "Entity",
        Kind::Vector2 => "{x: number, y: number}",
        Kind::Vector3 => "vector3",
        Kind::Any => "any",
        _ => "integer",
    }
}

fn out_type(out: Out) -> &'static str {
    match out {
        Out::Int | Out::Hash | Out::Handle => "integer",
        Out::Bool => "boolean",
        Out::Float => "number",
        Out::Vector3 => "vector3",
    }
}

fn write_native(text: &mut String, native: &Native) {
    let _ = writeln!(
        text,
        "---{native}\n---{} {:#018X}, {}",
        native.namespace, native.id, native.confidence
    );
    for p in &native.params {
        let optional = if matches!(p.kind, Kind::Pointer | Kind::Out(_)) {
            "?"
        } else {
            ""
        };
        let _ = writeln!(text, "---@param {}{optional} {}", p.name, param_type(p.kind));
    }
    if let Some(kind) = native.ret {
        let _ = writeln!(text, "---@return {}", result_type(kind));
    }
    for p in &native.params {
        match p.kind {
            Kind::Out(out) => {
                let _ = writeln!(text, "---@return {} {}", out_type(out), p.name);
            }
            Kind::Pointer => {
                let _ = writeln!(text, "---@return NativeBuffer {}", p.name);
            }
            _ => {}
        }
    }
    let names: Vec<&str> = native.params.iter().map(|p| p.name).collect();
    let pascal = native.pascal();
    let _ = writeln!(text, "function {pascal}({}) end", names.join(", "));
    if pascal != native.name {
        let _ = writeln!(text, "{} = {pascal}", native.name);
    }
    text.push('\n');
}

/// One file for the whole table: each native by its PascalCase name, its table name as an alias.
pub fn annotations(db: &Db) -> String {
    let mut text = String::from(
        "---@meta\n-- The game's natives, written by vi-scripting from its native table. Do not edit: it is rewritten.\n\n",
    );
    for native in db.iter() {
        write_native(&mut text, native);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::natives::db;

    #[test]
    fn every_native_is_annotated_in_valid_lua() {
        let text = annotations(db());
        mlua::Lua::new()
            .load(text.as_str())
            .into_function()
            .expect("the annotations compile");
        assert!(text.contains(
            "---@param p0 Entity\n---@param p1 boolean\n---@return vector3\nfunction GetEntityCoords(p0, p1) end\nGET_ENTITY_COORDS = GetEntityCoords\n"
        ));
        assert!(text.contains(
            "---@return boolean\n---@return number p1\n---@return number p2\nfunction GetScreenCoordFromWorldCoord(p0, p1, p2) end"
        ));
    }
}
