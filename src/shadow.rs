//! The shadow approver: works out what it would do with each pull request and
//! writes that down. It never acts on GitHub.

use crate::classify::Pr;
use crate::diff;
use crate::judge::{Answers, Asked};
use crate::verdict::{decide, DiffState, Facts, JudgeState, Verdict};
use crate::watch::Rules;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize)]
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
    pub topics: Vec<String>,
    pub judge: Option<Answers>,
    pub judge_error: Option<String>,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub rules: String,
}

/// The fields a later run needs back from the log. Unknown fields are ignored so
/// old logs stay readable when the line grows.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Logged {
    pub url: String,
    pub head: String,
    pub verdict: String,
    #[serde(default)]
    pub reasons: Vec<String>,
}

pub fn read_log(text: &str) -> Vec<Logged> {
    text.lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// A not-ready line names its blockers, so the same head is judged again once
/// they clear. Any other verdict settles that head for good.
fn key(url: &str, head: &str, not_ready: &[&str]) -> String {
    format!("{url} {head} {}", not_ready.join(","))
}

pub fn seen(log: &[Logged]) -> HashSet<String> {
    log.iter()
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

pub fn already_judged(seen: &HashSet<String>, pr: &Pr, not_ready: &[&str]) -> bool {
    seen.contains(&key(&pr.url, &pr.head, not_ready))
}

/// owner/name, read from the URL because search results carry only the name.
pub fn full_repo(pr: &Pr) -> String {
    pr.url
        .strip_prefix("https://github.com/")
        .and_then(|p| p.split("/pull/").next())
        .unwrap_or(&pr.repo)
        .to_string()
}

/// Works out one verdict. `ask` is only called when nothing else already sends
/// the change to a person, so no money is spent on a foregone answer. An Err
/// from `ask` means the key was refused and is passed up to stop the run.
pub fn evaluate(
    pr: &Pr,
    not_ready: Option<Vec<&'static str>>,
    raw: Option<Result<String, String>>,
    rules: &Rules,
    ask: &dyn Fn(&str) -> Result<Asked, String>,
    source: &'static str,
) -> Result<LogLine, String> {
    let mut topics = Vec::new();
    let mut diff_state = DiffState::Unreadable;
    let mut judge = match &rules.judge {
        None => JudgeState::Off,
        Some(_) => JudgeState::Skipped,
    };
    let (mut input_tokens, mut output_tokens) = (0, 0);
    let ready = not_ready.as_ref().is_none_or(|c| c.is_empty());
    // GitHub refuses diffs past its own size limit, which is the same fact as one past ours.
    if let Some(Err(e)) = &raw {
        if e.contains("too_large") || e.contains("exceeded the maximum") {
            diff_state = DiffState::TooLarge;
        }
    }
    if let (true, Some(Ok(text))) = (ready, &raw) {
        let files = diff::parse(text);
        topics = rules.hits(&files).into_iter().map(|t| t.name).collect();
        diff_state = DiffState::Read {
            files: files.len(),
            expected: pr.changed_files,
        };
        if let Some(j) = &rules.judge {
            if text.len() > j.config.max_diff_bytes {
                diff_state = DiffState::TooLarge;
            }
            let before = decide(&Facts {
                not_ready: None,
                topics: &topics,
                diff: &diff_state,
                judge: &JudgeState::Skipped,
            });
            if before.1 == ["judge-skipped"] {
                let asked = ask(text)?;
                input_tokens = asked.input_tokens;
                output_tokens = asked.output_tokens;
                judge = match asked.result {
                    Ok(a) => JudgeState::Answered(a),
                    Err(e) => JudgeState::Failed(e),
                };
            }
        }
    }
    let (verdict, reasons) = decide(&Facts {
        not_ready,
        topics: &topics,
        diff: &diff_state,
        judge: &judge,
    });
    let asked = matches!(judge, JudgeState::Answered(_) | JudgeState::Failed(_));
    let (answers, judge_error) = match judge {
        JudgeState::Answered(a) => (Some(a), None),
        JudgeState::Failed(e) => (None, Some(e)),
        _ => (None, None),
    };
    let judge_error = judge_error.or_else(|| match &raw {
        Some(Err(e)) if ready => Some(format!("diff: {e}")),
        _ => None,
    });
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
        topics,
        judge: answers,
        judge_error,
        model: rules
            .judge
            .as_ref()
            .filter(|_| asked)
            .map(|j| j.config.model.clone()),
        input_tokens,
        output_tokens,
        rules: rules.hash.clone(),
    })
}

#[derive(Debug, Default, Serialize)]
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

/// Civil date from days since 1970-01-01, after Howard Hinnant's algorithm.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

pub fn format_utc(secs: i64) -> String {
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        t / 3600,
        t % 3600 / 60,
        t % 60
    )
}

