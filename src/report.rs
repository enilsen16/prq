//! Compares shadow verdicts with what people did with the same pull requests.

use crate::diff::{self, FileDiff};
use crate::github::{
    fetch_diff, graphql, parse_ref, plain_name, search_pages, DiffFetch, MAX_PAGES,
};
use crate::parallel::parallel_map;
use crate::shadow::{read_log, Logged};
use crate::time::format_utc;
use crate::watch::Rules;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// A follow-up fix or revert counts when it merges within this many days.
pub const FOLLOW_UP_DAYS: i64 = 14;

/// What happened to one judged pull request.
pub struct Outcome {
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub merged_at: Option<i64>,
    pub human_approved: bool,
    pub hours_to_approval: Option<f64>,
    /// None when the judged head is not among the last commits GitHub returns.
    pub commits_after_head: Option<usize>,
    /// The branch the pull request targets, for reading the change at an older head.
    pub base: String,
    /// Set when the judged head was read again: true when it held the same changed lines.
    pub same_change: Option<bool>,
    pub files: Vec<String>,
}

impl Outcome {
    /// True when the code is known to be what was judged. A rebase or a merge of
    /// the base branch moves the head and changes no line of the pull request.
    pub fn unchanged(&self) -> bool {
        self.commits_after_head == Some(0) || self.same_change == Some(true)
    }
}

/// True when two diffs change the same lines in the same files.
pub fn same_change(a: &[FileDiff], b: &[FileDiff]) -> bool {
    diff::since_review(a, b).is_empty()
}

/// A merged pull request that might fix or revert an earlier one.
pub struct Later {
    pub number: u64,
    pub url: String,
    pub title: String,
    pub merged_at: i64,
    pub files: Vec<String>,
}

fn time(v: &Value) -> Option<i64> {
    v.as_str().and_then(crate::time::epoch)
}

