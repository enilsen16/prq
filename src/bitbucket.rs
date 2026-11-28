//! Reads from Bitbucket Cloud through the `bb` command, and maps what it returns to the
//! same `Pr` facts the GitHub side produces.

use crate::classify::{Forge, Pr, Review};
use crate::github::DiffFetch;
use crate::parallel::parallel_map;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::process::Command;

const API_ROOT: &str = "https://api.bitbucket.org/2.0/";

/// `bb` stops writing at 64 KiB when its output goes to a pipe, which cuts a large diff or
/// listing short without an error. A file has no such limit, so its output goes to one.
const PIPE_CUT: usize = 65_536;

fn scratch_file() -> Result<(std::path::PathBuf, std::fs::File), String> {
    use std::os::unix::fs::OpenOptionsExt;
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("prq-bb-{}-{n}", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok((path, file))
}

/// The only place that names the Bitbucket CLI and how it makes a request. The method
/// is always GET, so nothing in this module can write to Bitbucket.
fn api(path: &str) -> Result<String, String> {
    let (tmp, file) = scratch_file()?;
    let out = Command::new("bb")
        .args(["api", "-X", "GET", path])
        .stdout(file)
        .output();
    let body = std::fs::read(&tmp);
    let _ = std::fs::remove_file(&tmp);
    let out = out.map_err(|e| format!("cannot run bb: {e}"))?;
    let body = String::from_utf8_lossy(&body.map_err(|e| format!("cannot read bb output: {e}"))?)
        .into_owned();
    let short = path.split('?').next().unwrap_or(path);
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let text = if err.is_empty() { body.trim() } else { &err };
        return Err(format!("bb api {short}: {text}"));
    }
    if body.len() == PIPE_CUT {
        return Err(format!("bb api {short}: output stopped at 64 KiB"));
    }
    Ok(body)
}

fn get<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    serde_json::from_str(&api(path)?).map_err(|e| {
        format!(
            "bad Bitbucket response from {}: {e}",
            path.split('?').next().unwrap_or(path)
        )
    })
}

#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Page<T> {
    #[serde(default = "Vec::new")]
    values: Vec<T>,
    next: Option<String>,
}

/// Reads a listing page by page. Bitbucket hands back a full `next` URL, which is cut
/// back to a path for `bb`. More than `max` pages is an error, never a silent cut.
fn pages<T: DeserializeOwned>(first: &str, max: usize) -> Result<Vec<T>, String> {
    let mut out = Vec::new();
    let mut path = first.to_string();
    for _ in 0..max {
        let page: Page<T> = get(&path)?;
        out.extend(page.values);
        match page.next {
            Some(next) => path = next.strip_prefix(API_ROOT).unwrap_or(&next).to_string(),
            None => return Ok(out),
        }
    }
    Err(format!(
        "{} has more than {max} pages",
        first.split('?').next().unwrap_or(first)
    ))
}

// ---- references and settings ----

#[derive(Clone, Debug, PartialEq)]
pub struct BbRef {
    pub workspace: String,
    pub repo: String,
    pub number: u64,
}

impl BbRef {
    fn base(&self) -> String {
        format!(
            "repositories/{}/{}/pullrequests/{}",
            self.workspace, self.repo, self.number
        )
    }
}

/// True for the two Bitbucket spellings, so a caller can pick a backend before parsing.
pub fn is_ref(r: &str) -> bool {
    r.starts_with("bb:") || r.starts_with("https://bitbucket.org/")
}

/// Names go into API paths, so anything but a plain name is refused.
fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// Reads `https://bitbucket.org/{ws}/{repo}/pull-requests/{n}` or `bb:{ws}/{repo}#{n}`.
pub fn parse_ref(r: &str) -> Result<BbRef, String> {
    let bad = || {
        format!("cannot read Bitbucket reference {r}: use https://bitbucket.org/ws/repo/pull-requests/1 or bb:ws/repo#1")
    };
    let (ws, repo, n) = if let Some(path) = r.strip_prefix("https://bitbucket.org/") {
        let path = path.split(['?', '#']).next().unwrap_or(path);
        match path.split('/').collect::<Vec<_>>().as_slice() {
            [ws, repo, "pull-requests", n, ..] => (*ws, *repo, *n),
            _ => return Err(bad()),
        }
    } else {
        let (name, n) = r
            .strip_prefix("bb:")
            .and_then(|s| s.split_once('#'))
            .ok_or_else(bad)?;
        let (ws, repo) = name.split_once('/').ok_or_else(bad)?;
        (ws, repo, n)
    };
    let number = n.parse::<u64>().map_err(|_| bad())?;
    if !plain_name(ws) || !plain_name(repo) {
        return Err(bad());
    }
    Ok(BbRef {
        workspace: ws.into(),
        repo: repo.into(),
        number,
    })
}