pub fn now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_utc(secs)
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

    fn answer(pricing: bool) -> impl Fn(&str) -> Result<Asked, String> {
        move |_| {
            Ok(Asked {
                result: Ok(Answers {
                    flags: vec![("pricing".into(), pricing)],
                    evidence: vec![],
                    summary: "Adds shipping to the total.".into(),
                }),
                input_tokens: 100,
                output_tokens: 20,
            })
        }
    }

    fn run(
        not_ready: Option<Vec<&'static str>>,
        raw: Option<Result<String, String>>,
        rules: &Rules,
        ask: &dyn Fn(&str) -> Result<Asked, String>,
    ) -> LogLine {
        evaluate(&pr(), not_ready, raw, rules, ask, "run").unwrap()
    }

    #[test]
    fn a_clean_diff_the_judge_clears_would_be_approved() {
        let line = run(
            Some(vec![]),
            Some(Ok(DIFF.into())),
            &rules(true),
            &answer(false),
        );
        assert_eq!(line.verdict, Verdict::WouldApprove);
        assert_eq!(line.model.as_deref(), Some("vendor.small"));
        assert_eq!((line.input_tokens, line.output_tokens), (100, 20));
        let line = run(
            Some(vec![]),
            Some(Ok(DIFF.into())),
            &rules(true),
            &answer(true),
        );
        assert_eq!(line.verdict, Verdict::NeedsHuman);
        assert_eq!(line.reasons, vec!["judge:pricing"]);
    }

    #[test]
    fn the_judge_is_not_asked_when_a_rule_or_readiness_already_decides() {
        let calls = Cell::new(0);
        let ask = |d: &str| {
            calls.set(calls.get() + 1);
            answer(false)(d)
        };
        let r = rules(true);
        let line = run(Some(vec![]), Some(Ok(SCHEMA_DIFF.into())), &r, &ask);
        assert_eq!(
            (line.verdict, line.topics.clone()),
            (Verdict::NeedsHuman, vec!["schema".to_string()])
        );
        let line = run(Some(vec!["ci-pending"]), None, &r, &ask);
        assert_eq!(line.verdict, Verdict::NotReady);
        let big = format!("{DIFF}{}", "+x\n".repeat(400));
        let line = run(Some(vec![]), Some(Ok(big)), &r, &ask);
        assert_eq!(line.reasons, vec!["diff-too-large"]);
        assert_eq!(calls.get(), 0);
        assert!(line.model.is_none());
    }

    #[test]
    fn a_missing_judge_or_diff_needs_a_human() {
        let line = run(
            Some(vec![]),
            Some(Ok(DIFF.into())),
            &rules(false),
            &answer(false),
        );
        assert_eq!(line.reasons, vec!["judge-off"]);
        let line = run(
            Some(vec![]),
            Some(Err("too big".into())),
            &rules(true),
            &answer(false),
        );
        assert_eq!(line.reasons, vec!["diff-unreadable"]);
        assert_eq!(line.judge_error.as_deref(), Some("diff: too big"));
        let refused = "HTTP 406: the diff exceeded the maximum number of lines".to_string();
        let line = run(
            Some(vec![]),
            Some(Err(refused)),
            &rules(true),
            &answer(false),
        );
        assert_eq!(line.reasons, vec!["diff-too-large"]);
    }

    #[test]
    fn a_refused_key_stops_the_run() {
        let refuse = |_: &str| -> Result<Asked, String> { Err("refused".into()) };
        let r = evaluate(
            &pr(),
            Some(vec![]),
            Some(Ok(DIFF.into())),
            &rules(true),
            &refuse,
            "run",
        );
        assert!(r.is_err());
    }

    #[test]
    fn the_log_line_keeps_its_field_names() {
        let line = run(
            Some(vec![]),
            Some(Ok(DIFF.into())),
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
                "model",
                "number",
                "outputTokens",
                "reasons",
                "repo",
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
            Some(vec![]),
            Some(Ok(DIFF.into())),
            &rules(true),
            &answer(false),
        );
        let log = format!("{}\nnot json\n", serde_json::to_string(&line).unwrap());
        let s = seen(&read_log(&log));
        let mut p = pr();
        assert!(already_judged(&s, &p, &[]));
        p.head = "def456".into();
        assert!(!already_judged(&s, &p, &[]));
    }

    #[test]
    fn a_not_ready_head_is_checked_again_once_its_blockers_change() {
        let line = run(Some(vec!["ci-pending"]), None, &rules(true), &answer(false));
        let s = seen(&read_log(&serde_json::to_string(&line).unwrap()));
        let p = pr();
        assert!(already_judged(&s, &p, &["ci-pending"]));
        assert!(!already_judged(&s, &p, &["open-threads"]));
        assert!(!already_judged(&s, &p, &[]));
    }

    #[test]
    fn the_summary_keeps_its_field_names() {
        let mut s = Summary::default();
        s.add(&run(
            Some(vec![]),
            Some(Ok(DIFF.into())),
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

    #[test]
    fn formats_times_in_utc() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_772_323_200), "2026-03-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400 + 3_661), "2000-02-29T01:01:01Z");
    }
}
