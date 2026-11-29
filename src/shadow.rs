//! The shadow approver: works out what it would do with each pull request and
//! writes that down. It never acts on GitHub.

use crate::classify::{self, Forge, Pr};
use crate::diff;
use crate::github::{fetch_diff, parse_ref, DiffFetch};
use crate::judge::{Answers, Asked, Judge};
use crate::time::{format_utc, now_secs};
use crate::verdict::{decide, risk, rule_reasons, DiffState, Facts, JudgeState, Verdict};
use crate::watch::Rules;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    pub time: String,
    /// `run` for open pull requests, `replay` for merged ones.
    pub source: &'static str,
    pub repo: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub author: String,
    pub head: String,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    /// On a not-ready line, what the diff and the judge would send to a person once the blockers clear.
    pub risk: Option<Vec<String>>,
    pub topics: Vec<String>,
    pub judge: Option<Answers>,
    pub judge_error: Option<String>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub judge_retries: u64,
    pub judge_seconds: f64,
    pub rules: String,
}

/// The fields a later run needs back from the log. Unknown fields are ignored so
/// old logs stay readable when the line grows.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Logged {
    pub url: String,
    pub head: String,
    pub verdict: String,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub risk: Option<Vec<String>>,
    #[serde(default)]
    pub topics: Vec<String>,
}

pub fn read_log(text: &str) -> Vec<Logged> {
    text.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// A not-ready line names its blockers, so the same head is judged again once
/// they clear. Any other verdict settles that head for good. A not-ready line
/// from before diffs were read for such heads does not count, so its diff is read once.
fn key(url: &str, head: &str, not_ready: &[&str]) -> String {
    format!("{url} {head} {}", not_ready.join(","))
}

pub fn seen(log: &[Logged]) -> HashSet<String> {
    log.iter()
        .filter(|l| l.verdict != "not-ready" || l.risk.is_some())
        .map(|l| {
            let codes: Vec<&str> = if l.verdict == "not-ready" {
                l.reasons.iter().map(String::as_str).collect()
            } else {
                Vec::new()
            };
            key(&l.url, &l.head, &codes)
        })
        .collect()
}

/// The key of a head that has a final verdict.
pub fn head_key(url: &str, head: &str) -> String {
    key(url, head, &[])
}

/// The keys of every head the log has settled, for a caller that wants to leave
/// those pull requests out before it reads their details.
pub fn settled(log: &str) -> Result<HashSet<String>, String> {
    Ok(seen(&read_log(&read_optional(log)?)))
}

/// What the shadow log says about one head, for callers that list pull requests.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Note {
    pub verdict: String,
    pub reasons: Vec<String>,
    /// Only on a not-ready head whose diff was read. An empty list means nothing but the blockers stands in the way.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<Vec<String>>,
}

/// What an earlier not-ready line learned from the diff of each head. The diff
/// of a head does not change, so a later not-ready line carries this over.
pub fn read_risks(log: &[Logged]) -> HashMap<String, (Vec<String>, Vec<String>)> {
    log.iter()
        .filter(|l| l.verdict == "not-ready")
        .filter_map(|l| {
            let risk = l.risk.clone()?;
            Some((head_key(&l.url, &l.head), (risk, l.topics.clone())))
        })
        .collect()
}

/// The verdict for each head in the log. A final verdict stays, because it was
/// reached when the head was ready. A not-ready line is replaced by any later line.
pub fn notes(log: &[Logged]) -> HashMap<String, Note> {
    let mut out: HashMap<String, Note> = HashMap::new();
    for l in log {
        let k = head_key(&l.url, &l.head);
        if out.get(&k).is_some_and(|n| n.verdict != "not-ready") {
            continue;
        }
        out.insert(
            k,
            Note {
                verdict: l.verdict.clone(),
                reasons: l.reasons.clone(),
                risk: l.risk.clone().filter(|_| l.verdict == "not-ready"),
            },
        );
    }
    out
}