fn paths(v: &Value) -> Vec<String> {
    v["files"]["nodes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| f["path"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// When the wait for a review or approval began: at the ready-for-review event, or at creation.
/// A ready event after the stop belongs to a later round, so the clock then starts at creation.
pub fn clock_start(
    created: Option<i64>,
    ready_event: Option<i64>,
    stop: Option<i64>,
) -> Option<i64> {
    match (ready_event, stop) {
        (Some(r), Some(a)) if r <= a => Some(r),
        (Some(r), None) => Some(r),
        _ => created,
    }
}

/// Reads one pull request node. A person is a `User` other than the author, so
/// bot reviews and self-approvals never count as a human approval.
pub fn outcome(repo: &str, node: &Value, judged_head: &str) -> Outcome {
    let author = node["author"]["login"].as_str().unwrap_or_default();
    let approvals: Vec<i64> = node["reviews"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["author"]["__typename"] == "User" && r["author"]["login"].as_str() != Some(author)
        })
        .filter_map(|r| time(&r["submittedAt"]))
        .collect();
    let first = approvals.iter().min().copied();
    let created = time(&node["createdAt"]);
    let ready_event = node["timelineItems"]["nodes"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|e| time(&e["createdAt"]));
    let ready = clock_start(created, ready_event, first);
    let commits: Vec<&str> = node["commits"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["commit"]["oid"].as_str())
        .collect();
    Outcome {
        repo: repo.to_string(),
        number: node["number"].as_u64().unwrap_or(0),
        title: node["title"].as_str().unwrap_or_default().to_string(),
        url: node["url"].as_str().unwrap_or_default().to_string(),
        merged_at: time(&node["mergedAt"]),
        human_approved: first.is_some(),
        hours_to_approval: match (ready, first) {
            (Some(r), Some(a)) => Some(((a - r).max(0)) as f64 / 3600.0),
            _ => None,
        },
        commits_after_head: commits
            .iter()
            .position(|c| *c == judged_head)
            .map(|i| commits.len() - 1 - i),
        base: node["baseRefName"].as_str().unwrap_or_default().to_string(),
        same_change: None,
        files: paths(node),
    }
}

pub fn later(node: &Value) -> Option<Later> {
    Some(Later {
        number: node["number"].as_u64()?,
        url: node["url"].as_str()?.to_string(),
        title: node["title"].as_str()?.to_string(),
        merged_at: time(&node["mergedAt"])?,
        files: paths(node),
    })
}

/// A revert names the original in its title. A fix is a candidate when it starts
/// with "fix", names another ticket or none, and shares a hand-written file with the original. Sharing a file
/// says little on its own, so `summarize` also wants `reworks` to hold for a fix.
pub fn is_follow_up(p: &Outcome, l: &Later, rules: &Rules) -> bool {
    let Some(merged) = p.merged_at else {
        return false;
    };
    if l.number == p.number || l.merged_at <= merged {
        return false;
    }
    if l.merged_at - merged > FOLLOW_UP_DAYS * 86_400 {
        return false;
    }
    let title = l.title.to_lowercase();
    if title.starts_with("revert") {
        return (!p.title.is_empty() && l.title.contains(&p.title))
            || l.title.contains(&format!("#{}", p.number));
    }
    // A later change on the same ticket is the next step of planned work, not a repair.
    let ticket = crate::describe::ticket(&p.title);
    if ticket.is_some() && ticket == crate::describe::ticket(&l.title) {
        return false;
    }
    title.starts_with("fix")
        && l.files
            .iter()
            .any(|f| p.files.contains(f) && rules.kind(f) != "generated")
}

/// A line short enough to recur by chance in one file, such as a brace or a
/// bare error return, or a comment, proves nothing about which change it came from.
fn telling(line: &str) -> Option<&str> {
    let t = line.trim();
    let comment = ["//", "#", "/*", "*", "--"]
        .iter()
        .any(|c| t.starts_with(c));
    (t.len() >= 20 && !comment).then_some(t)
}

/// True when the later change removes or rewrites a line the original added in
/// the same code file. A fix that only adds lines elsewhere in a shared file was
/// not caused by the original, as far as the diffs can show. Tests and docs do
/// not count: fixture lines repeat, and a reworked test alone is not a defect.
const OUTCOME_FIELDS: &str = "number title url createdAt mergedAt baseRefName author{login} \
commits(last:100){nodes{commit{oid}}} \
reviews(first:100,states:[APPROVED]){nodes{submittedAt author{login __typename}}} \
timelineItems(itemTypes:[READY_FOR_REVIEW_EVENT],last:1){nodes{... on ReadyForReviewEvent{createdAt}}} \
files(first:100){nodes{path}}";

type Target<'a> = (&'a Logged, String, String, u64);

/// Asks for up to ten pull requests per GraphQL call, a few calls at a time. A
/// failed call is split in half and asked again, so one bad entry costs only itself.
pub fn fetch_outcomes(entries: &[Logged]) -> HashMap<String, Outcome> {
    let targets: Vec<Target> = entries
        .iter()
        .filter_map(|e| {
            let (o, r, n) = parse_ref(&e.url, "").ok()?;
            (plain_name(&o) && plain_name(&r)).then_some((e, o, r, n))
        })
        .collect();
    let batches: Vec<&[Target]> = targets.chunks(10).collect();
    parallel_map(&batches, 4, |b| outcomes_of(b))
        .into_iter()
        .flatten()
        .flatten()
        .collect()
}

fn outcomes_of(batch: &[Target]) -> Vec<(String, Outcome)> {
    let parts: String = batch
        .iter()
        .enumerate()
        .map(|(i, (_, o, r, n))| {
            format!("p{i}: repository(owner:\"{o}\",name:\"{r}\"){{pullRequest(number:{n}){{{OUTCOME_FIELDS}}}}} ")
        })
        .collect();
    match graphql::<Value>(&["-f", &format!("query=query{{{parts}}}")]) {
        Ok(data) => batch
            .iter()
            .enumerate()
            .filter_map(|(i, (e, o, r, _))| {
                let node = &data[format!("p{i}")]["pullRequest"];
                node.is_object()
                    .then(|| (e.url.clone(), outcome(&format!("{o}/{r}"), node, &e.head)))
            })
            .collect(),
        Err(_) if batch.len() > 1 => {
            let (a, b) = batch.split_at(batch.len() / 2);
            let mut out = outcomes_of(a);
            out.extend(outcomes_of(b));
            out
        }
        Err(_) => Vec::new(),
    }
}

