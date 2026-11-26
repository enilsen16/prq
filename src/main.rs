//! prq tells other tools whose turn each open pull request is. It only reads from GitHub.
mod classify;
mod describe;
mod diff;
mod judge;
mod parallel;
mod report;
mod shadow;
mod verdict;
mod watch;

use classify::{classify, Item, Pr, Review, Turn};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const FIELDS: &str =
    "number title url isDraft additions deletions changedFiles createdAt headRefOid reviewDecision mergeable mergeStateStatus \
author{login} repository{name} \
commits(last:1){nodes{commit{statusCheckRollup{state}}}} \
latestReviews(first:30){nodes{state author{login __typename} commit{oid}}} \
opinions: reviews(last:40, states:[APPROVED,CHANGES_REQUESTED,DISMISSED]){nodes{state author{login __typename} commit{oid}}} \
reviewThreads(first:100){nodes{isResolved}}";

const USAGE: &str = "usage: prq <command> [flags]

Tells a tool whose turn each open pull request is. Read-only. Output is JSON on stdout.

commands
  list                 every open PR by you and your team (default)
  next                 the one PR the viewer should act on next, or null
  pr <ref>             one PR: a URL, owner/repo#123, or repo#123 with --org
  describe <ref>       what one PR changes, read from its diff: areas, symbols, tests,
                       the split of code and tests, and the watch topics it hits
  watch                the team's PRs that hit a watch topic. Open PRs by default,
                       or merged ones with --since
  approve <ref>        approve one PR at its head commit, only when its turn is approve.
                       Without --yes it reports what it would do. Exit status 2 when refused.

shadow approver (records what it would approve, never writes to GitHub)
  run --once           judge each open team PR whose CI finished on a head with no log
                       line yet, and append one line per PR to the log
  shadow replay --since YYYY-MM-DD [--limit N]
                       the same over merged team PRs, newest first. Readiness is not
                       checked, only the change. Default log ~/.local/state/prq/replay.jsonl
  shadow report        compare a log's verdicts with what people did: approvals, hours
                       to approval, commits after the judged head, reverts and fixes
  judge --diff-file F  ask the judge about one diff file, without GitHub

  Steps per PR: readiness from GitHub, watch topics from the diff, then one model call
  only when nothing else already needs a person. The verdict is plain code:
    not-ready      draft, conflicts, mergeable-unknown, ci-red, ci-pending,
                   changes-requested (at head), open-threads
    needs-human    topic-hit, judge:<key> (a question answered true), judge-failed,
                   judge-off, judge-skipped, diff-too-large, diff-unreadable, no-files,
                   files-incomplete
    would-approve  none of the above
  The judge is set in the watch file ([judge] and [[question]], see watch.example.toml).
  It reads its key from AWS_BEARER_TOKEN_BEDROCK.

flags
  --org ORG            GitHub org to search (env PRQ_ORG)
  --team a,b           logins whose PRs the viewer reviews (env PRQ_TEAM)
  --repos a,b          repositories to scan when GitHub search cannot list an
                       author across the org (env PRQ_REPOS)
  --turn a,b           keep only these turns
  --waiting-on WHO     keep only viewer, reviewer or author
  --table              print a table for a person instead of JSON
  --since YYYY-MM-DD   watch, shadow replay: look at PRs merged on or after this date
  --all                watch: also list PRs that hit no topic
  --watch-file PATH    watch rules (env PRQ_WATCH_FILE, then ./watch.local.toml,
                       then ~/.config/prq/watch.toml, then built-in defaults)
  --log PATH           shadow log (env PRQ_SHADOW_LOG, then ~/.local/state/prq/shadow.jsonl)
  --limit N            shadow replay: at most N PRs. shadow report: check at most N (300)