/// `workspace/repo, workspace/repo` from the settings.
pub fn parse_repos(list: &str) -> Result<Vec<(String, String)>, String> {
    list.split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| match r.split_once('/') {
            Some((ws, repo)) if plain_name(ws) && plain_name(repo) => {
                Ok((ws.to_string(), repo.to_string()))
            }
            _ => Err(format!(
                "Bitbucket repository {r:?} must look like workspace/repo"
            )),
        })
        .collect()
}

/// Account IDs from the settings.
pub fn parse_team(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

// ---- what Bitbucket returns ----

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub struct User {
    #[serde(deserialize_with = "null_as_default")]
    account_id: String,
    #[serde(deserialize_with = "null_as_default")]
    uuid: String,
    #[serde(deserialize_with = "null_as_default")]
    display_name: String,
    #[serde(deserialize_with = "null_as_default")]
    nickname: String,
}

impl User {
    /// The ID people are compared by. Nicknames are not unique, so they are never used.
    fn id(&self) -> &str {
        if self.account_id.is_empty() {
            &self.uuid
        } else {
            &self.account_id
        }
    }

    fn name(&self) -> &str {
        if self.display_name.is_empty() {
            &self.nickname
        } else {
            &self.display_name
        }
    }
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct Commit {
    #[serde(deserialize_with = "null_as_default")]
    hash: String,
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct Side {
    commit: Option<Commit>,
}

impl Side {
    fn hash(&self) -> &str {
        self.commit.as_ref().map_or("", |c| c.hash.as_str())
    }
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct Participant {
    user: User,
    approved: bool,
    state: Option<String>,
    participated_on: Option<String>,
}

impl Participant {
    fn approves(&self) -> bool {
        self.approved || self.state.as_deref() == Some("approved")
    }

    fn requests_changes(&self) -> bool {
        self.state.as_deref() == Some("changes_requested")
    }
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct Href {
    href: String,
}

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
struct Links {
    html: Href,
}

/// A pull request as the listing or the single lookup returns it, trimmed by `fields`.
#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub struct PrJson {
    id: u64,
    #[serde(deserialize_with = "null_as_default")]
    title: String,
    draft: bool,
    #[serde(deserialize_with = "null_as_default")]
    created_on: String,
    comment_count: u64,
    task_count: u64,
    author: User,
    source: Side,
    links: Links,
    participants: Vec<Participant>,
}

const PR_FIELDS: &str = "id,title,draft,created_on,comment_count,task_count,author.account_id,author.uuid,author.display_name,author.nickname,\
source.commit.hash,links.html.href,participants.approved,participants.state,participants.participated_on,\
participants.user.account_id,participants.user.uuid,participants.user.display_name,participants.user.nickname";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Status {
    state: String,
    commit: Commit,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StatEntry {
    lines_added: u64,
    lines_removed: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Update {
    date: String,
    source: Side,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Event {
    date: String,
    user: User,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Comment {
    created_on: String,
    user: User,
    deleted: bool,
    pending: bool,
    parent: Option<Value>,
    /// `{}`, null or absent while open, an object once someone resolves the thread.
    resolution: Option<Value>,
}

impl Comment {
    fn is_open_thread(&self, author_id: &str) -> bool {
        let resolved = match &self.resolution {
            Some(Value::Object(o)) => !o.is_empty(),
            Some(Value::Null) | None => false,
            Some(_) => true,
        };
        self.parent.as_ref().is_none_or(Value::is_null)
            && !self.deleted
            && !self.pending
            && !resolved
            && self.user.id() != author_id
    }
}

/// One entry of a pull request's history. Exactly one of the four is set.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Activity {
    update: Option<Update>,
    approval: Option<Event>,
    changes_requested: Option<Event>,
    comment: Option<Comment>,
}

const ACTIVITY_FIELDS: &str = "next,values.update.date,values.update.source.commit.hash,\
values.approval.date,values.approval.user.account_id,values.approval.user.uuid,values.approval.user.display_name,\
values.changes_requested.date,values.changes_requested.user.account_id,values.changes_requested.user.uuid,values.changes_requested.user.display_name,\
values.comment.created_on,values.comment.deleted,values.comment.pending,values.comment.parent.id,values.comment.resolution,\
values.comment.user.account_id,values.comment.user.uuid,values.comment.user.display_name";

/// Everything about a pull request that the pull request object does not carry.
#[derive(Default)]
pub struct Extras {
    statuses: Vec<Status>,
    /// None when the conflict check failed, so the answer is "unknown", not "none".
    conflicts: Option<usize>,
    stat: Vec<StatEntry>,
    activity: Vec<Activity>,
}

// ---- the mapping ----

/// GitHub-style CI state of the head commit: any failure wins, then pending, else success.
fn ci_state(statuses: &[Status], head: &str) -> String {
    let at_head: Vec<&str> = statuses
        .iter()
        .filter(|s| head.is_empty() || s.commit.hash.is_empty() || s.commit.hash.starts_with(head))
        .map(|s| s.state.as_str())
        .collect();
    if at_head.is_empty() {
        return String::new();
    }
    if at_head.iter().any(|s| matches!(*s, "FAILED" | "STOPPED")) {
        "FAILURE"
    } else if at_head.iter().all(|s| *s == "SUCCESSFUL") {
        "SUCCESS"
    } else {
        "PENDING"
    }
    .into()
}

fn decision(participants: &[Participant]) -> &'static str {
    if participants.iter().any(Participant::requests_changes) {
        "CHANGES_REQUESTED"
    } else if participants.iter().any(Participant::approves) {
        "APPROVED"
    } else {
        "REVIEW_REQUIRED"
    }
}

/// Pushes in time order, each with the commit the head became.
fn head_timeline(activity: &[Activity]) -> Vec<(&str, &str)> {
    let mut t: Vec<(&str, &str)> = activity
        .iter()
        .filter_map(|a| a.update.as_ref())
        .filter(|u| !u.source.hash().is_empty())
        .map(|u| (u.date.as_str(), u.source.hash()))
        .collect();
    t.sort();
    t
}

/// The head as it stood at `time`. The history is not ordered, so it is sorted first.
fn head_at<'a>(timeline: &[(&'a str, &'a str)], time: &str) -> &'a str {
    timeline
        .iter()
        .rev()
        .find(|(date, _)| *date <= time)
        .or(timeline.first())
        .map_or("", |(_, hash)| hash)
}

/// The latest approval, change request or comment of each person other than the author,
/// each tied to the head commit at that moment. An approval or change request that
/// the participant list no longer shows was withdrawn, so it does not count.
fn reviews(pr: &PrJson, activity: &[Activity]) -> Vec<Review> {
    let timeline = head_timeline(activity);
    let standing = |user: &User| pr.participants.iter().find(|p| p.user.id() == user.id());
    let mut events: Vec<(&str, &User, &str)> = Vec::new();
    for a in activity {
        if let Some(e) = &a.approval {
            if standing(&e.user).is_none_or(Participant::approves) {
                events.push((&e.date, &e.user, "APPROVED"));
            }
        }
        if let Some(e) = &a.changes_requested {
            if standing(&e.user).is_none_or(Participant::requests_changes) {
                events.push((&e.date, &e.user, "CHANGES_REQUESTED"));
            }
        }
        if let Some(c) = a.comment.as_ref().filter(|c| !c.deleted && !c.pending) {
            events.push((&c.created_on, &c.user, "COMMENTED"));
        }
    }
    events.retain(|(_, user, _)| user.id() != pr.author.id());
    events.sort_by(|a, b| a.0.cmp(b.0));
    let mut latest: Vec<(&str, &User, &str)> = Vec::new();
    for e in events {
        latest.retain(|l| l.1.id() != e.1.id());
        latest.push(e);
    }
    latest
        .into_iter()
        .map(|(date, user, state)| Review {
            author: user.name().into(),
            author_id: user.id().into(),
            state: state.into(),
            commit: head_at(&timeline, date).into(),
            submitted_at: date.into(),
            bot: false,
        })
        .collect()
}

/// Standing change requests, each at the commit that was head when it was made. When the
/// history has no entry for one, the participant's own timestamp stands in for it.
fn standing_changes(pr: &PrJson, activity: &[Activity]) -> Vec<Review> {
    let timeline = head_timeline(activity);
    pr.participants
        .iter()
        .filter(|p| p.requests_changes())
        .map(|p| {
            let made = activity
                .iter()
                .filter_map(|a| a.changes_requested.as_ref())
                .filter(|e| e.user.id() == p.user.id())
                .map(|e| e.date.as_str())
                .max()
                .or(p.participated_on.as_deref());
            Review {
                author: p.user.name().into(),
                author_id: p.user.id().into(),
                state: "CHANGES_REQUESTED".into(),
                commit: made.map_or("", |t| head_at(&timeline, t)).into(),
                submitted_at: made.unwrap_or_default().into(),
                bot: false,
            }
        })
        .collect()
}

fn open_threads(pr: &PrJson, activity: &[Activity]) -> usize {
    let comments = activity
        .iter()
        .filter_map(|a| a.comment.as_ref())
        .filter(|c| c.is_open_thread(pr.author.id()))
        .count();
    comments + pr.task_count as usize
}

/// Bitbucket writes `2026-11-25T12:00:00.123456+00:00`. GitHub's form is what the rest reads.
fn utc_seconds(ts: &str) -> String {
    match ts.get(..19) {
        Some(t) => format!("{t}Z"),
        None => ts.to_string(),
    }
}

/// Maps a pull request and what was read about it to the facts the classifier uses.
pub fn build(workspace: &str, repo: &str, pr: PrJson, extras: Extras) -> Pr {
    let head = pr.source.hash().to_string();
    let mergeable = match extras.conflicts {
        Some(0) => "MERGEABLE",
        Some(_) => "CONFLICTING",
        None => "UNKNOWN",
    };
    let standing = standing_changes(&pr, &extras.activity);
    Pr {
        forge: Forge::Bitbucket,
        repo: repo.to_string(),
        number: pr.id,
        title: pr.title.clone(),
        url: if pr.links.html.href.is_empty() {
            format!(
                "https://bitbucket.org/{workspace}/{repo}/pull-requests/{}",
                pr.id
            )
        } else {
            pr.links.html.href.clone()
        },
        author: pr.author.name().into(),
        author_id: pr.author.id().into(),
        draft: pr.draft,
        additions: extras.stat.iter().map(|f| f.lines_added).sum(),
        deletions: extras.stat.iter().map(|f| f.lines_removed).sum(),
        decision: decision(&pr.participants).into(),
        mergeable: mergeable.into(),
        ci: ci_state(&extras.statuses, &head),
        open_threads: open_threads(&pr, &extras.activity),
        reviews: reviews(&pr, &extras.activity),
        approved_by: pr
            .participants
            .iter()
            .filter(|p| p.approves())
            .map(|p| p.user.name().to_string())
            .collect(),
        changes_requested: standing,
        created: utc_seconds(&pr.created_on),
        changed_files: Some(extras.stat.len() as u64),
        head,
        ..Pr::default()
    }
}

/// The facts the listing alone gives, for a command that only needs a diff or a title.
pub fn light(workspace: &str, repo: &str, pr: PrJson) -> Pr {
    build(workspace, repo, pr, Extras::default())
}

/// A teammate's pull request that is ready for review.
pub fn ready_peer(pr: &PrJson, peers: &[String]) -> bool {
    !pr.draft && peers.iter().any(|t| t == pr.author.id())
}

/// A pull request is worth fetching when it is the viewer's own, or a teammate's and ready.
pub fn wanted(pr: &PrJson, me: &str, team: &[String]) -> bool {
    pr.author.id() == me || ready_peer(pr, team)
}

/// Sorts a failed diff request. Bitbucket answers a diff past its limit with a 555 or a timeout.
fn diff_fetch(r: Result<String, String>) -> DiffFetch {
    match r {
        Ok(text) => DiffFetch::Text(text),
        Err(e) if e.contains("too large") || e.contains("555") || e.contains("too big") => {
            DiffFetch::TooLarge(e)
        }
        Err(e) => DiffFetch::Failed(e),
    }
}

// ---- reads ----

/// The signed-in user: the account ID to compare by, and a name to show.
pub fn viewer() -> Result<(String, String), String> {
    let u: User = get("user")?;
    if u.id().is_empty() {
        return Err("bb api user returned no account ID".into());
    }
    Ok((u.id().to_string(), u.name().to_string()))
}

/// One pull request, as far as the listing fields go.
pub fn fetch_summary(r: &BbRef) -> Result<PrJson, String> {
    get(&format!("{}?fields={PR_FIELDS}", r.base()))
}

enum Part {
    Statuses(Vec<Status>),
    Conflicts(Option<usize>),
    Stat(Vec<StatEntry>),
    Activity(Vec<Activity>),
}

const MAX_PAGES: usize = 40;

/// Whether the history has anything to say: a comment, or someone's approval or change request.
fn needs_activity(pr: &PrJson) -> bool {
    pr.comment_count > 0
        || pr
            .participants
            .iter()
            .any(|p| p.approves() || p.requests_changes())
}

/// Reads what the pull request object lacks, all calls at once. A pull request with no
/// comments and no approvals skips the history call.
fn fetch_extras(ws: &str, repo: &str, pr: &PrJson) -> Result<Extras, String> {
    let base = format!("repositories/{ws}/{repo}/pullrequests/{}", pr.id);
    let mut wanted = vec!["statuses", "conflicts", "diffstat"];
    if needs_activity(pr) {
        wanted.push("activity");
    }
    let parts = parallel_map(&wanted, wanted.len(), |what| match *what {
        "statuses" => pages(
            &format!("{base}/statuses?pagelen=100&fields=next,values.state,values.commit.hash"),
            MAX_PAGES,
        )
        .map(Part::Statuses),
        // A failed conflict check is "unknown", which holds a pull request back, not a failure.
        "conflicts" => Ok(Part::Conflicts(
            get::<Page<Value>>(&format!("{base}/conflicts"))
                .ok()
                .map(|p| p.values.len()),
        )),
        "diffstat" => pages(
            &format!(
                "{base}/diffstat?pagelen=500&fields=next,values.lines_added,values.lines_removed"
            ),
            MAX_PAGES,
        )
        .map(Part::Stat),
        _ => pages(
            &format!("{base}/activity?pagelen=50&fields={ACTIVITY_FIELDS}"),
            MAX_PAGES,
        )
        .map(Part::Activity),
    });
    let mut extras = Extras::default();
    for part in parts {
        match part?? {
            Part::Statuses(s) => extras.statuses = s,
            Part::Conflicts(c) => extras.conflicts = c,
            Part::Stat(s) => extras.stat = s,
            Part::Activity(a) => extras.activity = a,
        }
    }
    Ok(extras)
}

/// One pull request with everything the classifier needs.
pub fn fetch_one(r: &BbRef) -> Result<Pr, String> {
    let pr = fetch_summary(r)?;
    let extras = fetch_extras(&r.workspace, &r.repo, &pr)?;
    Ok(build(&r.workspace, &r.repo, pr, extras))
}

/// The pull request without its extras: enough to title and attribute a diff.
pub fn fetch_light(r: &BbRef) -> Result<Pr, String> {
    Ok(light(&r.workspace, &r.repo, fetch_summary(r)?))
}

/// The description the author wrote, as markdown. Empty when there is none.
pub fn fetch_description(r: &BbRef) -> Result<String, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Described {
        #[serde(deserialize_with = "null_as_default")]
        description: String,
    }
    get::<Described>(&format!("{}?fields=description", r.base())).map(|d| d.description)
}

pub fn fetch_diff(r: &BbRef) -> DiffFetch {
    diff_fetch(api(&format!("{}/diff", r.base())))
}

/// An open pull request found by a listing, with the workspace and repository it came from.
pub struct Listed {
    pub workspace: String,
    pub repo: String,
    pub pr: PrJson,
}

/// Every open pull request of each repository, one call per fifty. The listing carries
/// participants when asked for them by `fields`, so no pull request is read twice.
pub fn list_open(repos: &[(String, String)]) -> Result<Vec<Listed>, String> {
    let found = parallel_map(repos, repos.len(), |(ws, repo)| {
        pages::<PrJson>(
            &format!(
                "repositories/{ws}/{repo}/pullrequests?state=OPEN&pagelen=50&fields=next,{}",
                prefixed(PR_FIELDS)
            ),
            MAX_PAGES,
        )
    });
    let mut out = Vec::new();
    for ((ws, repo), prs) in repos.iter().zip(found) {
        out.extend(prs??.into_iter().map(|pr| Listed {
            workspace: ws.clone(),
            repo: repo.clone(),
            pr,
        }));
    }
    Ok(out)
}

/// `fields` for a listing names each field under `values.`.
fn prefixed(fields: &str) -> String {
    fields
        .split(',')
        .map(|f| format!("values.{f}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Reads the extras of each listed pull request a few at a time. One failure fails the
/// call, so a caller never takes a partial answer for the whole list.
pub fn fetch_details(listed: Vec<Listed>) -> Result<Vec<Pr>, String> {
    let extras = parallel_map(&listed, 6, |l| fetch_extras(&l.workspace, &l.repo, &l.pr));
    listed
        .into_iter()
        .zip(extras)
        .map(|(l, e)| Ok(build(&l.workspace, &l.repo, l.pr, e??)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::{classify, Turn};
    use serde_json::json;

    const AUTHOR: &str = "acct:ana";
    const ME: &str = "acct:ben";
    const HEAD: &str = "cccccccccccc";

    fn user(id: &str, name: &str) -> Value {
        json!({"account_id": id, "display_name": name, "nickname": name})
    }

    fn participant(id: &str, name: &str, approved: bool, state: Option<&str>) -> Value {
        json!({"user": user(id, name), "approved": approved, "state": state, "participated_on": null})
    }

    fn pr_with(participants: Vec<Value>, comments: u64, tasks: u64) -> PrJson {
        serde_json::from_value(json!({
            "id": 7, "title": "Add a thing", "draft": false,
            "created_on": "2026-01-02T03:04:05.678901+00:00",
            "comment_count": comments, "task_count": tasks,
            "author": user(AUTHOR, "Ana Roe"),
            "source": {"commit": {"hash": HEAD}},
            "links": {"html": {"href": "https://bitbucket.org/ws/repo/pull-requests/7"}},
            "participants": participants,
        }))
        .unwrap()
    }

    fn update(date: &str, hash: &str) -> Activity {
        serde_json::from_value(
            json!({"update": {"date": date, "source": {"commit": {"hash": hash}}}}),
        )
        .unwrap()
    }

    fn event(kind: &str, date: &str, id: &str, name: &str) -> Activity {
        serde_json::from_value(json!({ kind: {"date": date, "user": user(id, name)} })).unwrap()
    }

    fn comment(date: &str, id: &str, parent: bool, resolution: Value, deleted: bool) -> Activity {
        let mut c = json!({"created_on": date, "user": user(id, "X"), "deleted": deleted,
                           "pending": false, "resolution": resolution});
        if parent {
            c["parent"] = json!({"id": 1});
        }
        serde_json::from_value(json!({"comment": c})).unwrap()
    }

    fn status(state: &str) -> Status {
        serde_json::from_value(
            json!({"state": state, "commit": {"hash": format!("{HEAD}ffffffff")}}),
        )
        .unwrap()
    }

    fn mapped(pr: PrJson, extras: Extras) -> Pr {
        build("ws", "repo", pr, extras)
    }

    fn clean() -> Extras {
        Extras {
            statuses: vec![status("SUCCESSFUL")],
            conflicts: Some(0),
            ..Extras::default()
        }
    }

    #[test]
    fn reads_both_bitbucket_reference_forms() {
        let want = BbRef {
            workspace: "ws".into(),
            repo: "repo".into(),
            number: 7,
        };
        assert_eq!(
            parse_ref("https://bitbucket.org/ws/repo/pull-requests/7"),
            Ok(want.clone())
        );
        assert_eq!(
            parse_ref("https://bitbucket.org/ws/repo/pull-requests/7/diff?w=1#x"),
            Ok(want.clone())
        );
        assert_eq!(parse_ref("bb:ws/repo#7"), Ok(want));
    }

    #[test]
    fn refuses_references_it_cannot_place_or_that_could_bend_a_path() {
        for bad in [
            "bb:ws/repo",
            "bb:repo#7",
            "bb:ws/repo#x",
            "bb:ws/../x#7",
            "https://bitbucket.org/ws/repo/issues/7",
            "https://bitbucket.org/ws/re po/pull-requests/7",
        ] {
            assert!(parse_ref(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_bitbucket_forms_are_taken_as_bitbucket() {
        assert!(is_ref("bb:ws/repo#7") && is_ref("https://bitbucket.org/ws/repo/pull-requests/7"));
        for github in ["https://github.com/o/r/pull/7", "o/r#7", "r#7"] {
            assert!(!is_ref(github));
        }
        assert!(
            crate::github::parse_ref("https://bitbucket.org/ws/repo/pull-requests/7", "").is_err()
        );
    }

    #[test]
    fn reads_the_settings() {
        assert_eq!(
            parse_repos("ws/a, ws/b,,"),
            Ok(vec![("ws".into(), "a".into()), ("ws".into(), "b".into())])
        );
        assert!(parse_repos("justname").is_err());
        assert_eq!(parse_team(" a:1 ,b:2,"), vec!["a:1", "b:2"]);
    }

    #[test]
    fn a_pull_request_with_an_approval_is_approved_and_the_approval_is_at_its_head() {
        let pr = pr_with(
            vec![participant("acct:cy", "Cy Wu", true, Some("approved"))],
            0,
            0,
        );
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:04:05.1+00:00", HEAD),
                event(
                    "approval",
                    "2026-01-02T05:00:00.1+00:00",
                    "acct:cy",
                    "Cy Wu",
                ),
            ],
            ..clean()
        };
        let p = mapped(pr, extras);
        assert_eq!(p.decision, "APPROVED");
        assert_eq!(p.approved_by, vec!["Cy Wu"]);
        assert_eq!(p.reviews.len(), 1);
        assert_eq!(
            (p.reviews[0].state.as_str(), p.reviews[0].commit.as_str()),
            ("APPROVED", HEAD)
        );
        assert_eq!(p.reviews[0].author_id, "acct:cy");
        assert_eq!(
            (p.forge, p.head.as_str(), p.created.as_str()),
            (Forge::Bitbucket, HEAD, "2026-01-02T03:04:05Z")
        );
        assert_eq!(classify(p, AUTHOR).turn, Turn::Merge);
    }

    #[test]
    fn a_change_request_on_an_older_commit_is_the_reviewers_turn() {
        let pr = pr_with(
            vec![participant(
                "acct:cy",
                "Cy Wu",
                false,
                Some("changes_requested"),
            )],
            1,
            0,
        );
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", "aaaaaaaaaaaa"),
                event(
                    "changes_requested",
                    "2026-01-02T04:00:00.1+00:00",
                    "acct:cy",
                    "Cy Wu",
                ),
                update("2026-01-02T06:00:00.1+00:00", HEAD),
            ],
            ..clean()
        };
        let p = mapped(pr, extras);
        assert_eq!(p.decision, "CHANGES_REQUESTED");
        assert_eq!(p.changes_requested.len(), 1);
        assert_eq!(p.changes_requested[0].commit, "aaaaaaaaaaaa");
        let item = classify(p, AUTHOR);
        assert_eq!(
            (item.turn, item.reason_code),
            (Turn::WaitReview, "changes-request-stale")
        );
        assert_eq!(item.blocked_by, vec!["Cy Wu"]);
    }

    #[test]
    fn a_change_request_at_the_head_is_the_authors_turn() {
        let pr = pr_with(
            vec![participant(
                "acct:cy",
                "Cy Wu",
                false,
                Some("changes_requested"),
            )],
            0,
            0,
        );
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", HEAD),
                event(
                    "changes_requested",
                    "2026-01-02T04:00:00.1+00:00",
                    "acct:cy",
                    "Cy Wu",
                ),
            ],
            ..clean()
        };
        let item = classify(mapped(pr, extras), AUTHOR);
        assert_eq!(
            (item.turn, item.reason_code),
            (Turn::Fix, "changes-requested")
        );
    }

    #[test]
    fn a_change_request_missing_from_the_history_falls_back_to_the_participants_timestamp() {
        let mut p = participant("acct:cy", "Cy Wu", false, Some("changes_requested"));
        p["participated_on"] = json!("2026-01-02T04:00:00.1+00:00");
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", "aaaaaaaaaaaa"),
                update("2026-01-02T06:00:00.1+00:00", HEAD),
            ],
            ..clean()
        };
        let mapped = mapped(pr_with(vec![p], 0, 0), extras);
        assert_eq!(mapped.changes_requested[0].commit, "aaaaaaaaaaaa");
    }

    #[test]
    fn ci_follows_the_statuses_of_the_head() {
        let ci = |states: &[&str]| {
            let s: Vec<Status> = states.iter().map(|s| status(s)).collect();
            ci_state(&s, HEAD)
        };
        assert_eq!(ci(&[]), "");
        assert_eq!(ci(&["SUCCESSFUL", "SUCCESSFUL"]), "SUCCESS");
        assert_eq!(ci(&["SUCCESSFUL", "FAILED"]), "FAILURE");
        assert_eq!(ci(&["INPROGRESS", "STOPPED"]), "FAILURE");
        assert_eq!(ci(&["SUCCESSFUL", "INPROGRESS"]), "PENDING");
        let old: Status = serde_json::from_value(
            json!({"state": "FAILED", "commit": {"hash": "bbbbbbbbbbbbffff"}}),
        )
        .unwrap();
        assert_eq!(ci_state(&[old], HEAD), "");
    }

    #[test]
    fn a_failed_build_sends_the_pr_back_to_its_author() {
        let extras = Extras {
            statuses: vec![status("FAILED")],
            ..clean()
        };
        let item = classify(mapped(pr_with(vec![], 0, 0), extras), AUTHOR);
        assert_eq!((item.turn, item.reason_code), (Turn::Fix, "ci-red"));
    }

    #[test]
    fn an_unresolved_thread_and_an_open_task_both_count() {
        let pr = pr_with(vec![], 4, 1);
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", HEAD),
                comment(
                    "2026-01-02T04:00:00.1+00:00",
                    "acct:cy",
                    false,
                    json!({}),
                    false,
                ),
                // Resolved, deleted, a reply and the author's own note do not count.
                comment(
                    "2026-01-02T04:01:00.1+00:00",
                    "acct:cy",
                    false,
                    json!({"type": "comment_resolution"}),
                    false,
                ),
                comment(
                    "2026-01-02T04:02:00.1+00:00",
                    "acct:cy",
                    false,
                    json!({}),
                    true,
                ),
                comment(
                    "2026-01-02T04:03:00.1+00:00",
                    "acct:ana",
                    true,
                    json!(null),
                    false,
                ),
                comment(
                    "2026-01-02T04:04:00.1+00:00",
                    AUTHOR,
                    false,
                    json!({}),
                    false,
                ),
            ],
            ..clean()
        };
        let p = mapped(pr, extras);
        assert_eq!(p.open_threads, 2);
        let item = classify(p, AUTHOR);
        assert_eq!((item.turn, item.reason_code), (Turn::Fix, "open-threads"));
    }

    #[test]
    fn a_conflict_maps_to_the_three_values_the_classifier_reads() {
        let with = |c: Option<usize>| {
            mapped(
                pr_with(vec![], 0, 0),
                Extras {
                    conflicts: c,
                    ..clean()
                },
            )
        };
        assert_eq!(with(Some(0)).mergeable, "MERGEABLE");
        assert_eq!(with(Some(2)).mergeable, "CONFLICTING");
        assert_eq!(with(None).mergeable, "UNKNOWN");
        let item = classify(with(Some(1)), AUTHOR);
        assert_eq!((item.turn, item.reason_code), (Turn::Fix, "conflicts"));
    }

    #[test]
    fn a_review_before_a_push_is_at_the_old_head_and_one_after_is_at_the_head() {
        let pr = pr_with(vec![], 2, 0);
        // The history comes in no fixed order.
        let extras = Extras {
            activity: vec![
                comment(
                    "2026-01-02T08:00:00.1+00:00",
                    ME,
                    false,
                    json!({"type": "comment_resolution"}),
                    false,
                ),
                update("2026-01-02T06:00:00.1+00:00", HEAD),
                comment(
                    "2026-01-02T04:00:00.1+00:00",
                    ME,
                    false,
                    json!({"type": "comment_resolution"}),
                    false,
                ),
                update("2026-01-02T03:00:00.1+00:00", "aaaaaaaaaaaa"),
            ],
            ..clean()
        };
        let p = mapped(pr.clone(), extras);
        assert_eq!(p.reviews.len(), 1);
        assert_eq!(p.reviews[0].commit, HEAD);
        assert_eq!(classify(p, ME).reason_code, "reviewed-at-head");

        let before_push = Extras {
            activity: vec![
                update("2026-01-02T06:00:00.1+00:00", HEAD),
                comment(
                    "2026-01-02T04:00:00.1+00:00",
                    ME,
                    false,
                    json!({"type": "comment_resolution"}),
                    false,
                ),
                update("2026-01-02T03:00:00.1+00:00", "aaaaaaaaaaaa"),
            ],
            ..clean()
        };
        let item = classify(mapped(pr, before_push), ME);
        assert_eq!(
            (item.turn, item.reason_code),
            (Turn::Rereview, "head-moved")
        );
        assert_eq!(item.last_reviewed_sha.as_deref(), Some("aaaaaaaaaaaa"));
        assert!(item.compare.unwrap().contains("/branches/compare/"));
    }

    #[test]
    fn people_with_the_same_name_are_told_apart_by_account_id() {
        let pr = pr_with(vec![], 2, 0);
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", HEAD),
                event(
                    "approval",
                    "2026-01-02T04:00:00.1+00:00",
                    "acct:other",
                    "Ben Fox",
                ),
            ],
            ..clean()
        };
        let p = mapped(pr, extras);
        // The viewer is another "Ben Fox" and has not reviewed.
        assert_eq!(classify(p, ME).reason_code, "no-review");
    }

    #[test]
    fn a_withdrawn_approval_does_not_count_as_a_review() {
        let pr = pr_with(vec![participant("acct:cy", "Cy Wu", false, None)], 0, 0);
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", HEAD),
                event(
                    "approval",
                    "2026-01-02T04:00:00.1+00:00",
                    "acct:cy",
                    "Cy Wu",
                ),
            ],
            ..clean()
        };
        let p = mapped(pr, extras);
        assert_eq!(p.decision, "REVIEW_REQUIRED");
        assert!(p.reviews.is_empty() && p.approved_by.is_empty());
    }

    #[test]
    fn the_authors_own_comments_are_not_reviews() {
        let pr = pr_with(vec![], 1, 0);
        let extras = Extras {
            activity: vec![
                update("2026-01-02T03:00:00.1+00:00", HEAD),
                comment(
                    "2026-01-02T04:00:00.1+00:00",
                    AUTHOR,
                    false,
                    json!({}),
                    false,
                ),
            ],
            ..clean()
        };
        assert!(mapped(pr, extras).reviews.is_empty());
    }

    #[test]
    fn totals_come_from_the_diffstat() {
        let stat: Vec<StatEntry> = serde_json::from_value(json!([
            {"lines_added": 3, "lines_removed": 1}, {"lines_added": 10, "lines_removed": 0}
        ]))
        .unwrap();
        let p = mapped(pr_with(vec![], 0, 0), Extras { stat, ..clean() });
        assert_eq!(
            (p.additions, p.deletions, p.changed_files),
            (13, 1, Some(2))
        );
    }

    #[test]
    fn a_nickname_with_spaces_never_decides_who_someone_is() {
        let u: User = serde_json::from_value(json!({"account_id": null, "uuid": "{u-1}", "display_name": "Ana Roe", "nickname": "Ana R"})).unwrap();
        assert_eq!((u.id(), u.name()), ("{u-1}", "Ana Roe"));
    }

    #[test]
    fn teammates_ready_prs_and_the_viewers_own_are_wanted() {
        let team = vec![AUTHOR.to_string()];
        let mut pr = pr_with(vec![], 0, 0);
        assert!(wanted(&pr, ME, &team));
        pr.draft = true;
        assert!(!wanted(&pr, ME, &team));
        assert!(wanted(&pr, AUTHOR, &[]));
        assert!(!wanted(&pr_with(vec![], 0, 0), ME, &[]));
    }

    #[test]
    fn a_diff_fetch_sorts_the_failure_once() {
        assert!(matches!(diff_fetch(Ok("d".into())), DiffFetch::Text(t) if t == "d"));
        assert!(matches!(
            diff_fetch(Err("bb api x: Diff too large".to_lowercase())),
            DiffFetch::TooLarge(_)
        ));
        assert!(matches!(
            diff_fetch(Err("bb api x: HTTP 555".into())),
            DiffFetch::TooLarge(_)
        ));
        assert!(matches!(
            diff_fetch(Err("bb api x: Not Found".into())),
            DiffFetch::Failed(_)
        ));
    }

    #[test]
    fn the_history_call_is_skipped_when_nobody_has_acted() {
        assert!(!needs_activity(&pr_with(
            vec![participant("acct:cy", "Cy Wu", false, None)],
            0,
            0
        )));
        assert!(needs_activity(&pr_with(vec![], 1, 0)));
        assert!(needs_activity(&pr_with(
            vec![participant("acct:cy", "Cy Wu", true, None)],
            0,
            0
        )));
    }

    #[test]
    fn a_listing_names_each_field_under_values() {
        assert!(prefixed("id,links.html.href").starts_with("values.id,values.links.html.href"));
    }
}

#[cfg(test)]
mod scratch_tests {
    use super::scratch_file;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn each_call_gets_its_own_private_file() {
        let (a, fa) = scratch_file().unwrap();
        let (b, _fb) = scratch_file().unwrap();
        assert_ne!(a, b);
        assert_eq!(fa.metadata().unwrap().permissions().mode() & 0o077, 0);
        let _ = std::fs::remove_file(a);
        let _ = std::fs::remove_file(b);
    }
}
