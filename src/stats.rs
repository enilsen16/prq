//! Numbers that show whether review is getting faster: how long an approval
//! takes, how much review traffic a pull request gets, and how many open pull
//! requests sit behind a change request.

use crate::classify::Pr;
use crate::report::{clock_start, median};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// What one merged pull request adds to the numbers.
#[derive(Debug, Default, PartialEq)]
pub struct Sample {
    pub repo: String,
    pub hours_to_first_review: Option<f64>,
    pub hours_to_approval: Option<f64>,
    pub review_posts: u64,
    pub bot_review_posts: u64,
    pub peer_review_posts: u64,
    pub threads: u64,
    pub commits: u64,
    pub revert: bool,
}

fn time(v: &Value) -> Option<i64> {
    v.as_str().and_then(crate::time::epoch)
}

fn hours(from: Option<i64>, to: Option<i64>) -> Option<f64> {
    Some((to? - from?).max(0) as f64 / 3600.0)
}

/// Reads one merged pull request node. A person is a `User` other than the
/// author, so a bot review or an author's own review never stops a clock.
pub fn sample(node: &Value) -> Sample {
    let author = node["author"]["login"].as_str().unwrap_or_default();
    let reviews: Vec<&Value> = node["reviews"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let by_person = |r: &Value| {
        r["author"]["__typename"] == "User" && r["author"]["login"].as_str() != Some(author)
    };
    let first_review = reviews
        .iter()
        .filter(|r| by_person(r))
        .filter_map(|r| time(&r["submittedAt"]))
        .min();
    let first_approval = reviews
        .iter()
        .filter(|r| by_person(r))
        .filter(|r| r["state"] == "APPROVED")
        .filter_map(|r| time(&r["submittedAt"]))
        .min();
    let created = time(&node["createdAt"]);
    let ready_event = node["timelineItems"]["nodes"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|e| time(&e["createdAt"]));
    let bots = reviews
        .iter()
        .filter(|r| r["author"]["__typename"] == "Bot")
        .count() as u64;
    Sample {
        repo: node["repository"]["nameWithOwner"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        hours_to_first_review: hours(
            clock_start(created, ready_event, first_review),
            first_review,
        ),
        hours_to_approval: hours(
            clock_start(created, ready_event, first_approval),
            first_approval,
        ),
        // The total covers reviews past the first page, which the node list does not.
        review_posts: node["reviews"]["totalCount"]
            .as_u64()
            .unwrap_or(reviews.len() as u64),
        bot_review_posts: bots,
        // The author's replies to review threads are also review posts, so peers are counted apart.
        peer_review_posts: reviews.iter().filter(|r| by_person(r)).count() as u64,
        threads: node["reviewThreads"]["totalCount"].as_u64().unwrap_or(0),
        commits: node["commits"]["totalCount"].as_u64().unwrap_or(0),
        revert: node["title"]
            .as_str()
            .is_some_and(|t| t.trim_start().to_lowercase().starts_with("revert")),
    }
}

#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Numbers {
    pub merged: usize,
    pub approved_by_a_person: usize,
    pub median_hours_to_first_review: Option<f64>,
    pub median_hours_to_approval: Option<f64>,
    pub review_posts_per_pr: f64,
    pub bot_review_posts_per_pr: f64,
    pub peer_review_posts_per_pr: f64,
    pub threads_per_pr: f64,
    pub commits_per_pr: f64,
    pub reverts: usize,
}

fn per_pr(total: u64, n: usize) -> f64 {
    if n == 0 {
        return 0.0;
    }
    (total as f64 / n as f64 * 10.0).round() / 10.0
}

pub fn numbers<'a>(samples: impl IntoIterator<Item = &'a Sample>) -> Numbers {
    let s: Vec<&Sample> = samples.into_iter().collect();
    let n = s.len();
    let sum = |f: fn(&Sample) -> u64| per_pr(s.iter().map(|x| f(x)).sum(), n);
    Numbers {
        merged: n,
        approved_by_a_person: s.iter().filter(|x| x.hours_to_approval.is_some()).count(),
        median_hours_to_first_review: median(
            s.iter().filter_map(|x| x.hours_to_first_review).collect(),
        ),
        median_hours_to_approval: median(s.iter().filter_map(|x| x.hours_to_approval).collect()),
        review_posts_per_pr: sum(|x| x.review_posts),
        bot_review_posts_per_pr: sum(|x| x.bot_review_posts),
        peer_review_posts_per_pr: sum(|x| x.peer_review_posts),
        threads_per_pr: sum(|x| x.threads),
        commits_per_pr: sum(|x| x.commits),
        reverts: s.iter().filter(|x| x.revert).count(),
    }
}

/// Open pull requests that a change request still blocks, split by whose they are.
#[derive(Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Standing {
    pub open: usize,
    pub viewer: usize,
    pub team: usize,
}