output
  list  {\"viewer\": login, \"items\": [item]}     next, pr  item or null
  describe  {repo, number, title, author, url, head, files, additions, deletions,
             split, areas, symbols, testsAdded, claim, topics, watch}
  watch     {\"checked\": n, \"items\": [{repo, number, title, author, url, additions,
             deletions, topics}]}   topics: [{name, files, evidence: [{file, line?}]}]
  run, shadow replay
            {checked, skipped, judged, verdicts: {verdict: n}, reasons: {code: n},
             judgeFailures, inputTokens, outputTokens, log}
  log line  {time, source (run|replay), repo, number, url, title, author, head, verdict,
             reasons, topics, judge: {answers: {key: bool}, evidence, summary} | null,
             judgeError, model, inputTokens, outputTokens, rules (hash of the rule file)}
  shadow report
            {log, entries, checked, unchecked, followUpScanCapped,
             verdicts: {verdict: {count, merged, humanApproved, approvedNoFurtherCommits,
                        approvedNoFurtherCommitsShare, withFollowUp, medianHoursToApproval}},
             wouldApproveFollowUps: [{url, by: [url]}]}
  judge     {model, judge: {answers, evidence, summary} | null, error, inputTokens,
             outputTokens}
  item.turn        approve | re-review | review | fix | merge   (viewer acts)
                   wait-approval | wait-review                  (a reviewer acts)
                   wait-author | draft                          (the author acts)
  item.waitingOn   viewer | reviewer | author
  item.reasonCode  draft | conflicts | ci-red | ci-pending | changes-requested | open-threads
                   approved | no-review | head-moved | reviewed-at-head
                   changes-request-stale
  item.blockedBy   reviewers whose change request still blocks the merge
  item.mergeState  GitHub's verdict: CLEAN, BLOCKED, BEHIND, DIRTY, UNSTABLE
  item.lastReviewedSha, item.compare   set on re-review: review only that diff

exit status: 0 on success, 1 on error (message on stderr)";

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

#[derive(Serialize)]
struct Listing<'a> {
    viewer: &'a str,
    items: &'a [Item],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    warnings: &'a [String],
}

fn gh(args: &[&str]) -> Result<String, String> {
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
fn search(q: &str, limit: usize) -> Result<Vec<Pr>, String> {
    let (nodes, _) = search_pages::<Node>(q, FIELDS, 30, usize::MAX, limit)?;
    Ok(nodes
        .into_iter()
        .filter(|n| !n.url.is_empty())
        .map(Node::into_pr)
        .collect())
}

/// Splits a PR reference into owner, repo and number.
fn parse_ref(r: &str, org: &str) -> Result<(String, String, u64), String> {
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

fn fetch_one(owner: &str, repo: &str, number: u64) -> Result<Pr, String> {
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

/// Seconds since the epoch for a GitHub timestamp such as 2026-11-25T12:00:00Z.
pub(crate) fn epoch(ts: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| ts.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, s) = (n(11..13)?, n(14..16)?, n(17..19)?);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + h * 3_600 + mi * 60 + s)
}

/// Seconds since the epoch, now.
pub(crate) fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn age(created: &str) -> String {
    let now = now_secs();
    match epoch(created) {
        Some(t) if now - t < 48 * 3_600 => format!("{}h", (now - t).max(0) / 3_600),
        Some(t) => format!("{}d", (now - t) / 86_400),
        None => "?".into(),
    }
}

/// Cuts `s` to at most `n` characters, marking a cut with an ellipsis.
pub(crate) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n - 1).chain(std::iter::once('…')).collect()
}

fn print_table(items: &[Item]) {
    for t in Turn::ALL {
        let rows: Vec<&Item> = items.iter().filter(|i| i.turn == t).collect();
        if rows.is_empty() {
            continue;
        }
        println!("\n{} ({})", t.title(), rows.len());
        for i in rows {
            println!(
                "  {:<30} {:>5}  {:>4}  {:<14} {:<30} {}",
                format!("{}#{}", i.pr.repo, i.pr.number),
                i.pr.size(),
                age(&i.pr.created),
                i.pr.author,
                clip(&i.reason, 30),
                clip(&i.pr.title, 60)
            );
        }
    }
}

