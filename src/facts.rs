//! Facts about each item that need the clock, settings or local notes, added after `classify`.

use crate::classify::{ci_finished, ci_red, last_review, Forge, Item, Pr};
use crate::github::parse_ref;
use crate::time;
use regex::Regex;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::LazyLock;

#[derive(Clone, Debug)]
pub struct Settings {
    /// How long a head with no checks must sit before it counts as settled.
    pub settle_minutes: i64,
    /// Posted reviews after which a PR whose head moved is skipped, unless it is named. 0 turns the cap off.
    pub round_cap: u64,
    /// A first review of a PR with more changed lines than this is flagged large.
    pub large: u64,
    /// A claim older than this many hours is treated as abandoned.
    pub claim_hours: i64,
    /// PRs named by the caller, as `owner/repo#number`. Naming a PR lifts the round cap.
    pub named: HashSet<String>,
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
        Settings {
            settle_minutes: 20,
            round_cap: 0,
            large: 1500,
            claim_hours: 3,
            named: HashSet::new(),
        }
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

/// Where a PR stands in the viewer's review queue. `New` and `Updated` are the ones to review.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Queue {
    /// Never reviewed by the viewer.
    New,
    /// Commits since the viewer's last review.
    Updated,
    /// Marked as work in progress by its title or a label.
    Wip,
    /// Someone started a review recently.
    Claimed,
    /// The viewer already reviewed this head.
    Seen,
    /// The head's checks are still running, or it was pushed a moment ago.
    Settling,
    /// The viewer reviewed it as often as the round cap allows, and nobody named it.
    Capped,
}

impl Queue {
    fn to_review(self) -> bool {
        matches!(self, Queue::New | Queue::Updated)
    }
}

static WIP_TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*\[?(wip|dnm|do not merge)\b").unwrap());
static WIP_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"wip|do.not.(review|merge)|on.hold").unwrap());

fn is_wip(title: &str, labels: &[String]) -> bool {
    WIP_TITLE.is_match(title) || labels.iter().any(|l| WIP_LABEL.is_match(l))
}

/// What decides a PR's place in the queue, in the order the rules apply.
pub struct QueueFacts {
    pub wip: bool,
    pub claimed: bool,
    /// What the viewer last reviewed: true when that was the current head.
    pub reviewed: Option<bool>,
    pub settled: bool,
    pub rounds: u64,
    pub cap: u64,
    pub named: bool,
}

pub fn queue_of(f: &QueueFacts) -> Queue {
    if f.wip {
        Queue::Wip
    } else if f.claimed {
        Queue::Claimed
    } else if f.reviewed == Some(true) {
        Queue::Seen
    } else if !f.settled {
        Queue::Settling
    } else if f.reviewed.is_some() {
        if f.cap > 0 && f.rounds >= f.cap && !f.named {
            Queue::Capped
        } else {
            Queue::Updated
        }
    } else {
        Queue::New
    }
}

/// Orders the PRs to review: approved ones last, then red CI, then never-reviewed
/// before updated, then oldest first, then smallest.
fn rank_key(i: &Item) -> (bool, bool, bool, String, u64) {
    (
        i.pr.decision == "APPROVED",
        ci_red(&i.pr.ci),
        i.queue != Some(Queue::New),
        i.pr.created.clone(),
        i.pr.size(),
    )
}

fn claimed(pr: &Pr, now: i64, hours: i64) -> bool {
    pr.notes
        .claimed_at
        .as_deref()
        .and_then(time::epoch)
        .is_some_and(|t| now - t < hours * 3600)
}

/// `owner/repo#number`, the form `Settings::named` holds.
fn key(url: &str) -> Option<String> {
    parse_ref(url, "")
        .ok()
        .map(|(o, r, n)| format!("{o}/{r}#{n}"))
}