pub fn standing(open: &[Pr], me: &str) -> Standing {
    let blocked: Vec<&Pr> = open
        .iter()
        .filter(|p| !p.changes_requested.is_empty())
        .collect();
    let viewer = blocked.iter().filter(|p| p.authored_by(me)).count();
    Standing {
        open: open.len(),
        viewer,
        team: blocked.len() - viewer,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub at: String,
    pub since: String,
    #[serde(flatten)]
    pub all: Numbers,
    pub standing_change_requests: Standing,
    pub by_repo: BTreeMap<String, Numbers>,
    pub warnings: Vec<String>,
}

pub fn build(
    at: String,
    since: String,
    samples: &[Sample],
    standing: Standing,
    warnings: Vec<String>,
) -> Stats {
    let mut repos: BTreeMap<&str, Vec<&Sample>> = BTreeMap::new();
    for s in samples {
        repos.entry(&s.repo).or_default().push(s);
    }
    Stats {
        at,
        since,
        all: numbers(samples),
        standing_change_requests: standing,
        by_repo: repos
            .into_iter()
            .map(|(r, s)| (r.to_string(), numbers(s)))
            .collect(),
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn node(reviews: Value) -> Value {
        json!({
            "title": "Add a cart total",
            "createdAt": "2026-01-01T00:00:00Z",
            "author": {"login": "ana"},
            "repository": {"nameWithOwner": "acme/shop"},
            "commits": {"totalCount": 3},
            "reviewThreads": {"totalCount": 4},
            "timelineItems": {"nodes": []},
            "reviews": {"totalCount": reviews.as_array().unwrap().len(), "nodes": reviews},
        })
    }

    fn review(login: &str, kind: &str, state: &str, at: &str) -> Value {
        json!({"state": state, "submittedAt": at, "author": {"login": login, "__typename": kind}})
    }

    #[test]
    fn clocks_stop_at_the_first_review_and_first_approval_by_another_person() {
        let s = sample(&node(json!([
            review("lint-bot", "Bot", "APPROVED", "2026-01-01T00:05:00Z"),
            review("ana", "User", "COMMENTED", "2026-01-01T00:30:00Z"),
            review("ben", "User", "COMMENTED", "2026-01-01T01:00:00Z"),
            review("ben", "User", "APPROVED", "2026-01-01T05:00:00Z"),
        ])));
        assert_eq!(s.hours_to_first_review, Some(1.0));
        assert_eq!(s.hours_to_approval, Some(5.0));
        assert_eq!(
            (s.review_posts, s.bot_review_posts, s.peer_review_posts),
            (4, 1, 2)
        );
        assert_eq!((s.threads, s.commits, s.revert), (4, 3, false));
        assert_eq!(s.repo, "acme/shop");
    }

    #[test]
    fn a_pull_request_only_a_bot_approved_has_no_approval_time() {
        let s = sample(&node(json!([review(
            "lint-bot",
            "Bot",
            "APPROVED",
            "2026-01-01T00:05:00Z"
        )])));
        assert_eq!(s.hours_to_approval, None);
        assert_eq!(s.hours_to_first_review, None);
    }

    #[test]
    fn the_clock_starts_when_a_draft_is_marked_ready() {
        let mut n = node(json!([review(
            "ben",
            "User",
            "APPROVED",
            "2026-01-01T05:00:00Z"
        )]));
        n["timelineItems"] = json!({"nodes": [{"createdAt": "2026-01-01T03:00:00Z"}]});
        assert_eq!(sample(&n).hours_to_approval, Some(2.0));
    }

    #[test]
    fn a_revert_is_read_from_the_title() {
        let mut n = node(json!([]));
        n["title"] = json!("Revert \"Add a cart total\"");
        assert!(sample(&n).revert);
    }

    #[test]
    fn numbers_take_medians_of_times_and_means_of_counts() {
        let s = |h: Option<f64>, posts, threads| Sample {
            hours_to_approval: h,
            review_posts: posts,
            threads,
            ..Sample::default()
        };
        let n = numbers(&[s(Some(2.0), 4, 1), s(Some(10.0), 8, 2), s(None, 12, 6)]);
        assert_eq!(n.merged, 3);
        assert_eq!(n.approved_by_a_person, 2);
        assert_eq!(n.median_hours_to_approval, Some(6.0));
        assert_eq!(n.review_posts_per_pr, 8.0);
        assert_eq!(n.threads_per_pr, 3.0);
        assert_eq!(numbers(&[]).threads_per_pr, 0.0);
    }

    #[test]
    fn the_output_keeps_its_field_names() {
        let out = build(
            "2026-01-08T00:00:00Z".into(),
            "2026-01-01".into(),
            &[Sample {
                repo: "acme/shop".into(),
                ..Sample::default()
            }],
            Standing::default(),
            Vec::new(),
        );
        let v = serde_json::to_value(&out).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "approvedByAPerson",
                "at",
                "botReviewPostsPerPr",
                "byRepo",
                "commitsPerPr",
                "medianHoursToApproval",
                "medianHoursToFirstReview",
                "merged",
                "peerReviewPostsPerPr",
                "reverts",
                "reviewPostsPerPr",
                "since",
                "standingChangeRequests",
                "threadsPerPr",
                "warnings",
            ]
        );
        assert_eq!(v["byRepo"]["acme/shop"]["merged"], 1);
        assert_eq!(
            v["standingChangeRequests"],
            json!({"open": 0, "viewer": 0, "team": 0})
        );
    }
}
