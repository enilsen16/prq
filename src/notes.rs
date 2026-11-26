//! Per-PR notes that other tools keep in JSON files, read in place and never written.
//!
//! Each file is `<repo>-<number>.json` in a directory the caller names. Two kinds of
//! directory are read: one for PRs the viewer reviews and one for PRs the viewer wrote.
//! A file may hold any of the keys below, and keys it lacks stay empty.

use serde::{Deserialize, Serialize};
use std::path::Path;

fn no_rounds(n: &u64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Notes {
    /// The head the viewer last reviewed in a local run, which leaves nothing on GitHub when the review is clean.
    #[serde(skip_serializing)]
    pub last_reviewed_sha: Option<String>,
    #[serde(skip_serializing)]
    pub last_reviewed_at: Option<String>,
    /// Reviews posted so far, counted from the file's history.
    #[serde(skip_deserializing, skip_serializing_if = "no_rounds")]
    pub rounds: u64,
    /// When someone started reviewing, so others leave the PR alone for a while.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<String>,
    /// When the reviewers were last nudged, and the head at that moment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_nudge: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_nudge_sha: Option<String>,
    #[serde(skip_serializing)]
    history: Vec<Round>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Round {
    posted: bool,
}

impl Notes {
    pub fn parse(text: &str) -> Result<Notes, String> {
        let mut n: Notes = serde_json::from_str(text).map_err(|e| e.to_string())?;
        n.rounds = n.history.iter().filter(|r| r.posted).count() as u64;
        Ok(n)
    }

    /// Takes each value from `self`, and fills the ones it lacks from `other`.
    fn or(self, other: Notes) -> Notes {
        Notes {
            last_reviewed_sha: self.last_reviewed_sha.or(other.last_reviewed_sha),
            last_reviewed_at: self.last_reviewed_at.or(other.last_reviewed_at),
            rounds: self.rounds.max(other.rounds),
            claimed_at: self.claimed_at.or(other.claimed_at),
            last_nudge: self.last_nudge.or(other.last_nudge),
            last_nudge_sha: self.last_nudge_sha.or(other.last_nudge_sha),
            history: Vec::new(),
        }
    }
}

/// Where the notes live. An unset directory is skipped.
#[derive(Clone, Debug, Default)]
pub struct Dirs {
    pub review: Option<String>,
    pub author: Option<String>,
}

fn read_one(dir: &str, repo: &str, number: u64) -> Result<Option<Notes>, String> {
    let path = Path::new(dir).join(format!("{repo}-{number}.json"));
    match std::fs::read_to_string(&path) {
        Ok(text) => Notes::parse(&text)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

impl Dirs {
    /// The notes for one PR. A file that cannot be read is skipped and named in `warnings`.
    pub fn load(&self, repo: &str, number: u64, warnings: &mut Vec<String>) -> Notes {
        let mut found = Notes::default();
        for dir in [&self.review, &self.author].into_iter().flatten() {
            match read_one(dir, repo, number) {
                Ok(Some(n)) => found = found.or(n),
                Ok(None) => {}
                Err(e) => warnings.push(format!("skipped notes file {e}")),
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_file_gives_the_last_head_the_claim_and_the_posted_rounds() {
        let n = Notes::parse(
            r#"{"lastReviewedSha":"abc","lastReviewedAt":"2026-11-20T10:00:00Z",
                "claimedAt":"2026-11-20T11:00:00Z",
                "history":[{"posted":true},{"posted":false},{"posted":true}]}"#,
        )
        .unwrap();
        assert_eq!(n.last_reviewed_sha.as_deref(), Some("abc"));
        assert_eq!(n.claimed_at.as_deref(), Some("2026-11-20T11:00:00Z"));
        assert_eq!(n.rounds, 2);
    }

    #[test]
    fn an_author_file_gives_the_last_nudge_and_its_head() {
        let n = Notes::parse(
            r#"{"lastNudge":"2026-11-20T10:00:00Z","lastNudgeSha":"def","lastSimplifySha":"x"}"#,
        )
        .unwrap();
        assert_eq!(n.last_nudge.as_deref(), Some("2026-11-20T10:00:00Z"));
        assert_eq!(n.last_nudge_sha.as_deref(), Some("def"));
        assert_eq!(n.rounds, 0);
    }

    #[test]
    fn an_empty_file_is_empty_notes_and_a_broken_one_is_an_error() {
        assert_eq!(Notes::parse("{}").unwrap(), Notes::default());
        assert!(Notes::parse("{not json").is_err());
    }

    #[test]
    fn the_notes_print_only_what_is_set_and_never_the_review_head() {
        let n = Notes::parse(
            r#"{"lastReviewedSha":"abc","lastNudge":"t","history":[{"posted":true}]}"#,
        )
        .unwrap();
        let v = serde_json::to_value(&n).unwrap();
        assert_eq!(v, serde_json::json!({"rounds": 1, "lastNudge": "t"}));
    }

    #[test]
    fn notes_are_read_in_place_from_the_named_directories_and_merged() {
        let dir = std::env::temp_dir().join(format!("prq-notes-{}", std::process::id()));
        let (review, author) = (dir.join("review"), dir.join("author"));
        std::fs::create_dir_all(&review).unwrap();
        std::fs::create_dir_all(&author).unwrap();
        std::fs::write(review.join("acme-7.json"), r#"{"lastReviewedSha":"abc"}"#).unwrap();
        std::fs::write(author.join("acme-7.json"), r#"{"lastNudgeSha":"def"}"#).unwrap();
        std::fs::write(author.join("acme-8.json"), "{broken").unwrap();
        let dirs = Dirs {
            review: Some(review.display().to_string()),
            author: Some(author.display().to_string()),
        };
        let mut warnings = Vec::new();
        let n = dirs.load("acme", 7, &mut warnings);
        assert_eq!(n.last_reviewed_sha.as_deref(), Some("abc"));
        assert_eq!(n.last_nudge_sha.as_deref(), Some("def"));
        assert!(warnings.is_empty());
        assert_eq!(dirs.load("acme", 9, &mut warnings), Notes::default());
        assert!(warnings.is_empty(), "a missing file is not a problem");
        dirs.load("acme", 8, &mut warnings);
        assert_eq!(warnings.len(), 1);
        assert!(std::fs::read_to_string(review.join("acme-7.json"))
            .unwrap()
            .contains("abc"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