/// Merged pull requests that could be follow-ups, per repo, over the judged
/// window plus the follow-up days. Returns true when a scan hit its page cap.
pub fn fetch_laters(
    outcomes: &HashMap<String, Outcome>,
) -> Result<(HashMap<String, Vec<Later>>, bool), String> {
    let mut windows: HashMap<String, (i64, i64)> = HashMap::new();
    for o in outcomes.values() {
        if let Some(m) = o.merged_at {
            let w = windows.entry(o.repo.clone()).or_insert((m, m));
            w.0 = w.0.min(m);
            w.1 = w.1.max(m);
        }
    }
    let mut laters = HashMap::new();
    let mut capped = false;
    for (repo, (from, to)) in windows {
        let day = |t: i64| format_utc(t)[..10].to_string();
        let q = format!(
            "repo:{repo} is:pr is:merged merged:{}..{}",
            day(from),
            day(to + FOLLOW_UP_DAYS * 86_400)
        );
        let fields = "number title url mergedAt files(first:100){nodes{path}}";
        let (nodes, hit_cap) = search_pages::<Value>(&q, fields, 50, MAX_PAGES, usize::MAX)?;
        capped |= hit_cap;
        laters.insert(repo, nodes.iter().filter_map(later).collect());
    }
    Ok((laters, capped))
}

#[cfg(test)]
fn reworks(original: &[FileDiff], later: &[FileDiff], rules: &Rules) -> bool {
    !reworked(original, later, rules).is_empty()
}

/// The lines the original added that the later change removed, as "path: line".
/// A line the original added more than once in a file is left out, because a
/// repeated line such as a field assignment matches by chance.
pub fn reworked(original: &[FileDiff], later: &[FileDiff], rules: &Rules) -> Vec<String> {
    let mut lines = Vec::new();
    for l in later.iter().filter(|l| rules.kind(&l.path) == "code") {
        let old = l.old_path.as_deref().unwrap_or(&l.path);
        for o in original
            .iter()
            .filter(|o| o.path == l.path || o.path == old)
        {
            let added: Vec<&str> = o.added.iter().filter_map(|a| telling(a)).collect();
            let once = |r: &str| added.iter().filter(|a| **a == r).count() == 1;
            for r in l.removed.iter().filter_map(|r| telling(r)) {
                let line = format!("{}: {r}", l.path);
                if once(r) && !lines.contains(&line) {
                    lines.push(line);
                }
            }
        }
    }
    lines
}

/// Parsed diffs by pull request URL. A URL that is missing could not be read.
pub type Diffs = HashMap<String, Vec<FileDiff>>;

fn fix_candidates<'a>(
    o: &'a Outcome,
    laters: &'a HashMap<String, Vec<Later>>,
    rules: &'a Rules,
) -> impl Iterator<Item = &'a Later> {
    laters
        .get(&o.repo)
        .into_iter()
        .flatten()
        .filter(move |l| is_follow_up(o, l, rules))
}

/// Every pull request whose diff `summarize` needs: each original with a fix
/// candidate, and those candidates. Reverts need no diff.
pub fn diffs_needed(
    outcomes: &HashMap<String, Outcome>,
    laters: &HashMap<String, Vec<Later>>,
    rules: &Rules,
) -> Vec<String> {
    let mut urls = std::collections::BTreeSet::new();
    for o in outcomes.values() {
        for l in fix_candidates(o, laters, rules).filter(|l| !is_revert(l)) {
            urls.insert(o.url.clone());
            urls.insert(l.url.clone());
        }
    }
    urls.into_iter().collect()
}

