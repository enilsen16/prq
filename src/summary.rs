//! One line on what a pull request does, taken from the top of its description.

use regex::Regex;
use std::sync::OnceLock;

/// A summary runs on to the end of the sentence that passes this many characters.
const TARGET: usize = 200;
/// No summary is longer than this, whatever the sentence does.
const HARD_CAP: usize = 300;

/// What the first real paragraph of a description says, or None when it holds only
/// headings, template prompts, stack notes and checklists.
///
/// `prompts` are the lines a pull request template asks the author to answer, in
/// lower case. They say nothing about the change, so they are skipped.
pub fn summarize(body: &str, prompts: &[String]) -> Option<String> {
    let text = paragraphs(body, prompts)
        .into_iter()
        .find(|p| !p.is_empty())?;
    Some(cut(&text))
}

fn stack_note() -> &'static Regex {
    static NOTE: OnceLock<Regex> = OnceLock::new();
    NOTE.get_or_init(|| {
        let pr = r"(?:[\w./-]*#\d+|https?://\S+)";
        Regex::new(&format!(
            r"(?i)^(?:stacked|based|depends)\s+on\s+{pr}(?:\s*(?:,|and|\+)\s*{pr})*\s*[.:]?$"
        ))
        .expect("stack note pattern")
    })
}

/// True for a paragraph that only points at tickets and other pull requests, such as
/// "Linear: ABC-12 (slice 2 of 9). Stacked on #7, which must merge first."
fn only_references(text: &str) -> bool {
    static ID: OnceLock<Regex> = OnceLock::new();
    const FILLER: [&str; 22] = [
        "linear", "jira", "ticket", "issue", "ref", "refs", "closes", "fixes", "resolves",
        "stacked", "based", "depends", "on", "which", "must", "merge", "merges", "first", "slice",
        "part", "of", "and",
    ];
    let id = ID.get_or_init(|| Regex::new(r"[A-Z][A-Z0-9]+-\d+|#\d+").expect("id pattern"));
    id.is_match(text)
        && id
            .replace_all(text, " ")
            .to_lowercase()
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| !w.is_empty())
            .all(|w| FILLER.contains(&w))
}

fn checklist() -> &'static Regex {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    ITEM.get_or_init(|| Regex::new(r"^[-*+]\s*\[[ xX]\]").expect("checklist pattern"))
}

fn comments() -> &'static Regex {
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    COMMENT.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").expect("comment pattern"))
}

fn bullet() -> &'static Regex {
    static BULLET: OnceLock<Regex> = OnceLock::new();
    BULLET.get_or_init(|| Regex::new(r"^(?:[-*+]|\d+[.)])\s+").expect("bullet pattern"))
}

fn image() -> &'static Regex {
    static IMAGE: OnceLock<Regex> = OnceLock::new();
    IMAGE.get_or_init(|| Regex::new(r"!\[[^\]]*\]\([^)]*\)").expect("image pattern"))
}

fn link() -> &'static Regex {
    static LINK: OnceLock<Regex> = OnceLock::new();
    LINK.get_or_init(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").expect("link pattern"))
}

/// A line that is a template prompt, whatever markdown dresses it.
fn is_prompt(line: &str, prompts: &[String]) -> bool {
    let bare = line
        .trim_matches(|c: char| c.is_whitespace() || "*_:?.".contains(c))
        .to_lowercase();
    prompts.contains(&bare)
}

/// The text of each paragraph, with links reduced to their text. A paragraph ends at a
/// blank line or at anything that is not prose: a heading, a rule, a table, a list item.
fn paragraphs(body: &str, prompts: &[String]) -> Vec<String> {
    let body = comments().replace_all(body, "");
    let mut out = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut fenced = false;
    let mut flush = |current: &mut Vec<String>| {
        let text = current.join(" ");
        current.clear();
        let no_images = image().replace_all(&text, "");
        let text = link().replace_all(&no_images, "$1");
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // A paragraph that is only a link has nothing to say once the link is gone.
        if !text.is_empty() && !text.starts_with("http") && !only_references(&text) {
            out.push(text);
        }
    };
    for raw in body.lines() {
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            flush(&mut current);
            continue;
        }
        let prose = !fenced
            && !line.is_empty()
            && !line.starts_with('#')
            && !line.starts_with('|')
            && !line.starts_with("---")
            && !line.starts_with("***")
            && !checklist().is_match(line)
            && !stack_note().is_match(line)
            && !is_prompt(line, prompts);
        if !prose {
            flush(&mut current);
            continue;
        }
        let item = bullet().is_match(line);
        if item {
            flush(&mut current);
        }
        let line = bullet().replace(line, "");
        current.push(line.trim_start_matches("> ").to_string());
    }
    flush(&mut current);
    out
}

