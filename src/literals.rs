//! The values a change carries inside function bodies: a number or string that
//! changed in place, error names, and strings that look like keys or flags.

use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::OnceLock;

const MAX_VALUES: usize = 8;
const MAX_NAMES: usize = 12;
const MAX_TEXT: usize = 60;
const MAX_LINE: usize = 100;

/// One literal that changed on a line that is otherwise the same.
#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct Value {
    pub file: String,
    pub before: String,
    pub after: String,
    /// The new line, so a bare number has its meaning.
    pub line: String,
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Names {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

impl Names {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Literals {
    /// A number or string that changed in place, on a line that is otherwise the same.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Value>,
    /// Error names the change starts or stops using.
    #[serde(skip_serializing_if = "Names::is_empty")]
    pub errors: Names,
    /// Strings and atoms shaped like a key, a flag or a reason code.
    #[serde(skip_serializing_if = "Names::is_empty")]
    pub keys: Names,
}

impl Literals {
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.errors.is_empty() && self.keys.is_empty()
    }
}

fn literal() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#""(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|\b\d[\d_]*(?:\.\d+)?\b"#)
            .expect("literal pattern")
    })
}

fn error_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\bErr[A-Z][A-Za-z0-9]*\b|\bcodes\.[A-Z][A-Za-z]+\b|\bhttp\.Status[A-Z][A-Za-z]+\b|\b[A-Z][A-Za-z0-9]*(?:Error|Exception)\b|\{:error,\s*(:[a-z][a-z0-9_]*[?!]?)",
        )
        .expect("error name pattern")
    })
}

fn key_shape() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[a-z][a-z0-9]*(?:[_.:-][a-z0-9]+)+$").expect("key shape pattern")
    })
}

fn atom() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:^|[\s(\[{,=>])(:[a-z][a-z0-9]*(?:_[a-z0-9]+)+[?!]?)").expect("atom pattern")
    })
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    ["//", "#", "*", "/*", "--"]
        .iter()
        .any(|c| t.starts_with(c))
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars()
        .take(max - 1)
        .chain(std::iter::once('…'))
        .collect()
}

/// The line with every literal replaced by a mark, and the literals in order.
fn masked(line: &str) -> (String, Vec<&str>) {
    let found: Vec<&str> = literal().find_iter(line).map(|m| m.as_str()).collect();
    (
        literal().replace_all(line.trim(), "\u{1}").into_owned(),
        found,
    )
}

fn changed_values(file: &str, added: &[String], removed: &[String]) -> Vec<Value> {
    let mut old: HashMap<String, Vec<Vec<&str>>> = HashMap::new();
    for line in removed.iter().filter(|l| !is_comment(l)) {
        let (mask, found) = masked(line);
        // A line with nothing but a literal on it says too little to pair on.
        if !found.is_empty() && mask.chars().any(char::is_alphabetic) {
            old.entry(mask).or_default().push(found);
        }
    }
    let mut out = Vec::new();
    for line in added.iter().filter(|l| !is_comment(l)) {
        let (mask, found) = masked(line);
        let Some(before) = old.get_mut(&mask).and_then(|v| {
            // The same line kept elsewhere is a move, not a change.
            if v.contains(&found) {
                None
            } else {
                v.pop()
            }
        }) else {
            continue;
        };
        // A sentence that was reworded is prose, not a value.
        let prose = |s: &str| s.matches(' ').count() > 2;
        for (b, a) in before
            .iter()
            .zip(&found)
            .filter(|(b, a)| b != a && !prose(b) && !prose(a))
        {
            let value = Value {
                file: file.to_string(),
                before: clip(b, MAX_TEXT),
                after: clip(a, MAX_TEXT),
                line: clip(line.trim(), MAX_LINE),
            };
            if !out
                .iter()
                .any(|v: &Value| v.before == value.before && v.after == value.after)
            {
                out.push(value);
            }
        }
    }
    out
}

fn error_names(lines: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for line in lines.iter().filter(|l| !is_comment(l)) {
        for c in error_name().captures_iter(line) {
            let name = c
                .get(1)
                .unwrap_or_else(|| c.get(0).expect("match"))
                .as_str();
            if !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
        }
    }
    out
}

fn keys(lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |k: &str| {
        if (5..=MAX_TEXT).contains(&k.len()) && !out.iter().any(|n| n == k) {
            out.push(k.to_string());
        }
    };
    for line in lines.iter().filter(|l| !is_comment(l)) {
        for m in literal().find_iter(line) {
            let text = m.as_str();
            if text.len() > 2 && !text.starts_with(|c: char| c.is_ascii_digit()) {
                let inner = &text[1..text.len() - 1];
                if key_shape().is_match(inner) {
                    push(inner);
                }
            }
        }
        for c in atom().captures_iter(line) {
            push(&c[1]);
        }
    }
    out
}