fn is_revert(l: &Later) -> bool {
    l.title.to_lowercase().starts_with("revert")
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictStats {
    pub count: usize,
    pub merged: usize,
    pub human_approved: usize,
    pub approved_no_further_commits: usize,
    /// Share of the merged ones a person approved with the code as it was judged.
    pub approved_no_further_commits_share: Option<f64>,
    pub with_follow_up: usize,
    /// Checked ones, merged or open, whose changed lines are not the judged ones any more.
    pub changed_after: usize,
    pub median_hours_to_approval: Option<f64>,
}

#[derive(Serialize)]
pub struct FollowUp {
    pub url: String,
    pub by: Vec<String>,
    /// A few of the lines the later changes reworked, for a person to grade. Empty for a revert.
    pub lines: Vec<String>,
}

const MAX_LINES: usize = 5;

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub log: String,
    pub entries: usize,
    pub checked: usize,
    pub unchecked: usize,
    pub follow_up_scan_capped: bool,
    /// Fix candidates counted as follow-ups because one of the two diffs could not be read.
    pub follow_ups_unread: usize,
    pub verdicts: BTreeMap<String, VerdictStats>,
    pub would_approve_follow_ups: Vec<FollowUp>,
}

/// The last line for each pull request wins, since a later head supersedes an earlier one.
/// Lines keep the order of each pull request's last line.
pub fn latest(log: &[Logged]) -> Vec<Logged> {
    let last: HashMap<&str, usize> = log
        .iter()
        .enumerate()
        .map(|(i, l)| (l.url.as_str(), i))
        .collect();
    log.iter()
        .enumerate()
        .filter(|(i, l)| last[l.url.as_str()] == *i)
        .map(|(_, l)| l.clone())
        .collect()
}

/// The line each pull request is scored on: its first would-approve line, since
/// that is the head an approval would have gone to, and otherwise its last line.
pub fn scored(log: &[Logged]) -> Vec<Logged> {
    let mut first: HashMap<&str, &Logged> = HashMap::new();
    for l in log.iter().filter(|l| l.verdict == "would-approve") {
        first.entry(l.url.as_str()).or_insert(l);
    }
    latest(log)
        .into_iter()
        .map(|l| {
            first
                .get(l.url.as_str())
                .map_or(l.clone(), |f| (*f).clone())
        })
        .collect()
}

pub fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    let m = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    Some((m * 10.0).round() / 10.0)
}

pub fn summarize(
    entries: &[Logged],
    outcomes: &HashMap<String, Outcome>,
    laters: &HashMap<String, Vec<Later>>,
    diffs: &Diffs,
    rules: &Rules,
) -> Report {
    let mut report = Report {
        entries: entries.len(),
        ..Report::default()
    };
    let mut hours: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for e in entries {
        report.verdicts.entry(e.verdict.clone()).or_default().count += 1;
        let Some(o) = outcomes.get(&e.url) else {
            report.unchecked += 1;
            continue;
        };
        report.checked += 1;
        if !o.unchanged() {
            report
                .verdicts
                .entry(e.verdict.clone())
                .or_default()
                .changed_after += 1;
        }
        if o.merged_at.is_none() {
            continue;
        }
        report.verdicts.entry(e.verdict.clone()).or_default().merged += 1;
        let stats = report.verdicts.entry(e.verdict.clone()).or_default();
        if o.human_approved {
            stats.human_approved += 1;
            if o.unchanged() {
                stats.approved_no_further_commits += 1;
            }
        }
        if let Some(h) = o.hours_to_approval {
            hours.entry(e.verdict.clone()).or_default().push(h);
        }
        let mut by: Vec<String> = Vec::new();
        let mut lines: Vec<String> = Vec::new();
        for l in fix_candidates(o, laters, rules) {
            let counts = is_revert(l)
                || match (diffs.get(&o.url), diffs.get(&l.url)) {
                    (Some(a), Some(b)) => {
                        let hit = reworked(a, b, rules);
                        lines.extend(
                            hit.iter()
                                .take(MAX_LINES.saturating_sub(lines.len()))
                                .cloned(),
                        );
                        !hit.is_empty()
                    }
                    // An unread diff cannot clear the original, so it counts and is reported.
                    _ => {
                        report.follow_ups_unread += 1;
                        true
                    }
                };
            if counts {
                by.push(l.url.clone());
            }
        }
        if !by.is_empty() {
            stats.with_follow_up += 1;
            if e.verdict == "would-approve" {
                report.would_approve_follow_ups.push(FollowUp {
                    url: o.url.clone(),
                    by,
                    lines,
                });
            }
        }
    }
    for (verdict, stats) in report.verdicts.iter_mut() {
        if stats.merged > 0 {
            let share = stats.approved_no_further_commits as f64 / stats.merged as f64;
            stats.approved_no_further_commits_share = Some((share * 1000.0).round() / 1000.0);
        }
        stats.median_hours_to_approval = median(hours.remove(verdict).unwrap_or_default());
    }
    report
}

