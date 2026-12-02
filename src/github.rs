//! Reads from GitHub through the `gh` command.

use crate::classify::{Comment, Forge, OwnCommit, Pr, Reply, Review, Spot};
use crate::diff;
use crate::parallel::parallel_map;
use crate::report;
use crate::searchable;
use crate::shadow::Logged;
use crate::time::format_utc;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::process::Command;

/// GitHub takes about three times as long to work out `mergeStateStatus` as all
/// the other fields together, so only a single-PR lookup asks for it.
const MERGE_STATE_FIELD: &str = "mergeStateStatus";

const FIELDS: &str =
    "id number title url isDraft additions deletions changedFiles createdAt headRefOid reviewDecision mergeable \
baseRefName headRefName labels(first:20){nodes{name}} \
comments(last:30){nodes{createdAt author{login}}} \
reviewRequests(first:20){nodes{requestedReviewer{__typename ... on Team{slug} ... on User{login}}}} author{login} repository{name} \
headRef{target{... on Commit{committedDate statusCheckRollup{state}}}} \
recent: reviews(last:50){nodes{state submittedAt author{login __typename} commit{oid}}} \
viewerLatestReview{state submittedAt author{login __typename} commit{oid}} \
latestReviews(first:30){nodes{state submittedAt author{login __typename} commit{oid}}} \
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
struct CommitInfo {
    status_check_rollup: Option<State>,
    oid: String,
    committed_date: String,
}

/// The branch the pull request is opened from. Its target is the head commit, which
/// `commits(last:1)` can miss because it orders by commit date.
#[derive(Deserialize, Default)]
#[serde(default)]
struct HeadRef {
    target: CommitInfo,
}

