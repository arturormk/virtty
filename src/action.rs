//! Placeholders such as `{ip}` in the commands of user-defined actions.

/// Splits `text` into literal parts and placeholders. `{{word}}` is a literal `{word}`,
/// and braces around anything but a single word are left alone.
fn split(text: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut literal_start = 0;
    let mut i = 0;
    while let Some(offset) = text[i..].find('{') {
        let open = i + offset;
        let escaped = text[open..].starts_with("{{");
        let start = open + if escaped { 2 } else { 1 };
        let len = text[start..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(text.len() - start);
        let end = start + len;
        if len == 0 || !text[end..].starts_with(if escaped { "}}" } else { "}" }) {
            i = open + 1;
            continue;
        }
        parts.push(Part::Text(&text[literal_start..open]));
        if escaped {
            parts.push(Part::Text(&text[open + 1..=end]));
            i = end + 2;
        } else {
            parts.push(Part::Placeholder(&text[start..end]));
            i = end + 1;
        }
        literal_start = i;
    }
    parts.push(Part::Text(&text[literal_start..]));
    parts
}

enum Part<'a> {
    Text(&'a str),
    Placeholder(&'a str),
}

pub fn placeholders(text: &str) -> Vec<&str> {
    split(text)
        .into_iter()
        .filter_map(|part| match part {
            Part::Placeholder(name) => Some(name),
            Part::Text(_) => None,
        })
        .collect()
}

/// Fills in a command. Each item stays a single argument whatever the values contain.
/// Fails with the name of the first placeholder that has no value.
pub fn expand(
    command: &[String],
    value: impl Fn(&str) -> Option<String>,
) -> Result<Vec<String>, String> {
    command
        .iter()
        .map(|arg| {
            split(arg)
                .into_iter()
                .map(|part| match part {
                    Part::Text(text) => Ok(text.to_string()),
                    Part::Placeholder(name) => value(name).ok_or_else(|| name.to_string()),
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(text: &str) -> Result<String, String> {
        expand(&[text.to_string()], |name| match name {
            "user" => Some("al ice; {ip}".into()),
            "ip" => Some("10.0.0.1".into()),
            _ => None,
        })
        .map(|mut args| args.remove(0))
    }

    #[test]
    fn fills_in_values_without_looking_inside_them() {
        assert_eq!(fill("{user}@{ip}!").unwrap(), "al ice; {ip}@10.0.0.1!");
        assert_eq!(fill("{nope}").unwrap_err(), "nope");
    }

    #[test]
    fn other_braces_stay() {
        for text in [
            "{}",
            "{",
            "}",
            "{ip",
            "{print $1}",
            "{a,b}",
            r#"{"a":{"b":1}}"#,
            "é{",
        ] {
            assert_eq!(fill(text).unwrap(), text);
        }
        assert_eq!(
            fill("${{HOME}}/{{ip}}{ip}").unwrap(),
            "${HOME}/{ip}10.0.0.1"
        );
    }
}
