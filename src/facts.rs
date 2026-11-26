//! Facts about each item that need the clock, settings or local notes, added after `classify`.

use crate::classify::{ci_finished, Item};
use crate::time;

#[derive(Clone, Debug)]
pub struct Settings {
    /// How long a head with no checks must sit before it counts as settled.
    pub settle_minutes: i64,
}

impl Settings {
    /// Reads a whole-number setting from a flag value or an environment value.
    pub fn number(name: &str, v: &str) -> Result<i64, String> {
        v.trim()
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .ok_or_else(|| format!("{name} needs a whole number, not {v:?}"))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings { settle_minutes: 20 }
    }
}

/// A head is settled when its checks have finished. Heads with no checks at all
/// have nothing to finish, so they settle after a quiet period instead. Pending
/// checks never settle, however old the head is.
pub fn settled(ci: &str, head_committed_at: &str, now: i64, minutes: i64) -> bool {
    if ci_finished(ci) {
        return true;
    }
    if !ci.is_empty() {
        return false;
    }
    match time::epoch(head_committed_at) {
        Some(t) => now - t >= minutes * 60,
        None => true,
    }
}

pub fn apply(items: &mut [Item], settings: &Settings, now: i64) {
    for item in items {
        item.settled = settled(
            &item.pr.ci,
            &item.pr.head_committed_at,
            now,
            settings.settle_minutes,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn ago(minutes: i64) -> String {
        time::format_utc(NOW - minutes * 60)
    }

    #[test]
    fn finished_checks_settle_a_head_however_new_it_is() {
        for ci in ["SUCCESS", "FAILURE", "ERROR"] {
            assert!(settled(ci, &ago(0), NOW, 20), "{ci}");
        }
    }

    #[test]
    fn pending_checks_never_settle_however_old_the_head_is() {
        for ci in ["PENDING", "EXPECTED"] {
            assert!(!settled(ci, &ago(24 * 60), NOW, 20), "{ci}");
        }
    }

    #[test]
    fn a_head_with_no_checks_settles_after_the_timer() {
        assert!(!settled("", &ago(19), NOW, 20));
        assert!(settled("", &ago(20), NOW, 20));
        assert!(settled("", &ago(120), NOW, 20));
    }

    #[test]
    fn the_item_carries_settled_and_the_head_time_under_stable_names() {
        let pr = crate::classify::Pr {
            ci: "SUCCESS".into(),
            head_committed_at: ago(3),
            ..Default::default()
        };
        let mut items = [crate::classify::classify(pr, "me")];
        assert_eq!(serde_json::to_value(&items[0]).unwrap()["settled"], false);
        apply(&mut items, &Settings::default(), NOW);
        let v = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(v["settled"], true);
        assert_eq!(v["headCommittedAt"], ago(3));
    }

    #[test]
    fn a_head_with_no_checks_and_no_date_is_not_held_back() {
        assert!(settled("", "", NOW, 20));
    }
}