/// A missing or unreadable log means no verdicts, not an error: listing pull requests must not depend on it.
pub fn load_notes(log: &str) -> HashMap<String, Note> {
    notes(&read_log(&read_optional(log).unwrap_or_default()))
}

pub fn annotate(items: &mut [classify::Item], notes: &HashMap<String, Note>) {
    for item in items {
        item.shadow = notes.get(&head_key(&item.pr.url, &item.pr.head)).cloned();
    }
}

pub fn already_judged(seen: &HashSet<String>, pr: &Pr, not_ready: &[&str]) -> bool {
    seen.contains(&key(&pr.url, &pr.head, not_ready))
}

/// owner/name, read from the URL because search results carry only the name.
/// Why `run` should hold its verdict for now. Most changes after a first green
/// head answer a teammate's review, so a verdict waits for one and for the pull
/// request to go quiet after it.
pub fn waiting(pr: &Pr, hours: f64, now: i64) -> Option<&'static str> {
    if hours <= 0.0 {
        return None;
    }
    let by_author = |r: &&crate::classify::Review| {
        if r.author_id.is_empty() {
            r.author == pr.author
        } else {
            r.author_id == pr.author_id
        }
    };
    let peers: Vec<_> = pr
        .reviews
        .iter()
        .filter(|r| !r.bot && !by_author(r))
        .collect();
    if peers.is_empty() {
        return Some("no-review");
    }
    let last = peers
        .iter()
        .map(|r| r.submitted_at.as_str())
        .chain([pr.head_committed_at.as_str()])
        .filter_map(crate::time::epoch)
        .max()?;
    ((now - last) as f64 <= hours * 3600.0).then_some("not-quiet")
}

fn full_repo(pr: &Pr) -> String {
    match parse_ref(&pr.url, "") {
        Ok((owner, name, _)) => format!("{owner}/{name}"),
        Err(_) => pr.repo.clone(),
    }
}

