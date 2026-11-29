use std::fmt;

/// A value as it crosses from one resource (or language) to another: events, exports, commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Vector3([f64; 3]),
    Entity(u64, u64),
    List(Vec<Value>),
    Map(Vec<(Value, Value)>),
}

/// Numbers that came from the game's 32-bit floats print as such: 12.3, not 12.300000190734863.
pub fn number(n: f64) -> String {
    let single = n as f32;
    if f64::from(single) == n {
        format!("{single}")
    } else {
        format!("{n}")
    }
}

fn identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Value {
    fn write(&self, f: &mut fmt::Formatter<'_>, nested: bool) -> fmt::Result {
        match self {
            Self::Nil => f.write_str("nil"),
            Self::Bool(b) => write!(f, "{b}"),
            Self::Int(i) => write!(f, "{i}"),
            Self::Float(n) => f.write_str(&number(*n)),
            Self::Str(s) if nested => write!(f, "{s:?}"),
            Self::Str(s) => f.write_str(s),
            Self::Vector3([x, y, z]) => {
                write!(f, "vector3({}, {}, {})", number(*x), number(*y), number(*z))
            }
            Self::Entity(lo, hi) => write!(f, "Entity({lo:#x}:{hi:#x})"),
            Self::List(items) => {
                f.write_str("{")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    item.write(f, true)?;
                }
                f.write_str("}")
            }
            Self::Map(pairs) => {
                f.write_str("{")?;
                for (i, (key, value)) in pairs.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    match key {
                        Self::Str(s) if identifier(s) => write!(f, "{s} = ")?,
                        other => {
                            f.write_str("[")?;
                            other.write(f, true)?;
                            f.write_str("] = ")?;
                        }
                    }
                    value.write(f, true)?;
                }
                f.write_str("}")
            }
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write(f, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_print_like_lua_literals() {
        let v = Value::Map(vec![
            (Value::Str("name".into()), Value::Str("hello".into())),
            (
                Value::Int(2),
                Value::List(vec![Value::Int(1), Value::Float(1.5)]),
            ),
            (
                Value::Str("at".into()),
                Value::Vector3([1.0, f64::from(2.2f32), 3.0]),
            ),
        ]);
        assert_eq!(
            v.to_string(),
            "{name = \"hello\", [2] = {1, 1.5}, at = vector3(1, 2.2, 3)}"
        );
        assert_eq!(Value::Str("raw".into()).to_string(), "raw");
    }
}
