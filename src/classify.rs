use serde::Serialize;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Review {
    pub author: String,
    pub state: String,
    pub commit: String,
    /// True for GitHub App reviewers. Agents that post from a person's account are not bots here.
    pub bot: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pr {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub head: String,
    pub draft: bool,
    pub additions: u64,
    pub deletions: u64,
    pub decision: String,
    pub mergeable: String,
    pub ci: String,
    pub open_threads: usize,
    pub reviews: Vec<Review>,
    /// GitHub's own verdict on whether the PR can merge now, such as CLEAN or BLOCKED.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub merge_state: String,
    /// Reviewers whose standing verdict is an approval.
    pub approved_by: Vec<String>,
    /// Standing change requests. A later comment review does not clear one.
    pub changes_requested: Vec<Review>,
    pub created: String,
    /// GitHub's file count, kept out of the output because only the shadow checks use it.
    #[serde(skip)]
    pub changed_files: Option<u64>,
}

impl Pr {
    pub fn size(&self) -> u64 {
        self.additions + self.deletions
    }
}

/// Declared in display order. The first five need the viewer to act.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Turn {
    #[serde(rename = "approve")]
    Approve,
    #[serde(rename = "re-review")]
    Rereview,
    #[serde(rename = "review")]
    Review,
    #[serde(rename = "fix")]
    Fix,
    #[serde(rename = "merge")]
    Merge,
    #[serde(rename = "wait-approval")]
    WaitApproval,
    #[serde(rename = "wait-review")]
    WaitReview,
    #[serde(rename = "wait-author")]
    WaitAuthor,
    #[serde(rename = "draft")]
    Draft,
}

impl Turn {
    pub const ALL: [Turn; 9] = [
        Turn::Approve,
        Turn::Rereview,
        Turn::Review,
        Turn::Fix,
        Turn::Merge,
        Turn::WaitApproval,
        Turn::WaitReview,
        Turn::WaitAuthor,
        Turn::Draft,
    ];

    pub fn mine(self) -> bool {
        self <= Turn::Merge
    }

    pub fn name(self) -> &'static str {
        match self {
            Turn::Approve => "approve",
            Turn::Rereview => "re-review",
            Turn::Review => "review",
            Turn::Fix => "fix",
            Turn::Merge => "merge",
            Turn::WaitApproval => "wait-approval",
            Turn::WaitReview => "wait-review",
            Turn::WaitAuthor => "wait-author",
            Turn::Draft => "draft",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Turn::Approve => "APPROVE: reviewed at head, nothing open, CI green",
            Turn::Rereview => "RE-REVIEW: head moved since your review",
            Turn::Review => "REVIEW: you have not reviewed",
            Turn::Fix => "FIX: your PRs with something to address",
            Turn::Merge => "MERGE: your approved PRs",
            Turn::WaitApproval => "WAITING ON AN APPROVE CLICK: your PRs",
            Turn::WaitReview => "WAITING ON REVIEW: your PRs",
            Turn::WaitAuthor => "WAITING ON THE AUTHOR",
            Turn::Draft => "DRAFTS",
        }
    }
}