impl HeadRef {
    fn ci(self) -> String {
        self.target
            .status_check_rollup
            .map(|s| s.state)
            .unwrap_or_default()
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct State {
    state: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ReviewNode {
    state: String,
    submitted_at: Option<String>,
    author: Option<Login>,
    commit: Option<CommitInfo>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CommentNode {
    created_at: String,
    author: Option<Login>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RequestNode {
    requested_reviewer: Option<Requested>,
}

/// A user or a team: the query fills `login` for users and `slug` for teams.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Requested {
    #[serde(rename = "__typename")]
    kind: String,
    login: String,
    slug: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Label {
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Repo {
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Node {
    id: String,
    number: u64,
    title: String,
    url: String,
    state: String,
    is_draft: bool,
    additions: u64,
    deletions: u64,
    changed_files: Option<u64>,
    created_at: String,
    head_ref_oid: String,
    base_ref_name: String,
    head_ref_name: String,
    labels: Nodes<Label>,
    comments: Nodes<CommentNode>,
    review_requests: Nodes<RequestNode>,
    review_decision: Option<String>,
    mergeable: String,
    merge_state_status: String,
    opinions: Nodes<ReviewNode>,
    author: Option<Login>,
    repository: Repo,
    head_ref: Option<HeadRef>,
    latest_reviews: Nodes<ReviewNode>,
    recent: Nodes<ReviewNode>,
    viewer_latest_review: Option<ReviewNode>,
    review_threads: Nodes<Thread>,
}

fn review_of(r: ReviewNode) -> Review {
    let author = r.author.unwrap_or_default();
    Review {
        bot: author.kind == "Bot",
        author: author.login,
        state: r.state,
        commit: r.commit.unwrap_or_default().oid,
        submitted_at: r.submitted_at.unwrap_or_default(),
        ..Review::default()
    }
}

/// The newest posted review of each author, in the order the authors first appear. `latestReviews`
/// leaves out some people, such as a reviewer whose earlier review asked for changes, so the
/// recent reviews and the viewer's latest are read next to it.
fn latest_per_author(all: impl Iterator<Item = Review>) -> Vec<Review> {
    let mut out: Vec<Review> = Vec::new();
    for r in all.filter(|r| r.state != "PENDING") {
        match out.iter_mut().find(|o| o.author == r.author) {
            Some(o) if r.submitted_at >= o.submitted_at => *o = r,
            Some(_) => {}
            None => out.push(r),
        }
    }
    out
}

fn requested(requests: &Nodes<RequestNode>, kind: &str) -> Vec<String> {
    requests
        .nodes
        .iter()
        .filter_map(|n| n.requested_reviewer.as_ref())
        .filter(|r| r.kind == kind)
        .map(|r| {
            if kind == "Team" {
                r.slug.clone()
            } else {
                r.login.clone()
            }
        })
        .collect()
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
                ..Review::default()
            });
        }
        let approved_by = standing
            .iter()
            .filter(|r| r.state == "APPROVED")
            .map(|r| r.author.clone())
            .collect();
        standing.retain(|r| r.state == "CHANGES_REQUESTED");
        let head = self.head_ref.unwrap_or_default().target;
        let reviews = latest_per_author(
            self.latest_reviews
                .nodes
                .into_iter()
                .chain(self.recent.nodes)
                .chain(self.viewer_latest_review)
                .map(review_of),
        );
        Pr {
            forge: Forge::Github,
            head_committed_at: head.committed_date,
            base: self.base_ref_name,
            branch: self.head_ref_name,
            comments: self
                .comments
                .nodes
                .into_iter()
                .map(|c| Comment {
                    author: c.author.unwrap_or_default().login,
                    at: c.created_at,
                })
                .collect(),
            requested_users: requested(&self.review_requests, "User"),
            requested_teams: requested(&self.review_requests, "Team"),
            labels: self
                .labels
                .nodes
                .into_iter()
                .map(|l| l.name.to_lowercase())
                .collect(),
            merge_state: self.merge_state_status,
            approved_by,
            changes_requested: standing,
            repo: self.repository.name,
            node_id: self.id,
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
            ci: head
                .status_check_rollup
                .map(|s| s.state)
                .unwrap_or_default(),
            open_threads: self
                .review_threads
                .nodes
                .iter()
                .filter(|t| !t.is_resolved)
                .count(),
            reviews,
            created: self.created_at,
            changed_files: self.changed_files,
            ..Pr::default()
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

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct FoundNode {
    id: String,
    url: String,
    head_ref_oid: String,
    head_ref: Option<HeadRef>,
}

/// What a search returns for one pull request. Only `id` is set unless the
/// search asks for `HEAD_FIELDS`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub id: String,
    pub url: String,
    pub head: String,
    pub ci: String,
}

/// Search fields for a caller that only needs to find pull requests.
pub const ID_FIELDS: &str = "id";
/// Search fields that also say where each head is and how its checks ended, so
/// a caller can leave out pull requests it has nothing new to learn about.
pub const HEAD_FIELDS: &str =
    "id url headRefOid headRef{target{... on Commit{committedDate statusCheckRollup{state}}}}";

#[derive(Deserialize)]
struct NodesData {
    nodes: Vec<Option<Node>>,
}

/// How many pull requests one detail query asks for, and how many run at once.
const DETAIL_BATCH: usize = 20;
const DETAIL_WORKERS: usize = 12;

/// At most `limit` pull requests, in the order the query sorts them.
///
/// GitHub spends about as long on each pull request's full fields whatever the
/// page size, and search pages can only be read one after another. So a search
/// asks for a few light fields, which is fast, and `fetch_prs` reads the fields in parallel.
pub fn search_found(q: &str, fields: &str, limit: usize) -> Result<Vec<Found>, String> {
    let (nodes, _) = search_pages::<FoundNode>(q, fields, 100, usize::MAX, limit)?;
    Ok(nodes
        .into_iter()
        .filter(|n| !n.id.is_empty())
        .map(|n| Found {
            id: n.id,
            url: n.url,
            head: n.head_ref_oid,
            ci: n.head_ref.unwrap_or_default().ci(),
        })
        .collect())
}

/// The IDs with repeats dropped, keeping the first place each one appears.
fn unique_ids(found: &[Found]) -> Vec<&str> {
    let mut seen = std::collections::HashSet::new();
    found
        .iter()
        .map(|f| f.id.as_str())
        .filter(|id| seen.insert(*id))
        .collect()
}

/// The IDs go into the query text, so anything but a plain node ID is refused.
fn nodes_query(ids: &[&str]) -> Result<String, String> {
    nodes_query_for(ids, FIELDS)
}

fn nodes_query_for(ids: &[&str], fields: &str) -> Result<String, String> {
    if let Some(bad) = ids.iter().find(|id| {
        id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-=".contains(c))
    }) {
        return Err(format!("GitHub returned an unexpected node ID {bad:?}"));
    }
    let list: Vec<String> = ids.iter().map(|id| format!("\"{id}\"")).collect();
    Ok(format!(
        "query=query{{nodes(ids:[{}]){{... on PullRequest{{{fields}}}}}}}",
        list.join(",")
    ))
}

/// Reads the full fields of each pull request, a batch at a time on a few
/// workers. The result keeps the order of `found`, and one failed batch fails the
/// call, so a caller never mistakes a partial answer for the whole list.
pub fn fetch_prs(found: &[Found]) -> Result<Vec<Pr>, String> {
    let ids = unique_ids(found);
    let batches: Vec<&[&str]> = ids.chunks(DETAIL_BATCH).collect();
    let fetched = parallel_map(&batches, DETAIL_WORKERS, |batch| {
        let query = nodes_query(batch)?;
        let data = graphql::<NodesData>(&["-f", &query])?;
        Ok::<Vec<Pr>, String>(
            data.nodes
                .into_iter()
                .flatten()
                .filter(|n| !n.url.is_empty())
                .map(Node::into_pr)
                .collect(),
        )
    });
    let mut prs = Vec::with_capacity(ids.len());
    for batch in fetched {
        prs.extend(batch??);
    }
    Ok(prs)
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

fn fetch_node(owner: &str, repo: &str, number: u64) -> Result<Node, String> {
    let query = format!(
        "query=query($o:String!,$r:String!,$n:Int!){{repository(owner:$o,name:$r){{pullRequest(number:$n){{state {FIELDS} {MERGE_STATE_FIELD}}}}}}}"
    );
    let (o, r, n) = (
        format!("o={owner}"),
        format!("r={repo}"),
        format!("n={number}"),
    );
    graphql::<RepoQuery>(&["-f", &query, "-f", &o, "-f", &r, "-F", &n])?
        .repository
        .and_then(|d| d.pull_request)
        .ok_or_else(|| format!("{owner}/{repo}#{number} not found"))
}

pub fn fetch_one(owner: &str, repo: &str, number: u64) -> Result<Pr, String> {
    fetch_node(owner, repo, number).map(Node::into_pr)
}

/// Why a PR that is not open cannot be listed, or Ok when it can.
fn require_open(owner: &str, repo: &str, number: u64, state: &str) -> Result<(), String> {
    match state {
        "OPEN" => Ok(()),
        other => Err(format!(
            "{owner}/{repo}#{number} is {}, not open",
            other.to_lowercase()
        )),
    }
}

/// An open PR that the caller named, whoever wrote it. A closed or merged one is an error.
pub fn fetch_named(owner: &str, repo: &str, number: u64) -> Result<Pr, String> {
    let node = fetch_node(owner, repo, number)?;
    require_open(owner, repo, number, &node.state)?;
    Ok(node.into_pr())
}

/// The description a PR author wrote, as markdown.
pub fn fetch_body(owner: &str, repo: &str, number: u64) -> Result<String, String> {
    let n = number.to_string();
    let slug = format!("{owner}/{repo}");
    gh(&[
        "pr", "view", &n, "-R", &slug, "--json", "body", "-q", ".body",
    ])
}

/// The newest pull request whose head is `branch`, whatever its state.
pub fn pr_on_branch(owner: &str, repo: &str, branch: &str) -> Result<Option<u64>, String> {
    let slug = format!("{owner}/{repo}");
    let out = gh(&[
        "pr",
        "list",
        "-R",
        &slug,
        "--head",
        branch,
        "--state",
        "all",
        "--limit",
        "1",
        "--json",
        "number",
        "-q",
        ".[0].number",
    ])?;
    Ok(out.trim().parse().ok())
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

/// The change a commit made against its base branch, for a head a pull request has left.
pub fn fetch_diff_at(owner: &str, repo: &str, base: &str, sha: &str) -> DiffFetch {
    let path = format!("repos/{owner}/{repo}/compare/{base}...{sha}");
    DiffFetch::from_gh(gh(&[
        "api",
        &path,
        "-H",
        "Accept: application/vnd.github.diff",
    ]))
}

/// A PR's change as a commit saw it and as the head has it, both against `base`. The two
/// reads run at once. None when either one cannot be read.
pub fn change_then_and_now(
    url: &str,
    base: &str,
    sha: &str,
) -> Option<(Vec<crate::diff::FileDiff>, Vec<crate::diff::FileDiff>)> {
    let (owner, name, number) = parse_ref(url, "").ok()?;
    let (then, now) = std::thread::scope(|s| {
        let then = s.spawn(|| fetch_diff_at(&owner, &name, base, sha).files());
        let now = fetch_diff(&owner, &name, number).files();
        (then.join(), now)
    });
    Some((then.ok()?.ok()?, now.ok()?))
}

/// Reads what changed since the review on each re-review. A head that only a rebase or a merge
/// of the base moved names the reviewed commit in `same_change_as`, and any other head lists its
/// files in `since_review`. A diff that cannot be read leaves the PR a re-review with neither.
pub fn fetch_since_review(prs: &mut [Pr], me: &str) {
    let found = parallel_map(prs, 4, |p| {
        let sha = crate::classify::rereview_commit(p, me)?;
        let (then, now) = change_then_and_now(&p.url, &p.base, &sha)?;
        Some((sha, crate::diff::since_review(&then, &now)))
    });
    for (p, found) in prs.iter_mut().zip(found) {
        match found.ok().flatten() {
            Some((sha, since)) if since.is_empty() => p.same_change_as = Some(sha),
            Some((_, since)) => {
                p.threads_since_review = crate::classify::last_review(p, me).and_then(|seen| {
                    crate::classify::threads_since(&p.thread_spots, &since, &seen)
                });
                p.since_review = Some(since);
            }
            None => {}
        }
    }
}

/// The HTTP status `gh` names in an error, such as 422 in "Validation Failed (HTTP 422)".
fn http_status(err: &str) -> Option<u16> {
    let (_, rest) = err.split_once("HTTP ")?;
    rest.get(..3)?.parse().ok()
}

/// GitHub's search refuses some accounts under an org-wide scope and, in a query
/// that names several authors, drops them without an error. Asking about one
/// author at a time is the only way to see the refusal.
/// What the weekly numbers need from a merged pull request. Counts stand in for
/// lists where a list would cost a page per pull request.
const STATS_FIELDS: &str = "title createdAt author{login} repository{nameWithOwner} \
commits{totalCount} reviewThreads{totalCount} \
timelineItems(itemTypes:[READY_FOR_REVIEW_EVENT],last:1){nodes{... on ReadyForReviewEvent{createdAt}}} \
reviews(first:100){totalCount nodes{state submittedAt author{login __typename}}}";

/// The raw nodes for some IDs with the given fields, a batch at a time. One failed
/// batch fails the call, so a short answer is never taken for the whole list.
fn fetch_values(ids: &[&str], fields: &str) -> Result<Vec<Value>, String> {
    let batches: Vec<&[&str]> = ids.chunks(DETAIL_BATCH).collect();
    let fetched = parallel_map(&batches, DETAIL_WORKERS, |batch| {
        let query = nodes_query_for(batch, fields)?;
        let data = graphql::<Value>(&["-f", &query])?;
        Ok::<Vec<Value>, String>(
            data["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|n| n.is_object())
                .cloned()
                .collect(),
        )
    });
    let mut nodes = Vec::with_capacity(ids.len());
    for batch in fetched {
        nodes.extend(batch??);
    }
    Ok(nodes)
}

/// The raw nodes the weekly numbers are read from.
pub fn fetch_stats(found: &[Found]) -> Result<Vec<Value>, String> {
    fetch_values(&unique_ids(found), STATS_FIELDS)
}

/// Who wrote the last comment of each thread, and where the thread sits at the head.
const THREAD_FIELDS: &str =
    "id reviewThreads(first:100){nodes{isResolved path line startLine diffSide isOutdated \
first:comments(first:1){nodes{createdAt originalCommit{oid}}} \
comments(last:5){nodes{author{login __typename}}}}}";

/// The PR's own commits, which leave out what the base has, newest last. A merge has two parents.
const OWN_COMMIT_FIELDS: &str = "id commits(last:50){nodes{commit{oid parents{totalCount}}}}";

/// The author of the last comment on each unresolved thread of one PR node.
fn replies_of(node: &Value) -> Vec<Reply> {
    node["reviewThreads"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["isResolved"] != true)
        .map(|t| {
            let mut newest_first = t["comments"]["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .map(|c| Reply {
                    author: c["author"]["login"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    // Anything but a person's account is no one to wait for. A deleted account has no type.
                    bot: c["author"]["__typename"] != "User",
                    earlier: Vec::new(),
                });
            let mut last = newest_first.next().unwrap_or(Reply {
                bot: true,
                ..Reply::default()
            });
            last.earlier = newest_first.collect();
            last.settle();
            last
        })
        .collect()
}

/// Every review thread of one PR node, and where it sits at the head.
fn spots_of(node: &Value) -> Vec<Spot> {
    node["reviewThreads"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let line = |k: &str| t[k].as_u64().and_then(|n| u32::try_from(n).ok());
            // A comment on a removed line has a line number of the base, not of the head.
            let lines = line("line")
                .filter(|_| t["diffSide"] != "LEFT")
                .map(|last| [line("startLine").unwrap_or(last).min(last), last]);
            let first = &t["first"]["nodes"][0];
            let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
            Spot {
                path: text(&t["path"]),
                lines,
                outdated: t["isOutdated"] == true,
                resolved: t["isResolved"] == true,
                started_at: text(&first["createdAt"]),
                started_on: text(&first["originalCommit"]["oid"]),
            }
        })
        .collect()
}

/// The commits of one PR node, oldest first.
fn own_commits_of(node: &Value) -> Vec<OwnCommit> {
    node["commits"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| OwnCommit {
            sha: c["commit"]["oid"].as_str().unwrap_or_default().to_string(),
            merge: c["commit"]["parents"]["totalCount"].as_u64().unwrap_or(0) > 1,
        })
        .collect()
}

/// Whether a reviewer's commit may differ from the head, so the PR's own commits are needed
/// to tell if anything new came after it. When every review and the last nudge are at the head, nothing is.
pub fn needs_own_commits(pr: &Pr, me: &str) -> bool {
    pr.notes
        .last_nudge_sha
        .as_ref()
        .is_some_and(|s| *s != pr.head)
        || crate::classify::human_reviews(pr, me).any(|r| r.commit != pr.head)
}

/// Another person's PR the viewer reviewed at an older commit, whose threads say how the review was answered.
fn may_rereview(p: &Pr, me: &str) -> bool {
    !p.draft
        && !p.authored_by(me)
        && crate::classify::last_review(p, me).is_some_and(|r| r.commit != p.head)
}

/// Reads the fields that are too costly to ask for on every PR: the last commenter of each
/// unresolved thread, and for the viewer's own PRs the PR's own commits where a reviewer
/// is not at the head. Only the PRs that need them are asked, in one query each.
pub fn fetch_extras(prs: &mut [Pr], me: &str) -> Result<(), String> {
    let own = |p: &Pr| p.forge == Forge::Github && p.authored_by(me) && !p.node_id.is_empty();
    let ids = |want: &dyn Fn(&Pr) -> bool| -> Vec<String> {
        prs.iter()
            .filter(|p| own(p) && want(p))
            .map(|p| p.node_id.clone())
            .collect()
    };
    let with_threads: Vec<String> = prs
        .iter()
        .filter(|p| p.forge == Forge::Github && !p.node_id.is_empty())
        .filter(|p| p.open_threads > 0 || may_rereview(p, me))
        .map(|p| p.node_id.clone())
        .collect();
    let with_commits = ids(&|p| !p.draft && needs_own_commits(p, me));
    let (threads, commits) = std::thread::scope(|scope| {
        let t = scope.spawn(|| fetch_values(&refs(&with_threads), THREAD_FIELDS));
        let commits = fetch_values(&refs(&with_commits), OWN_COMMIT_FIELDS);
        let t = t
            .join()
            .unwrap_or_else(|_| Err("the thread read panicked".to_string()));
        (t, commits)
    });
    let (threads, commits) = (threads?, commits?);
    for p in prs.iter_mut() {
        if let Some(n) = threads.iter().find(|n| n["id"] == p.node_id.as_str()) {
            p.thread_replies = replies_of(n);
            p.thread_spots = spots_of(n);
        }
        if let Some(n) = commits.iter().find(|n| n["id"] == p.node_id.as_str()) {
            p.own_commits = own_commits_of(n);
        }
    }
    Ok(())
}

fn refs(ids: &[String]) -> Vec<&str> {
    ids.iter().map(String::as_str).collect()
}

/// The logins in a team of the org. A failed read is an error: a team taken for empty would drop its gating.
pub fn team_members(org: &str, slug: &str) -> Result<Vec<String>, String> {
    if !plain_name(org) || !plain_name(slug) {
        return Err(format!("{org}/{slug} is not a team name"));
    }
    let out = gh(&[
        "api",
        &format!("orgs/{org}/teams/{slug}/members"),
        "--paginate",
        "--jq",
        ".[].login",
    ])
    .map_err(|e| format!("could not list the members of team {slug}: {e}"))?;
    Ok(out
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect())
}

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

/// The IDs of one author's pull requests: org-wide when GitHub allows it, else repo by repo.
fn search_author(
    org: &str,
    repos: &[String],
    filters: &str,
    fields: &str,
    login: &str,
    limit: usize,
    warnings: &mut Vec<String>,
) -> Result<Vec<Found>, String> {
    let org_wide = || {
        search_found(
            &format!("org:{org} {filters} author:{login}"),
            fields,
            limit,
        )
    };
    if login == "@me" {
        return org_wide();
    }
    let by_repo = |warnings: &mut Vec<String>| -> Result<Vec<Found>, String> {
        if repos.is_empty() {
            warnings.push(format!(
                "GitHub search cannot list pull requests by {login} across {org}. Set PRQ_REPOS or --repos to the repositories to scan."
            ));
            return Ok(Vec::new());
        }
        let chunks: Vec<&[String]> = repos.chunks(6).collect();
        let found = parallel_map(&chunks, chunks.len(), |chunk| {
            let scope: String = chunk.iter().map(|r| format!("repo:{r} ")).collect();
            search_found(&format!("{scope}{filters} author:{login}"), fields, limit)
        });
        let mut all = Vec::new();
        for chunk in found {
            all.extend(chunk??);
        }
        Ok(all)
    };
    // The answer rarely changes, so it is kept for a day and the check is not sent again.
    match searchable::recall(org, login) {
        Some(true) => return org_wide(),
        Some(false) => return by_repo(warnings),
        None => {}
    }
    // The org-wide search runs while GitHub is asked if it can see this author, so the check costs no extra time.
    let (searchable, found) = std::thread::scope(|scope| {
        let check = scope.spawn(|| searchable_in_org(org, login));
        let found = org_wide();
        (
            check
                .join()
                .unwrap_or_else(|_| Err("the author check panicked".to_string())),
            found,
        )
    });
    let searchable = searchable?;
    searchable::remember(org, login, searchable);
    if searchable {
        return found;
    }
    by_repo(warnings)
}

/// The pull requests for several (author, filters) searches, run at once
/// because they do not depend on each other. Returns them in the order of
/// `searches`, and any warnings.
pub fn search_authors(
    org: &str,
    repos: &[String],
    searches: &[(&str, String)],
    fields: &str,
    limit: usize,
) -> Result<(Vec<Found>, Vec<String>), String> {
    let found = parallel_map(searches, searches.len(), |(login, filters)| {
        let mut warnings = Vec::new();
        search_author(org, repos, filters, fields, login, limit, &mut warnings)
            .map(|ids| (ids, warnings))
    });
    let (mut ids, mut warnings) = (Vec::new(), Vec::new());
    for one in found {
        let (i, w) = one??;
        ids.extend(i);
        warnings.extend(w);
    }
    Ok((ids, warnings))
}

/// GitHub names go into the query text, so anything but a plain name is refused.
fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

const OUTCOME_FIELDS: &str = "number title url createdAt mergedAt baseRefName author{login} \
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
mod fetch_tests {
    use super::*;

    #[test]
    fn the_detail_query_asks_for_the_id_and_the_pr_keeps_it_for_the_extra_reads() {
        assert!(FIELDS.starts_with("id "));
        let node: Node =
            serde_json::from_str(r#"{"id":"PR_7","number":7,"isDraft":false}"#).unwrap();
        assert_eq!(node.into_pr().node_id, "PR_7");
    }

    #[test]
    fn a_search_node_gives_the_head_and_how_its_checks_ended() {
        let node: FoundNode = serde_json::from_str(
            r#"{"id":"PR_1","url":"https://example.test/o/r/pull/1","headRefOid":"abc",
                "headRef":{"target":{"statusCheckRollup":{"state":"SUCCESS"}}}}"#,
        )
        .unwrap();
        assert_eq!(node.head_ref_oid, "abc");
        assert_eq!(node.head_ref.unwrap().ci(), "SUCCESS");
        // A search that asks only for the ID still parses.
        let bare: FoundNode = serde_json::from_str(r#"{"id":"PR_2"}"#).unwrap();
        assert!(bare.head_ref_oid.is_empty() && bare.head_ref.is_none());
    }

    #[test]
    fn ci_and_commit_time_come_from_the_head_ref() {
        let node: Node = serde_json::from_str(
            r#"{"number":4,"headRefOid":"h1",
                "headRef":{"target":{"committedDate":"2026-11-25T10:00:00Z",
                                     "statusCheckRollup":{"state":"PENDING"}}}}"#,
        )
        .unwrap();
        let pr = node.into_pr();
        assert_eq!(pr.ci, "PENDING");
        assert_eq!(pr.head_committed_at, "2026-11-25T10:00:00Z");
        // A branch that is gone leaves no head to read, which is not green.
        let gone = serde_json::from_str::<Node>(r#"{"number":5,"headRef":null}"#)
            .unwrap()
            .into_pr();
        assert!(gone.ci.is_empty() && gone.head_committed_at.is_empty());
    }

    #[test]
    fn the_viewers_own_review_is_kept_when_latest_reviews_leaves_it_out() {
        let node: Node = serde_json::from_str(
            r#"{"number":4,"latestReviews":{"nodes":[
                  {"state":"APPROVED","author":{"login":"ana","__typename":"User"},"commit":{"oid":"h"}}]},
                "viewerLatestReview":{"state":"COMMENTED","submittedAt":"2026-11-20T20:44:03Z",
                  "author":{"login":"me","__typename":"User"},"commit":{"oid":"old"}}}"#,
        )
        .unwrap();
        let reviews = node.into_pr().reviews;
        let who: Vec<_> = reviews.iter().map(|r| r.author.as_str()).collect();
        assert_eq!(who, ["ana", "me"]);
        assert_eq!(reviews[1].commit, "old");
        assert_eq!(reviews[1].submitted_at, "2026-11-20T20:44:03Z");
    }

    #[test]
    fn the_viewers_latest_replaces_their_older_entry_and_a_draft_is_ignored() {
        let both = |state: &str, oid: &str| {
            serde_json::from_str::<Node>(&format!(
                r#"{{"latestReviews":{{"nodes":[{{"state":"COMMENTED","author":{{"login":"me"}},"commit":{{"oid":"older"}}}}]}},
                    "viewerLatestReview":{{"state":"{state}","author":{{"login":"me"}},"commit":{{"oid":"{oid}"}}}}}}"#
            ))
            .unwrap()
            .into_pr()
            .reviews
        };
        let replaced = both("APPROVED", "newer");
        assert_eq!((replaced.len(), replaced[0].commit.as_str()), (1, "newer"));
        let draft = both("PENDING", "draft");
        assert_eq!((draft.len(), draft[0].commit.as_str()), (1, "older"));
    }

    #[test]
    fn a_reviewer_latest_reviews_leaves_out_is_found_in_the_recent_reviews() {
        let node: Node = serde_json::from_str(
            r#"{"number":4,"latestReviews":{"nodes":[
                  {"state":"COMMENTED","submittedAt":"2026-11-24T10:00:00Z","author":{"login":"ana"},"commit":{"oid":"h"}}]},
                "recent":{"nodes":[
                  {"state":"CHANGES_REQUESTED","submittedAt":"2026-11-24T01:00:00Z","author":{"login":"ben"},"commit":{"oid":"old"}},
                  {"state":"COMMENTED","submittedAt":"2026-11-24T22:00:00Z","author":{"login":"ben"},"commit":{"oid":"h"}},
                  {"state":"PENDING","submittedAt":null,"author":{"login":"ben"},"commit":{"oid":"draft"}}]}}"#,
        )
        .unwrap();
        let reviews = node.into_pr().reviews;
        let got: Vec<_> = reviews
            .iter()
            .map(|r| (r.author.as_str(), r.commit.as_str()))
            .collect();
        assert_eq!(got, [("ana", "h"), ("ben", "h")]);
    }

