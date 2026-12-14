//! Watch rules: which changed files and lines make a pull request worth a look.

use crate::diff::FileDiff;
use crate::judge::{Judge, JudgeConfig, Question};
use crate::shared::clip;
use regex::Regex;
use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG: &str = include_str!("../watch.example.toml");

/// At most this many pieces of evidence are kept per topic, so output stays small.
const MAX_EVIDENCE: usize = 5;

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    area_depth: usize,
    wait_hours: f64,
    test_paths: Vec<String>,
    generated_paths: Vec<String>,
    doc_paths: Vec<String>,
    template_prompts: Vec<String>,
    topic: Vec<TopicConfig>,
    judge: Option<JudgeConfig>,
    question: Vec<Question>,
}

impl Default for Config {
    fn default() -> Self {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect();
        Config {
            area_depth: 2,
            wait_hours: 0.0,
            test_paths: list(&[
                r"(^|/)tests?/",
                r"(^|/)testing/",
                r"(^|/)__tests__/",
                r"(^|/)testdata/",
                r"_test\.[a-z]+$",
                r"\.(test|spec)\.[jt]sx?$",
                r"(^|/)test_[^/]+\.py$",
            ]),
            generated_paths: list(&[
                r"\.pb\.go$",
                r"\.gen\.[a-z]+$",
                r"(^|/)(generated|vendor|node_modules)/",
                r"\.lock$",
                r"(^|/)(go\.sum|package-lock\.json|pnpm-lock\.yaml)$",
            ]),
            doc_paths: list(&[r"\.(mdx?|rst|adoc)$", r"(^|/)docs?/"]),
            template_prompts: list(&["describe your changes"]),
            topic: Vec::new(),
            judge: None,
            question: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TopicConfig {
    name: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    added: Vec<String>,
    #[serde(default)]
    removed: Vec<String>,
    #[serde(default)]
    ignore_tests: bool,
}

struct Topic {
    name: String,
    paths: Vec<Regex>,
    added: Vec<Regex>,
    removed: Vec<Regex>,
    ignore_tests: bool,
}

pub struct Rules {
    pub area_depth: usize,
    /// How long a reviewed pull request must go without a commit or a review
    /// before `run` gives it a final verdict. Zero turns the wait off.
    pub wait_hours: f64,
    /// Lines of a pull request template that a summary skips, in lower case.
    pub template_prompts: Vec<String>,
    tests: Vec<Regex>,
    generated: Vec<Regex>,
    docs: Vec<Regex>,
    topics: Vec<Topic>,
    /// Off when the file has no `[judge]` section.
    pub judge: Option<Judge>,
    /// Names the exact rule text a verdict was made under.
    pub hash: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Evidence {
    pub file: String,
    /// The changed line that matched, with its + or - sign. Absent for a path match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TopicHit {
    pub name: String,
    /// How many files matched. `evidence` may list fewer.
    pub files: usize,
    pub evidence: Vec<Evidence>,
}

/// FNV-1a is enough to tell rule files apart and needs no extra crate.
fn fnv1a(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn compile(patterns: &[String], what: &str) -> Result<Vec<Regex>, String> {
    patterns
        .iter()
        .map(|p| Regex::new(p).map_err(|e| format!("bad pattern in {what}: {e}")))
        .collect()
}

fn any(patterns: &[Regex], text: &str) -> bool {
    patterns.iter().any(|p| p.is_match(text))
}

/// Matched lines are cut to this many characters in the evidence.
const MAX_LINE: usize = 160;

impl Rules {
    pub fn from_toml(text: &str) -> Result<Rules, String> {
        let config: Config = toml::from_str(text).map_err(|e| format!("bad watch file: {e}"))?;
        let mut topics = Vec::new();
        for t in &config.topic {
            if t.paths.is_empty() && t.added.is_empty() && t.removed.is_empty() {
                return Err(format!(
                    "topic {} has no paths, added or removed patterns",
                    t.name
                ));
            }
            let what = format!("topic {}", t.name);
            topics.push(Topic {
                name: t.name.clone(),
                paths: compile(&t.paths, &what)?,
                added: compile(&t.added, &what)?,
                removed: compile(&t.removed, &what)?,
                ignore_tests: t.ignore_tests,
            });
        }
        let judge = match (config.judge, config.question) {
            (Some(j), q) => Some(Judge::new(j, q)?),
            (None, q) if q.is_empty() => None,
            (None, _) => return Err("[[question]] entries need a [judge] section".into()),
        };
        Ok(Rules {
            judge,
            hash: fnv1a(text),
            area_depth: config.area_depth.max(1),
            wait_hours: config.wait_hours.max(0.0),
            template_prompts: config
                .template_prompts
                .iter()
                .map(|p| {
                    p.trim_matches(|c: char| c.is_whitespace() || "#*_:?.".contains(c))
                        .to_lowercase()
                })
                .collect(),
            tests: compile(&config.test_paths, "test_paths")?,
            generated: compile(&config.generated_paths, "generated_paths")?,
            docs: compile(&config.doc_paths, "doc_paths")?,
            topics,
        })
    }

    /// Sorts a path into generated, test, docs or code. Generated wins, so a
    /// generated file under a test directory does not count as a test.
    pub fn kind(&self, path: &str) -> &'static str {
        if any(&self.generated, path) {
            "generated"
        } else if any(&self.tests, path) {
            "test"
        } else if any(&self.docs, path) {
            "docs"
        } else {
            "code"
        }
    }

    /// The diff the judge reads. Generated files are left out when the change
    /// also touches a file that is not generated, since they follow from it.
    /// A change made only of generated files is read whole, so none goes unread.
    pub fn judge_input<'a>(&self, diff: &'a str, files: &[FileDiff]) -> std::borrow::Cow<'a, str> {
        let generated = |path: &str| self.kind(path) == "generated";
        let some = files.iter().any(|f| generated(&f.path));
        let all = files.iter().all(|f| generated(&f.path));
        if some && !all {
            std::borrow::Cow::Owned(crate::diff::without(diff, generated))
        } else {
            std::borrow::Cow::Borrowed(diff)
        }
    }

    pub fn hits(&self, files: &[FileDiff]) -> Vec<TopicHit> {
        self.topics
            .iter()
            .filter_map(|topic| {
                let evidence: Vec<Evidence> = files
                    .iter()
                    .filter_map(|f| self.file_hit(topic, f))
                    .collect();
                if evidence.is_empty() {
                    return None;
                }
                Some(TopicHit {
                    name: topic.name.clone(),
                    files: evidence.len(),
                    evidence: evidence.into_iter().take(MAX_EVIDENCE).collect(),
                })
            })
            .collect()
    }

    fn file_hit(&self, topic: &Topic, file: &FileDiff) -> Option<Evidence> {
        let kind = self.kind(&file.path);
        if topic.ignore_tests && kind == "test" {
            return None;
        }
        let renamed_from = file.old_path.as_deref().unwrap_or("");
        // A rename counts under both names, so moving a file out of a watched path still hits.
        if !topic.paths.is_empty()
            && !any(&topic.paths, &file.path)
            && !any(&topic.paths, renamed_from)
        {
            return None;
        }
        if topic.added.is_empty() && topic.removed.is_empty() {
            return Some(Evidence {
                file: file.path.clone(),
                line: None,
            });
        }
        if kind == "generated" {
            return None;
        }
        let added = file.added.iter().find(|l| any(&topic.added, l));
        let removed = file.removed.iter().find(|l| any(&topic.removed, l));
        if (!topic.added.is_empty() && added.is_none())
            || (!topic.removed.is_empty() && removed.is_none())
        {
            return None;
        }
        let line = match (added, removed) {
            (Some(a), _) => format!("+{}", clip(a.trim(), MAX_LINE)),
            (None, Some(r)) => format!("-{}", clip(r.trim(), MAX_LINE)),
            (None, None) => return None,
        };
        Some(Evidence {
            file: file.path.clone(),
            line: Some(line),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, added: &[&str], removed: &[&str]) -> FileDiff {
        FileDiff {
            path: path.into(),
            status: "modified",
            added: added.iter().map(|s| s.to_string()).collect(),
            removed: removed.iter().map(|s| s.to_string()).collect(),
            ..FileDiff::default()
        }
    }

    fn names(hits: &[TopicHit]) -> Vec<&str> {
        hits.iter().map(|h| h.name.as_str()).collect()
    }

    #[test]
    fn the_shipped_defaults_load_and_catch_the_exact_things() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let files = [
            file(
                "db/migrations/0042_add_column.sql",
                &["ALTER TABLE t ADD c INT;"],
                &[],
            ),
            file(".github/workflows/ci.yml", &["  - run: make"], &[]),
            file("go.mod", &["require example.com/lib v1.2.0"], &[]),
            file("api/v1/orders.proto", &["  string id = 1;"], &[]),
            file("AGENTS.md", &["- a rule"], &[]),
        ];
        assert_eq!(
            names(&rules.hits(&files)),
            vec!["schema", "ci", "dependencies", "api", "agent-instructions"]
        );
    }

    #[test]
    fn an_ordinary_change_hits_nothing() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let files = [file(
            "internal/search/rank.go",
            &["return score * 2"],
            &["return score"],
        )];
        assert!(rules.hits(&files).is_empty());
    }

    #[test]
    fn a_path_topic_can_ignore_tests() {
        let rules = Rules::from_toml(
            "[[topic]]\nname = \"billing\"\npaths = ['(^|/)billing/']\nignore_tests = true\n",
        )
        .unwrap();
        assert!(rules
            .hits(&[file("billing/charge_test.go", &["x"], &[])])
            .is_empty());
        let hits = rules.hits(&[file("billing/charge.go", &["x"], &[])]);
        assert_eq!(names(&hits), vec!["billing"]);
        assert_eq!(hits[0].evidence[0].line, None);
    }

    #[test]
    fn a_switch_topic_needs_the_added_and_removed_line_in_one_file() {
        let rules = Rules::from_toml(
            "[[topic]]\nname = \"orm-to-raw-sql\"\nremoved = ['\"gorm\\.io/']\nadded = ['\"database/sql\"']\n",
        )
        .unwrap();
        let switched = file(
            "store/user.go",
            &["\t\"database/sql\""],
            &["\t\"gorm.io/gorm\""],
        );
        let hits = rules.hits(&[switched]);
        assert_eq!(names(&hits), vec!["orm-to-raw-sql"]);
        assert_eq!(
            hits[0].evidence[0].line.as_deref(),
            Some("+\"database/sql\"")
        );

        let split = [
            file("store/a.go", &["\t\"database/sql\""], &[]),
            file("store/b.go", &[], &["\t\"gorm.io/gorm\""]),
        ];
        assert!(rules.hits(&split).is_empty());
    }

    #[test]
    fn a_rename_out_of_a_watched_path_still_hits() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let moved = FileDiff {
            path: "archive/0042.sql".into(),
            old_path: Some("db/migrations/0042.sql".into()),
            status: "renamed",
            ..FileDiff::default()
        };
        assert_eq!(names(&rules.hits(&[moved])), vec!["schema"]);
    }

    #[test]
    fn evidence_is_capped_but_the_file_count_is_not() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let files: Vec<FileDiff> = (0..8)
            .map(|i| file(&format!("db/migrations/{i}.sql"), &["x"], &[]))
            .collect();
        let hits = rules.hits(&files);
        assert_eq!(hits[0].files, 8);
        assert_eq!(hits[0].evidence.len(), MAX_EVIDENCE);
    }

