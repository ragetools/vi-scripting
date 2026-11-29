use crate::log::Level;

pub type Rgba = [f32; 4];

pub const GOOD: Rgba = [0.4, 0.9, 0.4, 1.0];
pub const WARN: Rgba = [1.0, 0.85, 0.3, 1.0];
pub const BAD: Rgba = [1.0, 0.4, 0.4, 1.0];

/// `^1`..`^9` as in the usual console color codes; `^0` goes back to the line's own color.
fn code(digit: u8, base: Rgba) -> Rgba {
    match digit {
        1 => BAD,
        2 => GOOD,
        3 => WARN,
        4 => [0.4, 0.55, 1.0, 1.0],
        5 => [0.35, 0.75, 1.0, 1.0],
        6 => [0.75, 0.45, 1.0, 1.0],
        7 => [1.0, 1.0, 1.0, 1.0],
        8 => [0.8, 0.2, 0.2, 1.0],
        9 => [0.85, 0.45, 0.65, 1.0],
        _ => base,
    }
}

/// A line's own color: the style's text color, or what its level says.
pub fn level(level: Level, text: Rgba) -> Rgba {
    match level {
        Level::Info | Level::Echo => text,
        Level::Warn => WARN,
        Level::Error => BAD,
    }
}

/// The runs of `text` and their colors.
pub fn segments(text: &str, base: Rgba) -> Vec<(Rgba, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let (mut color, mut start, mut i) = (base, 0, 0);
    while i < bytes.len() {
        if bytes[i] == b'^' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            if i > start {
                out.push((color, &text[start..i]));
            }
            color = code(bytes[i + 1] - b'0', base);
            i += 2;
            start = i;
            continue;
        }
        i += 1;
    }
    if start < text.len() {
        out.push((color, &text[start..]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: Rgba = [1.0, 1.0, 1.0, 1.0];

    #[test]
    fn codes_split_the_line_and_zero_resets() {
        let parts = segments("plain ^2green^0 back ^", TEXT);
        let texts: Vec<&str> = parts.iter().map(|(_, t)| *t).collect();
        assert_eq!(texts, ["plain ", "green", " back ^"]);
        assert_eq!(parts[1].0, GOOD);
        assert_eq!(parts[2].0, TEXT);
        assert!(segments("^1", TEXT).is_empty());
        assert_eq!(segments("é ^3ü", TEXT)[1].1, "ü");
    }
}
