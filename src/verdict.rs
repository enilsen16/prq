//! Turns the facts about one pull request into a shadow verdict. Plain code
//! decides, so a model can inform the verdict but never make it.

use crate::judge::Answers;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Verdict {
    #[serde(rename = "would-approve")]
    WouldApprove,
    #[serde(rename = "needs-human")]
    NeedsHuman,
    #[serde(rename = "not-ready")]
    NotReady,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::WouldApprove => "would-approve",
            Verdict::NeedsHuman => "needs-human",
            Verdict::NotReady => "not-ready",
        }
    }
}

/// What was learned from the diff itself.
#[derive(Clone, Debug, PartialEq)]
pub enum DiffState {
    /// `expected` is the file count GitHub reports, so a short diff shows up.
    Read {
        files: usize,
        expected: Option<u64>,
    },
    TooLarge,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JudgeState {
    /// No `[judge]` section, so nothing vouches for the change.
    Off,
    /// Not asked, because a rule already sends the change to a person.
    Skipped,
    Failed(String),
    Answered(Answers),
}

pub struct Facts<'a> {
    /// Reasons the PR cannot be approved yet. None when readiness was not checked, as in a replay.
    pub not_ready: Option<Vec<&'static str>>,
    pub topics: &'a [String],
    pub diff: &'a DiffState,
    pub judge: &'a JudgeState,
}

/// Returns the verdict and every reason code behind it, in a fixed order.
pub fn decide(f: &Facts) -> (Verdict, Vec<String>) {
    if let Some(codes) = &f.not_ready {
        if !codes.is_empty() {
            return (
                Verdict::NotReady,
                codes.iter().map(|c| c.to_string()).collect(),
            );
        }
    }
    let mut reasons: Vec<String> = Vec::new();
    if !f.topics.is_empty() {
        reasons.push("topic-hit".into());
    }
    match f.diff {
        DiffState::Read { files: 0, .. } => reasons.push("no-files".into()),
        DiffState::Read {
            files,
            expected: Some(n),
        } if *files as u64 != *n => reasons.push("files-incomplete".into()),
        // GitHub always reports a count, so a missing one is unknown input.
        DiffState::Read { expected: None, .. } => reasons.push("files-incomplete".into()),
        DiffState::Read { .. } => {}
        DiffState::TooLarge => reasons.push("diff-too-large".into()),
        DiffState::Unreadable => reasons.push("diff-unreadable".into()),
    }
    match f.judge {
        JudgeState::Off => reasons.push("judge-off".into()),
        JudgeState::Skipped => {}
        JudgeState::Failed(_) => reasons.push("judge-failed".into()),
        JudgeState::Answered(a) => {
            if a.flags.is_empty() {
                reasons.push("judge-failed".into());
            }
            reasons.extend(
                a.flags
                    .iter()
                    .filter(|(_, yes)| *yes)
                    .map(|(k, _)| format!("judge:{k}")),
            );
        }
    }
    // A skipped judge with no rule behind it would let a change through unread.
    if *f.judge == JudgeState::Skipped && reasons.is_empty() {
        reasons.push("judge-skipped".into());
    }
    if reasons.is_empty() {
        (Verdict::WouldApprove, reasons)
    } else {
        (Verdict::NeedsHuman, reasons)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answers(flags: &[(&str, bool)]) -> JudgeState {
        JudgeState::Answered(Answers {
            flags: flags.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            evidence: Vec::new(),
            summary: "s".into(),
        })
    }

    const CLEAN: DiffState = DiffState::Read {
        files: 2,
        expected: Some(2),
    };

    fn verdict(
        not_ready: Option<Vec<&'static str>>,
        topics: &[&str],
        diff: &DiffState,
        judge: &JudgeState,
    ) -> (Verdict, Vec<String>) {
        let topics: Vec<String> = topics.iter().map(|t| t.to_string()).collect();
        decide(&Facts {
            not_ready,
            topics: &topics,
            diff,
            judge,
        })
    }

    #[test]
    fn a_ready_clean_change_the_judge_clears_would_be_approved() {
        let j = answers(&[("money", false), ("inventory", false)]);
        assert_eq!(
            verdict(Some(vec![]), &[], &CLEAN, &j),
            (Verdict::WouldApprove, vec![])
        );
        assert_eq!(verdict(None, &[], &CLEAN, &j).0, Verdict::WouldApprove);
    }

    #[test]
    fn readiness_wins_over_everything_and_lists_each_blocker() {
        let j = answers(&[("money", true)]);
        let (v, r) = verdict(
            Some(vec!["ci-pending", "open-threads"]),
            &["schema"],
            &DiffState::TooLarge,
            &j,
        );
        assert_eq!(v, Verdict::NotReady);
        assert_eq!(r, vec!["ci-pending", "open-threads"]);
    }

    #[test]
    fn a_topic_hit_needs_a_human_even_when_the_judge_was_not_asked() {
        let (v, r) = verdict(Some(vec![]), &["schema"], &CLEAN, &JudgeState::Skipped);
        assert_eq!(v, Verdict::NeedsHuman);
        assert_eq!(r, vec!["topic-hit"]);
    }

    #[test]
    fn a_skipped_judge_without_a_rule_hit_is_not_a_pass() {
        let (v, r) = verdict(Some(vec![]), &[], &CLEAN, &JudgeState::Skipped);
        assert_eq!(v, Verdict::NeedsHuman);
        assert_eq!(r, vec!["judge-skipped"]);
    }

    #[test]
    fn any_true_answer_needs_a_human() {
        let j = answers(&[("money", false), ("inventory", true)]);
        let (v, r) = verdict(Some(vec![]), &[], &CLEAN, &j);
        assert_eq!(v, Verdict::NeedsHuman);
        assert_eq!(r, vec!["judge:inventory"]);
    }

    #[test]
    fn an_off_failed_or_empty_judge_needs_a_human() {
        for (j, code) in [
            (JudgeState::Off, "judge-off"),
            (JudgeState::Failed("bad json".into()), "judge-failed"),
            (answers(&[]), "judge-failed"),
        ] {
            assert_eq!(
                verdict(Some(vec![]), &[], &CLEAN, &j),
                (Verdict::NeedsHuman, vec![code.to_string()])
            );
        }
    }

    #[test]
    fn a_diff_that_cannot_be_read_in_full_needs_a_human() {
        let j = answers(&[("money", false)]);
        for (d, code) in [
            (DiffState::TooLarge, "diff-too-large"),
            (DiffState::Unreadable, "diff-unreadable"),
            (
                DiffState::Read {
                    files: 0,
                    expected: Some(0),
                },
                "no-files",
            ),
            (
                DiffState::Read {
                    files: 2,
                    expected: Some(3),
                },
                "files-incomplete",
            ),
            (
                DiffState::Read {
                    files: 2,
                    expected: None,
                },
                "files-incomplete",
            ),
        ] {
            assert_eq!(
                verdict(Some(vec![]), &[], &d, &j),
                (Verdict::NeedsHuman, vec![code.to_string()])
            );
        }
    }

    #[test]
    fn reasons_come_in_a_fixed_order() {
        let j = answers(&[("money", true), ("direction", true)]);
        let (_, r) = verdict(None, &["ci"], &DiffState::Unreadable, &j);
        assert_eq!(
            r,
            vec![
                "topic-hit",
                "diff-unreadable",
                "judge:money",
                "judge:direction"
            ]
        );
    }
}