/// Adds the facts that need the clock, the settings or the viewer's identity.
pub fn apply(items: &mut [Item], settings: &Settings, me: &str, now: i64) {
    for item in items.iter_mut() {
        item.settled = settled(
            &item.pr.ci,
            &item.pr.head_committed_at,
            now,
            settings.settle_minutes,
        );
        let reviewable =
            item.pr.forge == Forge::Github && !item.pr.draft && !item.pr.authored_by(me);
        if !reviewable {
            continue;
        }
        let pr = &item.pr;
        item.requested = key(&pr.url).is_some_and(|k| settings.named.contains(&k));
        let queue = queue_of(&QueueFacts {
            wip: is_wip(&pr.title, &pr.labels),
            claimed: claimed(pr, now, settings.claim_hours),
            reviewed: last_review(pr, me).map(|r| r.commit == pr.head),
            settled: item.settled,
            rounds: pr.notes.rounds,
            cap: settings.round_cap,
            named: item.requested,
        });
        item.queue = Some(queue);
        item.large = queue == Queue::New && pr.size() > settings.large;
    }
    let mut order: Vec<usize> = (0..items.len())
        .filter(|&i| items[i].queue.is_some_and(Queue::to_review))
        .collect();
    order.sort_by_key(|&i| rank_key(&items[i]));
    for (place, i) in order.into_iter().enumerate() {
        items[i].rank = Some(place + 1);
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
        apply(&mut items, &Settings::default(), "me", NOW);
        let v = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(v["settled"], true);
        assert_eq!(v["headCommittedAt"], ago(3));
    }

    #[test]
    fn a_head_with_no_checks_and_no_date_is_not_held_back() {
        assert!(settled("", "", NOW, 20));
    }

    fn facts() -> QueueFacts {
        QueueFacts {
            wip: false,
            claimed: false,
            reviewed: None,
            settled: true,
            rounds: 0,
            cap: 0,
            named: false,
        }
    }

    #[test]
    fn a_pr_never_reviewed_is_new_and_one_with_older_reviews_is_updated() {
        assert_eq!(queue_of(&facts()), Queue::New);
        let f = QueueFacts {
            reviewed: Some(false),
            ..facts()
        };
        assert_eq!(queue_of(&f), Queue::Updated);
    }

    #[test]
    fn the_skip_reasons_apply_in_a_fixed_order() {
        let all = QueueFacts {
            wip: true,
            claimed: true,
            reviewed: Some(true),
            settled: false,
            ..facts()
        };
        assert_eq!(queue_of(&all), Queue::Wip);
        let f = QueueFacts { wip: false, ..all };
        assert_eq!(queue_of(&f), Queue::Claimed);
        let f = QueueFacts {
            claimed: false,
            ..f
        };
        assert_eq!(queue_of(&f), Queue::Seen);
        let f = QueueFacts {
            reviewed: Some(false),
            ..f
        };
        assert_eq!(queue_of(&f), Queue::Settling);
    }

    #[test]
    fn the_round_cap_skips_a_moved_head_unless_the_pr_is_named() {
        let at_cap = QueueFacts {
            reviewed: Some(false),
            rounds: 3,
            cap: 3,
            ..facts()
        };
        assert_eq!(queue_of(&at_cap), Queue::Capped);
        let under = QueueFacts {
            rounds: 2,
            ..at_cap
        };
        assert_eq!(queue_of(&under), Queue::Updated);
        let named = QueueFacts {
            rounds: 3,
            named: true,
            ..under
        };
        assert_eq!(queue_of(&named), Queue::Updated);
        let off = QueueFacts {
            cap: 0,
            named: false,
            ..named
        };
        assert_eq!(queue_of(&off), Queue::Updated);
    }

    #[test]
    fn the_cap_never_applies_to_a_pr_the_viewer_has_not_reviewed() {
        let f = QueueFacts {
            rounds: 9,
            cap: 3,
            ..facts()
        };
        assert_eq!(queue_of(&f), Queue::New);
    }

    #[test]
    fn work_in_progress_is_read_from_the_title_or_a_label() {
        for t in ["WIP: x", "[wip] x", "  DNM x", "Do not merge yet"] {
            assert!(is_wip(t, &[]), "{t}");
        }
        for t in ["Wipe the cache", "Add wiper", "Fix dnmx"] {
            assert!(!is_wip(t, &[]), "{t}");
        }
        assert!(is_wip("x", &["do not review".to_string()]));
        assert!(is_wip("x", &["on-hold".to_string()]));
        assert!(!is_wip("x", &["bug".to_string()]));
    }

    fn peer(number: u64, created: &str, size: u64) -> Pr {
        Pr {
            number,
            title: format!("pr {number}"),
            url: format!("https://github.com/acme/app/pull/{number}"),
            author: "ana".into(),
            head: "h".into(),
            head_committed_at: ago(600),
            created: created.into(),
            additions: size,
            ci: "SUCCESS".into(),
            ..Pr::default()
        }
    }

    fn ranked(prs: Vec<Pr>, settings: &Settings) -> Vec<(u64, Option<Queue>, Option<usize>)> {
        let mut items: Vec<Item> = prs
            .into_iter()
            .map(|p| crate::classify::classify(p, "me"))
            .collect();
        apply(&mut items, settings, "me", NOW);
        items
            .iter()
            .map(|i| (i.pr.number, i.queue, i.rank))
            .collect()
    }

    #[test]
    fn rank_puts_approved_last_then_red_ci_then_new_before_updated_then_oldest() {
        let mut approved = peer(1, "2026-11-01T00:00:00Z", 10);
        approved.decision = "APPROVED".into();
        let mut red = peer(2, "2026-11-01T00:00:00Z", 10);
        red.ci = "FAILURE".into();
        let mut updated = peer(3, "2026-11-01T00:00:00Z", 10);
        updated.reviews = vec![crate::classify::Review {
            author: "me".into(),
            commit: "old".into(),
            state: "COMMENTED".into(),
            ..Default::default()
        }];
        let newer = peer(4, "2026-11-05T00:00:00Z", 10);
        let older = peer(5, "2026-11-02T00:00:00Z", 10);
        let order: Vec<u64> = {
            let r = ranked(
                vec![approved, red, updated, newer, older],
                &Settings::default(),
            );
            let mut by_rank: Vec<_> = r
                .iter()
                .filter_map(|(n, _, k)| k.map(|k| (k, *n)))
                .collect();
            by_rank.sort();
            by_rank.into_iter().map(|(_, n)| n).collect()
        };
        assert_eq!(order, vec![5, 4, 3, 2, 1]);
    }

    #[test]
    fn skipped_prs_and_the_viewers_own_have_no_rank_or_queue() {
        let mut wip = peer(1, "2026-11-01T00:00:00Z", 10);
        wip.title = "WIP x".into();
        let mut mine = peer(2, "2026-11-01T00:00:00Z", 10);
        mine.author = "me".into();
        let mut draft = peer(3, "2026-11-01T00:00:00Z", 10);
        draft.draft = true;
        let r = ranked(vec![wip, mine, draft], &Settings::default());
        assert_eq!(
            r,
            vec![
                (1, Some(Queue::Wip), None),
                (2, None, None),
                (3, None, None)
            ]
        );
    }

    #[test]
    fn a_claim_holds_a_pr_only_inside_the_claim_window() {
        let mut fresh = peer(1, "2026-11-01T00:00:00Z", 10);
        fresh.notes.claimed_at = Some(ago(60));
        let mut stale = peer(2, "2026-11-01T00:00:00Z", 10);
        stale.notes.claimed_at = Some(ago(181));
        let r = ranked(vec![fresh, stale], &Settings::default());
        assert_eq!(r[0].1, Some(Queue::Claimed));
        assert_eq!(r[1].1, Some(Queue::New));
    }

    #[test]
    fn a_named_pr_is_marked_requested_and_a_big_first_review_is_large() {
        let mut settings = Settings {
            large: 100,
            ..Settings::default()
        };
        settings.named.insert("acme/app#1".into());
        let mut items: Vec<Item> = [
            peer(1, "2026-11-01T00:00:00Z", 500),
            peer(2, "2026-11-01T00:00:00Z", 50),
        ]
        .into_iter()
        .map(|p| crate::classify::classify(p, "me"))
        .collect();
        apply(&mut items, &settings, "me", NOW);
        assert!(items[0].requested && items[0].large);
        assert!(!items[1].requested && !items[1].large);
    }

    #[test]
    fn the_queue_fields_keep_their_names_and_codes() {
        let mut items = [crate::classify::classify(
            peer(1, "2026-11-01T00:00:00Z", 10),
            "me",
        )];
        apply(&mut items, &Settings::default(), "me", NOW);
        let v = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(v["queue"], "new");
        assert_eq!(v["rank"], 1);
        assert!(v.get("large").is_none() && v.get("requested").is_none());
        for (q, name) in [
            (Queue::Updated, "updated"),
            (Queue::Wip, "wip"),
            (Queue::Claimed, "claimed"),
            (Queue::Seen, "seen"),
            (Queue::Settling, "settling"),
            (Queue::Capped, "capped"),
        ] {
            assert_eq!(serde_json::to_value(q).unwrap(), name);
        }
    }
}
