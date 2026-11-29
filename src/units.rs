//! Groups the viewer's own PRs into units: a stack of PRs that land bottom first, or one PR alone.

use crate::classify::{Item, Turn};
use crate::facts::parents;
use crate::time;
use serde::Serialize;

/// A PR, or a stack of them bottom first. The unit's turn is the turn of its blocker.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unit {
    pub repo: String,
    /// The number of the lowest PR.
    pub bottom: u64,
    pub members: Vec<Item>,
    /// The turn of the blocker, or `merge` when every member is ready.
    pub turn: Turn,
    pub waiting_on: &'static str,
    /// The lowest member that is not ready to merge. Everything above it waits on it.
    pub blocker: Option<u64>,
    /// Ready PRs from the bottom up to the blocker, which can land now in this order.
    pub mergeable_now: Vec<u64>,
    pub oldest_days: u64,
    pub total_size: u64,
    pub threads_waiting_on_me: usize,
    pub gated_teams: Vec<String>,
    /// Members with a nudge due. A layer is held back while one below it waits on its author.
    pub nudge_due: Vec<u64>,
    /// How long the blocker has waited on reviewers, when it waits on them.
    pub waiting_hours: Option<u64>,
}

/// The members of each stack from the bottom up, depth first. When two PRs sit on one PR, the
/// newer one comes first, as GitHub's search lists them. A loop of PRs that name each other is cut at its newest PR.
fn chains(items: &[Item]) -> Vec<Vec<usize>> {
    let parent = parents(items);
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(items[i].pr.number));
    let mut seen = vec![false; items.len()];
    let mut out = Vec::new();
    // Roots first, then whatever is left, which can only be a loop.
    let starts = order
        .iter()
        .copied()
        .filter(|&i| parent[i].is_none())
        .chain(order.iter().copied());
    for start in starts {
        if seen[start] {
            continue;
        }
        let mut chain = Vec::new();
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            if std::mem::replace(&mut seen[i], true) {
                continue;
            }
            chain.push(i);
            // Pushed in reverse so the first of the order is taken first.
            stack.extend(
                order
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&c| parent[c] == Some(i)),
            );
        }
        out.push(chain);
    }
    out
}

/// The PRs from the bottom that are ready, up to the first one that is not. Nothing can land past a PR that is not ready.
fn mergeable_now(members: &[Item]) -> Vec<u64> {
    members
        .iter()
        .take_while(|m| m.turn == Turn::Merge)
        .map(|m| m.pr.number)
        .collect()
}

fn unit_of(members: Vec<Item>, now: i64) -> Unit {
    let blocker = members.iter().find(|m| m.turn != Turn::Merge);
    let turn = blocker.map_or(Turn::Merge, |b| b.turn);
    let age = |m: &Item| time::epoch(&m.pr.created).map_or(0, |t| (now - t).max(0) as u64 / 86_400);
    let mut gated: Vec<String> = members.iter().flat_map(|m| m.gated_teams.clone()).collect();
    gated.sort();
    gated.dedup();
    Unit {
        repo: members[0].pr.repo.clone(),
        bottom: members[0].pr.number,
        turn,
        waiting_on: turn.waiting_on(),
        blocker: blocker.map(|b| b.pr.number),
        mergeable_now: mergeable_now(&members),
        oldest_days: members.iter().map(age).max().unwrap_or(0),
        total_size: members.iter().map(|m| m.pr.size()).sum(),
        threads_waiting_on_me: members
            .iter()
            .map(|m| m.threads_waiting_on_me.unwrap_or(0))
            .sum(),
        gated_teams: gated,
        nudge_due: members
            .iter()
            .filter(|m| m.nudge_due == Some(true))
            .map(|m| m.pr.number)
            .collect(),
        waiting_hours: blocker.and_then(|b| b.waiting_hours),
        members,
    }
}

