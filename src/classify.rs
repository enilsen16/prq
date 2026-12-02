use crate::notes::Notes;
use crate::time;
use serde::Serialize;

/// Where a pull request lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Forge {
    #[default]
    Github,
    Bitbucket,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub author: String,
    /// A stable account ID, for forges whose display names are not unique. Empty on GitHub.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_id: String,
    pub state: String,
    pub commit: String,
    /// When the review was submitted. Empty when the forge does not say.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub submitted_at: String,
    /// True for GitHub App reviewers. Agents that post from a person's account are not bots here.
    pub bot: bool,
}

/// Compares a person to the viewer by account ID when the forge gives one, else by name.
fn is_viewer(id: &str, name: &str, me: &str) -> bool {
    if id.is_empty() {
        name == me
    } else {
        id == me
    }
}

impl Review {
    fn by(&self, me: &str) -> bool {
        is_viewer(&self.author_id, &self.author, me)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Comment {
    pub author: String,
    pub at: String,
}

/// Who spoke last on an unresolved review thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub author: String,
    /// True for anything but a person's account: an app, or a deleted account.
    pub bot: bool,
    /// The comments before the last one, newest first.
    pub earlier: Vec<Reply>,
}

impl Reply {
    /// A bot that replies after a person does not take the last word from them,
    /// because the person's answer still waits for another person.
    pub fn settle(&mut self) {
        if !self.bot {
            return;
        }
        if let Some(person) = self.earlier.iter().find(|r| !r.bot) {
            self.author = person.author.clone();
            self.bot = false;
        }
    }
}

/// Where an unresolved review thread sits at the head.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spot {
    pub path: String,
    /// The head lines the thread is on, as `[first, last]`. None when GitHub cannot place it
    /// on a head line: its code changed after the comment, or the comment is on a removed line.
    pub lines: Option<[u32; 2]>,
    /// GitHub says the code under the thread changed after its first comment.
    pub outdated: bool,
    pub resolved: bool,
    /// When the first comment was written, and the commit it was written on.
    pub started_at: String,
    pub started_on: String,
}

/// How the threads a review round dealt with fared since the viewer's review.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadsSince {
    /// Threads with a line that is new since the review on them or near them.
    pub changed: usize,
    /// Threads GitHub took off the head because their code changed after the comment.
    pub outdated: usize,
    /// Threads on a removed line, so their change is not known.
    pub unplaced: usize,
    /// Open threads with nothing new near them, as `path:line`.
    pub unchanged: Vec<String>,
    /// Resolved threads with nothing new near them, as `path:line`: resolved without a change there.
    pub resolved_unchanged: Vec<String>,
}

/// A fix often lands a few lines from the line a comment is on, such as a guard above it.
const NEAR: u32 = 5;

/// GitHub does not say when a thread was resolved. A resolved thread started on the reviewed
/// commit or after the review belongs to this round, and an older one most likely to an earlier round.
fn this_round(s: &Spot, seen: &Seen) -> bool {
    !s.resolved || s.started_on == seen.commit || time::epoch(&s.started_at) > time::epoch(&seen.at)
}

/// Sorts this round's threads by whether a line new since the review is on them or near them.
/// None when no thread belongs to this round.
pub fn threads_since(
    spots: &[Spot],
    since: &[crate::diff::Since],
    seen: &Seen,
) -> Option<ThreadsSince> {
    let round: Vec<&Spot> = spots.iter().filter(|s| this_round(s, seen)).collect();
    if round.is_empty() {
        return None;
    }
    let mut out = ThreadsSince::default();
    for s in round {
        let near = s.lines.is_some_and(|[first, last]| {
            let (lo, hi) = (first.saturating_sub(NEAR), last + NEAR);
            since
                .iter()
                .filter(|f| f.path == s.path)
                .flat_map(|f| &f.new_lines)
                .any(|[a, b]| *a <= hi && *b >= lo)
        });
        match s.lines {
            _ if near => out.changed += 1,
            _ if s.outdated => out.outdated += 1,
            None => out.unplaced += 1,
            Some([_, last]) if s.resolved => {
                out.resolved_unchanged.push(format!("{}:{last}", s.path))
            }
            Some([_, last]) => out.unchanged.push(format!("{}:{last}", s.path)),
        }
    }
    Some(out)
}