/// Words that end in a period without ending the sentence.
const ABBREVIATIONS: [&str; 5] = ["e.g.", "i.e.", "etc.", "vs.", "cf."];

fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    for (i, c) in text.char_indices() {
        if !matches!(c, '.' | '!' | '?') {
            continue;
        }
        let next = bytes.get(i + 1);
        if next.is_some_and(|b| *b != b' ') {
            continue;
        }
        let head = &text[start..=i];
        let word = head.rsplit(' ').next().unwrap_or(head).to_lowercase();
        if ABBREVIATIONS.contains(&word.as_str()) {
            continue;
        }
        out.push(head.trim());
        start = i + 1;
    }
    if !text[start..].trim().is_empty() {
        out.push(text[start..].trim());
    }
    out
}

/// Whole sentences up to the first that passes the target length, never past the hard cap.
fn cut(text: &str) -> String {
    let mut parts = sentences(text);
    // A sentence that ends in a colon introduces a list that the summary leaves out.
    if parts.len() > 1 && parts.last().is_some_and(|s| s.ends_with(':')) {
        parts.pop();
    }
    let mut out = String::new();
    for s in parts {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(s);
        if out.chars().count() >= TARGET {
            break;
        }
    }
    if out.chars().count() <= HARD_CAP {
        return out;
    }
    let kept: String = out.chars().take(HARD_CAP - 1).collect();
    let at_word = kept.rfind(' ').unwrap_or(kept.len());
    format!(
        "{}…",
        kept[..at_word].trim_end_matches([',', ';', ':', ' '])
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPT: &str = "## What does this change do and why?";
    const TESTS: &str = "## How was this tested?\n";
    const CHECKLIST: &str = "## Checklist\n\n- [ ] I did a thing\n- [x] Self-review";
    const STACKED: &str = "## What does this change do and why?\n\nStacked on #41.\n\nWhen a user saves a draft, the service now decides whether the stored copy is reused instead of making a new one.\n\n- The decision is stored on the draft.\n- Nothing is reused yet.\n\n## How was this tested?\n\nUnit tests.\n";
    const PART_OF_TWO: &str = "## What does this change do and why?\n\nPart 1 of 2 for [ABC-110](https://example.com/issue/ABC-110): write the index before the cache, so no read path (web, app, batch) can serve an entry whose index never landed.\n\nPart 2 removes the old order.\n";

    fn one(body: &str) -> Option<String> {
        let prompts = [
            "what does this change do and why".to_string(),
            "how was this tested".to_string(),
            "checklist".to_string(),
        ];
        summarize(body, &prompts)
    }

    #[test]
    fn a_stacked_pr_skips_the_prompt_and_the_stack_note_and_stops_before_its_list() {
        assert_eq!(
            one(STACKED).as_deref(),
            Some("When a user saves a draft, the service now decides whether the stored copy is reused instead of making a new one.")
        );
    }

    #[test]
    fn a_pr_whose_first_paragraph_links_a_ticket_keeps_the_link_text() {
        assert_eq!(
            one(PART_OF_TWO).as_deref(),
            Some("Part 1 of 2 for ABC-110: write the index before the cache, so no read path (web, app, batch) can serve an entry whose index never landed.")
        );
    }

    #[test]
    fn a_body_with_nothing_but_template_text_has_no_summary() {
        for body in [
            "",
            "   \n\n",
            PROMPT,
            &format!("{PROMPT}\n\n{TESTS}\n\n{CHECKLIST}"),
            "<!-- describe your change -->\n\n## Summary\n\n- [ ] done",
            "Stacked on #41.",
            "What does this change do and why?",
            "**What does this change do and why?**",
            "https://example.com/issue/ABC-1",
        ] {
            assert_eq!(one(body), None, "{body:?}");
        }
    }

    #[test]
    fn a_stack_note_is_skipped_in_each_spelling() {
        for note in [
            "Stacked on #41.",
            "stacked on #41",
            "Based on org/repo#12.",
            "Depends on #1 and #2.",
            "Stacked on https://github.com/org/repo/pull/9",
        ] {
            assert_eq!(
                one(&format!("{note}\n\nFixes the retry.")).as_deref(),
                Some("Fixes the retry."),
                "{note}"
            );
        }
    }

    #[test]
    fn a_note_that_says_more_than_the_stack_is_kept() {
        assert_eq!(
            one("Stacked on #41, and it moves the retry into the task.").as_deref(),
            Some("Stacked on #41, and it moves the retry into the task.")
        );
    }

    #[test]
    fn checklist_items_and_headings_are_not_a_paragraph() {
        assert_eq!(
            one("# Title\n\n- [ ] one\n- [x] two\n\nMoves the cache."),
            Some("Moves the cache.".into())
        );
    }

    #[test]
    fn links_are_cut_to_their_text_and_images_are_dropped() {
        assert_eq!(
            one("See [the doc](https://x.test/a) and ![shot](https://x.test/b.png) for [it](https://x.test/c)."),
            Some("See the doc and for it.".into())
        );
    }

    #[test]
    fn lines_of_one_paragraph_are_joined_and_comments_are_dropped() {
        assert_eq!(
            one("<!-- hint\nspans lines -->\nAdds a retry\nto the sync."),
            Some("Adds a retry to the sync.".into())
        );
    }

    #[test]
    fn code_fences_and_tables_are_not_prose() {
        assert_eq!(
            one("```\ngo test ./...\n```\n\n| a | b |\n|---|---|\n\nReal text."),
            Some("Real text.".into())
        );
    }

    #[test]
    fn a_bullet_list_gives_its_first_item() {
        assert_eq!(
            one("- Adds the flag\n- Moves the check"),
            Some("Adds the flag".into())
        );
    }

    #[test]
    fn a_short_paragraph_keeps_every_sentence_until_one_passes_the_target() {
        assert_eq!(
            one("Adds a retry. Then stops."),
            Some("Adds a retry. Then stops.".into())
        );
    }

    #[test]
    fn the_summary_ends_at_the_first_sentence_end_after_the_target() {
        let first = format!("{}.", "word ".repeat(45).trim_end());
        let body = format!("{first} A second sentence that stays out.");
        assert_eq!(one(&body), Some(first));
    }

    #[test]
    fn a_sentence_past_the_hard_cap_is_cut_at_a_word_with_an_ellipsis() {
        let long = "word ".repeat(100);
        let got = one(&long).expect("summary");
        assert!(got.chars().count() <= HARD_CAP, "{}", got.chars().count());
        assert!(got.ends_with("word…"), "{got}");
    }

    #[test]
    fn an_abbreviation_does_not_end_the_sentence() {
        assert_eq!(
            one("Handles retries, e.g. a timeout on the charge. Then stops."),
            Some("Handles retries, e.g. a timeout on the charge. Then stops.".into())
        );
    }

    #[test]
    fn a_trailing_colon_sentence_stays_when_it_is_the_only_one() {
        assert_eq!(
            one("These checks changed:\n- a"),
            Some("These checks changed:".into())
        );
    }

    #[test]
    fn a_paragraph_of_ticket_and_stack_references_is_skipped() {
        assert_eq!(
            one("Linear: [ABC-12](https://example.com/ABC-12) (slice 2 of 9 of ABC-3)\n\n## What changed\n\nAdds a rate limit to search.").as_deref(),
            Some("Adds a rate limit to search.")
        );
        assert_eq!(
            one("Linear: ABC-12. Stacked on #7, which must merge first.\n\nThe summary gets an address field.").as_deref(),
            Some("The summary gets an address field.")
        );
        // A ticket followed by what the change does is kept.
        assert!(!only_references(
            "Part 1 of 2 for ABC-12: send the credit first."
        ));
        assert!(!only_references("Fixes the first merge issue."));
    }
}
