//! Facts about each item that need the clock, settings or local notes, added after `classify`.

use crate::classify::{
    ci_finished, ci_red, human_reviews, last_reply, last_review, Forge, Item, Pr, Turn,
};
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
    /// A PR must have waited on its reviewers this many hours before a nudge is due.
    pub nudge_hours: u64,
    /// Reviewers whose login matches are bots, next to GitHub Apps.
    pub bots: Option<Regex>,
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
            nudge_hours: 0,
            bots: None,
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

/// Reviewers get one reminder per round, so a nudge waits a day or for a human review after it.
const NUDGE_REPEAT_SECS: i64 = 24 * 3600;

pub struct NudgeFacts<'a> {
    pub turn: Turn,
    pub reason_code: &'a str,
    pub ci: &'a str,
    pub waiting_hours: u64,
    pub min_hours: u64,
    pub nudge_to: usize,
    pub requested_teams: usize,
    pub head: &'a str,
    pub last_nudge: Option<&'a str>,
    pub last_nudge_sha: Option<&'a str>,
    /// When a person other than the viewer last reviewed.
    pub last_human_review: Option<i64>,
    pub now: i64,
}

/// A reminder is due when the PR waits on a human, its checks passed, someone has
/// something new to read, and the last reminder is a day old or a person has reviewed
/// since it and the head moved.
pub fn nudge_due(f: &NudgeFacts) -> bool {
    let waits = matches!(f.turn, Turn::WaitReview | Turn::WaitApproval);
    let first_review = f.turn == Turn::WaitReview && f.reason_code == "no-review";
    let something_new =
        first_review || f.nudge_to > 0 || f.requested_teams > 0 || f.turn == Turn::WaitApproval;
    let quiet = match f.last_nudge.and_then(time::epoch) {
        None => true,
        Some(t) => {
            let moved = f.last_nudge_sha != Some(f.head);
            f.now - t >= NUDGE_REPEAT_SECS || (moved && f.last_human_review.is_some_and(|r| r > t))
        }
    };
    waits && f.ci == "SUCCESS" && f.waiting_hours >= f.min_hours && something_new && quiet
}

/// The index of the item each item sits on: same repo, same author, and its base is that item's branch.
fn parents(items: &[Item]) -> Vec<Option<usize>> {
    items
        .iter()
        .map(|i| {
            if i.pr.base.is_empty() {
                return None;
            }
            items.iter().position(|o| {
                o.pr.forge == i.pr.forge
                    && o.pr.repo == i.pr.repo
                    && o.pr.author == i.pr.author
                    && o.pr.branch == i.pr.base
                    && o.pr.number != i.pr.number
            })
        })
        .collect()
}

/// The chain of items under `i`, nearest first. It stops at a loop.
fn below(parent: &[Option<usize>], i: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut at = i;
    while let Some(p) = parent[at] {
        if p == i || out.contains(&p) {
            break;
        }
        out.push(p);
        at = p;
    }
    out
}

fn apply_stacks(items: &mut [Item]) {
    let parent = parents(items);
    for i in 0..items.len() {
        let chain = below(&parent, i);
        let has_child = parent.contains(&Some(i));
        if chain.is_empty() && !has_child {
            continue;
        }
        let bottom = chain.last().copied().unwrap_or(i);
        items[i].stack_below = parent[i].map(|p| items[p].pr.number);
        items[i].stack_bottom = Some(items[bottom].pr.number);
    }
}

/// Sets the waiting time, who to nudge and whether a nudge is due on one of the viewer's own PRs.
fn nudge_facts(item: &mut Item, settings: &Settings, me: &str, now: i64) {
    let pr = &item.pr;
    let humans: Vec<_> = human_reviews(pr, me).collect();
    let fresh: HashSet<&str> = humans
        .iter()
        .filter(|r| r.commit == pr.head)
        .map(|r| r.author.as_str())
        .collect();
    let mut to: Vec<String> = Vec::new();
    for who in pr
        .requested_users
        .iter()
        .chain(humans.iter().map(|r| &r.author))
    {
        if !fresh.contains(who.as_str()) && !to.contains(who) {
            to.push(who.clone());
        }
    }
    let since = [
        time::epoch(&pr.created),
        time::epoch(&pr.head_committed_at),
        last_reply(pr, me),
    ]
    .into_iter()
    .flatten()
    .max();
    let hours = since.map_or(0, |t| ((now - t).max(0) / 3600) as u64);
    let on_reviewers = matches!(item.turn, Turn::WaitReview | Turn::WaitApproval);
    item.waiting_hours = on_reviewers.then_some(hours);
    item.nudge_due = Some(nudge_due(&NudgeFacts {
        turn: item.turn,
        reason_code: item.reason_code,
        ci: &pr.ci,
        waiting_hours: hours,
        min_hours: settings.nudge_hours,
        nudge_to: to.len(),
        requested_teams: pr.requested_teams.len(),
        head: &pr.head,
        last_nudge: pr.notes.last_nudge.as_deref(),
        last_nudge_sha: pr.notes.last_nudge_sha.as_deref(),
        last_human_review: humans
            .iter()
            .filter_map(|r| time::epoch(&r.submitted_at))
            .max(),
        now,
    }));
    item.nudge_to = to;
}