/// What is in `new` and not in `old`, in first-seen order.
fn only(new: Vec<String>, old: &[String]) -> Vec<String> {
    new.into_iter().filter(|n| !old.contains(n)).collect()
}

/// Reads the literals of one change. Each input is one code file: its path, added
/// lines and removed lines. A name counts as added only when no file removes it.
pub fn read(files: &[(&str, &[String], &[String])]) -> Literals {
    let mut out = Literals::default();
    let (mut err_new, mut err_old) = (Vec::new(), Vec::new());
    let (mut key_new, mut key_old) = (Vec::new(), Vec::new());
    let extend = |into: &mut Vec<String>, from: Vec<String>| {
        for n in from {
            if !into.contains(&n) {
                into.push(n);
            }
        }
    };
    for (path, added, removed) in files {
        out.values.extend(changed_values(path, added, removed));
        extend(&mut err_new, error_names(added));
        extend(&mut err_old, error_names(removed));
        extend(&mut key_new, keys(added));
        extend(&mut key_old, keys(removed));
    }
    out.values.truncate(MAX_VALUES);
    out.errors = Names {
        added: only(err_new.clone(), &err_old),
        removed: only(err_old, &err_new),
    };
    // An error atom is already under errors.
    out.keys = Names {
        added: only(only(key_new.clone(), &key_old), &out.errors.added),
        removed: only(only(key_old, &key_new), &out.errors.removed),
    };
    for list in [
        &mut out.errors.added,
        &mut out.errors.removed,
        &mut out.keys.added,
        &mut out.keys.removed,
    ] {
        list.truncate(MAX_NAMES);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|l| l.to_string()).collect()
    }

    fn one(added: &[&str], removed: &[&str]) -> Literals {
        read(&[("shop/price.go", &lines(added), &lines(removed))])
    }

    #[test]
    fn a_number_that_changes_in_place_is_a_value() {
        let l = one(
            &["\tif cents > 100_000 {", "\tlog.Info(\"done\")"],
            &["\tif cents > 1_000_000 {"],
        );
        assert_eq!(
            l.values,
            vec![Value {
                file: "shop/price.go".into(),
                before: "1_000_000".into(),
                after: "100_000".into(),
                line: "if cents > 100_000 {".into(),
            }]
        );
    }

    #[test]
    fn a_reworded_sentence_is_not_a_value() {
        let l = one(
            &["\treturn errors.New(\"the order could not be found here\")"],
            &["\treturn errors.New(\"no such order in the store\")"],
        );
        assert!(l.values.is_empty());
    }

    #[test]
    fn a_line_that_only_moves_or_is_a_comment_is_not_a_value() {
        let l = one(
            &["\tlimit := 5", "// wait 30 seconds"],
            &["\tlimit := 5", "// wait 10 seconds"],
        );
        assert!(l.values.is_empty());
    }

    #[test]
    fn error_names_are_listed_when_the_change_starts_or_stops_using_them() {
        let l = one(
            &[
                "\treturn status.Error(codes.FailedPrecondition, ErrNotReady.Error())",
                "    {:error, :card_declined}",
                "    reason = :card_declined",
                "\tthrow new LimitError('x')",
                "\treturn ErrKept",
            ],
            &["\treturn codes.Internal", "\treturn ErrKept"],
        );
        assert_eq!(
            l.errors.added,
            vec![
                "codes.FailedPrecondition",
                "ErrNotReady",
                ":card_declined",
                "LimitError"
            ]
        );
        assert_eq!(l.errors.removed, vec!["codes.Internal"]);
        assert!(l.keys.is_empty(), "an error atom is not listed twice");
    }

    #[test]
    fn strings_and_atoms_shaped_like_keys_are_listed_and_prose_is_not() {
        let l = one(
            &[
                "\tif flags.On(\"wallet_enabled\") {",
                "\treason := \"settle-cancel.unconfirmed\"",
                "\tlog.Info(\"the charge went through\")",
                "    Keyword.get(opts, :wallet_enabled?, false)",
                "\timport \"context\"",
            ],
            &[],
        );
        assert_eq!(
            l.keys.added,
            vec![
                "wallet_enabled",
                "settle-cancel.unconfirmed",
                ":wallet_enabled?"
            ]
        );
    }

    #[test]
    fn a_name_one_file_removes_and_another_adds_is_not_new() {
        let (a, r) = (lines(&["x := \"old_key\""]), lines(&["y := \"old_key\""]));
        let l = read(&[("a.go", &a, &[]), ("b.go", &[], &r)]);
        assert!(l.is_empty());
    }

    #[test]
    fn nothing_found_serializes_to_an_empty_object() {
        assert_eq!(serde_json::to_string(&Literals::default()).unwrap(), "{}");
    }
}
