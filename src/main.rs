//! prq tells other tools whose turn each open pull request is. It only reads, from GitHub and Bitbucket.
mod bitbucket;
mod classify;
mod describe;
mod diff;
mod facts;
mod github;
mod judge;
mod literals;
mod notes;
mod parallel;
mod report;
mod searchable;
mod shadow;
mod stack;
mod stats;
mod summary;
mod time;
mod units;
mod verdict;
mod watch;

use classify::{classify, Forge, Item, Pr, Turn};
use github::{
    fetch_body, fetch_diff, fetch_extras, fetch_named, fetch_one, fetch_prs, fetch_stats, gh,
    parse_ref, search_authors, team_members, DiffFetch, HEAD_FIELDS, ID_FIELDS,
};
use serde::Serialize;
use std::collections::HashSet;

const USAGE: &str = "usage: prq <command> [flags]

Tells a tool whose turn each open pull request is. Read-only. Output is JSON on stdout.

commands
  list                 every open PR by you and your team (default). With --units, only
                       your own PRs, grouped into stacks
  next                 the one PR the viewer should act on next, or null
  pr <ref>             one PR: a URL, owner/repo#123, or repo#123 with --org. A Bitbucket
                       PR is a URL (https://bitbucket.org/ws/repo/pull-requests/1) or bb:ws/repo#1
  describe <ref>       what one PR changes, read from its diff: areas, symbols, tests,
                       the split of code and tests, and the watch topics it hits, with
                       a summary taken from the PR body
  watch                the team's PRs that hit a watch topic. Open PRs by default,
                       or merged ones with --since
  stats                numbers for the team's PRs merged since a date: hours to first
                       review and to approval, review posts, threads and commits per
                       PR, reverts, and open PRs behind a change request. GitHub only.
  approve <ref>        approve one PR at its head commit, only when its turn is approve.
                       Without --yes it reports what it would do. Exit status 2 when refused.
                       GitHub only: a Bitbucket reference is refused and nothing is called.

shadow approver (GitHub only, records what it would approve, never writes to GitHub)
  run --once           judge each open team PR whose CI finished on a head with no log
                       line yet, and append one line per PR to the log
  shadow replay --since YYYY-MM-DD [--limit N]
                       the same over merged team PRs, newest first. Readiness is not
                       checked, only the change. Default log ~/.local/state/prq/replay.jsonl
  shadow report        compare a log's verdicts with what people did: approvals, hours
                       to approval, code changes after the judged head, reverts and fixes.
                       A later fix PR counts as a follow-up only when it removes or
                       rewrites a code line the judged PR added (tests, docs, comments
                       lines under 20 characters and lines the judged PR added twice do
                       not count), and it names
                       another ticket in its title or none
  judge --diff-file F  ask the judge about one diff file, without GitHub

  Steps per PR: readiness from GitHub, watch topics from the diff, then one model call
  only when no rule already needs a person. The verdict is plain code:
    not-ready      draft, conflicts, mergeable-unknown, ci-red, ci-pending,
                   changes-requested (at head), open-threads, and with wait_hours
                   set: no-review, not-quiet
    needs-human    topic-hit, judge:<key> (a question answered true), judge-failed,
                   judge-off, judge-skipped, diff-too-large, diff-unreadable, no-files,
                   files-incomplete
    would-approve  none of the above
  A not-ready PR is read too. Its line keeps the blockers as reasons and adds risk: the
  needs-human codes that wait behind them, or [] when there are none. The diff of one
  head is read once, and later not-ready lines for that head carry the risk over.
  The judge is set in the watch file ([judge] and [[question]], see watch.example.toml).
  It reads its key from AWS_BEARER_TOKEN_BEDROCK.

flags
  --org ORG            GitHub org to search (env PRQ_ORG)
  --team a,b           logins whose PRs the viewer reviews (env PRQ_TEAM)
  --repos a,b          repositories to scan when GitHub search cannot list an
                       author across the org (env PRQ_REPOS)
  --bitbucket-repos a,b
                       Bitbucket repositories (workspace/repo) that list, next and
                       watch scan, next to GitHub. Without them nothing changes
                       (env PRQ_BITBUCKET_REPOS)
  --bitbucket-team a,b
                       Bitbucket account IDs whose PRs count as the team's
                       (env PRQ_BITBUCKET_TEAM)
  --settle-minutes N   how long a head with no checks sits before it is settled, default 20
                       (env PRQ_SETTLE_MINUTES)
  --review-state DIR   notes kept per PR you review, read in place, never written
                       (env PRQ_REVIEW_STATE). One file per PR, named <repo>-<number>.json,
                       with lastReviewedSha, lastReviewedAt, claimedAt and
                       history: [{posted: bool}]
  --author-state DIR   the same for PRs you wrote (env PRQ_AUTHOR_STATE): lastNudge and
                       lastNudgeSha
  --round-cap N        item.queue becomes capped for a PR the viewer has reviewed N times
                       whose head moved. 0 turns the cap off (env PRQ_ROUND_CAP)
  --named a,b          PRs to treat as asked for: a URL, owner/repo#123 or repo#123.
                       A named PR is never capped, and shows item.requested. list and next
                       include it whoever its author is, even outside --team. One that is
                       closed, merged or missing becomes a warning. run judges it too,
                       so list shows a shadow verdict for it. GitHub only
  --large N            item.large marks a first review of more than N changed lines, default 1500
  --claim-hours N      a claim in the notes older than this is abandoned, default 3
  --nudge-hours N      a PR of yours must wait this long on reviewers before item.nudgeDue, default 0
  --units              list: print your own PRs as units instead of items. Reads the GitHub
                       team members of --gated-teams. --turn and --waiting-on then keep
                       units by their turn
  --gated-teams a,b    team slugs of the org whose review gates a PR (env PRQ_GATED_TEAMS):
                       item.gatedTeams names the ones that were asked or have a member among
                       the reviewers. Needs a token that may list team members; a team that
                       cannot be read stops the run
  --bot-pattern RE     reviewers whose login matches RE count as bots, next to GitHub Apps,
                       so their reviews do not move a PR toward approval (env PRQ_BOT_PATTERN)
  --turn a,b           keep only these turns
  --waiting-on WHO     keep only viewer, reviewer or author
  --table              print a table for a person instead of JSON
  --since YYYY-MM-DD   watch, shadow replay, stats: look at PRs merged on or after this
                       date. stats defaults to seven days ago.
  --append PATH        stats: also append the output as one line to this file
  --all                watch: also list PRs that hit no topic
  --watch-file PATH    watch rules (env PRQ_WATCH_FILE, then ./watch.local.toml,
                       then ~/.config/prq/watch.toml, then built-in defaults)
  --log PATH           shadow log (env PRQ_SHADOW_LOG, then ~/.local/state/prq/shadow.jsonl)
  --limit N            shadow replay: at most N PRs. shadow report: check at most N (300)

output
  list  {\"viewer\": login, \"items\": [item]}     next, pr  item or null
  item.forge       github | bitbucket. On Bitbucket, people are compared by account ID
                   (item.authorId, reviews[].authorId) and item.repo is the repository name
  Bitbucket is read through the `bb` CLI, with GET requests only. Its pull requests have no
  review objects, so a review is a person's latest approval, change request or comment, and
  its commit is the head at that moment, read from the history.
  watch --since does not cover Bitbucket, whose listing has no merge date.
  run --once covers Bitbucket too. shadow replay and shadow report do not, for the same reason.
  describe  {forge, repo, number, title, author, url, head, summary, stack, files, additions, deletions,
             split, areas, symbols, testsAdded, testsEdited, literals, claim, topics, watch}
            summary: the first real paragraph of the PR body (the description on Bitbucket),
            one or two sentences of at most 300 characters, links cut to their text. Headings,
            template prompts, stack notes and checklists are skipped. null when the body has
            nothing else, or cannot be read (a warning goes to stderr).
            stack: {position (such as 2/3), base (a base branch that is not a trunk), below
            (the pull request on that branch), notes (what the body says about related pull
            requests, three at most)}, left out when empty.
            symbols: {added, removed, changed, edited, more}   changed: the declaration line
            itself changed, with before and after on the first six when one line of each
            declares the name.
            edited: only lines inside it changed, comments not counted.
            testsAdded, testsEdited: test names, or titles such as it('...'), without helpers.
            literals: {values, errors, keys} from code files, left out when empty.
            values: [{file, before, after, line}] a number or string that changed on a line
            that is otherwise the same. errors, keys: {added, removed} error names, and
            strings or atoms shaped like a key or flag, that the change starts or stops using.
  watch     {\"checked\": n, \"items\": [{forge, repo, number, title, author, url, additions,
             deletions, topics}]}   topics: [{name, files, evidence: [{file, line?}]}]
  run, shadow replay
            {checked, skipped, judged, verdicts: {verdict: n}, reasons: {code: n},
             judgeFailures, inputTokens, outputTokens, log}
  log line  {time, source (run|replay), repo, number, url, title, author, head, verdict,
             reasons, risk: [code] | null, topics, judge: {answers: {key: bool}, runs, votes: {key: n}
             (how many of the runs said yes), evidence, summary} | null,
             judgeError, model, inputTokens, outputTokens, judgeRetries (calls sent again after
             a throttle or network error), judgeSeconds, rules (hash of the rule file)}
  shadow report
            {log, entries, checked, unchecked, followUpScanCapped,
             followUpsUnread (fixes counted because a diff could not be read),
             verdicts: {verdict: {count, merged, humanApproved, approvedNoFurtherCommits,
                        approvedNoFurtherCommitsShare, withFollowUp, changedAfter,
                        medianHoursToApproval}},
            A pull request is scored on its first would-approve head, or its last line when
            it has none. A moved head is read again, so a rebase is not a code change.
             wouldApproveFollowUps: [{url, by: [url], lines: [\"path: reworked line\"]}]}
  judge     {model, judge: {answers, evidence, summary} | null, error, inputTokens,
             outputTokens, retries, seconds}
  item.turn        approve | re-review | review | fix | merge   (viewer acts)
                   wait-approval | wait-review                  (a reviewer acts)
                   wait-author | draft                          (the author acts)
  item.waitingOn   viewer | reviewer | author
  item.reasonCode  draft | conflicts | ci-red | ci-pending | changes-requested | open-threads
                   approved | no-review | head-moved | reviewed-at-head | threads-answered
                   (open threads are all that holds the PR and the author wrote last on each)
                   changes-request-stale
                   rebased (approve: only a rebase or a merge of the base moved the head since
                   your review, so its change against the base is the one you reviewed)
  item.blockedBy   reviewers whose change request still blocks the merge
    item.mergeState  GitHub's verdict (CLEAN, BLOCKED, BEHIND, DIRTY, UNSTABLE). Only `prq pr` returns it:
                   it is slow to compute, so `list` and `next` leave it out
  item.lastReviewedSha, item.compare   set on re-review: review only that diff
  item.sinceReview  on a GitHub re-review, the files whose change against the base differs from the
                   one you reviewed: [{path, lines, newLines: [[first, last]]}]. lines counts both
                   sides, newLines are head lines you have not seen. A rebase alone adds nothing here
  item.threadsSinceReview  with sinceReview, when the PR has review threads: {changed, outdated,
                   unplaced, unchanged, resolvedUnchanged}. It counts open threads, and resolved ones
                   started on the reviewed commit or after the review. changed: a new line within 5
                   lines. outdated: GitHub says its code changed. unplaced: on a removed line.
                   unchanged and resolvedUnchanged name the threads with nothing new near them as
                   \"path:line\". A resolved one there was resolved without a change near it
  item.shadow      {verdict, reasons} from the shadow log, when it has a line for this head
                   plus risk on a not-ready head whose diff was read ([] means only the blockers)
  item.stackBelow  the number of your open PR this one is stacked on (its base is that PR's branch)
  item.stackBottom the lowest PR of the stack, on every PR in a stack of two or more
  item.waitingHours, item.nudgeTo, item.nudgeDue   on your own PRs. nudgeDue: waiting on a
                   human, checks green, someone has something new to read or only an
                   approval is missing (waitsOnApproval), and the last nudge in the notes is
                   a day old or a person reviewed after it and the PR got work of its own
  item.freshReviewers   reviewers whose latest review covers the head: the PR has no commit of
                   its own after it. A merge from the base or from a lower PR of a stack is
                   not work, so nudgeTo and nudgeDue ignore it too
  item.waitsOnApproval  on your own PRs that are not drafts: every reviewer has seen the head,
                   none asks for changes, and GitHub has no approval yet
  item.threadsWaitingOnMe  on your own PRs: unresolved review threads whose last comment is by
                   a person other than you (a bot does not count). It does not change the turn
  item.threadsWaitingOnAuthor  on other people's PRs: unresolved review threads whose last
                   comment is by a person other than the author (a bot does not count)
  item.threadsAnsweredByAuthor  on other people's PRs: unresolved review threads whose last
                   comment is by the author, so a reviewer has the next move
  item.gatedTeams  the --gated-teams slugs that were asked for a review or have a reviewer
  item.queue       other people's open PRs: new | updated, or why it is skipped: wip | claimed |
                   seen | settling | capped. item.rank orders the new and updated ones,
                   item.large and item.requested are set only when true
  list --units  {\"viewer\": login, \"units\": [unit]}, ordered by turn, then size. A unit is one of
                   your PRs or a stack of them, bottom first (a PR whose base is another of
                   your open PRs' branches sits on it). Two PRs on one PR are listed newest first
  unit.members     the items, bottom first    unit.bottom   the number of the lowest one
  unit.blocker     the lowest member that is not ready to merge, or null
  unit.turn        the turn of the blocker, or merge when every member is ready
                   unit.waitingOn is its waitingOn, and unit.waitingHours is the blocker's
  unit.mergeableNow  members that can land now, in order: the ready ones from the bottom
                   up to the blocker. Empty when the bottom is not ready
  unit.nudgeDue    numbers of the members with a nudge due
  unit.oldestDays, unit.totalSize, unit.threadsWaitingOnMe, unit.gatedTeams  summed or joined
                   over the members
  item.rounds, item.claimedAt, item.lastNudge, item.lastNudgeSha   from the notes, when set
  item.settled     true once the head's checks have finished. A head with no checks at all
                   settles after --settle-minutes. Pending checks never settle
  item.headCommittedAt   when the head commit was made (GitHub)

exit status: 0 on success, 1 on error (message on stderr)";

#[derive(Serialize)]
struct Listing<'a> {
    viewer: &'a str,
    items: &'a [Item],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    warnings: &'a [String],
}

#[derive(Serialize)]
struct UnitListing<'a> {
    viewer: &'a str,
    units: &'a [units::Unit],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    warnings: &'a [String],
}

/// Reads the members of each gated team. A team that cannot be read stops the run: without it a gated PR would look free.
fn load_gated(org: &str, slugs: &str, settings: &mut facts::Settings) -> Result<(), String> {
    let slugs: Vec<&str> = slugs
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let members =
        parallel::parallel_map(&slugs, slugs.len().max(1), |slug| team_members(org, slug));
    for (slug, members) in slugs.iter().zip(members) {
        settings.gated.push(facts::GatedTeam {
            slug: slug.to_string(),
            members: members??,
        });
    }
    Ok(())
}

fn age(created: &str) -> String {
    let now = time::now_secs();
    match time::epoch(created) {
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
    forge: Forge,
    repo: &'a str,
    number: u64,
    title: &'a str,
    author: &'a str,
    url: &'a str,
    head: &'a str,
    /// The first real paragraph of the PR body, or null when the body says nothing of its own.
    summary: Option<String>,
    /// Left out when nothing ties the pull request to another one.
    #[serde(skip_serializing_if = "stack::Stack::is_empty")]
    stack: stack::Stack,
    #[serde(flatten)]
    facts: describe::Description,
}

#[derive(Serialize)]
struct Watched {
    forge: Forge,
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

/// The diff of a PR from whichever forge holds it.
fn fetch_pr_diff(org: &str, pr: &Pr) -> DiffFetch {
    match pr.forge {
        Forge::Github => fetch_diff(org, &pr.repo, pr.number),
        Forge::Bitbucket => match bitbucket::parse_ref(&pr.url) {
            Ok(r) => bitbucket::fetch_diff(&r),
            Err(e) => DiffFetch::Failed(e),
        },
    }
}

/// Fetches the diffs a few at a time, because one `gh` call per PR is slow in series.
/// A diff its forge refuses as too large skips that PR and names it in the warnings.
fn watch_prs(
    org: &str,
    prs: Vec<Pr>,
    rules: &watch::Rules,
    all: bool,
) -> Result<WatchList, String> {
    let results = parallel::parallel_map(&prs, 8, |pr| fetch_pr_diff(org, pr));
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    for (pr, r) in prs.iter().zip(results) {
        let files = match r? {
            DiffFetch::TooLarge(_) => {
                let forge = match pr.forge {
                    Forge::Github => "GitHub",
                    Forge::Bitbucket => "Bitbucket",
                };
                warnings.push(format!(
                    "skipped {}: {forge} refused its diff as too large",
                    pr.url
                ));
                continue;
            }
            fetched => fetched.files()?,
        };
        let topics = rules.hits(&files);
        if all || !topics.is_empty() {
            let (additions, deletions) = match pr.forge {
                Forge::Github => (pr.additions, pr.deletions),
                // The Bitbucket listing has no line counts, and the diff is already in hand.
                Forge::Bitbucket => (
                    files.iter().map(|f| f.added.len() as u64).sum(),
                    files.iter().map(|f| f.removed.len() as u64).sum(),
                ),
            };
            items.push(Watched {
                forge: pr.forge,
                repo: pr.repo.clone(),
                number: pr.number,
                title: pr.title.clone(),
                author: pr.author.clone(),
                url: pr.url.clone(),
                additions,
                deletions,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JudgeOut {
    model: String,
    judge: Option<judge::Answers>,
    error: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    retries: u64,
    seconds: f64,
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
        retries: 0,
        seconds: 0.0,
    };
    let text = rules.judge_input(&text, &diff::parse(&text));
    if !j.fits(&text) {
        out.error = Some("diff too large".into());
        return Ok(out);
    }
    let asked = j.ask(&text, &shadow::bedrock_token(rules)?)?;
    out.input_tokens = asked.input_tokens;
    out.output_tokens = asked.output_tokens;
    out.retries = asked.retries;
    out.seconds = (asked.seconds * 10.0).round() / 10.0;
    match asked.result {
        Ok(a) => out.judge = Some(a),
        Err(e) => out.error = Some(e),
    }
    Ok(out)
}

fn print_warnings(warnings: &[String]) {
    for w in warnings {
        eprintln!("prq: warning: {w}");
    }
}

fn to_json<T: Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

/// Why `approve` will not touch this reference, if it will not. Approving is GitHub only.
fn approve_refusal(r: &str) -> Option<String> {
    bitbucket::is_ref(r).then(|| {
        "approve works on GitHub pull requests only. prq never writes to Bitbucket, and nothing was called".to_string()
    })
}

fn github_viewer() -> Result<String, String> {
    Ok(gh(&["api", "user", "-q", ".login"])?.trim().to_string())
}

/// Attaches the local notes to a GitHub pull request. Notes are keyed by GitHub repository name.
fn noted(
    mut pr: Pr,
    dirs: &notes::Dirs,
    settings: &facts::Settings,
    warnings: &mut Vec<String>,
) -> Pr {
    if pr.forge == Forge::Github {
        pr.notes = dirs.load(&pr.repo, pr.number, warnings);
        if let Some(bots) = &settings.bots {
            pr.mark_bots(bots);
        }
    }
    pr
}

/// The named GitHub PRs that `have` does not hold, as owner, repo and number, in a fixed order.
/// A Bitbucket reference has a `:` in its owner and is left for the Bitbucket scan.
fn missing_named(named: &HashSet<String>, have: &[Pr]) -> Vec<(String, String, u64)> {
    let held: HashSet<String> = have
        .iter()
        .filter(|p| p.forge == Forge::Github)
        .filter_map(|p| facts::key(&p.url))
        .map(|k| k.to_lowercase())
        .collect();
    let mut missing: Vec<_> = named
        .iter()
        .filter(|k| !held.contains(&k.to_lowercase()))
        .filter_map(|k| parse_ref(k, "").ok())
        .filter(|(owner, _, _)| !owner.contains(':'))
        .collect();
    missing.sort();
    missing
}

/// Adds the PRs fetched by name to `prs`. One that cannot be listed, because it is closed,
/// merged or missing, becomes a warning instead of an error, and a repeat is added once.
fn add_named(
    prs: &mut Vec<Pr>,
    asked: &[(String, String, u64)],
    fetched: Vec<Result<Result<Pr, String>, String>>,
    warnings: &mut Vec<String>,
) {
    for ((owner, repo, number), got) in asked.iter().zip(fetched) {
        match got.and_then(|r| r) {
            Ok(pr) if prs.iter().any(|p| p.url == pr.url) => {}
            Ok(pr) => prs.push(pr),
            Err(e) => warnings.push(format!("named PR {owner}/{repo}#{number} skipped: {e}")),
        }
    }
}

/// Adds the facts that need the clock and the settings to a freshly classified item.
fn finish(
    item: Item,
    settings: &facts::Settings,
    me: &str,
    verdicts: &std::collections::HashMap<String, shadow::Note>,
) -> Item {
    let mut items = [item];
    facts::apply(&mut items, settings, me, time::now_secs());
    shadow::annotate(&mut items, verdicts);
    let [item] = items;
    item
}

/// The commit a GitHub re-review would start from, when the head may still hold the same change.
fn reviewed_to_check(i: &Item) -> Option<&str> {
    if i.turn != Turn::Rereview || i.pr.forge != Forge::Github || i.pr.base.is_empty() {
        return None;
    }
    i.last_reviewed_sha.as_deref()
}

/// What two diffs of a re-review said: the change is the reviewed one, or these files differ.
enum SinceReview {
    Same(String),
    Changed(Vec<diff::Since>),
}

/// Reads what changed since the review for each GitHub re-review. A head that only a rebase or
/// a merge of the base moved is classified again. A diff that cannot be read keeps the re-review as it is.
fn check_since_review(items: Vec<Item>, me: &str) -> Vec<Item> {
    let checks = parallel::parallel_map(&items, 4, |i| {
        let sha = reviewed_to_check(i)?;
        let (owner, name, number) = parse_ref(&i.pr.url, "").ok()?;
        let then = github::fetch_diff_at(&owner, &name, &i.pr.base, sha)
            .files()
            .ok()?;
        let now = fetch_diff(&owner, &name, number).files().ok()?;
        let since = diff::since_review(&then, &now);
        Some(if since.is_empty() {
            SinceReview::Same(sha.to_string())
        } else {
            SinceReview::Changed(since)
        })
    });
    items
        .into_iter()
        .zip(checks)
        .map(|(mut item, check)| match check.ok().flatten() {
            Some(SinceReview::Same(sha)) => classify(
                Pr {
                    same_change_as: Some(sha),
                    ..item.pr
                },
                me,
            ),
            Some(SinceReview::Changed(files)) => {
                if let Some(seen) = classify::last_review(&item.pr, me) {
                    if !item.pr.thread_spots.is_empty() {
                        item.threads_since_review =
                            classify::threads_since(&item.pr.thread_spots, &files, &seen);
                    }
                }
                item.since_review = Some(files);
                item
            }
            None => item,
        })
        .collect()
}

fn show(item: &Item, table: bool) -> Result<(), String> {
    if table {
        print_table(std::slice::from_ref(item));
    } else {
        println!("{}", to_json(item)?);
    }
    Ok(())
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
    let mut bb_repos = std::env::var("PRQ_BITBUCKET_REPOS").unwrap_or_default();
    let mut bb_team = std::env::var("PRQ_BITBUCKET_TEAM").unwrap_or_default();
    let (mut turns, mut waiting_on, mut table) = (Vec::<String>::new(), None::<String>, false);
    let mut pr_ref = None;
    let mut yes = false;
    let (mut since, mut watch_file, mut all) = (None::<String>, None::<String>, false);
    let (mut once, mut log, mut limit, mut diff_file) =
        (false, None::<String>, None::<usize>, None::<String>);
    let mut sub = None::<String>;
    let (mut units, mut gated) = (false, std::env::var("PRQ_GATED_TEAMS").unwrap_or_default());
    let mut settings = facts::Settings::default();
    let mut named = Vec::<String>::new();
    let mut bot_pattern = std::env::var("PRQ_BOT_PATTERN")
        .ok()
        .filter(|v| !v.is_empty());
    let mut dirs = notes::Dirs {
        review: std::env::var("PRQ_REVIEW_STATE")
            .ok()
            .filter(|v| !v.is_empty()),
        author: std::env::var("PRQ_AUTHOR_STATE")
            .ok()
            .filter(|v| !v.is_empty()),
    };
    if let Ok(v) = std::env::var("PRQ_ROUND_CAP") {
        settings.round_cap = facts::Settings::number("PRQ_ROUND_CAP", &v)? as u64;
    }
    if let Ok(v) = std::env::var("PRQ_SETTLE_MINUTES") {
        settings.settle_minutes = facts::Settings::number("PRQ_SETTLE_MINUTES", &v)?;
    }
    let mut append = None::<String>;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--org" => org = args.next().ok_or("--org needs a value")?,
            "--repos" => repos = args.next().ok_or("--repos needs a value")?,
            "--team" => team = args.next().ok_or("--team needs a value")?,
            "--bitbucket-repos" => {
                bb_repos = args.next().ok_or("--bitbucket-repos needs a value")?
            }
            "--bitbucket-team" => bb_team = args.next().ok_or("--bitbucket-team needs a value")?,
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
            "--settle-minutes" => {
                let v = args.next().ok_or("--settle-minutes needs a number")?;
                settings.settle_minutes = facts::Settings::number("--settle-minutes", &v)?;
            }
            "--review-state" => {
                dirs.review = Some(args.next().ok_or("--review-state needs a directory")?)
            }
            "--author-state" => {
                dirs.author = Some(args.next().ok_or("--author-state needs a directory")?)
            }
            "--round-cap" => {
                let v = args.next().ok_or("--round-cap needs a number")?;
                settings.round_cap = facts::Settings::number("--round-cap", &v)? as u64;
            }
            "--large" => {
                let v = args.next().ok_or("--large needs a number")?;
                settings.large = facts::Settings::number("--large", &v)? as u64;
            }
            "--claim-hours" => {
                let v = args.next().ok_or("--claim-hours needs a number")?;
                settings.claim_hours = facts::Settings::number("--claim-hours", &v)?;
            }
            "--nudge-hours" => {
                let v = args.next().ok_or("--nudge-hours needs a number")?;
                settings.nudge_hours = facts::Settings::number("--nudge-hours", &v)? as u64;
            }
            "--bot-pattern" => {
                bot_pattern = Some(args.next().ok_or("--bot-pattern needs a regex")?)
            }
            "--named" => {
                let v = args.next().ok_or("--named needs PR references")?;
                named = v.split(',').map(|r| r.trim().to_string()).collect();
            }
            "--units" => units = true,
            "--gated-teams" => gated = args.next().ok_or("--gated-teams needs team names")?,
            "--table" => table = true,
            "--yes" => yes = true,
            "--all" => all = true,
            "--append" => append = Some(args.next().ok_or("--append needs a path")?),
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
    if let Some(p) = &bot_pattern {
        settings.bots = Some(
            regex::RegexBuilder::new(p)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("--bot-pattern is not a regex: {e}"))?,
        );
    }
    for r in named.iter().filter(|r| !r.is_empty()) {
        let (o, name, n) = parse_ref(r, &org)?;
        settings.named.insert(format!("{o}/{name}#{n}"));
    }
    if ![
        "list", "next", "pr", "approve", "describe", "watch", "run", "shadow", "judge", "stats",
    ]
    .contains(&cmd.as_str())
    {
        return Err(format!("unknown command {cmd} (see prq --help)"));
    }
    if units && (cmd != "list" || table) {
        return Err("--units goes with list and prints JSON only".into());
    }
    if cmd == "run" && !once {
        return Err("run needs --once: a scheduler starts it every few minutes".into());
    }
    if cmd == "approve" {
        if let Some(why) = pr_ref.as_deref().and_then(approve_refusal) {
            eprintln!("prq: {why}");
            std::process::exit(2);
        }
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
        let r = report::build(&shadow::log_path(log), &rules, limit.unwrap_or(300))?;
        println!("{}", to_json(&r)?);
        return Ok(());
    }

    if cmd == "describe" {
        let r = pr_ref.ok_or("this command needs a PR reference")?;
        let rules = load_rules(watch_file)?;
        let (pr, diff, body, below) = if bitbucket::is_ref(&r) {
            let target = bitbucket::parse_ref(&r)?;
            (
                bitbucket::fetch_light(&target)?,
                bitbucket::fetch_diff(&target),
                bitbucket::fetch_description(&target),
                None,
            )
        } else {
            let (owner, repo, number) = parse_ref(&r, &org)?;
            let pr = fetch_one(&owner, &repo, number)?;
            // A lookup that fails only leaves the number out.
            let below = stack::stacked_base(&pr.base)
                .and_then(|b| github::pr_on_branch(&owner, &repo, b).ok().flatten());
            (
                pr,
                fetch_diff(&owner, &repo, number),
                fetch_body(&owner, &repo, number),
                below,
            )
        };
        // The diff facts are the point of describe, so a body that cannot be read only blanks the summary.
        let (summary, mut stack) = match body {
            Ok(text) => (
                summary::summarize(&text, &rules.template_prompts),
                stack::read(&pr.title, &text),
            ),
            Err(e) => {
                print_warnings(&[format!("the PR body was not read: {e}")]);
                (None, stack::read(&pr.title, ""))
            }
        };
        stack.base = stack::stacked_base(&pr.base).map(str::to_string);
        stack.below = below;
        let facts = describe::describe(&pr.title, &diff.files()?, &rules);
        println!(
            "{}",
            to_json(&Described {
                forge: pr.forge,
                repo: &pr.repo,
                number: pr.number,
                title: &pr.title,
                author: &pr.author,
                url: &pr.url,
                head: &pr.head,
                summary,
                stack,
                facts,
            })?
        );
        return Ok(());
    }

    if cmd == "pr" || cmd == "approve" {
        let verdicts = shadow::load_notes(&shadow::log_path(log.clone()));
        let r = pr_ref.ok_or("this command needs a PR reference")?;
        if bitbucket::is_ref(&r) {
            let target = bitbucket::parse_ref(&r)?;
            let (me, _) = bitbucket::viewer()?;
            let item = classify(bitbucket::fetch_one(&target)?, &me);
            return show(&finish(item, &settings, &me, &verdicts), table);
        }
        let (owner, repo, number) = parse_ref(&r, &org)?;
        // The three lookups do not depend on each other, so they run together.
        let (me, teams, fetched) = std::thread::scope(|s| {
            let me = s.spawn(github_viewer);
            let fetched = s.spawn(|| fetch_one(&owner, &repo, number));
            let teams = load_gated(&owner, &gated, &mut settings);
            (me.join(), teams, fetched.join())
        });
        let me = me.map_err(|_| "the viewer lookup stopped")??;
        teams?;
        let fetched = fetched.map_err(|_| "the pull request lookup stopped")??;
        let mut pr = [noted(fetched, &dirs, &settings, &mut Vec::new())];
        fetch_extras(&mut pr, &me)?;
        let [pr] = pr;
        let [item]: [Item; 1] = check_since_review(vec![classify(pr, &me)], &me)
            .try_into()
            .map_err(|_| "the since-review check lost the pull request")?;
        let item = finish(item, &settings, &me, &verdicts);
        if cmd == "approve" {
            return approve(&owner, &repo, &item, yes);
        }
        return show(&item, table);
    }

    let bb_repos = bitbucket::parse_repos(&bb_repos)?;
    let bb_team = bitbucket::parse_team(&bb_team);
    // GitHub is scanned when it is set up. With only Bitbucket set up, it is left out.
    let github_on = !org.is_empty() && !team.is_empty();
    let github_only = matches!(cmd.as_str(), "shadow" | "stats");
    let bitbucket_only = !bb_repos.is_empty() && !github_only && org.is_empty() && team.is_empty();
    if !github_on && !bitbucket_only {
        return Err("set --org and --team, or PRQ_ORG and PRQ_TEAM".into());
    }
    let me = if github_on {
        github_viewer()?
    } else {
        String::new()
    };
    if github_on {
        load_gated(&org, &gated, &mut settings)?;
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
    let peer_searches = |filters: &str| -> Vec<(&str, String)> {
        peers.iter().map(|l| (*l, filters.to_string())).collect()
    };
    let peer_prs =
        |filters: &str, limit: usize, warnings: &mut Vec<String>| -> Result<Vec<Pr>, String> {
            let (ids, mut found) =
                search_authors(&org, &repos, &peer_searches(filters), ID_FIELDS, limit)?;
            warnings.append(&mut found);
            fetch_prs(&ids)
        };

    if cmd == "run" {
        let rules = load_rules(watch_file)?;
        let log = shadow::log_path(log);
        let settled = shadow::settled(&log)?;
        let mut prs: Vec<Pr> = Vec::new();
        let mut done = 0;
        if github_on {
            // A head whose checks are still running gets judged on a later run, once they finish.
            let (found, mut w) = search_authors(
                &org,
                &repos,
                &peer_searches(&format!("{open} draft:false")),
                HEAD_FIELDS,
                usize::MAX,
            )?;
            warnings.append(&mut w);
            // The search already says where each head is. A head with a final verdict
            // in the log has nothing left to read, so its details are not fetched.
            let (seen, open): (Vec<_>, Vec<_>) = found
                .into_iter()
                .filter(|f| classify::ci_finished(&f.ci))
                .partition(|f| settled.contains(&shadow::head_key(&f.url, &f.head)));
            done += seen.len();
            prs.extend(fetch_prs(&open)?);
        }
        if !bb_repos.is_empty() {
            // A Bitbucket failure must not stop the GitHub pull requests from being judged.
            let read = || -> Result<(usize, Vec<Pr>), String> {
                let (id, _) = bitbucket::viewer()?;
                let peers: Vec<String> = bb_team.iter().filter(|t| **t != id).cloned().collect();
                // The listing gives the head, so a settled head is left out before its details are read.
                let (seen, open): (Vec<_>, Vec<_>) = bitbucket::list_open(&bb_repos)?
                    .into_iter()
                    .filter(|l| bitbucket::ready_peer(&l.pr, &peers))
                    .partition(|l| {
                        let pr = bitbucket::light(&l.workspace, &l.repo, l.pr.clone());
                        settled.contains(&shadow::head_key(&pr.url, &pr.head))
                    });
                Ok((seen.len(), bitbucket::fetch_details(open)?))
            };
            match read() {
                Ok((seen, found)) => {
                    done += seen;
                    prs.extend(found);
                }
                Err(e) if github_on => warnings.push(format!("Bitbucket was not read: {e}")),
                Err(e) => return Err(e),
            }
        }
        if github_on {
            // A named PR is judged whoever wrote it, so a review asked for by name has a verdict.
            let missing = missing_named(&settings.named, &prs);
            let fetched = parallel::parallel_map(&missing, 4, |(o, r, n)| fetch_named(o, r, *n));
            add_named(&mut prs, &missing, fetched, &mut warnings);
        }
        prs.retain(|p| classify::ci_finished(&p.ci));
        print_warnings(&warnings);
        let mut summary = shadow::batch(prs, &rules, true, &log, "run")?;
        summary.checked += done;
        summary.skipped += done;
        println!("{}", to_json(&summary)?);
        return Ok(());
    }

    if cmd == "stats" {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_secs() as i64;
        let at = time::format_utc(now);
        let since = since.unwrap_or_else(|| time::format_utc(now - 7 * 86400)[..10].to_string());
        let with_me = |filters: String| {
            let mut s = peer_searches(&filters);
            s.push(("@me", filters));
            s
        };
        // The merged window and the open queue do not depend on each other, so both are read at once.
        let (merged, open) = std::thread::scope(|scope| {
            let merged = scope.spawn(|| {
                let filters = format!("is:pr is:merged merged:>={since} archived:false");
                let (found, w) =
                    search_authors(&org, &repos, &with_me(filters), ID_FIELDS, usize::MAX)?;
                Ok::<_, String>((fetch_stats(&found)?, w))
            });
            let open = (|| {
                let (found, _) = search_authors(
                    &org,
                    &repos,
                    &with_me(format!("{open} draft:false")),
                    ID_FIELDS,
                    usize::MAX,
                )?;
                fetch_prs(&found)
            })();
            let merged = merged
                .join()
                .unwrap_or_else(|_| Err("the merged scan panicked".to_string()));
            (merged, open)
        });
        let (nodes, mut found) = merged?;
        warnings.append(&mut found);
        print_warnings(&warnings);
        let samples: Vec<stats::Sample> = nodes.iter().map(stats::sample).collect();
        let out = to_json(&stats::build(
            at,
            since,
            &samples,
            stats::standing(&open?, &me),
            warnings,
        ))?;
        if let Some(path) = append {
            use std::io::Write;
            if let Some(dir) = std::path::Path::new(&path).parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|e| format!("cannot open {path}: {e}"))?;
            writeln!(file, "{out}").map_err(|e| format!("cannot write {path}: {e}"))?;
        }
        println!("{out}");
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
        let path = log.unwrap_or_else(|| shadow::state_file("replay.jsonl"));
        let summary = shadow::batch(prs, &rules, false, &path, "replay")?;
        println!("{}", to_json(&summary)?);
        return Ok(());
    }

    if cmd == "watch" {
        let rules = load_rules(watch_file)?;
        let filters = match &since {
            Some(date) => format!("is:pr is:merged merged:>={date} archived:false"),
            None => format!("{open} draft:false"),
        };
        let mut prs = if github_on {
            peer_prs(&filters, usize::MAX, &mut warnings)?
        } else {
            Vec::new()
        };
        if !bb_repos.is_empty() {
            if since.is_some() {
                warnings.push(
                    "Bitbucket is not scanned with --since: its listing has no merge date".into(),
                );
            } else {
                let (id, _) = bitbucket::viewer()?;
                let peers: Vec<String> = bb_team.iter().filter(|t| **t != id).cloned().collect();
                let listed = bitbucket::list_open(&bb_repos)?;
                prs.extend(
                    listed
                        .into_iter()
                        .filter(|l| bitbucket::ready_peer(&l.pr, &peers))
                        .map(|l| bitbucket::light(&l.workspace, &l.repo, l.pr)),
                );
            }
        }
        let mut list = watch_prs(&org, prs, &rules, all)?;
        warnings.append(&mut list.warnings);
        print_warnings(&warnings);
        list.warnings = warnings;
        println!("{}", to_json(&list)?);
        return Ok(());
    }

    // The two forges are scanned at once. On GitHub the team's and the viewer's pull
    // requests go into one fetch, so their details load together.
    let github_items = || -> Result<(Vec<Item>, Vec<String>), String> {
        if !github_on {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut searches = peer_searches(&format!("{open} draft:false"));
        searches.push(("@me", open.to_string()));
        let (ids, found) = search_authors(&org, &repos, &searches, ID_FIELDS, usize::MAX)?;
        let mut found = found;
        let mut prs = fetch_prs(&ids)?;
        // A named PR is asked for whoever wrote it, so the team search may not have found it.
        let missing = missing_named(&settings.named, &prs);
        let fetched = parallel::parallel_map(&missing, 4, |(o, r, n)| fetch_named(o, r, *n));
        add_named(&mut prs, &missing, fetched, &mut found);
        let mut prs: Vec<Pr> = prs
            .into_iter()
            .map(|p| noted(p, &dirs, &settings, &mut found))
            .collect();
        fetch_extras(&mut prs, &me)?;
        let items = check_since_review(prs.into_iter().map(|p| classify(p, &me)).collect(), &me);
        Ok((items, found))
    };
    let bitbucket_items = || -> Result<(Vec<Item>, String), String> {
        if bb_repos.is_empty() {
            return Ok((Vec::new(), String::new()));
        }
        let (id, name) = bitbucket::viewer()?;
        let listed: Vec<_> = bitbucket::list_open(&bb_repos)?
            .into_iter()
            .filter(|l| bitbucket::wanted(&l.pr, &id, &bb_team))
            .collect();
        let items = bitbucket::fetch_details(listed)?
            .into_iter()
            .map(|p| classify(p, &id))
            .collect();
        Ok((items, name))
    };
    let (github, bitbucket) = std::thread::scope(|scope| {
        let bb = scope.spawn(bitbucket_items);
        let gh = github_items();
        let bb = bb
            .join()
            .unwrap_or_else(|_| Err("the Bitbucket scan panicked".to_string()));
        (gh, bb)
    });
    let (mut items, mut found) = github?;
    let (bb_items, bb_name) = bitbucket?;
    items.extend(bb_items);
    warnings.append(&mut found);
    let viewer = if github_on {
        me.as_str()
    } else {
        bb_name.as_str()
    };
    print_warnings(&warnings);
    let now = time::now_secs();
    facts::apply(&mut items, &settings, &me, now);
    shadow::annotate(&mut items, &shadow::load_notes(&shadow::log_path(log)));
    if units {
        let own = items
            .into_iter()
            .filter(|i| i.pr.forge == Forge::Github && i.pr.authored_by(&me))
            .collect();
        let mut list = units::build(own, now);
        list.retain(|u| {
            (turns.is_empty() || turns.iter().any(|t| t == u.turn.name()))
                && waiting_on.as_deref().is_none_or(|w| w == u.waiting_on)
        });
        println!(
            "{}",
            to_json(&UnitListing {
                viewer,
                units: &list,
                warnings: &warnings,
            })?
        );
        return Ok(());
    }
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
                viewer,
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
    use super::{add_named, approve_refusal, missing_named, reviewed_to_check};
    use crate::classify::{classify, Forge, Pr, Review};
    use std::collections::HashSet;

    #[test]
    fn only_a_github_re_review_with_a_known_base_has_its_diffs_read_again() {
        let moved = |forge| Pr {
            author: "peer".into(),
            head: "new".into(),
            base: "main".into(),
            ci: "SUCCESS".into(),
            reviews: vec![Review {
                author: "me".into(),
                state: "COMMENTED".into(),
                commit: "old".into(),
                ..Review::default()
            }],
            ..pr("https://github.com/o/r/pull/7", forge)
        };
        let item = classify(moved(Forge::Github), "me");
        assert_eq!(reviewed_to_check(&item), Some("old"));
        let at_head = Pr {
            head: "old".into(),
            ..moved(Forge::Github)
        };
        assert_eq!(reviewed_to_check(&classify(at_head, "me")), None);
        let no_base = Pr {
            base: String::new(),
            ..moved(Forge::Github)
        };
        assert_eq!(reviewed_to_check(&classify(no_base, "me")), None);
        assert_eq!(
            reviewed_to_check(&classify(moved(Forge::Bitbucket), "me")),
            None
        );
    }

    fn pr(url: &str, forge: Forge) -> Pr {
        Pr {
            url: url.into(),
            forge,
            ..Pr::default()
        }
    }

    fn named(refs: &[&str]) -> HashSet<String> {
        refs.iter().map(|r| r.to_string()).collect()
    }

    #[test]
    fn a_named_pr_the_search_already_holds_is_not_fetched_again() {
        let have = [pr("https://github.com/Acme/App/pull/7", Forge::Github)];
        assert_eq!(
            missing_named(&named(&["acme/app#7", "acme/app#9", "acme/api#1"]), &have),
            vec![
                ("acme".into(), "api".into(), 1),
                ("acme".into(), "app".into(), 9)
            ]
        );
    }

    #[test]
    fn nothing_named_means_nothing_to_fetch() {
        let have = [pr("https://github.com/acme/app/pull/7", Forge::Github)];
        assert!(missing_named(&named(&[]), &have).is_empty());
    }

    #[test]
    fn a_bitbucket_reference_is_not_fetched_from_github() {
        assert!(missing_named(&named(&["bb:ws/repo#7"]), &[]).is_empty());
    }

    #[test]
    fn a_fetched_named_pr_joins_the_set_and_a_failed_one_is_a_warning() {
        let mut prs = vec![pr("https://github.com/acme/app/pull/1", Forge::Github)];
        let asked = vec![
            ("acme".to_string(), "app".to_string(), 2),
            ("acme".to_string(), "app".to_string(), 3),
            ("acme".to_string(), "app".to_string(), 4),
        ];
        let fetched = vec![
            Ok(Ok(pr("https://github.com/acme/app/pull/2", Forge::Github))),
            Ok(Err("acme/app#3 is merged, not open".to_string())),
            Err("the fetch panicked".to_string()),
        ];
        let mut warnings = Vec::new();
        add_named(&mut prs, &asked, fetched, &mut warnings);
        let urls: Vec<&str> = prs.iter().map(|p| p.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://github.com/acme/app/pull/1",
                "https://github.com/acme/app/pull/2"
            ]
        );
        assert_eq!(
            warnings,
            [
                "named PR acme/app#3 skipped: acme/app#3 is merged, not open",
                "named PR acme/app#4 skipped: the fetch panicked"
            ]
        );
    }

    #[test]
    fn a_named_pr_found_twice_is_listed_once() {
        let mut prs = vec![pr("https://github.com/acme/app/pull/1", Forge::Github)];
        let asked = vec![("acme".to_string(), "app".to_string(), 1)];
        let fetched = vec![Ok(Ok(pr(
            "https://github.com/acme/app/pull/1",
            Forge::Github,
        )))];
        add_named(&mut prs, &asked, fetched, &mut Vec::new());
        assert_eq!(prs.len(), 1);
    }

    #[test]
    fn approve_refuses_a_bitbucket_reference_without_calling_anything() {
        for r in [
            "bb:ws/repo#7",
            "https://bitbucket.org/ws/repo/pull-requests/7",
        ] {
            let why = approve_refusal(r).expect(r);
            assert!(why.contains("GitHub") && why.contains("nothing was called"));
        }
    }

    #[test]
    fn approve_leaves_github_references_alone() {
        for r in ["https://github.com/o/r/pull/7", "o/r#7", "r#7"] {
            assert_eq!(approve_refusal(r), None);
        }
    }
}