/// Works out one verdict. `ask` is only called when no rule already sends the
/// change to a person, so no money is spent on a foregone answer. A not-ready
/// pull request is read too, so its line says what waits behind the blockers. An Err
/// from `ask` means the key was refused and is passed up to stop the run.
pub fn evaluate(
    pr: &Pr,
    not_ready: &[&'static str],
    raw: Option<DiffFetch>,
    rules: &Rules,
    ask: &dyn Fn(&Judge, &str) -> Result<Asked, String>,
    source: &'static str,
) -> Result<LogLine, String> {
    let text = match &raw {
        Some(DiffFetch::Text(text)) => Some(text.as_str()),
        _ => None,
    };
    let mut judged = None;
    let (topics, diff_state) = match (text, &raw) {
        (Some(text), _) => {
            let files = diff::parse(text);
            let topics = rules.hits(&files).into_iter().map(|t| t.name).collect();
            let input = rules.judge_input(text, &files);
            let fits = rules.judge.as_ref().is_none_or(|j| j.fits(&input));
            judged = Some(input);
            let state = if !fits {
                DiffState::TooLarge
            } else {
                DiffState::Read {
                    files: files.len(),
                    expected: pr.changed_files,
                }
            };
            (topics, state)
        }
        // GitHub refuses diffs past its own size limit, which is the same fact as one past ours.
        (None, Some(DiffFetch::TooLarge(_))) => (Vec::new(), DiffState::TooLarge),
        _ => (Vec::new(), DiffState::Unreadable),
    };
    let asked = match (&rules.judge, &judged) {
        (Some(j), Some(text)) if rule_reasons(&topics, &diff_state).is_empty() => {
            Some(ask(j, text)?)
        }
        _ => None,
    };
    let (input_tokens, output_tokens) = asked
        .as_ref()
        .map_or((0, 0), |a| (a.input_tokens, a.output_tokens));
    let (judge_retries, judge_seconds) = asked
        .as_ref()
        .map_or((0, 0.0), |a| (a.retries, (a.seconds * 10.0).round() / 10.0));
    let model = rules
        .judge
        .as_ref()
        .filter(|_| asked.is_some())
        .map(|j| j.config.model.clone());
    let judge = match (&rules.judge, asked.map(|a| a.result)) {
        (None, _) => JudgeState::Off,
        (Some(_), None) => JudgeState::Skipped,
        (Some(_), Some(Ok(a))) => JudgeState::Answered(a),
        (Some(_), Some(Err(e))) => JudgeState::Failed(e),
    };
    let facts = Facts {
        not_ready,
        topics: &topics,
        diff: &diff_state,
        judge: &judge,
    };
    let (verdict, reasons) = decide(&facts);
    let risk = (verdict == Verdict::NotReady).then(|| risk(&facts));
    let (answers, judge_error) = match judge {
        JudgeState::Answered(a) => (Some(a), None),
        JudgeState::Failed(e) => (None, Some(e)),
        JudgeState::Off | JudgeState::Skipped => match &raw {
            Some(DiffFetch::TooLarge(e) | DiffFetch::Failed(e)) => {
                (None, Some(format!("diff: {e}")))
            }
            _ => (None, None),
        },
    };
    Ok(LogLine {
        time: now_utc(),
        source,
        repo: full_repo(pr),
        number: pr.number,
        url: pr.url.clone(),
        title: pr.title.clone(),
        author: pr.author.clone(),
        head: pr.head.clone(),
        verdict,
        reasons,
        risk,
        topics,
        judge: answers,
        judge_error,
        model,
        input_tokens,
        output_tokens,
        judge_retries,
        judge_seconds,
        rules: rules.hash.clone(),
    })
}

/// The line for a not-ready head whose diff an earlier line already read.
fn carried(
    pr: &Pr,
    not_ready: &[&'static str],
    (risk, topics): &(Vec<String>, Vec<String>),
    rules: &Rules,
    source: &'static str,
) -> LogLine {
    LogLine {
        time: now_utc(),
        source,
        repo: full_repo(pr),
        number: pr.number,
        url: pr.url.clone(),
        title: pr.title.clone(),
        author: pr.author.clone(),
        head: pr.head.clone(),
        verdict: Verdict::NotReady,
        reasons: not_ready.iter().map(|c| c.to_string()).collect(),
        risk: Some(risk.clone()),
        topics: topics.clone(),
        judge: None,
        judge_error: None,
        model: None,
        input_tokens: 0,
        output_tokens: 0,
        judge_retries: 0,
        judge_seconds: 0.0,
        rules: rules.hash.clone(),
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub checked: usize,
    pub skipped: usize,
    pub judged: usize,
    pub verdicts: BTreeMap<String, usize>,
    pub reasons: BTreeMap<String, usize>,
    pub judge_failures: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub log: String,
}

impl Summary {
    pub fn add(&mut self, line: &LogLine) {
        *self
            .verdicts
            .entry(line.verdict.name().to_string())
            .or_default() += 1;
        for r in &line.reasons {
            *self.reasons.entry(r.clone()).or_default() += 1;
        }
        if line.model.is_some() {
            self.judged += 1;
        }
        if line.reasons.iter().any(|r| r == "judge-failed") {
            self.judge_failures += 1;
        }
        self.input_tokens += line.input_tokens;
        self.output_tokens += line.output_tokens;
    }
}

fn now_utc() -> String {
    format_utc(now_secs())
}

/// The live shadow log: --log, then PRQ_SHADOW_LOG, then ~/.local/state/prq/shadow.jsonl.
pub fn log_path(explicit: Option<String>) -> String {
    explicit
        .or_else(|| {
            std::env::var("PRQ_SHADOW_LOG")
                .ok()
                .filter(|p| !p.is_empty())
        })
        .unwrap_or_else(|| state_file("shadow.jsonl"))
}

pub fn state_file(name: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    format!("{home}/.local/state/prq/{name}")
}

/// Read from the environment only, so the key never sits in a file or a process list.
pub fn bedrock_token(rules: &Rules) -> Result<String, String> {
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
pub fn batch(
    prs: Vec<Pr>,
    rules: &Rules,
    check_ready: bool,
    log: &str,
    source: &'static str,
) -> Result<Summary, String> {
    use std::io::Write;
    use std::sync::Mutex;
    let token = bedrock_token(rules)?;
    let logged = read_log(&read_optional(log)?);
    let seen = seen(&logged);
    let risks = read_risks(&logged);
    let mut summary = Summary {
        checked: prs.len(),
        log: log.to_string(),
        ..Summary::default()
    };
    let mut todo = Vec::new();
    for pr in prs {
        let not_ready = if check_ready {
            let mut codes = classify::not_ready(&pr);
            codes.extend(waiting(&pr, rules.wait_hours, crate::time::now_secs()));
            codes
        } else {
            Vec::new()
        };
        if already_judged(&seen, &pr, &not_ready) {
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
    let ask = |j: &Judge, d: &str| j.ask(d, &token);
    let stop = |e: String| {
        fatal.lock().unwrap().get_or_insert(e);
    };
    let lines = crate::parallel::parallel_map(&todo, 4, |(pr, not_ready)| {
        if fatal.lock().unwrap().is_some() {
            return None;
        }
        let known = risks
            .get(&head_key(&pr.url, &pr.head))
            .filter(|_| !not_ready.is_empty());
        let line = match known {
            Some(known) => carried(pr, not_ready, known, rules, source),
            None => {
                let raw = match pr.forge {
                    Forge::Github => match parse_ref(&pr.url, "") {
                        Ok((owner, name, number)) => fetch_diff(&owner, &name, number),
                        Err(e) => DiffFetch::Failed(e),
                    },
                    Forge::Bitbucket => match crate::bitbucket::parse_ref(&pr.url) {
                        Ok(r) => crate::bitbucket::fetch_diff(&r),
                        Err(e) => DiffFetch::Failed(e),
                    },
                };
                match evaluate(pr, not_ready, Some(raw), rules, &ask, source) {
                    Ok(line) => line,
                    Err(e) => {
                        stop(e);
                        return None;
                    }
                }
            }
        };
        let written = crate::to_json(&line).and_then(|text| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::judge::Asked;
    use std::cell::Cell;

    const DIFF: &str = "\
diff --git a/shop/cart.go b/shop/cart.go
--- a/shop/cart.go
+++ b/shop/cart.go
@@ -1,2 +1,2 @@
-	total := sum(items)
+	total := sum(items) + shipping
";

    const SCHEMA_DIFF: &str = "\
diff --git a/db/migrations/0001_init.sql b/db/migrations/0001_init.sql
new file mode 100644
--- /dev/null
+++ b/db/migrations/0001_init.sql
@@ -0,0 +1 @@
+CREATE TABLE t (id INT);
";

    fn rules(judge: bool) -> Rules {
        let mut text = "[[topic]]\nname = \"schema\"\npaths = ['(^|/)migrations/']\n".to_string();
        if judge {
            text.push_str(
                "[judge]\nprovider = \"bedrock\"\nmodel = \"vendor.small\"\nregion = \"r-1\"\nmax_diff_bytes = 1000\n\
                 [[question]]\nkey = \"pricing\"\nask = \"true if prices change\"\n",
            );
        }
        Rules::from_toml(&text).unwrap()
    }

    fn pr() -> Pr {
        Pr {
            repo: "shop".into(),
            number: 12,
            url: "https://github.com/acme/shop/pull/12".into(),
            title: "feat: add shipping".into(),
            author: "dev1".into(),
            head: "abc123".into(),
            changed_files: Some(1),
            ..Pr::default()
        }
    }

    fn answer(pricing: bool) -> impl Fn(&Judge, &str) -> Result<Asked, String> {
        move |_, _| {
            Ok(Asked {
                result: Ok(Answers {
                    flags: vec![("pricing".into(), pricing)],
                    runs: 1,
                    votes: vec![u32::from(pricing)],
                    evidence: vec![],
                    summary: "Adds shipping to the total.".into(),
                }),
                retries: 0,
                seconds: 0.0,
                input_tokens: 100,
                output_tokens: 20,
            })
        }
    }

    fn run(
        not_ready: &[&'static str],
        raw: Option<DiffFetch>,
        rules: &Rules,
        ask: &dyn Fn(&Judge, &str) -> Result<Asked, String>,
    ) -> LogLine {
        evaluate(&pr(), not_ready, raw, rules, ask, "run").unwrap()
    }

    #[test]
    fn a_clean_diff_the_judge_clears_would_be_approved() {
        let line = run(
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &answer(false),
        );
        assert_eq!(line.verdict, Verdict::WouldApprove);
        assert_eq!(line.model.as_deref(), Some("vendor.small"));
        assert_eq!((line.input_tokens, line.output_tokens), (100, 20));
        let line = run(
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &answer(true),
        );
        assert_eq!(line.verdict, Verdict::NeedsHuman);
        assert_eq!(line.reasons, vec!["judge:pricing"]);
    }

    #[test]
    fn the_judge_is_not_asked_when_a_rule_already_decides() {
        let calls = Cell::new(0);
        let ask = |j: &Judge, d: &str| {
            calls.set(calls.get() + 1);
            answer(false)(j, d)
        };
        let r = rules(true);
        let line = run(&[], Some(DiffFetch::Text(SCHEMA_DIFF.into())), &r, &ask);
        assert_eq!(
            (line.verdict, line.topics.clone()),
            (Verdict::NeedsHuman, vec!["schema".to_string()])
        );
        let line = run(
            &["ci-red"],
            Some(DiffFetch::Text(SCHEMA_DIFF.into())),
            &r,
            &ask,
        );
        assert_eq!(line.risk, Some(vec!["topic-hit".to_string()]));
        let big = format!("{DIFF}{}", "+x\n".repeat(400));
        let line = run(&[], Some(DiffFetch::Text(big)), &r, &ask);
        assert_eq!(line.reasons, vec!["diff-too-large"]);
        assert_eq!(calls.get(), 0);
        assert!(line.model.is_none());
    }

    #[test]
    fn a_not_ready_change_is_read_and_stays_not_ready() {
        let r = rules(true);
        let diff = || Some(DiffFetch::Text(DIFF.into()));
        let line = run(&["ci-red"], diff(), &r, &answer(true));
        assert_eq!(line.verdict, Verdict::NotReady);
        assert_eq!(line.reasons, vec!["ci-red"]);
        assert_eq!(line.risk, Some(vec!["judge:pricing".to_string()]));
        assert_eq!(line.model.as_deref(), Some("vendor.small"));
        let line = run(&["ci-red"], diff(), &r, &answer(false));
        assert_eq!(line.risk, Some(vec![]));
        // A ready line has no risk of its own: its reasons already say it.
        assert_eq!(run(&[], diff(), &r, &answer(true)).risk, None);
    }

    #[test]
    fn a_later_not_ready_line_carries_the_risk_of_the_same_head() {
        let line = run(
            &["ci-red"],
            Some(DiffFetch::Text(SCHEMA_DIFF.into())),
            &rules(true),
            &answer(false),
        );
        let log = read_log(&serde_json::to_string(&line).unwrap());
        let p = pr();
        let known = &read_risks(&log)[&head_key(&p.url, &p.head)];
        let next = carried(&p, &["open-threads"], known, &rules(true), "run");
        assert_eq!(next.reasons, vec!["open-threads"]);
        assert_eq!(next.risk, Some(vec!["topic-hit".to_string()]));
        assert_eq!(next.topics, vec!["schema".to_string()]);
        assert!(next.model.is_none());
        let n = notes(&read_log(&serde_json::to_string(&next).unwrap()));
        assert_eq!(n[&head_key(&p.url, &p.head)].risk, next.risk);
    }

    #[test]
    fn a_not_ready_line_without_a_read_diff_is_read_once_more() {
        let old = r#"{"url":"https://github.com/acme/shop/pull/12","head":"abc123","verdict":"not-ready","reasons":["ci-red"]}"#;
        let s = seen(&read_log(old));
        assert!(!already_judged(&s, &pr(), &["ci-red"]));
    }

    #[test]
    fn a_missing_judge_or_diff_needs_a_human() {
        let line = run(
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(false),
            &answer(false),
        );
        assert_eq!(line.reasons, vec!["judge-off"]);
        let line = run(
            &[],
            Some(DiffFetch::Failed("too big".into())),
            &rules(true),
            &answer(false),
        );
        assert_eq!(line.reasons, vec!["diff-unreadable"]);
        assert_eq!(line.judge_error.as_deref(), Some("diff: too big"));
        let refused = "HTTP 406: the diff exceeded the maximum number of lines".to_string();
        let line = run(
            &[],
            Some(DiffFetch::TooLarge(refused)),
            &rules(true),
            &answer(false),
        );
        assert_eq!(line.reasons, vec!["diff-too-large"]);
    }

    #[test]
    fn a_refused_key_stops_the_run() {
        let refuse = |_: &Judge, _: &str| -> Result<Asked, String> { Err("refused".into()) };
        let r = evaluate(
            &pr(),
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &refuse,
            "run",
        );
        assert!(r.is_err());
    }

    #[test]
    fn the_log_line_keeps_its_field_names() {
        let line = run(
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &answer(false),
        );
        let v = serde_json::to_value(&line).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "author",
                "head",
                "inputTokens",
                "judge",
                "judgeError",
                "judgeRetries",
                "judgeSeconds",
                "model",
                "number",
                "outputTokens",
                "reasons",
                "repo",
                "risk",
                "rules",
                "source",
                "time",
                "title",
                "topics",
                "url",
                "verdict"
            ]
        );
        assert_eq!(v["verdict"], "would-approve");
        assert_eq!(v["repo"], "acme/shop");
        assert_eq!(v["judge"]["answers"]["pricing"], false);
        assert_eq!(v["judge"]["summary"], "Adds shipping to the total.");
        assert_eq!(v["rules"].as_str().unwrap().len(), 16);
    }

    #[test]
    fn already_judged_at_this_head_is_skipped() {
        let line = run(
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &answer(false),
        );
        let log = format!("{}\nnot json\n", serde_json::to_string(&line).unwrap());
        let s = seen(&read_log(&log));
        let mut p = pr();
        assert!(already_judged(&s, &p, &[]));
        // The same answer is available from the URL and head alone, before any details are read.
        assert!(s.contains(&head_key(&p.url, &p.head)));
        p.head = "def456".into();
        assert!(!already_judged(&s, &p, &[]));
        assert!(!s.contains(&head_key(&p.url, &p.head)));
    }

    #[test]
    fn a_final_verdict_stays_and_a_not_ready_one_is_replaced() {
        let line = |head: &str, verdict: &str, reasons: &[&str]| Logged {
            url: "https://example.test/o/r/pull/1".into(),
            head: head.into(),
            verdict: verdict.into(),
            reasons: reasons.iter().map(|r| r.to_string()).collect(),
            risk: None,
            topics: Vec::new(),
        };
        let n = notes(&[
            line("a", "not-ready", &["ci-red"]),
            line("a", "would-approve", &[]),
            line("a", "not-ready", &["changes-requested"]),
            line("b", "not-ready", &["ci-red"]),
            line("b", "not-ready", &["open-threads"]),
        ]);
        let at = |head: &str| n.get(&head_key("https://example.test/o/r/pull/1", head));
        assert_eq!(at("a").unwrap().verdict, "would-approve");
        assert_eq!(at("b").unwrap().reasons, vec!["open-threads".to_string()]);
        assert_eq!(at("c"), None);
    }

    #[test]
    fn an_item_gets_the_verdict_for_its_own_head_only() {
        let mut items = vec![classify::classify(pr(), "me")];
        let p = pr();
        let mut n = HashMap::new();
        n.insert(
            head_key(&p.url, &p.head),
            Note {
                verdict: "needs-human".into(),
                reasons: vec!["topic-hit".into()],
                risk: None,
            },
        );
        annotate(&mut items, &n);
        let v = serde_json::to_value(&items[0]).unwrap();
        assert_eq!(
            v["shadow"],
            serde_json::json!({"verdict": "needs-human", "reasons": ["topic-hit"]})
        );
        items[0].pr.head = "moved".into();
        annotate(&mut items, &n);
        assert!(serde_json::to_value(&items[0])
            .unwrap()
            .get("shadow")
            .is_none());
    }

    #[test]
    fn a_not_ready_head_is_checked_again_once_its_blockers_change() {
        let line = run(
            &["ci-pending"],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &answer(false),
        );
        let s = seen(&read_log(&serde_json::to_string(&line).unwrap()));
        let p = pr();
        assert!(already_judged(&s, &p, &["ci-pending"]));
        assert!(!already_judged(&s, &p, &["open-threads"]));
        assert!(!already_judged(&s, &p, &[]));
        // So a not-ready head is never left out before its details are read.
        assert!(!s.contains(&head_key(&p.url, &p.head)));
    }

    #[test]
    fn the_summary_keeps_its_field_names() {
        let mut s = Summary::default();
        s.add(&run(
            &[],
            Some(DiffFetch::Text(DIFF.into())),
            &rules(true),
            &answer(true),
        ));
        let v = serde_json::to_value(&s).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "checked",
                "inputTokens",
                "judgeFailures",
                "judged",
                "log",
                "outputTokens",
                "reasons",
                "skipped",
                "verdicts"
            ]
        );
        assert_eq!(v["verdicts"]["needs-human"], 1);
        assert_eq!(v["reasons"]["judge:pricing"], 1);
    }

    fn reviewed(by: &str, at: &str, bot: bool) -> crate::classify::Review {
        crate::classify::Review {
            author: by.to_string(),
            author_id: String::new(),
            state: "COMMENTED".to_string(),
            commit: "abc".to_string(),
            submitted_at: at.to_string(),
            bot,
        }
    }

    #[test]
    fn a_verdict_waits_for_a_review_and_then_for_quiet() {
        let now = crate::time::epoch("2026-01-02T12:00:00Z").unwrap();
        let mut p = pr();
        p.head_committed_at = "2026-01-02T06:00:00Z".to_string();
        assert_eq!(waiting(&p, 0.0, now), None);
        assert_eq!(waiting(&p, 2.0, now), Some("no-review"));

        // A bot and the author do not count as a teammate's review.
        let author = p.author.clone();
        p.reviews = vec![
            reviewed("helper", "2026-01-02T07:00:00Z", true),
            reviewed(&author, "2026-01-02T07:00:00Z", false),
        ];
        assert_eq!(waiting(&p, 2.0, now), Some("no-review"));

        p.reviews
            .push(reviewed("peer", "2026-01-02T11:00:00Z", false));
        assert_eq!(waiting(&p, 2.0, now), Some("not-quiet"));
        assert_eq!(waiting(&p, 2.0, now + 3601), None);

        // A commit after the review starts the wait again.
        p.head_committed_at = "2026-01-02T12:30:00Z".to_string();
        assert_eq!(waiting(&p, 2.0, now + 3601), Some("not-quiet"));
    }
}