/// One commit of the PR's own, which leaves out what the base already has.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnCommit {
    pub sha: String,
    /// A merge brings in work from the base or from a lower layer of a stack.
    pub merge: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pr {
    pub forge: Forge,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: String,
    /// The author's account ID on forges that have one. Empty on GitHub.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_id: String,
    pub head: String,
    /// The branch the PR is opened from, and the branch it merges into.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub base: String,
    /// People and teams whose review is asked for and not yet given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requested_users: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub requested_teams: Vec<String>,
    /// Recent top-level comments, newest last. Only read by the nudge rule, so not printed.
    #[serde(skip)]
    pub comments: Vec<Comment>,
    /// Label names, lower-cased. Only read by the queue rules, so not printed.
    #[serde(skip)]
    pub labels: Vec<String>,
    /// GitHub's ID for the PR, used to read more fields for it. Not printed.
    #[serde(skip)]
    pub node_id: String,
    /// The last comment of each unresolved thread. Read only for GitHub PRs with open threads.
    #[serde(skip)]
    pub thread_replies: Vec<Reply>,
    /// Every review thread and where it sits at the head. Read for open threads and for re-reviews.
    #[serde(skip)]
    pub thread_spots: Vec<Spot>,
    /// The last commits of the PR itself, oldest first. Read only when a reviewer's commit is not the head.
    #[serde(skip)]
    pub own_commits: Vec<OwnCommit>,
    /// A commit whose change against the base is the head's, so only a rebase or a merge of
    /// the base moved the head since then. Read only for PRs the viewer would re-review.
    #[serde(skip)]
    pub same_change_as: Option<String>,
    /// The files whose change against the base differs from the one the viewer reviewed.
    /// Read on GitHub re-reviews, and left out when a diff cannot be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_review: Option<Vec<crate::diff::Since>>,
    /// How this round's threads fared since the review. Set with `since_review` when the PR has threads.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_since_review: Option<ThreadsSince>,
    /// When the head commit was made. Empty when the forge does not say.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub head_committed_at: String,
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
    /// What other tools noted about this PR in local files, read in place.
    #[serde(flatten)]
    pub notes: Notes,
    /// GitHub's file count, kept out of the output because only the shadow checks use it.
    #[serde(skip)]
    pub changed_files: Option<u64>,
}

impl Pr {
    /// Treats reviewers whose login matches the pattern as bots, next to GitHub Apps.
    pub fn mark_bots(&mut self, pattern: &regex::Regex) {
        for r in self.reviews.iter_mut().chain(&mut self.changes_requested) {
            r.bot = r.bot || pattern.is_match(&r.author);
        }
        for r in &mut self.thread_replies {
            r.bot = r.bot || pattern.is_match(&r.author);
            for c in &mut r.earlier {
                c.bot = c.bot || pattern.is_match(&c.author);
            }
            r.settle();
        }
    }

    pub fn size(&self) -> u64 {
        self.additions + self.deletions
    }

    /// True when a review of `sha` saw the change as it is at the head.
    pub fn covers_head(&self, sha: &str) -> bool {
        sha == self.head || self.same_change_as.as_deref() == Some(sha)
    }

    pub fn authored_by(&self, me: &str) -> bool {
        is_viewer(&self.author_id, &self.author, me)
    }

    /// Link to the changes between a commit and the head.
    fn compare_from(&self, sha: &str) -> String {
        match self.forge {
            Forge::Github => format!("{}/files/{}..{}", self.url, sha, self.head),
            // Bitbucket compares `source..destination` and shows what the source adds.
            Forge::Bitbucket => {
                let base = self
                    .url
                    .split("/pull-requests/")
                    .next()
                    .unwrap_or(&self.url);
                format!("{base}/branches/compare/{}..{sha}", self.head)
            }
        }
    }
}

