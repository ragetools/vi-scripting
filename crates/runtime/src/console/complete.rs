/// Commands whose arguments are resource names.
const TAKES_RESOURCES: [&str; 4] = ["start", "stop", "restart", "ensure"];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Completion {
    pub suggestions: Vec<String>,
    /// What Tab puts in the input.
    pub fill: Option<String>,
}

fn common_prefix(words: &[String]) -> String {
    let Some(first) = words.first() else {
        return String::new();
    };
    let mut len = first.len();
    for word in &words[1..] {
        len = first
            .char_indices()
            .zip(word.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((i, a), _)| i + a.len_utf8())
            .min(len);
    }
    first[..len].to_owned()
}

fn finish(before: &str, partial: &str, mut matches: Vec<String>) -> Completion {
    matches.sort();
    matches.dedup();
    let fill = match matches.as_slice() {
        [] => None,
        [only] => Some(format!("{before}{only} ")),
        many => {
            let prefix = common_prefix(many);
            (prefix.len() > partial.len()).then(|| format!("{before}{prefix}"))
        }
    };
    Completion {
        suggestions: matches,
        fill,
    }
}

pub fn complete(input: &str, commands: &[String], resources: &[String]) -> Completion {
    let line = input.trim_start();
    let Some((command, rest)) = line.split_once(' ') else {
        if line.is_empty() {
            return Completion::default();
        }
        let partial = line.to_ascii_lowercase();
        let matches = commands
            .iter()
            .filter(|c| c.starts_with(&partial))
            .cloned()
            .collect();
        return finish("", &partial, matches);
    };
    if !TAKES_RESOURCES.contains(&command.to_ascii_lowercase().as_str()) {
        return Completion::default();
    }
    let partial = rest.rsplit(' ').next().unwrap_or_default();
    let before = &input[..input.len() - partial.len()];
    let matches = resources
        .iter()
        .filter(|r| r.starts_with(partial))
        .cloned()
        .collect();
    finish(before, partial, matches)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn command_names_complete_to_their_common_prefix() {
        let commands = list(&["restart", "resources", "refresh", "help"]);
        let c = complete("res", &commands, &[]);
        assert_eq!(c.suggestions, ["resources", "restart"]);
        assert_eq!(c.fill.as_deref(), None);
        let c = complete("rest", &commands, &[]);
        assert_eq!(c.fill.as_deref(), Some("restart "));
        let c = complete("re", &commands, &[]);
        assert_eq!(c.suggestions.len(), 3);
        assert_eq!(complete("", &commands, &[]), Completion::default());
    }

    #[test]
    fn resource_commands_complete_resource_names() {
        let resources = list(&["hello", "helper", "timeofday"]);
        let c = complete("ensure hel", &[], &resources);
        assert_eq!(c.suggestions, ["hello", "helper"]);
        assert_eq!(c.fill, None);
        let c = complete("ensure hell", &[], &resources);
        assert_eq!(c.fill.as_deref(), Some("ensure hello "));
        let c = complete("start hello ti", &[], &resources);
        assert_eq!(c.fill.as_deref(), Some("start hello timeofday "));
        assert!(complete("help he", &[], &resources).suggestions.is_empty());
    }
}