/// Reads a shadow log and checks its latest lines against GitHub.
pub fn build(log: &str, rules: &Rules, limit: usize) -> Result<Report, String> {
    let text = std::fs::read_to_string(log).map_err(|e| format!("cannot read {log}: {e}"))?;
    let entries = scored(&read_log(&text));
    let mut outcomes = fetch_outcomes(&entries[..entries.len().min(limit)]);
    // A moved head is read again, so a rebase is not taken for a code change.
    let moved: Vec<&Logged> = entries
        .iter()
        .filter(|e| outcomes.get(&e.url).is_some_and(|o| !o.unchanged()))
        .collect();
    let same = crate::parallel::parallel_map(&moved, 8, |e| {
        let base = &outcomes.get(&e.url)?.base;
        let (then, now) = crate::github::change_then_and_now(&e.url, base, &e.head)?;
        Some((e.url.clone(), same_change(&then, &now)))
    });
    for (url, same) in same.into_iter().flatten().flatten() {
        if let Some(o) = outcomes.get_mut(&url) {
            o.same_change = Some(same);
        }
    }
    let (laters, capped) = fetch_laters(&outcomes)?;
    let urls = diffs_needed(&outcomes, &laters, rules);
    let diffs: Diffs = crate::parallel::parallel_map(&urls, 8, |url| {
        let (owner, name, number) = parse_ref(url, "").ok()?;
        match fetch_diff(&owner, &name, number) {
            DiffFetch::Text(text) => Some((url.clone(), diff::parse(&text))),
            DiffFetch::TooLarge(_) | DiffFetch::Failed(_) => None,
        }
    })
    .into_iter()
    .flatten()
    .flatten()
    .collect();
    let mut r = summarize(&entries, &outcomes, &laters, &diffs, rules);
    r.log = log.to_string();
    r.follow_up_scan_capped = capped;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rules() -> Rules {
        Rules::from_toml("").unwrap()
    }

    fn node() -> Value {
        json!({
            "number": 7, "title": "feat: add coupons", "url": "https://github.com/acme/shop/pull/7",
            "createdAt": "2026-03-01T08:00:00Z", "mergedAt": "2026-03-02T12:00:00Z",
            "author": {"login": "dev1"},
            "commits": {"nodes": [{"commit": {"oid": "a1"}}, {"commit": {"oid": "b2"}}]},
            "reviews": {"nodes": [
                {"author": {"login": "dev1", "__typename": "User"}, "submittedAt": "2026-03-01T09:00:00Z"},
                {"author": {"login": "helper", "__typename": "Bot"}, "submittedAt": "2026-03-01T09:30:00Z"},
                {"author": {"login": "dev2", "__typename": "User"}, "submittedAt": "2026-03-01T14:00:00Z"}
            ]},
            "timelineItems": {"nodes": [{"createdAt": "2026-03-01T10:00:00Z"}]},
            "files": {"nodes": [{"path": "shop/coupon.go"}, {"path": "go.sum"}]}
        })
    }

    #[test]
    fn reads_who_approved_and_how_long_it_took() {
        let o = outcome("acme/shop", &node(), "b2");
        assert!(o.human_approved);
        assert_eq!(o.hours_to_approval, Some(4.0));
        assert_eq!(o.commits_after_head, Some(0));
        assert_eq!(
            outcome("acme/shop", &node(), "a1").commits_after_head,
            Some(1)
        );
        assert_eq!(
            outcome("acme/shop", &node(), "gone").commits_after_head,
            None
        );
        let mut n = node();
        n["reviews"]["nodes"].as_array_mut().unwrap().pop();
        let o = outcome("acme/shop", &n, "b2");
        assert!(!o.human_approved);
        assert_eq!(o.hours_to_approval, None);
    }

    fn later(number: u64, title: &str, merged: &str, files: &[&str]) -> Later {
        Later {
            number,
            url: format!("https://github.com/acme/shop/pull/{number}"),
            title: title.into(),
            merged_at: crate::time::epoch(merged).unwrap(),
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    #[test]
    fn a_fix_on_the_same_ticket_is_planned_work_not_a_follow_up() {
        let mut o = outcome("acme/shop", &node(), "b2");
        o.title = "feat(PAY-7): add coupons".into();
        let r = rules();
        let files = &["shop/coupon.go"];
        let same = later(11, "fix(PAY-7): coupon cap", "2026-03-10T00:00:00Z", files);
        let other = later(
            12,
            "fix(PAY-9): coupon rounding",
            "2026-03-10T00:00:00Z",
            files,
        );
        assert!(!is_follow_up(&o, &same, &r));
        assert!(is_follow_up(&o, &other, &r));
    }

    #[test]
    fn finds_reverts_and_fixes_within_fourteen_days() {
        let o = outcome("acme/shop", &node(), "b2");
        let r = rules();
        let yes = [
            later(
                9,
                "Revert \"feat: add coupons\"",
                "2026-03-03T00:00:00Z",
                &[],
            ),
            later(10, "revert #7", "2026-03-03T00:00:00Z", &[]),
            later(
                11,
                "fix: coupon rounding",
                "2026-03-10T00:00:00Z",
                &["shop/coupon.go"],
            ),
        ];
        for l in &yes {
            assert!(is_follow_up(&o, l, &r), "{}", l.title);
        }
        let no = [
            later(
                12,
                "fix: coupon rounding",
                "2026-03-20T00:00:00Z",
                &["shop/coupon.go"],
            ),
            later(13, "fix: lockfile", "2026-03-03T00:00:00Z", &["go.sum"]),
            later(
                14,
                "feat: more coupons",
                "2026-03-03T00:00:00Z",
                &["shop/coupon.go"],
            ),
            later(
                15,
                "Revert \"other\"",
                "2026-03-03T00:00:00Z",
                &["shop/coupon.go"],
            ),
            later(
                16,
                "fix: coupon",
                "2026-03-01T00:00:00Z",
                &["shop/coupon.go"],
            ),
            later(7, "fix: self", "2026-03-03T00:00:00Z", &["shop/coupon.go"]),
        ];
        for l in &no {
            assert!(!is_follow_up(&o, l, &r), "{}", l.title);
        }
    }

    fn logged(url: &str, head: &str, verdict: &str) -> Logged {
        serde_json::from_value(json!({"url": url, "number": 7, "head": head, "verdict": verdict}))
            .unwrap()
    }

    #[test]
    fn the_last_line_per_pull_request_wins() {
        let log = vec![
            logged("u1", "a", "not-ready"),
            logged("u2", "a", "needs-human"),
            logged("u1", "b", "would-approve"),
        ];
        let l = latest(&log);
        assert_eq!(l.len(), 2);
        assert_eq!((l[1].url.as_str(), l[1].head.as_str()), ("u1", "b"));
    }

    #[test]
    fn summarizes_per_verdict_and_counts_what_could_not_be_checked() {
        let url = "https://github.com/acme/shop/pull/7".to_string();
        let entries = vec![
            logged(&url, "b2", "would-approve"),
            logged("https://github.com/acme/shop/pull/8", "c3", "needs-human"),
        ];
        let outcomes = HashMap::from([(url.clone(), outcome("acme/shop", &node(), "b2"))]);
        let laters = HashMap::from([(
            "acme/shop".to_string(),
            vec![later(10, "revert #7", "2026-03-03T00:00:00Z", &[])],
        )]);
        let r = summarize(&entries, &outcomes, &laters, &Diffs::new(), &rules());
        assert_eq!((r.entries, r.checked, r.unchecked), (2, 1, 1));
        let wa = &r.verdicts["would-approve"];
        assert_eq!(
            (
                wa.count,
                wa.merged,
                wa.human_approved,
                wa.approved_no_further_commits
            ),
            (1, 1, 1, 1)
        );
        assert_eq!(wa.approved_no_further_commits_share, Some(1.0));
        assert_eq!(wa.median_hours_to_approval, Some(4.0));
        assert_eq!(wa.with_follow_up, 1);
        assert_eq!(
            r.would_approve_follow_ups[0].by,
            vec!["https://github.com/acme/shop/pull/10"]
        );
        assert_eq!(r.verdicts["needs-human"].count, 1);
        let v = serde_json::to_value(&r).unwrap();
        for k in [
            "log",
            "entries",
            "checked",
            "unchecked",
            "followUpScanCapped",
            "followUpsUnread",
            "verdicts",
            "wouldApproveFollowUps",
        ] {
            assert!(v.get(k).is_some(), "{k}");
        }
        for k in [
            "count",
            "merged",
            "humanApproved",
            "approvedNoFurtherCommits",
            "approvedNoFurtherCommitsShare",
            "withFollowUp",
            "medianHoursToApproval",
        ] {
            assert!(v["verdicts"]["would-approve"].get(k).is_some(), "{k}");
        }
    }

    fn file(path: &str, added: &[&str], removed: &[&str]) -> FileDiff {
        FileDiff {
            path: path.into(),
            status: "modified",
            added: added.iter().map(|l| l.to_string()).collect(),
            removed: removed.iter().map(|l| l.to_string()).collect(),
            ..FileDiff::default()
        }
    }

    #[test]
    fn a_fix_reworks_the_original_only_when_it_removes_a_line_the_original_added() {
        let r = rules();
        let mut original = vec![file(
            "shop/coupon.go",
            &[
                "\ttotal := price - coupon.Amount",
                "\t}",
                "\t// round the total down",
            ],
            &[],
        )];
        let rewrites = vec![file(
            "shop/coupon.go",
            &["\ttotal := max(price-coupon.Amount, 0)"],
            &["  total := price - coupon.Amount"],
        )];
        assert!(reworks(&original, &rewrites, &r));
        original.push(file(
            "shop/coupon_test.go",
            &["\ttotal := price - coupon.Amount"],
            &[],
        ));
        let mut renamed = rewrites.clone();
        renamed[0].path = "shop/discount.go".into();
        renamed[0].old_path = Some("shop/coupon.go".into());
        assert!(reworks(&original, &renamed, &r));
        assert_eq!(
            reworked(&original, &rewrites, &r),
            vec!["shop/coupon.go: total := price - coupon.Amount"]
        );
        // A line the original added twice in the file matches by chance.
        let twice = vec![file(
            "shop/order.go",
            &["	orderId: payload.orderId,", "	orderId: payload.orderId,"],
            &[],
        )];
        let drops_one = file("shop/order.go", &[], &["	orderId: payload.orderId,"]);
        assert!(!reworks(&twice, std::slice::from_ref(&drops_one), &r));
        for unrelated in [
            // Same file, but the removed line is not one the original added.
            file("shop/coupon.go", &[], &["\tlimit := coupon.MaxUses - used"]),
            // Braces, short lines and comments recur by chance.
            file("shop/coupon.go", &[], &["\t}", "\t// round the total down"]),
            // The same line in another file.
            file("shop/cart.go", &[], &["\ttotal := price - coupon.Amount"]),
            // The same line in a test.
            file(
                "shop/coupon_test.go",
                &[],
                &["\ttotal := price - coupon.Amount"],
            ),
            // Only adds lines.
            file("shop/coupon.go", &["\tlog.Info(\"coupon applied\")"], &[]),
        ] {
            assert!(
                !reworks(&original, std::slice::from_ref(&unrelated), &r),
                "{unrelated:?}"
            );
        }
    }

    #[test]
    fn a_fix_in_a_shared_file_counts_only_when_it_reworks_the_original() {
        let url = "https://github.com/acme/shop/pull/7".to_string();
        let fix = "https://github.com/acme/shop/pull/11".to_string();
        let entries = vec![logged(&url, "b2", "would-approve")];
        let outcomes = HashMap::from([(url.clone(), outcome("acme/shop", &node(), "b2"))]);
        let laters = HashMap::from([(
            "acme/shop".to_string(),
            vec![later(
                11,
                "fix: coupon rounding",
                "2026-03-03T00:00:00Z",
                &["shop/coupon.go"],
            )],
        )]);
        assert_eq!(
            diffs_needed(&outcomes, &laters, &rules()),
            vec![fix.clone(), url.clone()]
        );
        let added = "\ttotal := price - coupon.Amount";
        let original = vec![file("shop/coupon.go", &[added], &[])];
        let run = |later: Option<Vec<FileDiff>>| {
            let mut diffs = Diffs::from([(url.clone(), original.clone())]);
            if let Some(d) = later {
                diffs.insert(fix.clone(), d);
            }
            let r = summarize(&entries, &outcomes, &laters, &diffs, &rules());
            (
                r.verdicts["would-approve"].with_follow_up,
                r.follow_ups_unread,
            )
        };
        assert_eq!(
            run(Some(vec![file("shop/coupon.go", &[], &[added])])),
            (1, 0)
        );
        assert_eq!(
            run(Some(vec![file(
                "shop/coupon.go",
                &["\tlog.Info(\"coupon applied\")"],
                &[]
            )])),
            (0, 0)
        );
        // A diff that could not be read cannot clear the original.
        assert_eq!(run(None), (1, 1));
    }

    #[test]
    fn median_handles_odd_even_and_empty() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
    }

    #[test]
    fn a_pull_request_is_scored_on_its_first_would_approve_head() {
        let log = vec![
            logged("u/1", "a", "not-ready"),
            logged("u/1", "b", "would-approve"),
            logged("u/1", "c", "needs-human"),
            logged("u/2", "d", "needs-human"),
            logged("u/2", "e", "not-ready"),
        ];
        let heads: Vec<(String, String)> = scored(&log)
            .into_iter()
            .map(|l| (l.head, l.verdict))
            .collect();
        assert_eq!(
            heads,
            vec![
                ("b".to_string(), "would-approve".to_string()),
                ("e".to_string(), "not-ready".to_string())
            ]
        );
    }

    #[test]
    fn a_rebase_is_the_same_change_and_a_new_line_is_not() {
        let then = vec![file("a.go", &["x := 1"], &["x := 0"])];
        let rebased = vec![
            file("a.go", &["x := 1"], &["x := 0"]),
            file("b.go", &[], &[]),
        ];
        let edited = vec![file("a.go", &["x := 2"], &["x := 0"])];
        assert!(same_change(&then, &rebased));
        assert!(!same_change(&then, &edited));
    }

    #[test]
    fn a_moved_head_with_the_same_change_counts_as_unchanged() {
        let mut o = outcome("acme/shop", &node(), "gone");
        assert!(!o.unchanged());
        o.same_change = Some(true);
        assert!(o.unchanged());
    }
}
