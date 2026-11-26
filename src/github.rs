//! Reads from GitHub through the `gh` command.

use crate::classify::{Pr, Review};
use crate::diff;
use crate::parallel::parallel_map;
use crate::report;
use crate::shadow::Logged;
use crate::time::format_utc;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::process::Command;

const FIELDS: &str =
    "number title url isDraft additions deletions changedFiles createdAt headRefOid reviewDecision mergeable mergeStateStatus \
author{login} repository{name} \
commits(last:1){nodes{commit{statusCheckRollup{state}}}} \
latestReviews(first:30){nodes{state author{login __typename} commit{oid}}} \
opinions: reviews(last:40, states:[APPROVED,CHANGES_REQUESTED,DISMISSED]){nodes{state author{login __typename} commit{oid}}} \
reviewThreads(first:100){nodes{isResolved}}";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Login {
    login: String,
    #[serde(rename = "__typename")]
    kind: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CommitNode {
    commit: CommitInfo,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CommitInfo {
    status_check_rollup: Option<State>,
    oid: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct State {
    state: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReviewNode {
    state: String,
    author: Option<Login>,
    commit: Option<CommitInfo>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Repo {
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Node {
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    additions: u64,
    deletions: u64,
    changed_files: Option<u64>,
    created_at: String,
    head_ref_oid: String,
    review_decision: Option<String>,
    mergeable: String,
    merge_state_status: String,
    opinions: Nodes<ReviewNode>,
    author: Option<Login>,
    repository: Repo,
    commits: Nodes<CommitNode>,
    latest_reviews: Nodes<ReviewNode>,
    review_threads: Nodes<Thread>,
}

impl Node {
    fn into_pr(self) -> Pr {
        // Reviews arrive oldest first, so the last opinion from each reviewer is the standing one.
        let mut standing: Vec<Review> = Vec::new();
        for r in self.opinions.nodes {
            let author = r.author.unwrap_or_default();
            standing.retain(|s| s.author != author.login);
            standing.push(Review {
                bot: author.kind == "Bot",
                author: author.login,
                state: r.state,
                commit: r.commit.unwrap_or_default().oid,
            });
        }
        let approved_by = standing
            .iter()
            .filter(|r| r.state == "APPROVED")
            .map(|r| r.author.clone())
            .collect();
        standing.retain(|r| r.state == "CHANGES_REQUESTED");
        Pr {
            merge_state: self.merge_state_status,
            approved_by,
            changes_requested: standing,
            repo: self.repository.name,
            number: self.number,
            title: self.title,
            url: self.url,
            author: self.author.unwrap_or_default().login,
            head: self.head_ref_oid,
            draft: self.is_draft,
            additions: self.additions,
            deletions: self.deletions,
            decision: self.review_decision.unwrap_or_default(),
            mergeable: self.mergeable,
            ci: self
                .commits
                .nodes
                .into_iter()
                .next()
                .and_then(|c| c.commit.status_check_rollup)
                .map(|s| s.state)
                .unwrap_or_default(),
            open_threads: self
                .review_threads
                .nodes
                .iter()
                .filter(|t| !t.is_resolved)
                .count(),
            reviews: self
                .latest_reviews
                .nodes
                .into_iter()
                .map(|r| {
                    let author = r.author.unwrap_or_default();
                    Review {
                        bot: author.kind == "Bot",
                        author: author.login,
                        state: r.state,
                        commit: r.commit.unwrap_or_default().oid,
                    }
                })
                .collect(),
            created: self.created_at,
            changed_files: self.changed_files,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned", rename_all = "camelCase")]
struct Page<T> {
    #[serde(default)]
    page_info: PageInfo,
    #[serde(default = "Vec::new")]
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct SearchData<T> {
    search: Page<T>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RepoData {
    pull_request: Option<Node>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RepoQuery {
    repository: Option<RepoData>,
}

#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Response<T> {
    data: Option<T>,
}

pub fn gh(args: &[&str]) -> Result<String, String> {
    let out = Command::new("gh")
        .args(args)
        .output()
        .map_err(|e| format!("cannot run gh: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "gh {}: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs one GraphQL call and returns its `data`, typed or as a `Value`.
fn graphql<T: DeserializeOwned>(args: &[&str]) -> Result<T, String> {
    let mut full = vec!["api", "graphql"];
    full.extend(args);
    let resp: Response<T> =
        serde_json::from_str(&gh(&full)?).map_err(|e| format!("bad GitHub response: {e}"))?;
    resp.data
        .ok_or_else(|| "GitHub response has no data".to_string())
}

/// The most pages a scan for follow-up pull requests reads.
const MAX_PAGES: usize = 10;

/// Pages through a pull request search, `first` nodes a page, until it ends,
/// `limit` nodes are in, or `max_pages` pages are read. True means the page cap
/// stopped it with more left.
fn search_pages<T: DeserializeOwned>(
    q: &str,
    fields: &str,
    first: u32,
    max_pages: usize,
    limit: usize,
) -> Result<(Vec<T>, bool), String> {
    let query = format!(
        "query=query($q:String!,$after:String){{search(query:$q,type:ISSUE,first:{first},after:$after){{\
         pageInfo{{hasNextPage endCursor}} nodes{{... on PullRequest{{{fields}}}}}}}}}"
    );
    let qarg = format!("q={q}");
    let mut nodes = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..max_pages {
        let mut args = vec!["-f", query.as_str(), "-f", qarg.as_str()];
        let cursor = after.as_ref().map(|c| format!("after={c}"));
        if let Some(c) = &cursor {
            args.extend(["-f", c.as_str()]);
        }
        let page = graphql::<SearchData<T>>(&args)?.search;
        nodes.extend(page.nodes);
        if nodes.len() >= limit {
            nodes.truncate(limit);
            return Ok((nodes, false));
        }
        match page.page_info.end_cursor {
            Some(c) if page.page_info.has_next_page => after = Some(c),
            _ => return Ok((nodes, false)),
        }
    }
    Ok((nodes, true))
}

/// At most `limit` pull requests, in the order the query sorts them.
pub fn search(q: &str, limit: usize) -> Result<Vec<Pr>, String> {
    let (nodes, _) = search_pages::<Node>(q, FIELDS, 30, usize::MAX, limit)?;
    Ok(nodes
        .into_iter()
        .filter(|n| !n.url.is_empty())
        .map(Node::into_pr)
        .collect())
}

/// Splits a PR reference into owner, repo and number.
pub fn parse_ref(r: &str, org: &str) -> Result<(String, String, u64), String> {
    let bad = || format!("cannot read PR reference {r}: use a URL, owner/repo#123 or repo#123");
    let num = |s: &str| s.parse::<u64>().map_err(|_| bad());
    if let Some(path) = r.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = path.split('/').collect();
        return match parts.as_slice() {
            [owner, repo, "pull", n, ..] => Ok((owner.to_string(), repo.to_string(), num(n)?)),
            _ => Err(bad()),
        };
    }
    let (name, n) = r.split_once('#').ok_or_else(bad)?;
    match name.split_once('/') {
        Some((owner, repo)) => Ok((owner.into(), repo.into(), num(n)?)),
        None if !org.is_empty() && !name.is_empty() => Ok((org.into(), name.into(), num(n)?)),
        None => Err(bad()),
    }
}

pub fn fetch_one(owner: &str, repo: &str, number: u64) -> Result<Pr, String> {
    let query = format!(
        "query=query($o:String!,$r:String!,$n:Int!){{repository(owner:$o,name:$r){{pullRequest(number:$n){{{FIELDS}}}}}}}"
    );
    let (o, r, n) = (
        format!("o={owner}"),
        format!("r={repo}"),
        format!("n={number}"),
    );
    graphql::<RepoQuery>(&["-f", &query, "-f", &o, "-f", &r, "-F", &n])?
        .repository
        .and_then(|d| d.pull_request)
        .map(Node::into_pr)
        .ok_or_else(|| format!("{owner}/{repo}#{number} not found"))
}

/// What fetching one pull request diff gave.
pub enum DiffFetch {
    Text(String),
    /// GitHub refused to send it. The message is kept for the log.
    TooLarge(String),
    Failed(String),
}

impl DiffFetch {
    /// Sorts a `gh pr diff` result. GitHub refuses diffs past its own size limit.
    fn from_gh(r: Result<String, String>) -> DiffFetch {
        match r {
            Ok(text) => DiffFetch::Text(text),
            Err(e) if e.contains("too_large") || e.contains("exceeded the maximum") => {
                DiffFetch::TooLarge(e)
            }
            Err(e) => DiffFetch::Failed(e),
        }
    }

    pub fn files(self) -> Result<Vec<diff::FileDiff>, String> {
        match self {
            DiffFetch::Text(text) => Ok(diff::parse(&text)),
            DiffFetch::TooLarge(e) | DiffFetch::Failed(e) => Err(e),
        }
    }
}

pub fn fetch_diff(owner: &str, repo: &str, number: u64) -> DiffFetch {
    let slug = format!("{owner}/{repo}");
    DiffFetch::from_gh(gh(&["pr", "diff", &number.to_string(), "--repo", &slug]))
}

/// The HTTP status `gh` names in an error, such as 422 in "Validation Failed (HTTP 422)".
fn http_status(err: &str) -> Option<u16> {
    let (_, rest) = err.split_once("HTTP ")?;
    rest.get(..3)?.parse().ok()
}

/// GitHub's search refuses some accounts under an org-wide scope and, in a query
/// that names several authors, drops them without an error. Asking about one
/// author at a time is the only way to see the refusal.
fn searchable_in_org(org: &str, login: &str) -> Result<bool, String> {
    let q = format!("q=org:{org} is:pr author:{login}");
    match gh(&[
        "api",
        "-X",
        "GET",
        "search/issues",
        "-f",
        &q,
        "-f",
        "per_page=1",
        "-q",
        ".total_count",
    ]) {
        Ok(_) => Ok(true),
        // The query is well formed, so a validation failure here means GitHub refused the author.
        Err(e) if e.contains("cannot be searched") || http_status(&e) == Some(422) => Ok(false),
        Err(e) => Err(e),
    }
}

/// One author's pull requests: org-wide when GitHub allows it, else repo by repo.
pub fn search_author(
    org: &str,
    repos: &[String],
    filters: &str,
    login: &str,
    limit: usize,
    warnings: &mut Vec<String>,
) -> Result<Vec<Pr>, String> {
    if login == "@me" || searchable_in_org(org, login)? {
        return search(&format!("org:{org} {filters} author:{login}"), limit);
    }
    if repos.is_empty() {
        warnings.push(format!(
            "GitHub search cannot list pull requests by {login} across {org}. Set PRQ_REPOS or --repos to the repositories to scan."
        ));
        return Ok(Vec::new());
    }
    let mut prs = Vec::new();
    for chunk in repos.chunks(6) {
        let scope: String = chunk.iter().map(|r| format!("repo:{r} ")).collect();
        prs.extend(search(&format!("{scope}{filters} author:{login}"), limit)?);
    }
    Ok(prs)
}

/// GitHub names go into the query text, so anything but a plain name is refused.
fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

const OUTCOME_FIELDS: &str = "number title url createdAt mergedAt author{login} \
commits(last:100){nodes{commit{oid}}} \
reviews(first:100,states:[APPROVED]){nodes{submittedAt author{login __typename}}} \
timelineItems(itemTypes:[READY_FOR_REVIEW_EVENT],last:1){nodes{... on ReadyForReviewEvent{createdAt}}} \
files(first:100){nodes{path}}";

type Target<'a> = (&'a Logged, String, String, u64);

/// Asks for up to ten pull requests per GraphQL call, a few calls at a time. A
/// failed call is split in half and asked again, so one bad entry costs only itself.
pub fn fetch_outcomes(entries: &[Logged]) -> HashMap<String, report::Outcome> {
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

fn outcomes_of(batch: &[Target]) -> Vec<(String, report::Outcome)> {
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
                node.is_object().then(|| {
                    (
                        e.url.clone(),
                        report::outcome(&format!("{o}/{r}"), node, &e.head),
                    )
                })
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
    outcomes: &HashMap<String, report::Outcome>,
) -> Result<(HashMap<String, Vec<report::Later>>, bool), String> {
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
            day(to + report::FOLLOW_UP_DAYS * 86_400)
        );
        let fields = "number title url mergedAt files(first:100){nodes{path}}";
        let (nodes, hit_cap) = search_pages::<Value>(&q, fields, 50, MAX_PAGES, usize::MAX)?;
        capped |= hit_cap;
        laters.insert(repo, nodes.iter().filter_map(report::later).collect());
    }
    Ok((laters, capped))
}

#[cfg(test)]
mod tests {
    use super::{http_status, parse_ref, DiffFetch};

    #[test]
    fn a_diff_fetch_sorts_the_gh_failure_once() {
        let refused = "gh pr diff: could not find pull request diff: HTTP 406: Sorry, the diff exceeded the maximum number of lines (20000)";
        assert!(matches!(DiffFetch::from_gh(Ok("d".into())), DiffFetch::Text(t) if t == "d"));
        assert!(
            matches!(DiffFetch::from_gh(Err(refused.into())), DiffFetch::TooLarge(e) if e == refused)
        );
        assert!(matches!(
            DiffFetch::from_gh(Err("x: too_large".into())),
            DiffFetch::TooLarge(_)
        ));
        assert!(matches!(
            DiffFetch::from_gh(Err("gh pr diff: HTTP 502".into())),
            DiffFetch::Failed(_)
        ));
        assert!(DiffFetch::from_gh(Err(refused.into())).files().is_err());
        assert_eq!(DiffFetch::from_gh(Ok(String::new())).files(), Ok(vec![]));
    }

    #[test]
    fn reads_the_http_status_from_a_gh_error() {
        assert_eq!(
            http_status("gh api: Validation Failed (HTTP 422)"),
            Some(422)
        );
        assert_eq!(http_status("HTTP 406: Sorry, the diff exceeded"), Some(406));
        assert_eq!(http_status("cannot run gh: not found"), None);
        assert_eq!(http_status("HTTP 4"), None);
    }

    #[test]
    fn parse_ref_reads_the_three_forms() {
        let want = Ok(("o".to_string(), "r".to_string(), 7));
        assert_eq!(parse_ref("https://github.com/o/r/pull/7", ""), want);
        assert_eq!(parse_ref("https://github.com/o/r/pull/7/files", ""), want);
        assert_eq!(parse_ref("o/r#7", ""), want);
        assert_eq!(parse_ref("r#7", "o"), want);
    }

    #[test]
    fn parse_ref_rejects_what_it_cannot_place() {
        assert!(parse_ref("r#7", "").is_err());
        assert!(parse_ref("o/r", "").is_err());
        assert!(parse_ref("https://github.com/o/r/issues/7", "").is_err());
    }
}