#[derive(Serialize)]
struct Approval<'a> {
    approved: bool,
    refused: Option<String>,
    item: &'a Item,
}

/// Approves at the commit that was checked, so a push in between cannot ride along.
fn approve(owner: &str, repo: &str, item: &Item, yes: bool) -> Result<(), String> {
    let agent =
        std::env::var_os("CLAUDECODE").is_some() || std::env::var_os("CODEX_HOME").is_some();
    let allowed = std::env::var("PRQ_AGENT_APPROVE").is_ok_and(|v| v == "1");
    let refused = if item.turn != Turn::Approve {
        Some(format!("turn is {}: {}", item.turn.name(), item.reason))
    } else if yes && agent && !allowed {
        Some("an agent session may not approve unless PRQ_AGENT_APPROVE=1".to_string())
    } else {
        None
    };
    let approved = yes && refused.is_none();
    if approved {
        let path = format!("repos/{owner}/{repo}/pulls/{}/reviews", item.pr.number);
        let commit = format!("commit_id={}", item.pr.head);
        gh(&[
            "api",
            "-X",
            "POST",
            &path,
            "-f",
            "event=APPROVE",
            "-f",
            &commit,
        ])?;
    }
    println!(
        "{}",
        to_json(&Approval {
            approved,
            refused: refused.clone(),
            item
        })?
    );
    if refused.is_some() {
        std::process::exit(2);
    }
    Ok(())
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

    fn files(self) -> Result<Vec<diff::FileDiff>, String> {
        match self {
            DiffFetch::Text(text) => Ok(diff::parse(&text)),
            DiffFetch::TooLarge(e) | DiffFetch::Failed(e) => Err(e),
        }
    }
}

fn fetch_diff(owner: &str, repo: &str, number: u64) -> DiffFetch {
    let slug = format!("{owner}/{repo}");
    DiffFetch::from_gh(gh(&["pr", "diff", &number.to_string(), "--repo", &slug]))
}

/// The HTTP status `gh` names in an error, such as 422 in "Validation Failed (HTTP 422)".
fn http_status(err: &str) -> Option<u16> {
    let (_, rest) = err.split_once("HTTP ")?;
    rest.get(..3)?.parse().ok()
}

/// Finds the watch rules: an explicit path, then a local file, then the user's
/// config directory, then the defaults built into the binary.
fn load_rules(explicit: Option<String>) -> Result<watch::Rules, String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let explicit = explicit.or_else(|| {
        std::env::var("PRQ_WATCH_FILE")
            .ok()
            .filter(|p| !p.is_empty())
    });
    if let Some(path) = explicit {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read watch file {path}: {e}"))?;
        return watch::Rules::from_toml(&text);
    }
    for path in [
        "watch.local.toml".to_string(),
        format!("{home}/.config/prq/watch.toml"),
    ] {
        if let Ok(text) = std::fs::read_to_string(&path) {
            return watch::Rules::from_toml(&text).map_err(|e| format!("{path}: {e}"));
        }
    }
    watch::Rules::from_toml(watch::DEFAULT_CONFIG)
}

#[derive(Serialize)]
struct Described<'a> {
    repo: &'a str,
    number: u64,
    title: &'a str,
    author: &'a str,
    url: &'a str,
    head: &'a str,
    #[serde(flatten)]
    facts: describe::Description,
}

#[derive(Serialize)]
struct Watched {
    repo: String,
    number: u64,
    title: String,
    author: String,
    url: String,
    additions: u64,
    deletions: u64,
    topics: Vec<watch::TopicHit>,
}