impl Turn {
    /// Who must act next: the caller, a reviewer of the caller's PR, or the PR's author.
    pub fn waiting_on(self) -> &'static str {
        match self {
            t if t.mine() => "viewer",
            Turn::WaitApproval | Turn::WaitReview => "reviewer",
            _ => "author",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    #[serde(flatten)]
    pub pr: Pr,
    pub turn: Turn,
    pub waiting_on: &'static str,
    /// Stable code for callers to branch on. `reason` is the same thing in words.
    pub reason_code: &'static str,
    pub reason: String,
    /// Reviewers whose change request still blocks the merge.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// The commit the viewer last reviewed, when it is not the head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reviewed_sha: Option<String>,
    /// Link to the diff between that commit and the head.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compare: Option<String>,
}

type Verdict = (Turn, &'static str, String);

/// GitHub keeps "changes requested" after the author pushes, so a request
/// made on an older commit is the reviewer's turn, not the author's.
fn changes_requested_at_head(p: &Pr) -> bool {
    p.changes_requested.iter().any(|r| r.commit == p.head)
}

/// A change request blocks the merge until its reviewer approves, even when
/// someone else approved and the reviewer later left a clean comment review.
fn stale_change_request(p: &Pr) -> Option<Verdict> {
    if p.decision != "CHANGES_REQUESTED" {
        return None;
    }
    let who = match p.changes_requested.as_slice() {
        [] => "a reviewer".to_string(),
        rs => rs
            .iter()
            .map(|r| r.author.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let reason = match p.approved_by.as_slice() {
        [] => format!("addressed, but {who} must clear an older change request"),
        a => format!(
            "approved by {}, but {who} must clear an older change request",
            a.join(", ")
        ),
    };
    Some((Turn::WaitReview, "changes-request-stale", reason))
}

/// One reason a PR cannot be approved yet.
struct Blocker {
    code: &'static str,
    text: String,
    /// Counts only for the shadow check, which treats anything short of green CI
    /// or a known merge state as not ready. `classify` handles drafts on its own.
    strict: bool,
}

/// Every blocker, in a fixed order. One list keeps `blocker` and `not_ready` in step.
fn blockers(p: &Pr) -> Vec<Blocker> {
    let mut out = Vec::new();
    let mut add = |code, text: &str, strict| {
        out.push(Blocker {
            code,
            text: text.to_string(),
            strict,
        })
    };
    if p.draft {
        add("draft", "draft", true);
    }
    match p.mergeable.as_str() {
        "MERGEABLE" => {}
        "CONFLICTING" => add("conflicts", "merge conflicts", false),
        _ => add("mergeable-unknown", "merge state unknown", true),
    }
    match p.ci.as_str() {
        "SUCCESS" => {}
        "FAILURE" | "ERROR" => add("ci-red", "CI red", false),
        _ => add("ci-pending", "CI not green yet", true),
    }
    if changes_requested_at_head(p) {
        add("changes-requested", "changes requested", false);
    }
    if p.open_threads > 0 {
        add(
            "open-threads",
            &format!("{} open threads", p.open_threads),
            false,
        );
    }
    out
}

/// Names what the author must address before anyone can approve.
fn blocker(p: &Pr) -> Option<(&'static str, String)> {
    blockers(p)
        .into_iter()
        .find(|b| !b.strict)
        .map(|b| (b.code, b.text))
}

/// Every reason the PR cannot be approved yet, strict ones included.
pub fn not_ready(p: &Pr) -> Vec<&'static str> {
    blockers(p).into_iter().map(|b| b.code).collect()
}

/// Decides whose turn a PR is from GitHub state alone, as seen by `me`.
pub fn classify(pr: Pr, me: &str) -> Item {
    let mut last_reviewed_sha = None;
    let (turn, reason_code, reason): Verdict = if pr.draft {
        (Turn::Draft, "draft", "draft".into())
    } else if pr.author == me {
        classify_mine(&pr, me)
    } else if pr.decision == "APPROVED" {
        (Turn::WaitAuthor, "approved", "approved, not merged".into())
    } else if let Some((code, text)) = blocker(&pr) {
        (Turn::WaitAuthor, code, text)
    } else {
        match pr.reviews.iter().find(|r| r.author == me) {
            None => (Turn::Review, "no-review", "no review from you".into()),
            Some(r) if r.commit != pr.head => {
                last_reviewed_sha = Some(r.commit.clone());
                (
                    Turn::Rereview,
                    "head-moved",
                    "head moved since your review".into(),
                )
            }
            Some(_) if pr.ci != "SUCCESS" => {
                (Turn::WaitAuthor, "ci-pending", "CI not green yet".into())
            }
            Some(_) => (
                Turn::Approve,
                "reviewed-at-head",
                "your review is at head".into(),
            ),
        }
    };
    let compare = last_reviewed_sha
        .as_ref()
        .map(|sha| format!("{}/files/{}..{}", pr.url, sha, pr.head));
    let blocked_by = if pr.decision == "CHANGES_REQUESTED" {
        pr.changes_requested
            .iter()
            .map(|r| r.author.clone())
            .collect()
    } else {
        Vec::new()
    };
    Item {
        waiting_on: turn.waiting_on(),
        blocked_by,
        pr,
        turn,
        reason_code,
        reason,
        last_reviewed_sha,
        compare,
    }
}

fn classify_mine(pr: &Pr, me: &str) -> Verdict {
    if let Some((code, text)) = blocker(pr) {
        return (Turn::Fix, code, text);
    }
    if pr.decision == "APPROVED" {
        return (Turn::Merge, "approved", "approved, not merged".into());
    }
    if let Some(v) = stale_change_request(pr) {
        return v;
    }
    // A bot review at head does not move the PR toward an approval, so only teammates count.
    let mut peers = pr
        .reviews
        .iter()
        .filter(|r| r.author != me && !r.bot)
        .peekable();
    if peers.peek().is_none() {
        return (Turn::WaitReview, "no-review", "no review yet".into());
    }
    match peers.find(|r| r.commit == pr.head) {
        Some(r) => (
            Turn::WaitApproval,
            "reviewed-at-head",
            format!("reviewed at head by {}", r.author),
        ),
        None => (
            Turn::WaitReview,
            "head-moved",
            "head moved since last review".into(),
        ),
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    /// Other tools parse this output, so the field names and codes are pinned here.
    #[test]
    fn item_json_keeps_its_field_names_and_codes() {
        let pr = Pr {
            author: "peer".into(),
            head: "new".into(),
            ci: "SUCCESS".into(),
            url: "https://github.com/o/r/pull/7".into(),
            reviews: vec![Review {
                author: "me".into(),
                state: "COMMENTED".into(),
                commit: "old".into(),
                ..Review::default()
            }],
            ..Pr::default()
        };
        let v = serde_json::to_value(classify(pr, "me")).unwrap();
        assert_eq!(v["turn"], "re-review");
        assert_eq!(v["waitingOn"], "viewer");
        assert_eq!(v["reasonCode"], "head-moved");
        assert_eq!(v["lastReviewedSha"], "old");
        assert_eq!(v["compare"], "https://github.com/o/r/pull/7/files/old..new");
        assert_eq!(v["openThreads"], 0);
        assert_eq!(v["head"], "new");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "me";
    const HEAD: &str = "aaa";

    fn pr(author: &str) -> Pr {
        Pr {
            author: author.into(),
            head: HEAD.into(),
            ci: "SUCCESS".into(),
            decision: "REVIEW_REQUIRED".into(),
            ..Pr::default()
        }
    }

    #[test]
    fn not_ready_lists_every_blocker_and_treats_unknown_as_not_ready() {
        let mut p = pr("peer");
        p.mergeable = "MERGEABLE".into();
        assert!(not_ready(&p).is_empty());
        p.mergeable = "UNKNOWN".into();
        p.ci = String::new();
        assert_eq!(not_ready(&p), vec!["mergeable-unknown", "ci-pending"]);
        p.draft = true;
        p.mergeable = "CONFLICTING".into();
        p.ci = "FAILURE".into();
        p.open_threads = 2;
        p.changes_requested = vec![Review {
            author: "r".into(),
            state: "CHANGES_REQUESTED".into(),
            commit: HEAD.into(),
            bot: false,
        }];
        assert_eq!(
            not_ready(&p),
            vec![
                "draft",
                "conflicts",
                "ci-red",
                "changes-requested",
                "open-threads"
            ]
        );
        p.changes_requested[0].commit = "older".into();
        assert!(!not_ready(&p).contains(&"changes-requested"));
    }

    #[test]
    fn blocker_is_the_first_non_strict_entry_and_not_ready_is_all_of_them() {
        let mut p = pr("peer");
        p.draft = true;
        p.mergeable = "UNKNOWN".into();
        p.ci = "PENDING".into();
        p.open_threads = 3;
        let all = blockers(&p);
        let strict: Vec<&str> = all.iter().filter(|b| b.strict).map(|b| b.code).collect();
        assert_eq!(strict, vec!["draft", "mergeable-unknown", "ci-pending"]);
        assert_eq!(
            not_ready(&p),
            vec!["draft", "mergeable-unknown", "ci-pending", "open-threads"]
        );
        assert_eq!(blocker(&p), Some(("open-threads", "3 open threads".into())));
        p.mergeable = "CONFLICTING".into();
        p.ci = "ERROR".into();
        assert_eq!(blocker(&p), Some(("conflicts", "merge conflicts".into())));
        p.mergeable = "MERGEABLE".into();
        assert_eq!(blocker(&p), Some(("ci-red", "CI red".into())));
        p.ci = "SUCCESS".into();
        p.open_threads = 0;
        assert_eq!(blocker(&p), None);
        assert_eq!(not_ready(&p), vec!["draft"]);
    }

    fn rev(author: &str, commit: &str) -> Vec<Review> {
        vec![Review {
            author: author.into(),
            state: "COMMENTED".into(),
            commit: commit.into(),
            ..Review::default()
        }]
    }

    fn turn(p: Pr) -> Turn {
        classify(p, ME).turn
    }

    #[test]
    fn draft_is_set_aside() {
        assert_eq!(
            turn(Pr {
                draft: true,
                ..pr("peer")
            }),
            Turn::Draft
        );
    }

    #[test]
    fn peer_pr_without_my_review_needs_review() {
        assert_eq!(turn(pr("peer")), Turn::Review);
    }

    #[test]
    fn peer_pr_reviewed_at_head_and_green_is_approvable() {
        assert_eq!(
            turn(Pr {
                reviews: rev(ME, HEAD),
                ..pr("peer")
            }),
            Turn::Approve
        );
    }

    #[test]
    fn peer_pr_pushed_after_my_review_needs_rereview_with_delta_link() {
        let p = Pr {
            reviews: rev(ME, "old"),
            url: "https://github.com/o/r/pull/7".into(),
            ..pr("peer")
        };
        let it = classify(p, ME);
        assert_eq!(it.turn, Turn::Rereview);
        assert_eq!(
            it.compare.as_deref(),
            Some("https://github.com/o/r/pull/7/files/old..aaa")
        );
    }

    #[test]
    fn peer_pr_is_not_approvable_while_ci_runs() {
        let p = Pr {
            reviews: rev(ME, HEAD),
            ci: "PENDING".into(),
            ..pr("peer")
        };
        assert_eq!(turn(p), Turn::WaitAuthor);
    }

    #[test]
    fn peer_pr_with_blockers_is_the_authors_turn() {
        assert_eq!(
            turn(Pr {
                reviews: rev(ME, HEAD),
                open_threads: 2,
                ..pr("peer")
            }),
            Turn::WaitAuthor
        );
        assert_eq!(
            turn(Pr {
                ci: "FAILURE".into(),
                ..pr("peer")
            }),
            Turn::WaitAuthor
        );
        assert_eq!(
            turn(Pr {
                decision: "APPROVED".into(),
                ..pr("peer")
            }),
            Turn::WaitAuthor
        );
    }

    #[test]
    fn my_pr_waits_on_review_until_a_peer_reviews_the_head() {
        assert_eq!(turn(pr(ME)), Turn::WaitReview);
        assert_eq!(
            turn(Pr {
                reviews: rev("peer", "old"),
                ..pr(ME)
            }),
            Turn::WaitReview
        );
        assert_eq!(
            turn(Pr {
                reviews: rev(ME, HEAD),
                ..pr(ME)
            }),
            Turn::WaitReview
        );
    }

    #[test]
    fn my_pr_reviewed_at_head_waits_on_the_approve_click() {
        assert_eq!(
            turn(Pr {
                reviews: rev("peer", HEAD),
                ..pr(ME)
            }),
            Turn::WaitApproval
        );
    }

    #[test]
    fn my_pr_with_blockers_is_mine_to_fix() {
        assert_eq!(
            turn(Pr {
                open_threads: 1,
                ..pr(ME)
            }),
            Turn::Fix
        );
        assert_eq!(
            turn(Pr {
                mergeable: "CONFLICTING".into(),
                ..pr(ME)
            }),
            Turn::Fix
        );
        assert_eq!(
            turn(Pr {
                ci: "ERROR".into(),
                ..pr(ME)
            }),
            Turn::Fix
        );
        let approved_but_red = Pr {
            decision: "APPROVED".into(),
            ci: "FAILURE".into(),
            ..pr(ME)
        };
        assert_eq!(turn(approved_but_red), Turn::Fix);
    }

    fn changes_requested(author: &str, reviewer: &str, commit: &str) -> Pr {
        Pr {
            decision: "CHANGES_REQUESTED".into(),
            changes_requested: rev(reviewer, commit),
            reviews: vec![Review {
                author: reviewer.into(),
                state: "CHANGES_REQUESTED".into(),
                commit: commit.into(),
                ..Review::default()
            }],
            ..pr(author)
        }
    }

    #[test]
    fn changes_requested_is_the_authors_turn_only_at_head() {
        assert_eq!(turn(changes_requested(ME, "peer", HEAD)), Turn::Fix);
        assert_eq!(turn(changes_requested(ME, "peer", "old")), Turn::WaitReview);
        assert_eq!(turn(changes_requested("peer", ME, HEAD)), Turn::WaitAuthor);
        assert_eq!(turn(changes_requested("peer", ME, "old")), Turn::Rereview);
    }

    #[test]
    fn a_bot_review_at_head_does_not_count_as_a_teammate_review() {
        let mut p = pr(ME);
        p.reviews = rev("some-bot", HEAD);
        p.reviews[0].bot = true;
        assert_eq!(turn(p), Turn::WaitReview);
    }

    #[test]
    fn one_approval_does_not_unblock_an_older_change_request() {
        let mut p = changes_requested(ME, "ana", "old");
        p.approved_by = vec!["ben".into()];
        // Ana's later clean comment review hides his request from the latest reviews.
        p.reviews = rev("ana", HEAD);
        let it = classify(p, ME);
        assert_eq!(it.turn, Turn::WaitReview);
        assert_eq!(it.reason_code, "changes-request-stale");
        assert_eq!(it.blocked_by, vec!["ana".to_string()]);
        assert_eq!(
            it.reason,
            "approved by ben, but ana must clear an older change request"
        );
    }

    #[test]
    fn my_approved_pr_is_mine_to_merge() {
        assert_eq!(
            turn(Pr {
                decision: "APPROVED".into(),
                ..pr(ME)
            }),
            Turn::Merge
        );
    }
}