    #[test]
    fn repeated_ids_are_fetched_once_in_first_seen_order() {
        let ids: Vec<Found> = ["b", "a", "b", "c", "a"]
            .iter()
            .map(|s| Found {
                id: s.to_string(),
                ..Found::default()
            })
            .collect();
        assert_eq!(unique_ids(&ids), vec!["b", "a", "c"]);
    }

    #[test]
    fn a_detail_query_names_each_id_and_the_full_fields() {
        let q = nodes_query(&["PR_kwDOAbc123", "PR_kwDO-_x="]).unwrap();
        assert!(q.starts_with("query=query{nodes(ids:[\"PR_kwDOAbc123\",\"PR_kwDO-_x=\"])"));
        assert!(q.contains("headRefOid"));
    }

    #[test]
    fn an_id_that_could_break_out_of_the_query_is_refused() {
        assert!(nodes_query(&["PR_1\"]){evil"]).is_err());
        assert!(nodes_query(&[""]).is_err());
    }

    #[test]
    fn a_thread_node_gives_the_last_commenter_of_each_unresolved_thread() {
        let node: Value = serde_json::from_str(
            r#"{"id":"X","reviewThreads":{"nodes":[
              {"isResolved":false,"comments":{"nodes":[{"author":{"login":"ana","__typename":"User"}}]}},
              {"isResolved":true,"comments":{"nodes":[{"author":{"login":"ben","__typename":"User"}}]}},
              {"isResolved":false,"comments":{"nodes":[{"author":{"login":"robo","__typename":"Bot"}}]}},
              {"isResolved":false,"comments":{"nodes":[{"author":null}]}}]}}"#,
        )
        .unwrap();
        let r = replies_of(&node);
        let seen: Vec<(&str, bool)> = r.iter().map(|r| (r.author.as_str(), r.bot)).collect();
        assert_eq!(seen, [("ana", false), ("robo", true), ("", true)]);
    }

    #[test]
    fn a_thread_node_gives_where_each_thread_sits_and_when_it_started() {
        let node = serde_json::json!({"reviewThreads": {"nodes": [
            {"isResolved": false, "path": "a.go", "line": 12, "startLine": 10, "diffSide": "RIGHT",
             "first": {"nodes": [{"createdAt": "2026-11-20T10:00:00Z", "originalCommit": {"oid": "abc"}}]}},
            {"isResolved": true, "path": "a.go", "line": 7, "startLine": null, "diffSide": "RIGHT"},
            {"isResolved": false, "path": "c.go", "line": null, "isOutdated": true, "diffSide": "RIGHT"},
            {"isResolved": false, "path": "d.go", "line": 4, "diffSide": "LEFT"},
        ]}});
        let s = spots_of(&node);
        let at: Vec<(&str, Option<[u32; 2]>, bool, bool)> = s
            .iter()
            .map(|s| (s.path.as_str(), s.lines, s.resolved, s.outdated))
            .collect();
        assert_eq!(
            at,
            vec![
                ("a.go", Some([10, 12]), false, false),
                ("a.go", Some([7, 7]), true, false),
                ("c.go", None, false, true),
                ("d.go", None, false, false),
            ]
        );
        assert_eq!(
            (s[0].started_at.as_str(), s[0].started_on.as_str()),
            ("2026-11-20T10:00:00Z", "abc")
        );
    }

    #[test]
    fn threads_are_read_for_open_threads_and_for_a_review_the_head_has_moved_past() {
        let mut p = Pr {
            author: "peer".into(),
            head: "new".into(),
            reviews: vec![Review {
                author: "me".into(),
                state: "COMMENTED".into(),
                commit: "old".into(),
                ..Review::default()
            }],
            ..Pr::default()
        };
        assert!(may_rereview(&p, "me"));
        p.head = "old".into();
        assert!(!may_rereview(&p, "me"));
        p.head = "new".into();
        p.author = "me".into();
        assert!(!may_rereview(&p, "me"));
    }

    #[test]
    fn a_commit_node_marks_a_commit_with_two_parents_as_a_merge() {
        let node: Value = serde_json::from_str(
            r#"{"id":"X","commits":{"nodes":[
              {"commit":{"oid":"a","parents":{"totalCount":1}}},
              {"commit":{"oid":"m","parents":{"totalCount":2}}}]}}"#,
        )
        .unwrap();
        let c = own_commits_of(&node);
        assert_eq!((c[0].sha.as_str(), c[0].merge), ("a", false));
        assert_eq!((c[1].sha.as_str(), c[1].merge), ("m", true));
    }

    #[test]
    fn the_author_keeps_the_last_word_when_a_bot_replies_after_them() {
        let who = |login: &str, kind: &str| serde_json::json!({"author": {"login": login, "__typename": kind}});
        let node = serde_json::json!({"reviewThreads": {"nodes": [
            {"isResolved": false, "comments": {"nodes": [who("lint", "Bot"), who("ana", "User"), who("lint", "Bot")]}},
            {"isResolved": false, "comments": {"nodes": [who("lint", "Bot")]}},
            {"isResolved": true, "comments": {"nodes": [who("ben", "User")]}},
        ]}});
        let last: Vec<(String, bool)> = replies_of(&node)
            .into_iter()
            .map(|r| (r.author, r.bot))
            .collect();
        assert_eq!(
            last,
            vec![("ana".to_string(), false), ("lint".to_string(), true)]
        );
    }

    #[test]
    fn the_extra_query_asks_for_the_last_comment_of_threads_and_the_parent_count_of_commits() {
        let q = nodes_query_for(&["A1"], THREAD_FIELDS).unwrap();
        assert!(q.contains("comments(last:5)") && q.contains("author{login __typename}"));
        assert!(!q.contains("body"), "the text of a comment is not needed");
        assert!(q.contains("path line startLine diffSide isOutdated"));
        assert!(q.contains("first:comments(first:1){nodes{createdAt originalCommit{oid}}}"));
        let q = nodes_query_for(&["A1"], OWN_COMMIT_FIELDS).unwrap();
        assert!(q.contains("parents{totalCount}") && q.contains("commits(last:50)"));
    }

    #[test]
    fn own_commits_are_read_only_when_a_review_or_the_last_nudge_is_not_at_the_head() {
        let review = |commit: &str| Review {
            author: "ana".into(),
            commit: commit.into(),
            ..Review::default()
        };
        let mut p = Pr {
            head: "h".into(),
            author: "me".into(),
            reviews: vec![review("h")],
            ..Pr::default()
        };
        assert!(!needs_own_commits(&p, "me"));
        p.notes.last_nudge_sha = Some("h".into());
        assert!(!needs_own_commits(&p, "me"));
        p.notes.last_nudge_sha = Some("old".into());
        assert!(needs_own_commits(&p, "me"));
        p.notes.last_nudge_sha = None;
        p.reviews = vec![review("old")];
        assert!(needs_own_commits(&p, "me"));
        p.reviews[0].author = "me".into();
        assert!(
            !needs_own_commits(&p, "me"),
            "the viewer's own review does not count"
        );
    }

    #[test]
    fn a_team_name_that_could_break_out_of_the_path_is_refused() {
        assert!(team_members("acme", "a/b").is_err());
        assert!(team_members("acme", "").is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::{http_status, parse_ref, require_open, DiffFetch};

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
    fn only_an_open_pr_can_be_listed_by_name() {
        assert_eq!(require_open("o", "r", 7, "OPEN"), Ok(()));
        assert_eq!(
            require_open("o", "r", 7, "MERGED"),
            Err("o/r#7 is merged, not open".into())
        );
        assert_eq!(
            require_open("o", "r", 7, "CLOSED"),
            Err("o/r#7 is closed, not open".into())
        );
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