/// A layer is nudged only when nothing below it waits on its author: the bottom has to move first.
fn gate_nudges_by_stack(items: &mut [Item]) {
    let parent = parents(items);
    for i in 0..items.len() {
        if items[i].nudge_due == Some(true)
            && below(&parent, i)
                .iter()
                .any(|&b| items[b].turn == Turn::Fix)
        {
            items[i].nudge_due = Some(false);
        }
    }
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
        if item.pr.forge == Forge::Github && !item.pr.draft && item.pr.authored_by(me) {
            nudge_facts(item, settings, me, now);
        }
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
    apply_stacks(items);
    gate_nudges_by_stack(items);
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

    fn due() -> NudgeFacts<'static> {
        NudgeFacts {
            turn: Turn::WaitReview,
            reason_code: "no-review",
            ci: "SUCCESS",
            waiting_hours: 5,
            min_hours: 0,
            nudge_to: 0,
            requested_teams: 0,
            head: "h2",
            last_nudge: None,
            last_nudge_sha: None,
            last_human_review: None,
            now: NOW,
        }
    }

    #[test]
    fn a_pr_with_no_review_and_green_checks_is_due_a_nudge() {
        assert!(nudge_due(&due()));
    }

    #[test]
    fn no_nudge_while_checks_are_not_green_or_the_wait_is_short() {
        for ci in ["PENDING", "FAILURE", ""] {
            assert!(!nudge_due(&NudgeFacts { ci, ..due() }), "{ci}");
        }
        let f = NudgeFacts {
            waiting_hours: 3,
            min_hours: 4,
            ..due()
        };
        assert!(!nudge_due(&f));
    }

    #[test]
    fn no_nudge_when_it_is_the_viewers_turn_or_a_reviewer_has_seen_everything() {
        let mine = NudgeFacts {
            turn: Turn::Fix,
            ..due()
        };
        assert!(!nudge_due(&mine));
        // A re-review wait with nobody who has something new to read has nobody to ask.
        let seen = NudgeFacts {
            reason_code: "head-moved",
            ..due()
        };
        assert!(!nudge_due(&seen));
        assert!(nudge_due(&NudgeFacts {
            nudge_to: 1,
            ..seen
        }));
    }

    #[test]
    fn a_pr_that_waits_only_on_an_approve_click_is_due() {
        let f = NudgeFacts {
            turn: Turn::WaitApproval,
            reason_code: "reviewed-at-head",
            ..due()
        };
        assert!(nudge_due(&f));
    }

    #[test]
    fn after_a_nudge_wait_a_day_or_a_review_after_it_on_a_moved_head() {
        let (two_hours, day_old) = (ago(120), ago(25 * 60));
        let base = NudgeFacts {
            last_nudge: Some(&two_hours),
            last_nudge_sha: Some("h1"),
            ..due()
        };
        assert!(!nudge_due(&base));
        let day = NudgeFacts {
            last_nudge: Some(&day_old),
            ..due()
        };
        assert!(nudge_due(&day));
        let reviewed_after = NudgeFacts {
            last_human_review: Some(NOW - 3600),
            ..base
        };
        assert!(nudge_due(&reviewed_after));
        // The same review without new work since the nudge does not reopen it.
        let same_head = NudgeFacts {
            last_nudge_sha: Some("h2"),
            ..reviewed_after
        };
        assert!(!nudge_due(&same_head));
    }

    fn mine(number: u64, branch: &str, base: &str) -> Pr {
        Pr {
            repo: "app".into(),
            number,
            author: "me".into(),
            branch: branch.into(),
            base: base.into(),
            head: "h".into(),
            ci: "SUCCESS".into(),
            mergeable: "MERGEABLE".into(),
            head_committed_at: ago(600),
            created: ago(600),
            ..Pr::default()
        }
    }

    fn stacked(prs: Vec<Pr>) -> Vec<Item> {
        let mut items: Vec<Item> = prs
            .into_iter()
            .map(|p| crate::classify::classify(p, "me"))
            .collect();
        apply(&mut items, &Settings::default(), "me", NOW);
        items
    }

    #[test]
    fn a_pr_whose_base_is_another_open_prs_branch_sits_above_it() {
        let items = stacked(vec![
            mine(3, "c", "b"),
            mine(1, "a", "main"),
            mine(2, "b", "a"),
            mine(9, "z", "main"),
        ]);
        let get = |n: u64| items.iter().find(|i| i.pr.number == n).unwrap();
        assert_eq!((get(1).stack_below, get(1).stack_bottom), (None, Some(1)));
        assert_eq!(
            (get(2).stack_below, get(2).stack_bottom),
            (Some(1), Some(1))
        );
        assert_eq!(
            (get(3).stack_below, get(3).stack_bottom),
            (Some(2), Some(1))
        );
        assert_eq!((get(9).stack_below, get(9).stack_bottom), (None, None));
    }

    #[test]
    fn a_base_that_is_a_different_authors_or_repos_branch_is_not_a_stack() {
        let mut other_author = mine(1, "a", "main");
        other_author.author = "ben".into();
        let mut other_repo = mine(3, "q", "a");
        other_repo.repo = "lib".into();
        let items = stacked(vec![other_author, mine(2, "b", "a"), other_repo]);
        assert!(items.iter().all(|i| i.stack_bottom.is_none()));
    }

    #[test]
    fn two_prs_that_name_each_other_do_not_loop() {
        let items = stacked(vec![mine(1, "a", "b"), mine(2, "b", "a")]);
        assert!(items.iter().all(|i| i.stack_bottom.is_some()));
    }

    #[test]
    fn a_layer_is_not_nudged_while_a_layer_below_waits_on_its_author() {
        let mut low = mine(1, "a", "main");
        low.ci = "FAILURE".into();
        let items = stacked(vec![low, mine(2, "b", "a")]);
        assert_eq!(items[0].turn, Turn::Fix);
        assert_eq!(items[1].turn, Turn::WaitReview);
        assert_eq!(items[1].nudge_due, Some(false));
        let clear = stacked(vec![mine(1, "a", "main"), mine(2, "b", "a")]);
        assert_eq!(clear[1].nudge_due, Some(true));
    }

    #[test]
    fn nudge_to_names_reviewers_who_have_not_seen_the_head_and_skips_bots() {
        let review = |who: &str, commit: &str, bot: bool| crate::classify::Review {
            author: who.into(),
            commit: commit.into(),
            state: "COMMENTED".into(),
            bot,
            ..Default::default()
        };
        let mut p = mine(1, "a", "main");
        p.reviews = vec![
            review("ana", "old", false),
            review("ben", "h", false),
            review("robo", "old", true),
        ];
        p.requested_users = vec!["cy".into(), "ana".into()];
        let items = stacked(vec![p]);
        assert_eq!(items[0].nudge_to, vec!["cy", "ana"]);
        let v = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(v["nudgeDue"], true);
        assert_eq!(v["nudgeTo"], serde_json::json!(["cy", "ana"]));
        assert!(v["waitingHours"].is_u64());
    }

    #[test]
    fn a_login_matching_the_bot_pattern_does_not_count_as_a_reviewer() {
        let mut p = mine(1, "a", "main");
        p.reviews = vec![crate::classify::Review {
            author: "Review-Helper".into(),
            commit: "h".into(),
            state: "COMMENTED".into(),
            ..Default::default()
        }];
        assert_eq!(stacked(vec![p.clone()])[0].turn, Turn::WaitApproval);
        p.mark_bots(
            &regex::RegexBuilder::new("helper")
                .case_insensitive(true)
                .build()
                .unwrap(),
        );
        assert_eq!(stacked(vec![p])[0].turn, Turn::WaitReview);
    }

    #[test]
    fn the_viewers_own_reply_restarts_the_wait() {
        let mut p = mine(1, "a", "main");
        p.created = ago(10 * 60);
        p.head_committed_at = ago(10 * 60);
        p.comments = vec![crate::classify::Comment {
            author: "me".into(),
            at: ago(60),
        }];
        assert_eq!(stacked(vec![p])[0].waiting_hours, Some(1));
    }

    /// Other tools parse this output, so every name the queue rules add is pinned here.
    #[test]
    fn the_stack_notes_and_review_request_fields_keep_their_names() {
        let mut low = mine(1, "a", "main");
        low.notes = crate::notes::Notes::parse(
            r#"{"claimedAt":"2026-11-20T10:00:00Z","lastNudge":"2026-11-20T11:00:00Z",
                "lastNudgeSha":"h0","history":[{"posted":true}]}"#,
        )
        .unwrap();
        low.requested_users = vec!["ana".into()];
        low.requested_teams = vec!["core".into()];
        let mut high = mine(2, "b", "a");
        high.reviews = vec![crate::classify::Review {
            author: "ana".into(),
            state: "COMMENTED".into(),
            commit: "h".into(),
            submitted_at: "2026-11-20T12:00:00Z".into(),
            ..Default::default()
        }];
        let items = stacked(vec![low, high]);
        let v: Vec<serde_json::Value> = items
            .iter()
            .map(|i| serde_json::to_value(i).unwrap())
            .collect();
        let has = |v: &serde_json::Value, keys: &[&str]| {
            keys.iter().all(|k| v.get(*k).is_some_and(|x| !x.is_null()))
        };
        assert!(has(
            &v[0],
            &[
                "branch",
                "base",
                "stackBottom",
                "rounds",
                "claimedAt",
                "lastNudge",
                "lastNudgeSha",
                "requestedUsers",
                "requestedTeams",
                "nudgeDue",
                "waitingHours",
                "settled",
                "headCommittedAt"
            ]
        ));
        assert!(
            v[0].get("stackBelow").is_none(),
            "the bottom has nothing below it"
        );
        assert_eq!(v[1]["stackBelow"], 1);
        assert_eq!(v[1]["stackBottom"], 1);
        assert_eq!(v[1]["reviews"][0]["submittedAt"], "2026-11-20T12:00:00Z");
    }
}
