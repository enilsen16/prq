//! prq tells other tools whose turn each open pull request is. It only reads from GitHub.
mod classify;
mod describe;
mod diff;
mod github;
mod judge;
mod parallel;
mod report;
mod shadow;
mod time;
mod verdict;
mod watch;

use classify::{classify, Item, Pr, Turn};
use github::{fetch_diff, fetch_one, fetch_prs, gh, parse_ref, search_authors_ids, DiffFetch};
use serde::Serialize;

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
    item.mergeState  GitHub's verdict (CLEAN, BLOCKED, BEHIND, DIRTY, UNSTABLE). Only `prq pr` returns it:
                   it is slow to compute, so `list` and `next` leave it out
  item.lastReviewedSha, item.compare   set on re-review: review only that diff

exit status: 0 on success, 1 on error (message on stderr)";

#[derive(Serialize)]
struct Listing<'a> {
    viewer: &'a str,
    items: &'a [Item],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    warnings: &'a [String],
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
    let asked = j.ask(&text, &shadow::bedrock_token(rules)?)?;
    out.input_tokens = asked.input_tokens;
    out.output_tokens = asked.output_tokens;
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
        let r = report::build(&shadow::log_path(log), &rules, limit.unwrap_or(300))?;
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
    let peer_searches = |filters: &str| -> Vec<(&str, String)> {
        peers.iter().map(|l| (*l, filters.to_string())).collect()
    };
    let peer_prs =
        |filters: &str, limit: usize, warnings: &mut Vec<String>| -> Result<Vec<Pr>, String> {
            let (ids, mut found) =
                search_authors_ids(&org, &repos, &peer_searches(filters), limit)?;
            warnings.append(&mut found);
            fetch_prs(&ids)
        };

    if cmd == "run" {
        let rules = load_rules(watch_file)?;
        // A head whose checks are still running gets judged on a later run, once they finish.
        let prs: Vec<Pr> = peer_prs(&format!("{open} draft:false"), usize::MAX, &mut warnings)?
            .into_iter()
            .filter(|p| ["SUCCESS", "FAILURE", "ERROR"].contains(&p.ci.as_str()))
            .collect();
        print_warnings(&warnings);
        let summary = shadow::batch(prs, &rules, true, &shadow::log_path(log), "run")?;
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
        let prs = peer_prs(&filters, usize::MAX, &mut warnings)?;
        let mut list = watch_prs(&org, prs, &rules, all)?;
        warnings.append(&mut list.warnings);
        print_warnings(&warnings);
        list.warnings = warnings;
        println!("{}", to_json(&list)?);
        return Ok(());
    }

    // The team's and the viewer's pull requests go into one fetch, so their details load together.
    let mut searches = peer_searches(&format!("{open} draft:false"));
    searches.push(("@me", open.to_string()));
    let (ids, mut found) = search_authors_ids(&org, &repos, &searches, usize::MAX)?;
    warnings.append(&mut found);
    let mut items: Vec<Item> = fetch_prs(&ids)?
        .into_iter()
        .map(|p| classify(p, &me))
        .collect();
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
