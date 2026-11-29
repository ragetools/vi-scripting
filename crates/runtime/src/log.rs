use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
    Echo,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub level: Level,
    pub channel: String,
    pub text: String,
}

impl Line {
    pub fn new(level: Level, channel: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            level,
            channel: channel.into(),
            text: text.into(),
        }
    }
}

/// Where the runtime's lines go: the console in game, a list in tests.
pub type Sink = Arc<dyn Fn(Line) + Send + Sync>;

/// `^0`..`^9` are color codes in the console; elsewhere they are dropped.
pub fn strip_colors(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '^' && chars.peek().is_some_and(char::is_ascii_digit) {
            chars.next();
            continue;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_codes_are_dropped_and_other_carets_kept() {
        assert_eq!(strip_colors("^1red^7 and ^ caret ^x"), "red and ^ caret ^x");
        assert_eq!(strip_colors("trailing ^"), "trailing ^");
    }
}