/// Reviews by people other than the viewer and bots: the ones that move a PR toward an approval.
pub fn human_reviews<'a>(p: &'a Pr, me: &'a str) -> impl Iterator<Item = &'a Review> {
    p.reviews.iter().filter(move |r| !r.by(me) && !r.bot)
}

/// True when the PR has work of its own after `sha`, which is a commit that is not a merge.
/// A review of the head has seen everything. A commit the list does not hold counts as changed.
pub fn new_work_since(p: &Pr, sha: &str) -> bool {
    if sha == p.head {
        return false;
    }
    match p.own_commits.iter().position(|c| c.sha == sha) {
        Some(at) => p.own_commits[at + 1..].iter().any(|c| !c.merge),
        None => true,
    }
}

/// The latest time the viewer replied on the PR, by review or by comment.
pub fn last_reply(p: &Pr, me: &str) -> Option<i64> {
    let reviews = p
        .reviews
        .iter()
        .filter(|r| r.by(me))
        .map(|r| r.submitted_at.as_str());
    let comments = p
        .comments
        .iter()
        .filter(|c| c.author == me)
        .map(|c| c.at.as_str());
    reviews.chain(comments).filter_map(time::epoch).max()
}

/// The head the viewer last reviewed, and when.
pub struct Seen {
    pub commit: String,
    pub at: String,
    /// True when it comes from the viewer's notes and nothing was posted for it.
    pub local: bool,
}