#[derive(Serialize)]
struct WatchList {
    checked: usize,
    items: Vec<Watched>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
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
fn search_author(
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

/// Fetches the diffs a few at a time, because one `gh` call per PR is slow in series.
/// A diff GitHub refuses as too large skips that PR and names it in the warnings.
fn watch_prs(
    org: &str,
    prs: Vec<Pr>,
    rules: &watch::Rules,
    all: bool,
) -> Result<WatchList, String> {
    let results = parallel::parallel_map(&prs, 8, |pr| fetch_diff(org, &pr.repo, pr.number));
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    for (pr, r) in prs.iter().zip(results) {
        let files = match r? {
            DiffFetch::TooLarge(_) => {
                warnings.push(format!(
                    "skipped {}: GitHub refused its diff as too large",
                    pr.url
                ));
                continue;
            }
            fetched => fetched.files()?,
        };
        let topics = rules.hits(&files);
        if all || !topics.is_empty() {
            items.push(Watched {
                repo: pr.repo.clone(),
                number: pr.number,
                title: pr.title.clone(),
                author: pr.author.clone(),
                url: pr.url.clone(),
                additions: pr.additions,
                deletions: pr.deletions,
                topics,
            });
        }
    }
    Ok(WatchList {
        checked: prs.len(),
        items,
        warnings,
    })
}

/// The live shadow log: --log, then PRQ_SHADOW_LOG, then ~/.local/state/prq/shadow.jsonl.
fn log_path(explicit: Option<String>) -> String {
    explicit
        .or_else(|| {
            std::env::var("PRQ_SHADOW_LOG")
                .ok()
                .filter(|p| !p.is_empty())
        })
        .unwrap_or_else(|| state_file("shadow.jsonl"))
}

fn state_file(name: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/.local/state/prq/{name}")
}

/// Read from the environment only, so the key never sits in a file or a process list.
fn bedrock_token(rules: &watch::Rules) -> Result<String, String> {
    if rules.judge.is_none() {
        return Ok(String::new());
    }
    std::env::var("AWS_BEARER_TOKEN_BEDROCK")
        .ok()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "the judge needs AWS_BEARER_TOKEN_BEDROCK in the environment".to_string())
}

fn read_optional(path: &str) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("cannot read {path}: {e}")),
    }
}

/// Judges each pull request that has no log line for its current state, a few
/// at a time, and appends its line as soon as it is judged. A refused key stops
/// the pull requests not yet started.
fn shadow_batch(
    prs: Vec<Pr>,
    rules: &watch::Rules,
    check_ready: bool,
    log: &str,
    source: &'static str,
) -> Result<shadow::Summary, String> {
    use std::io::Write;
    use std::sync::Mutex;
    let token = bedrock_token(rules)?;
    let seen = shadow::seen(&shadow::read_log(&read_optional(log)?));
    let mut summary = shadow::Summary {
        checked: prs.len(),
        log: log.to_string(),
        ..shadow::Summary::default()
    };
    let mut todo = Vec::new();
    for pr in prs {
        let not_ready = if check_ready {
            classify::not_ready(&pr)
        } else {
            Vec::new()
        };
        if shadow::already_judged(&seen, &pr, &not_ready) {
            summary.skipped += 1;
        } else {
            todo.push((pr, not_ready));
        }
    }
    if let Some(dir) = std::path::Path::new(log).parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|e| format!("cannot open {log}: {e}"))?;
    let file = Mutex::new(file);
    let fatal: Mutex<Option<String>> = Mutex::new(None);
    let ask = |j: &judge::Judge, d: &str| j.ask(d, &token);
    let stop = |e: String| {
        fatal.lock().unwrap().get_or_insert(e);
    };
    let lines = parallel::parallel_map(&todo, 4, |(pr, not_ready)| {
        if fatal.lock().unwrap().is_some() {
            return None;
        }
        let raw = not_ready.is_empty().then(|| match parse_ref(&pr.url, "") {
            Ok((owner, name, number)) => fetch_diff(&owner, &name, number),
            Err(e) => DiffFetch::Failed(e),
        });
        let line = match shadow::evaluate(pr, not_ready, raw, rules, &ask, source) {
            Ok(line) => line,
            Err(e) => {
                stop(e);
                return None;
            }
        };
        let written = to_json(&line).and_then(|text| {
            writeln!(file.lock().unwrap(), "{text}").map_err(|e| format!("cannot write {log}: {e}"))
        });
        match written {
            Ok(()) => Some(line),
            Err(e) => {
                stop(e);
                None
            }
        }
    });
    if let Some(e) = fatal.into_inner().unwrap() {
        return Err(e);
    }
    for line in lines {
        summary.add(&line?.ok_or("a shadow check stopped early")?);
    }
    Ok(summary)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JudgeOut {
    model: String,
    judge: Option<judge::Answers>,
    error: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
}