/// Groups items into units, ordered by turn and then size, as items are. The items are the viewer's own.
pub fn build(items: Vec<Item>, now: i64) -> Vec<Unit> {
    let chains = chains(&items);
    let mut slots: Vec<Option<Item>> = items.into_iter().map(Some).collect();
    let mut units: Vec<Unit> = chains
        .into_iter()
        .map(|chain| {
            let members = chain.into_iter().filter_map(|i| slots[i].take()).collect();
            unit_of(members, now)
        })
        .collect();
    units.sort_by_key(|u| (u.turn, u.total_size, u.bottom));
    units
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::{classify, Pr, Review};
    use crate::facts::{apply, GatedTeam, Settings};

    const NOW: i64 = 1_800_000_000;

    fn ago(hours: i64) -> String {
        time::format_utc(NOW - hours * 3600)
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
            head_committed_at: ago(10),
            created: ago(48),
            additions: 10,
            ..Pr::default()
        }
    }

    fn approved(mut p: Pr) -> Pr {
        p.decision = "APPROVED".into();
        p
    }

    fn red(mut p: Pr) -> Pr {
        p.ci = "FAILURE".into();
        p
    }

    fn units(prs: Vec<Pr>, settings: &Settings) -> Vec<Unit> {
        let mut items: Vec<Item> = prs.into_iter().map(|p| classify(p, "me")).collect();
        apply(&mut items, settings, "me", NOW);
        build(items, NOW)
    }

    fn numbers(u: &Unit) -> Vec<u64> {
        u.members.iter().map(|m| m.pr.number).collect()
    }

    #[test]
    fn a_stack_is_one_unit_listed_bottom_first_and_a_loose_pr_is_its_own() {
        let us = units(
            vec![
                mine(3, "c", "b"),
                mine(1, "a", "main"),
                mine(2, "b", "a"),
                mine(9, "z", "main"),
            ],
            &Settings::default(),
        );
        assert_eq!(us.len(), 2);
        let stack = us.iter().find(|u| u.bottom == 1).unwrap();
        assert_eq!(numbers(stack), [1, 2, 3]);
        assert_eq!(numbers(us.iter().find(|u| u.bottom == 9).unwrap()), [9]);
    }

    #[test]
    fn two_prs_on_one_base_follow_it_newest_first_and_a_loop_does_not_hang() {
        let us = units(
            vec![
                mine(1, "a", "main"),
                mine(4, "d", "a"),
                mine(2, "b", "a"),
                mine(3, "c", "b"),
            ],
            &Settings::default(),
        );
        assert_eq!(numbers(&us[0]), [1, 4, 2, 3]);
        let us = units(
            vec![mine(5, "x", "y"), mine(6, "y", "x")],
            &Settings::default(),
        );
        assert_eq!(us.iter().map(|u| u.members.len()).sum::<usize>(), 2);
    }

    /// Pins the unit rule: the lowest PR that is not ready sets the turn of the unit.
    #[test]
    fn the_unit_takes_the_turn_of_its_lowest_pr_that_is_not_ready() {
        let us = units(
            vec![
                approved(mine(1, "a", "main")),
                red(approved(mine(2, "b", "a"))),
                mine(3, "c", "b"),
            ],
            &Settings::default(),
        );
        assert_eq!(us[0].blocker, Some(2));
        assert_eq!(us[0].turn, Turn::Fix);
        assert_eq!(us[0].waiting_on, "viewer");
        assert_eq!(us[0].mergeable_now, [1]);
    }

    #[test]
    fn a_unit_of_ready_prs_has_no_blocker_and_everything_can_land_in_order() {
        let us = units(
            vec![approved(mine(1, "a", "main")), approved(mine(2, "b", "a"))],
            &Settings::default(),
        );
        assert_eq!(us[0].turn, Turn::Merge);
        assert_eq!(us[0].blocker, None);
        assert_eq!(us[0].mergeable_now, [1, 2]);
        assert_eq!(us[0].waiting_hours, None);
    }

    #[test]
    fn nothing_lands_when_the_bottom_is_not_ready_even_if_a_layer_above_is() {
        let us = units(
            vec![mine(1, "a", "main"), approved(mine(2, "b", "a"))],
            &Settings::default(),
        );
        assert_eq!(us[0].blocker, Some(1));
        assert!(us[0].mergeable_now.is_empty());
    }

    #[test]
    fn a_unit_adds_up_its_members_and_names_the_age_of_the_oldest() {
        let mut low = mine(1, "a", "main");
        low.created = ago(24 * 5 + 3);
        low.thread_replies = vec![crate::classify::Reply {
            author: "ana".into(),
            bot: false,
            ..Default::default()
        }];
        low.open_threads = 1;
        let mut high = mine(2, "b", "a");
        high.additions = 5;
        high.deletions = 7;
        let us = units(vec![low, high], &Settings::default());
        assert_eq!(us[0].oldest_days, 5);
        assert_eq!(us[0].total_size, 22);
        assert_eq!(us[0].threads_waiting_on_me, 1);
    }

    #[test]
    fn a_unit_is_gated_by_any_team_that_gates_one_of_its_members() {
        let mut low = mine(1, "a", "main");
        low.requested_teams = vec!["core".into()];
        let mut high = mine(2, "b", "a");
        high.reviews = vec![Review {
            author: "cy".into(),
            commit: "h".into(),
            state: "COMMENTED".into(),
            ..Review::default()
        }];
        let settings = Settings {
            gated: vec![
                GatedTeam {
                    slug: "infra".into(),
                    members: vec!["cy".into()],
                },
                GatedTeam {
                    slug: "core".into(),
                    members: vec![],
                },
            ],
            ..Settings::default()
        };
        let us = units(vec![low, high], &settings);
        assert_eq!(us[0].gated_teams, ["core", "infra"]);
    }

    #[test]
    fn the_unit_lists_the_layers_with_a_nudge_due_and_the_blockers_wait() {
        let us = units(vec![mine(1, "a", "main")], &Settings::default());
        assert_eq!(us[0].nudge_due, [1]);
        assert_eq!(us[0].turn, Turn::WaitReview);
        assert_eq!(us[0].waiting_hours, Some(10));
    }

    /// Other tools parse this output, so the names are pinned here.
    #[test]
    fn the_unit_keeps_its_field_names() {
        let us = units(vec![mine(1, "a", "main")], &Settings::default());
        let v = serde_json::to_value(&us[0]).unwrap();
        for k in [
            "repo",
            "bottom",
            "members",
            "turn",
            "waitingOn",
            "blocker",
            "mergeableNow",
            "oldestDays",
            "totalSize",
            "threadsWaitingOnMe",
            "gatedTeams",
            "nudgeDue",
            "waitingHours",
        ] {
            assert!(v.get(k).is_some(), "{k}");
        }
        assert_eq!(v["turn"], "wait-review");
        assert_eq!(v["members"][0]["number"], 1);
    }

    #[test]
    fn units_are_ordered_by_turn_then_size() {
        let mut big = mine(1, "a", "main");
        big.additions = 100;
        let small = mine(2, "b", "main");
        let us = units(
            vec![big, approved(mine(3, "c", "main")), small],
            &Settings::default(),
        );
        assert_eq!(us.iter().map(|u| u.bottom).collect::<Vec<_>>(), [3, 2, 1]);
    }
}