/// The viewer's last review of the PR: the later of their latest posted review
/// and their last local run. A clean local review posts nothing, so GitHub alone
/// would call the PR unreviewed. A draft review that was never posted does not count.
pub fn last_review(p: &Pr, me: &str) -> Option<Seen> {
    let posted = p
        .reviews
        .iter()
        .find(|r| r.by(me) && r.state != "PENDING")
        .map(|r| Seen {
            commit: r.commit.clone(),
            at: r.submitted_at.clone(),
            local: false,
        });
    let local = p.notes.last_reviewed_sha.as_ref().map(|sha| Seen {
        commit: sha.clone(),
        at: p.notes.last_reviewed_at.clone().unwrap_or_default(),
        local: true,
    });
    match (posted, local) {
        (Some(g), Some(l)) => {
            // Ties and unreadable times go to GitHub, which is the record other people can see.
            let (gt, lt) = (time::epoch(&g.at), time::epoch(&l.at));
            Some(if lt > gt { l } else { g })
        }
        (g, l) => g.or(l),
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
    /// The head's checks have finished, so nobody is still pushing or waiting on them.
    /// Set by `facts::apply`, because it needs the clock and the settings.
    pub settled: bool,
    /// The PR sits on another open PR of the same author: this is that PR's number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_below: Option<u64>,
    /// The lowest PR of the stack this one belongs to. Set only on PRs in a stack of two or more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_bottom: Option<u64>,
    /// Hours the viewer's PR has waited on reviewers since the ball last passed to them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_hours: Option<u64>,
    /// Reviewers who have something new to read: asked or past reviewers who have not seen the head.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nudge_to: Vec<String>,
    /// A reminder to the reviewers is due. Set on the viewer's own PRs that wait on review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nudge_due: Option<bool>,
    /// Reviewers whose latest review covers the head: no work of the PR's own came after it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fresh_reviewers: Vec<String>,
    /// Every reviewer has seen the head and none asks for changes, but GitHub has no approval.
    /// Set on the viewer's own PRs that are not drafts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits_on_approval: Option<bool>,
    /// Unresolved review threads whose last comment is by a person other than the viewer.
    /// Set on the viewer's own GitHub PRs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_waiting_on_me: Option<usize>,
    /// Unresolved review threads whose last comment is by a person other than the author.
    /// Set on other people's GitHub PRs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_waiting_on_author: Option<usize>,
    /// Unresolved review threads whose last comment is by the author, so a reviewer has the next move.
    /// Set on other people's GitHub PRs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads_answered_by_author: Option<usize>,
    /// The gated teams that requested this review or have a member among the reviewers.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gated_teams: Vec<String>,
    /// What the shadow log says about this head, when it has a line for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow: Option<crate::shadow::Note>,
    /// Where the PR stands in the viewer's review queue: new, updated, or why it is
    /// skipped (wip, claimed, seen, settling, capped). Set on other people's open PRs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<crate::facts::Queue>,
    /// Position among the PRs the viewer should review now, 1 first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<usize>,
    /// A first review of a PR bigger than the large-size setting.
    #[serde(skip_serializing_if = "is_false")]
    pub large: bool,
    /// The PR was named on the command line, which lifts the round cap.
    #[serde(skip_serializing_if = "is_false")]
    pub requested: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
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

/// True once the head's checks have reached a final state. Pending is not final.
pub fn ci_finished(ci: &str) -> bool {
    matches!(ci, "SUCCESS" | "FAILURE" | "ERROR")
}

/// True when the head's checks ended in failure.
pub fn ci_red(ci: &str) -> bool {
    matches!(ci, "FAILURE" | "ERROR")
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
        ci if ci_red(ci) => add("ci-red", "CI red", false),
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

/// True when open threads are all that holds the PR and the author wrote the last comment
/// of each one, so a reviewer has the next move.
fn threads_answered(p: &Pr) -> bool {
    blocker(p).is_some_and(|(code, _)| code == "open-threads")
        && !p.thread_replies.is_empty()
        && p.thread_replies
            .iter()
            .all(|r| r.author.eq_ignore_ascii_case(&p.author))
}

/// Every reason the PR cannot be approved yet, strict ones included.
pub fn not_ready(p: &Pr) -> Vec<&'static str> {
    blockers(p).into_iter().map(|b| b.code).collect()
}

/// The commit a GitHub re-review of the PR would start from, when the PR's base is known.
pub fn rereview_commit(p: &Pr, me: &str) -> Option<String> {
    if p.forge != Forge::Github || p.base.is_empty() {
        return None;
    }
    let it = classify(p.clone(), me);
    if it.turn == Turn::Rereview {
        it.last_reviewed_sha
    } else {
        None
    }
}

/// Decides whose turn a PR is from GitHub state alone, as seen by `me`.
pub fn classify(pr: Pr, me: &str) -> Item {
    let mut last_reviewed_sha = None;
    let (turn, reason_code, reason): Verdict = if pr.draft {
        (Turn::Draft, "draft", "draft".into())
    } else if pr.authored_by(me) {
        classify_mine(&pr, me)
    } else if pr.decision == "APPROVED" {
        (Turn::WaitAuthor, "approved", "approved, not merged".into())
    } else if let Some((code, text)) = blocker(&pr).filter(|_| !threads_answered(&pr)) {
        (Turn::WaitAuthor, code, text)
    } else if let Some(r) = last_review(&pr, me).filter(|_| threads_answered(&pr)) {
        last_reviewed_sha = Some(r.commit);
        (
            Turn::Rereview,
            "threads-answered",
            "the author answered every open thread".into(),
        )
    } else {
        match last_review(&pr, me) {
            None => (Turn::Review, "no-review", "no review from you".into()),
            Some(r) if !pr.covers_head(&r.commit) => {
                last_reviewed_sha = Some(r.commit);
                (
                    Turn::Rereview,
                    "head-moved",
                    "head moved since your review".into(),
                )
            }
            Some(_) if pr.ci != "SUCCESS" => {
                (Turn::WaitAuthor, "ci-pending", "CI not green yet".into())
            }
            Some(r) if r.commit != pr.head => (
                Turn::Approve,
                "rebased",
                "the head moved by a rebase or a merge of the base, the change is the one you reviewed"
                    .into(),
            ),
            // Other people cannot see a local review, so the reason says which one it was.
            Some(r) if r.local => (
                Turn::Approve,
                "reviewed-at-head",
                "your local review is at head, nothing was posted for it".into(),
            ),
            Some(_) => (
                Turn::Approve,
                "reviewed-at-head",
                "your review is at head".into(),
            ),
        }
    };
    // After a rebase the old commit is not in the PR, and after a merge of the base the range
    // holds the base's work, so a link between them would show the wrong diff.
    let compare = last_reviewed_sha
        .as_ref()
        .filter(|sha| !pr.covers_head(sha))
        .map(|sha| pr.compare_from(sha));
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
        settled: false,
        stack_below: None,
        stack_bottom: None,
        waiting_hours: None,
        nudge_to: Vec::new(),
        nudge_due: None,
        fresh_reviewers: Vec::new(),
        waits_on_approval: None,
        threads_waiting_on_me: None,
        threads_waiting_on_author: None,
        threads_answered_by_author: None,
        shadow: None,
        gated_teams: Vec::new(),
        queue: None,
        rank: None,
        large: false,
        requested: false,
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
    let mut peers = human_reviews(pr, me).peekable();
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

    fn commits(list: &[(&str, bool)]) -> Vec<OwnCommit> {
        list.iter()
            .map(|(sha, merge)| OwnCommit {
                sha: sha.to_string(),
                merge: *merge,
            })
            .collect()
    }

    /// Pins the nudge rule: a merge from the base is not work for a reviewer, a commit of the PR's own is.
    #[test]
    fn only_a_commit_that_is_not_a_merge_after_the_reviewed_one_is_new_work() {
        let mut p = pr("me");
        p.head = "d".into();
        p.own_commits = commits(&[("a", false), ("b", false), ("c", true), ("d", true)]);
        assert!(
            !new_work_since(&p, "b"),
            "two merges after it are not new work"
        );
        assert!(new_work_since(&p, "a"), "b is the PR's own");
        assert!(!new_work_since(&p, "d"), "the head has been seen");
    }

    #[test]
    fn a_commit_outside_the_list_counts_as_changed_unless_it_is_the_head() {
        let mut p = pr("me");
        p.own_commits = commits(&[("x", false)]);
        assert!(new_work_since(&p, "gone"));
        assert!(!new_work_since(&p, HEAD), "no list is needed for the head");
        p.own_commits.clear();
        assert!(
            new_work_since(&p, "gone"),
            "nothing known means changed, as before"
        );
    }

    #[test]
    fn a_bot_that_replies_after_a_person_leaves_the_last_word_with_the_person() {
        let say = |author: &str, bot: bool| Reply {
            author: author.into(),
            bot,
            ..Default::default()
        };
        let mut p = pr("me");
        p.thread_replies = vec![
            Reply {
                earlier: vec![
                    say("Review-Helper", false),
                    say("ana", false),
                    say("ben", false),
                ],
                ..say("lint", true)
            },
            Reply {
                earlier: vec![say("lint", true)],
                ..say("lint", true)
            },
        ];
        p.mark_bots(&regex::Regex::new("(?i)helper").unwrap());
        let last: Vec<(&str, bool)> = p
            .thread_replies
            .iter()
            .map(|r| (r.author.as_str(), r.bot))
            .collect();
        assert_eq!(last, vec![("ana", false), ("lint", true)]);
    }

    #[test]
    fn a_thread_reply_by_a_login_that_matches_the_bot_pattern_is_a_bot() {
        let mut p = pr("me");
        p.thread_replies = vec![
            Reply {
                author: "Review-Helper".into(),
                bot: false,
                ..Default::default()
            },
            Reply {
                author: "ana".into(),
                bot: false,
                ..Default::default()
            },
        ];
        p.mark_bots(&regex::Regex::new("(?i)helper").unwrap());
        assert_eq!(
            p.thread_replies.iter().map(|r| r.bot).collect::<Vec<_>>(),
            [true, false]
        );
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
            ..Review::default()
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

    fn noted(p: &mut Pr, sha: &str, at: &str) {
        p.notes.last_reviewed_sha = Some(sha.into());
        p.notes.last_reviewed_at = Some(at.into());
    }

    fn posted(commit: &str, at: &str, state: &str) -> Review {
        Review {
            submitted_at: at.into(),
            state: state.into(),
            ..rev("me", commit).remove(0)
        }
    }

    #[test]
    fn a_local_review_at_head_counts_when_nothing_was_posted() {
        let mut p = pr("peer");
        noted(&mut p, HEAD, "2026-11-20T10:00:00Z");
        let item = classify(p, ME);
        assert_eq!(item.turn, Turn::Approve);
        assert!(item.reason.contains("local"), "{}", item.reason);
        let mut p = pr("peer");
        p.reviews = vec![posted(HEAD, "2026-11-20T10:00:00Z", "COMMENTED")];
        assert_eq!(classify(p, ME).reason, "your review is at head");
    }

    #[test]
    fn the_later_of_a_posted_and_a_local_review_decides() {
        let mut p = pr("peer");
        p.reviews = vec![posted("old", "2026-11-20T10:00:00Z", "COMMENTED")];
        noted(&mut p, HEAD, "2026-11-21T10:00:00Z");
        assert_eq!(turn(p.clone()), Turn::Approve);
        noted(&mut p, "older", "2026-11-19T10:00:00Z");
        let item = classify(p, ME);
        assert_eq!(item.turn, Turn::Rereview);
        assert_eq!(item.last_reviewed_sha.as_deref(), Some("old"));
    }

    #[test]
    fn a_review_draft_that_was_never_posted_does_not_count() {
        let mut p = pr("peer");
        p.reviews = vec![posted(HEAD, "2026-11-20T10:00:00Z", "PENDING")];
        assert_eq!(turn(p), Turn::Review);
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

    fn rebased(same_change_as: &str) -> Pr {
        Pr {
            reviews: rev(ME, "old"),
            url: "https://github.com/o/r/pull/7".into(),
            same_change_as: Some(same_change_as.into()),
            ..pr("peer")
        }
    }

    #[test]
    fn a_head_moved_only_by_a_rebase_is_approvable_with_no_diff_to_read() {
        let it = classify(rebased("old"), ME);
        assert_eq!((it.turn, it.reason_code), (Turn::Approve, "rebased"));
        assert_eq!(it.compare, None);
        assert_eq!(it.last_reviewed_sha, None);
    }

    #[test]
    fn a_rebase_counts_only_for_the_commit_the_viewer_reviewed() {
        let it = classify(rebased("other"), ME);
        assert_eq!((it.turn, it.reason_code), (Turn::Rereview, "head-moved"));
        assert!(it.compare.is_some());
    }

    #[test]
    fn a_rebased_head_still_waits_for_ci() {
        let p = Pr {
            ci: "PENDING".into(),
            ..rebased("old")
        };
        assert_eq!(classify(p, ME).reason_code, "ci-pending");
    }

    #[test]
    fn answered_threads_on_a_rebased_head_have_no_diff_to_read() {
        let p = Pr {
            open_threads: 1,
            thread_replies: replies(&["peer"]),
            ..rebased("old")
        };
        let it = classify(p, ME);
        assert_eq!(it.reason_code, "threads-answered");
        assert_eq!(it.compare, None);
    }

    fn spot(path: &str, lines: Option<[u32; 2]>) -> Spot {
        Spot {
            path: path.into(),
            lines,
            started_on: "old".into(),
            ..Spot::default()
        }
    }

    fn since(path: &str, new_lines: &[[u32; 2]]) -> crate::diff::Since {
        crate::diff::Since {
            path: path.into(),
            lines: 1,
            new_lines: new_lines.to_vec(),
        }
    }

    fn seen() -> Seen {
        Seen {
            commit: "old".into(),
            at: "2026-11-20T10:00:00Z".into(),
            local: false,
        }
    }

    #[test]
    fn a_thread_with_a_new_line_on_or_near_it_changed_and_one_without_did_not() {
        let spots = [
            spot("a.go", Some([20, 22])),
            spot("a.go", Some([40, 40])),
            spot("b.go", Some([10, 10])),
        ];
        let t = threads_since(&spots, &[since("a.go", &[[26, 30]])], &seen()).unwrap();
        assert_eq!(t.changed, 1);
        assert_eq!(t.unchanged, vec!["a.go:40", "b.go:10"]);
    }

    #[test]
    fn a_new_line_counts_only_in_the_threads_own_file() {
        let t = threads_since(
            &[spot("b.go", Some([10, 10]))],
            &[since("a.go", &[[10, 10]])],
            &seen(),
        )
        .unwrap();
        assert_eq!((t.changed, t.unchanged.len()), (0, 1));
    }

    #[test]
    fn an_outdated_thread_and_one_on_a_removed_line_are_counted_apart() {
        let outdated = Spot {
            outdated: true,
            ..spot("a.go", None)
        };
        let t = threads_since(&[outdated, spot("a.go", None)], &[], &seen()).unwrap();
        assert_eq!((t.changed, t.outdated, t.unplaced), (0, 1, 1));
    }

    #[test]
    fn a_resolved_thread_with_nothing_new_near_it_is_named() {
        let resolved = |line| Spot {
            resolved: true,
            ..spot("a.go", Some([line, line]))
        };
        let t = threads_since(
            &[resolved(10), resolved(80)],
            &[since("a.go", &[[12, 12]])],
            &seen(),
        )
        .unwrap();
        assert_eq!(t.changed, 1);
        assert_eq!(t.resolved_unchanged, vec!["a.go:80"]);
        assert!(t.unchanged.is_empty());
    }

    #[test]
    fn a_resolved_thread_from_an_earlier_round_is_left_out() {
        let at = |on: &str, when: &str| Spot {
            resolved: true,
            started_on: on.into(),
            started_at: when.into(),
            ..spot("a.go", Some([5, 5]))
        };
        let spots = [
            at("older", "2026-11-01T10:00:00Z"),
            at("older", "2026-11-21T10:00:00Z"),
            at("old", "2026-11-19T10:00:00Z"),
        ];
        let t = threads_since(&spots, &[], &seen()).unwrap();
        assert_eq!(t.resolved_unchanged.len(), 2);
        assert_eq!(threads_since(&spots[..1], &[], &seen()), None);
        let open = Spot {
            resolved: false,
            ..spots[0].clone()
        };
        assert_eq!(
            threads_since(&[open], &[], &seen())
                .unwrap()
                .unchanged
                .len(),
            1
        );
    }

    #[test]
    fn only_a_github_re_review_with_a_known_base_has_its_diffs_read() {
        let moved = |forge| Pr {
            forge,
            base: "main".into(),
            reviews: rev(ME, "old"),
            ..pr("peer")
        };
        assert_eq!(
            rereview_commit(&moved(Forge::Github), ME).as_deref(),
            Some("old")
        );
        let at_head = Pr {
            reviews: rev(ME, HEAD),
            ..moved(Forge::Github)
        };
        assert_eq!(rereview_commit(&at_head, ME), None);
        let no_base = Pr {
            base: String::new(),
            ..moved(Forge::Github)
        };
        assert_eq!(rereview_commit(&no_base, ME), None);
        assert_eq!(rereview_commit(&moved(Forge::Bitbucket), ME), None);
    }

    #[test]
    fn a_review_covers_the_head_at_the_head_or_at_a_commit_with_the_same_change() {
        let p = rebased("old");
        assert!(p.covers_head(HEAD));
        assert!(p.covers_head("old"));
        assert!(!p.covers_head("other"));
        assert!(!pr("peer").covers_head("old"));
    }

    fn replies(authors: &[&str]) -> Vec<Reply> {
        authors
            .iter()
            .map(|a| Reply {
                author: a.to_string(),
                bot: false,
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn open_threads_the_author_answered_are_the_reviewers_turn() {
        let answered = |reviews| Pr {
            reviews,
            open_threads: 2,
            thread_replies: replies(&["peer", "Peer"]),
            ..pr("peer")
        };
        let it = classify(answered(rev(ME, HEAD)), ME);
        assert_eq!(
            (it.turn, it.reason_code),
            (Turn::Rereview, "threads-answered")
        );
        assert_eq!(turn(answered(Vec::new())), Turn::Review);
    }

    #[test]
    fn open_threads_stay_the_authors_turn_while_one_waits_or_another_blocker_stands() {
        let base = || Pr {
            reviews: rev(ME, HEAD),
            open_threads: 2,
            thread_replies: replies(&["peer", "ana"]),
            ..pr("peer")
        };
        assert_eq!(turn(base()), Turn::WaitAuthor);
        assert_eq!(
            turn(Pr {
                thread_replies: replies(&["peer", "peer"]),
                ci: "FAILURE".into(),
                ..base()
            }),
            Turn::WaitAuthor
        );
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

#[cfg(test)]
mod identity_tests {
    use super::*;

    fn reviewer(name: &str, id: &str, commit: &str) -> Review {
        Review {
            author: name.into(),
            author_id: id.into(),
            state: "COMMENTED".into(),
            commit: commit.into(),
            ..Review::default()
        }
    }

    /// Two people can share a display name, so the account ID decides who the viewer is.
    #[test]
    fn the_viewer_is_matched_by_account_id_when_there_is_one() {
        let pr = Pr {
            forge: Forge::Bitbucket,
            author: "Sam Lee".into(),
            author_id: "acct:author".into(),
            head: "new".into(),
            ci: "SUCCESS".into(),
            reviews: vec![
                reviewer("Pat Kim", "acct:other", "new"),
                reviewer("Pat Kim", "acct:me", "old"),
            ],
            ..Pr::default()
        };
        let item = classify(pr, "acct:me");
        assert_eq!(item.reason_code, "head-moved");
        assert_eq!(item.last_reviewed_sha.as_deref(), Some("old"));
    }

    #[test]
    fn a_pr_is_mine_by_account_id_not_by_name() {
        let mut pr = Pr {
            author: "Pat Kim".into(),
            author_id: "acct:me".into(),
            head: "h".into(),
            ci: "FAILURE".into(),
            ..Pr::default()
        };
        assert_eq!(classify(pr.clone(), "acct:me").turn, Turn::Fix);
        pr.author_id = "acct:someone-else".into();
        assert_eq!(classify(pr, "acct:me").turn, Turn::WaitAuthor);
    }

    #[test]
    fn github_still_matches_by_login() {
        let pr = Pr {
            author: "me".into(),
            ci: "FAILURE".into(),
            ..Pr::default()
        };
        assert_eq!(classify(pr, "me").turn, Turn::Fix);
    }

    #[test]
    fn the_item_names_its_forge_and_adds_no_id_field_on_github() {
        let v = serde_json::to_value(classify(Pr::default(), "me")).unwrap();
        assert_eq!(v["forge"], "github");
        assert!(v.get("authorId").is_none());
    }

    #[test]
    fn a_bitbucket_compare_link_shows_what_the_head_adds_to_the_reviewed_commit() {
        let pr = Pr {
            forge: Forge::Bitbucket,
            url: "https://bitbucket.org/ws/repo/pull-requests/7".into(),
            head: "newnewnew".into(),
            ..Pr::default()
        };
        assert_eq!(
            pr.compare_from("oldoldold"),
            "https://bitbucket.org/ws/repo/branches/compare/newnewnew..oldoldold"
        );
    }
}
