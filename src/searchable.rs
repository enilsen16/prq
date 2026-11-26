//! Remembers whether GitHub's org-wide search can see an author.
//!
//! GitHub leaves some authors out of an org-wide search without an error, and
//! finding that out costs a call on the search limit. The answer changes
//! rarely, so it is kept in a small state file for a day.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

const KEEP_SECS: u64 = 24 * 60 * 60;

#[derive(Serialize, Deserialize, Clone, Copy)]
struct Entry {
    ok: bool,
    at: u64,
}

type Table = BTreeMap<String, Entry>;

fn path() -> String {
    crate::shadow::state_file("searchable.json")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn key(org: &str, login: &str) -> String {
    format!("{org}/{login}")
}

/// The remembered answer, or none when there is no entry or it is older than a
/// day. An entry from the future is not trusted either.
fn lookup(table: &Table, org: &str, login: &str, now: u64) -> Option<bool> {
    let e = table.get(&key(org, login))?;
    (e.at <= now && now - e.at < KEEP_SECS).then_some(e.ok)
}

fn load() -> Table {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn recall(org: &str, login: &str) -> Option<bool> {
    lookup(&load(), org, login, now())
}

/// A failed write only costs one extra check on the next run, so it is not an error.
pub fn remember(org: &str, login: &str, ok: bool) {
    let mut table = load();
    table.insert(key(org, login), Entry { ok, at: now() });
    let path = path();
    if let Some(dir) = std::path::Path::new(&path).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string(&table) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(ok: bool, at: u64) -> Table {
        Table::from([(key("acme", "ana"), Entry { ok, at })])
    }

    #[test]
    fn a_fresh_answer_is_used_and_an_old_one_is_asked_again() {
        assert_eq!(
            lookup(&table(false, 1000), "acme", "ana", 1000 + KEEP_SECS - 1),
            Some(false)
        );
        assert_eq!(lookup(&table(true, 1000), "acme", "ana", 1500), Some(true));
        assert_eq!(
            lookup(&table(false, 1000), "acme", "ana", 1000 + KEEP_SECS),
            None
        );
    }

    #[test]
    fn another_author_or_a_future_entry_is_not_trusted() {
        assert_eq!(lookup(&table(true, 1000), "acme", "ben", 1500), None);
        assert_eq!(lookup(&table(true, 2000), "acme", "ana", 1500), None);
    }
}