fn judge_file(rules: &watch::Rules, path: &str) -> Result<JudgeOut, String> {
    let j = rules
        .judge
        .as_ref()
        .ok_or("the watch rules have no [judge] section")?;
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let mut out = JudgeOut {
        model: j.config.model.clone(),
        judge: None,
        error: None,
        input_tokens: 0,
        output_tokens: 0,
    };
    if !j.fits(&text) {
        out.error = Some("diff too large".into());
        return Ok(out);
    }
    let asked = j.ask(&text, &bedrock_token(rules)?)?;
    out.input_tokens = asked.input_tokens;
    out.output_tokens = asked.output_tokens;
    match asked.result {
        Ok(a) => out.judge = Some(a),
        Err(e) => out.error = Some(e),
    }
    Ok(out)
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

type Target<'a> = (&'a shadow::Logged, String, String, u64);

/// Asks for up to ten pull requests per GraphQL call, a few calls at a time. A
/// failed call is split in half and asked again, so one bad entry costs only itself.
fn fetch_outcomes(entries: &[shadow::Logged]) -> HashMap<String, report::Outcome> {
    let targets: Vec<Target> = entries
        .iter()
        .filter_map(|e| {
            let (o, r, n) = parse_ref(&e.url, "").ok()?;
            (plain_name(&o) && plain_name(&r)).then_some((e, o, r, n))
        })
        .collect();
    let batches: Vec<&[Target]> = targets.chunks(10).collect();
    parallel::parallel_map(&batches, 4, |b| outcomes_of(b))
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
fn fetch_laters(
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
        let day = |t: i64| shadow::format_utc(t)[..10].to_string();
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

fn shadow_report(log: &str, rules: &watch::Rules, limit: usize) -> Result<report::Report, String> {
    let text = std::fs::read_to_string(log).map_err(|e| format!("cannot read {log}: {e}"))?;
    let entries = report::latest(&shadow::read_log(&text));
    let outcomes = fetch_outcomes(&entries[..entries.len().min(limit)]);
    let (laters, capped) = fetch_laters(&outcomes)?;
    let mut r = report::summarize(&entries, &outcomes, &laters, rules);
    r.log = log.to_string();
    r.follow_up_scan_capped = capped;
    Ok(r)
}

fn print_warnings(warnings: &[String]) {
    for w in warnings {
        eprintln!("prq: warning: {w}");
    }
}

fn to_json<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1).peekable();
    let mut cmd = "list".to_string();
    if let Some(a) = args.peek() {
        if !a.starts_with('-') {
            cmd = args.next().unwrap();
        }
    }
    let mut org = std::env::var("PRQ_ORG").unwrap_or_default();
    let mut team = std::env::var("PRQ_TEAM").unwrap_or_default();
    let mut repos = std::env::var("PRQ_REPOS").unwrap_or_default();
    let (mut turns, mut waiting_on, mut table) = (Vec::<String>::new(), None::<String>, false);
    let mut pr_ref = None;
    let mut yes = false;
    let (mut since, mut watch_file, mut all) = (None::<String>, None::<String>, false);
    let (mut once, mut log, mut limit, mut diff_file) =
        (false, None::<String>, None::<usize>, None::<String>);
    let mut sub = None::<String>;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--org" => org = args.next().ok_or("--org needs a value")?,
            "--repos" => repos = args.next().ok_or("--repos needs a value")?,
            "--team" => team = args.next().ok_or("--team needs a value")?,
            "--turn" => {
                let v = args.next().ok_or("--turn needs a value")?;
                turns = v.split(',').map(|s| s.trim().to_string()).collect();
                if let Some(bad) = turns
                    .iter()
                    .find(|t| !Turn::ALL.iter().any(|k| k.name() == t.as_str()))
                {
                    return Err(format!("unknown turn {bad}"));
                }
            }
            "--waiting-on" => {
                let v = args.next().ok_or("--waiting-on needs a value")?;
                if !["viewer", "reviewer", "author"].contains(&v.as_str()) {
                    return Err(format!("unknown --waiting-on {v}"));
                }
                waiting_on = Some(v);
            }
            "--table" => table = true,
            "--yes" => yes = true,
            "--all" => all = true,
            "--since" => since = Some(args.next().ok_or("--since needs a date")?),
            "--watch-file" => watch_file = Some(args.next().ok_or("--watch-file needs a path")?),
            "--once" => once = true,
            "--log" => log = Some(args.next().ok_or("--log needs a path")?),
            "--diff-file" => diff_file = Some(args.next().ok_or("--diff-file needs a path")?),
            "--limit" => {
                let v = args.next().ok_or("--limit needs a number")?;
                limit = Some(
                    v.parse()
                        .map_err(|_| format!("--limit {v} is not a number"))?,
                );
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other
                if ["pr", "approve", "describe"].contains(&cmd.as_str())
                    && pr_ref.is_none()
                    && !other.starts_with('-') =>
            {
                pr_ref = Some(other.to_string())
            }
            other if cmd == "shadow" && sub.is_none() && !other.starts_with('-') => {
                sub = Some(other.to_string())
            }
            other => return Err(format!("unknown argument {other} (see prq --help)")),
        }
    }
    if ![
        "list", "next", "pr", "approve", "describe", "watch", "run", "shadow", "judge",
    ]
    .contains(&cmd.as_str())
    {
        return Err(format!("unknown command {cmd} (see prq --help)"));
    }
    if cmd == "run" && !once {
        return Err("run needs --once: a scheduler starts it every few minutes".into());
    }
    let sub = sub.unwrap_or_default();
    if cmd == "shadow" && !["replay", "report"].contains(&sub.as_str()) {
        return Err("shadow needs replay or report (see prq --help)".into());
    }

    if cmd == "judge" {
        let rules = load_rules(watch_file)?;
        let path = diff_file.ok_or("judge needs --diff-file PATH")?;
        println!("{}", to_json(&judge_file(&rules, &path)?)?);
        return Ok(());
    }

    if cmd == "shadow" && sub == "report" {
        let rules = load_rules(watch_file)?;
        let r = shadow_report(&log_path(log), &rules, limit.unwrap_or(300))?;
        println!("{}", to_json(&r)?);
        return Ok(());
    }

    if cmd == "describe" {
        let r = pr_ref.ok_or("this command needs a PR reference")?;
        let (owner, repo, number) = parse_ref(&r, &org)?;
        let rules = load_rules(watch_file)?;
        let pr = fetch_one(&owner, &repo, number)?;
        let facts = describe::describe(
            &pr.title,
            &fetch_diff(&owner, &repo, number).files()?,
            &rules,
        );
        println!(
            "{}",
            to_json(&Described {
                repo: &pr.repo,
                number: pr.number,
                title: &pr.title,
                author: &pr.author,
                url: &pr.url,
                head: &pr.head,
                facts,
            })?
        );
        return Ok(());
    }

    let me = gh(&["api", "user", "-q", ".login"])?.trim().to_string();

    if cmd == "pr" || cmd == "approve" {
        let r = pr_ref.ok_or("this command needs a PR reference")?;
        let (owner, repo, number) = parse_ref(&r, &org)?;
        let item = classify(fetch_one(&owner, &repo, number)?, &me);
        if cmd == "approve" {
            return approve(&owner, &repo, &item, yes);
        }
        if table {
            print_table(std::slice::from_ref(&item));
        } else {
            println!("{}", to_json(&item)?);
        }
        return Ok(());
    }

    if org.is_empty() || team.is_empty() {
        return Err("set --org and --team, or PRQ_ORG and PRQ_TEAM".into());
    }
    let open = "is:pr is:open archived:false";
    let peers: Vec<&str> = team
        .split(',')
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != me)
        .collect();
    let repos: Vec<String> = repos
        .split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| {
            if r.contains('/') {
                r.to_string()
            } else {
                format!("{org}/{r}")
            }
        })
        .collect();
    let mut warnings = Vec::new();
    let peer_prs =
        |filters: &str, limit: usize, warnings: &mut Vec<String>| -> Result<Vec<Pr>, String> {
            let mut prs: Vec<Pr> = Vec::new();
            for login in &peers {
                for pr in search_author(&org, &repos, filters, login, limit, warnings)? {
                    if !prs.iter().any(|p| p.url == pr.url) {
                        prs.push(pr);
                    }
                }
            }
            Ok(prs)
        };

    if cmd == "run" {
        let rules = load_rules(watch_file)?;
        // A head whose checks are still running gets judged on a later run, once they finish.
        let prs: Vec<Pr> = peer_prs(&format!("{open} draft:false"), usize::MAX, &mut warnings)?
            .into_iter()
            .filter(|p| ["SUCCESS", "FAILURE", "ERROR"].contains(&p.ci.as_str()))
            .collect();
        print_warnings(&warnings);
        let summary = shadow_batch(prs, &rules, true, &log_path(log), "run")?;
        println!("{}", to_json(&summary)?);
        return Ok(());
    }

    if cmd == "shadow" {
        let rules = load_rules(watch_file)?;
        let date = since.ok_or("shadow replay needs --since YYYY-MM-DD")?;
        // Each search returns its newest first, so the newest across them all are in.
        let limit = limit.unwrap_or(usize::MAX);
        let mut prs = peer_prs(
            &format!("is:pr is:merged merged:>={date} archived:false sort:created-desc"),
            limit,
            &mut warnings,
        )?;
        prs.sort_by(|a, b| b.created.cmp(&a.created));
        prs.truncate(limit);
        print_warnings(&warnings);
        let path = log.unwrap_or_else(|| state_file("replay.jsonl"));
        let summary = shadow_batch(prs, &rules, false, &path, "replay")?;
        println!("{}", to_json(&summary)?);
        return Ok(());
    }

    if cmd == "watch" {
        let rules = load_rules(watch_file)?;
        let filters = match &since {
            Some(date) => format!("is:pr is:merged merged:>={date} archived:false"),
            None => format!("{open} draft:false"),
        };
        let prs = peer_prs(&filters, usize::MAX, &mut warnings)?;
        let mut list = watch_prs(&org, prs, &rules, all)?;
        warnings.append(&mut list.warnings);
        print_warnings(&warnings);
        list.warnings = warnings;
        println!("{}", to_json(&list)?);
        return Ok(());
    }

    let mut items: Vec<Item> = peer_prs(&format!("{open} draft:false"), usize::MAX, &mut warnings)?
        .into_iter()
        .map(|p| classify(p, &me))
        .collect();
    items.extend(
        search(&format!("org:{org} {open} author:{me}"), usize::MAX)?
            .into_iter()
            .map(|p| classify(p, &me)),
    );
    print_warnings(&warnings);
    items.retain(|i| {
        (turns.is_empty() || turns.iter().any(|t| t == i.turn.name()))
            && waiting_on.as_deref().is_none_or(|w| w == i.waiting_on)
    });
    // Smallest first inside each turn, so the cheapest decisions come up first.
    items.sort_by_key(|i| (i.turn, i.pr.size()));

    if cmd == "next" {
        items.retain(|i| i.turn.mine());
        items.truncate(1);
    }
    if table {
        print_table(&items);
    } else if cmd == "next" {
        println!("{}", to_json(&items.first())?);
    } else {
        println!(
            "{}",
            to_json(&Listing {
                viewer: &me,
                items: &items,
                warnings: &warnings,
            })?
        );
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("prq: {e}");
        std::process::exit(1);
    }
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
