//! Where a pull request sits among related ones, read from its title and description.

use regex::Regex;
use serde::Serialize;
use std::sync::OnceLock;

const MAX_NOTES: usize = 3;
const MAX_NOTE: usize = 200;
/// Branches a pull request targets when it is not stacked on another one.
const TRUNKS: [&str; 5] = ["main", "master", "develop", "dev", "trunk"];

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct Stack {
    /// Such as "2/3", from the title or the description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    /// The branch the pull request targets, when it is not a trunk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The pull request whose branch is the base.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub below: Option<u64>,
    /// What the description says about related pull requests.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Stack {
    pub fn is_empty(&self) -> bool {
        *self == Stack::default()
    }
}

/// The base when another pull request may own it.
pub fn stacked_base(base: &str) -> Option<&str> {
    let name = base.trim();
    (!name.is_empty()
        && !TRUNKS.contains(&name)
        && !name.starts_with("release")
        && !name.starts_with("hotfix"))
    .then_some(name)
}

fn position() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:stack|layer|part|slice)\s*(\d{1,2})\s*(?:/|of)\s*(\d{1,2})\b")
            .expect("position pattern")
    })
}

fn relation() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:stack(?:ed)?|layer\s+\d|depends\s+on|based\s+on|builds\s+on|follow[- ]up|separate\s+from|split\s+(?:out|from|off)|blocked\s+by|merge[sd]?\s+(?:first|after|before)|base:)",
        )
        .expect("relation pattern")
    })
}

fn reference() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)#\d+|/pull/\d+|/pull-requests/\d+|\bstack\s+\d|\blayer\s+\d")
            .expect("reference pattern")
    })
}

fn link() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").expect("link pattern"))
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_NOTE {
        return s.to_string();
    }
    s.chars()
        .take(MAX_NOTE - 1)
        .chain(std::iter::once('…'))
        .collect()
}

/// Sentences of one line. A full stop inside a word, such as a file name, does not end one.
fn sentences(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = line.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        let ends = *b == b'.' && bytes.get(i + 1).is_none_or(|n| *n == b' ');
        if ends {
            out.push(line[start..=i].trim());
            start = i + 1;
        }
    }
    out.push(line[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

/// Reads the position and the notes. The base and the pull request below come from the forge.
pub fn read(title: &str, body: &str) -> Stack {
    let at = |text: &str| {
        position()
            .captures(text)
            .map(|c| format!("{}/{}", &c[1], &c[2]))
    };
    let mut notes: Vec<String> = Vec::new();
    for line in body.lines() {
        let line = line
            .trim()
            .trim_start_matches(['-', '*', '>', ' '])
            .trim_start();
        if line.starts_with('#') || line.starts_with("<!--") {
            continue;
        }
        for s in sentences(line) {
            // The link target can be the only reference, so it is read before it is cut.
            if relation().is_match(s) && reference().is_match(s) {
                let note = clip(&link().replace_all(s, "$1"));
                if !notes.contains(&note) {
                    notes.push(note);
                }
            }
        }
    }
    notes.truncate(MAX_NOTES);
    Stack {
        position: at(title).or_else(|| at(body)),
        base: None,
        below: None,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_position_comes_from_the_title_first_and_the_body_second() {
        assert_eq!(
            read("feat(ABC-1): [stack 2/3] add a cap", "Part 1 of 9.").position,
            Some("2/3".into())
        );
        assert_eq!(
            read("add a cap", "Stack 2 of 3 for ABC-1.").position,
            Some("2/3".into())
        );
        assert_eq!(read("bump to 2/3 of the quota", "").position, None);
    }

    #[test]
    fn notes_are_the_sentences_that_tie_the_change_to_another_pull_request() {
        let body = "## Stack\n\nStacked on #41.\n\nThe cap is now 10. This is a follow-up to \
ABC-7 (#12), which set it to 100 by mistake. Tests cover both.\n- Separate from \
[the big one](https://example.com/o/r/pull/19) because that one is too long.\n";
        assert_eq!(
            read("add a cap", body).notes,
            vec![
                "Stacked on #41.",
                "This is a follow-up to ABC-7 (#12), which set it to 100 by mistake.",
                "Separate from the big one because that one is too long.",
            ]
        );
    }

    #[test]
    fn a_sentence_with_no_relation_or_no_reference_is_not_a_note() {
        let body = "Fixes #12. The stack trace is gone. See config.stack.yaml for the base: value.";
        assert!(read("fix", body).notes.is_empty());
    }

    #[test]
    fn a_trunk_or_release_branch_is_not_a_stacked_base() {
        assert_eq!(stacked_base("ana/cap-part-1"), Some("ana/cap-part-1"));
        for trunk in ["main", "master", "release/2.1", ""] {
            assert_eq!(stacked_base(trunk), None, "{trunk}");
        }
    }

    #[test]
    fn nothing_found_is_empty() {
        assert!(read("fix a typo", "One word changed.").is_empty());
    }
}