    #[test]
    fn a_topic_with_no_patterns_or_an_unknown_key_is_refused() {
        assert!(Rules::from_toml("[[topic]]\nname = \"empty\"\n").is_err());
        assert!(
            Rules::from_toml("[[topic]]\nname = \"x\"\npaths = ['a']\npath = ['a']\n").is_err()
        );
        assert!(Rules::from_toml("[[topic]]\nname = \"x\"\npaths = ['(']\n").is_err());
    }

    #[test]
    fn the_judge_is_off_without_a_judge_section() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        assert!(rules.judge.is_none());
        assert!(Rules::from_toml("[[question]]\nkey = \"x\"\nask = \"y\"\n").is_err());
    }

    #[test]
    fn a_judge_section_loads_its_questions_and_the_hash_follows_the_text() {
        let text = "[judge]\nprovider = \"bedrock\"\nmodel = \"m\"\nregion = \"r-1\"\n\
                    [[question]]\nkey = \"risky\"\nask = \"true if risky\"\n";
        let rules = Rules::from_toml(text).unwrap();
        let judge = rules.judge.as_ref().unwrap();
        assert_eq!(judge.keys(), vec!["risky"]);
        assert_eq!(judge.config.max_diff_bytes, 150_000);
        assert_eq!(rules.hash.len(), 16);
        assert_ne!(rules.hash, Rules::from_toml(DEFAULT_CONFIG).unwrap().hash);
        assert!(
            Rules::from_toml(&format!("{text}\n# comment\n"))
                .unwrap()
                .hash
                != rules.hash
        );
        assert!(Rules::from_toml(&text.replace("region", "zone")).is_err());
    }

    #[test]
    fn the_judge_skips_generated_files_only_beside_other_files() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let code = "diff --git a/pay/fee.go b/pay/fee.go\n@@ -1 +1 @@\n-a\n+b\n";
        let generated = "diff --git a/api/fee.pb.go b/api/fee.pb.go\n@@ -1 +1 @@\n-c\n+d\n";
        let both = format!("{code}{generated}");
        assert_eq!(rules.judge_input(&both, &crate::diff::parse(&both)), code);
        assert_eq!(
            rules.judge_input(generated, &crate::diff::parse(generated)),
            generated
        );
    }

    #[test]
    fn kinds_sort_generated_before_test_before_docs() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        assert_eq!(rules.kind("api/v1/orders.pb.go"), "generated");
        assert_eq!(rules.kind("billing/charge_test.go"), "test");
        assert_eq!(rules.kind("web/src/cart.test.tsx"), "test");
        assert_eq!(rules.kind("docs/guide.md"), "docs");
        assert_eq!(rules.kind("billing/charge.go"), "code");
    }
}
