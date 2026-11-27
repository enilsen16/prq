//! Facts about what a pull request changes, read from its diff alone.

use crate::diff::FileDiff;
use crate::watch::{Rules, TopicHit};
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Each symbol list stops here, so one huge change cannot flood the output.
const MAX_SYMBOLS: usize = 20;
const MAX_TESTS: usize = 30;

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Split {
    pub code: usize,
    pub tests: usize,
    pub docs: usize,
    pub generated: usize,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Area {
    pub path: String,
    pub files: usize,
    pub lines: usize,
    /// True when every changed file in the area is a test.
    pub tests_only: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub file: String,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Symbols {
    pub added: Vec<Symbol>,
    pub removed: Vec<Symbol>,
    /// Declared on both a removed and an added line, so its signature or kind changed.
    pub changed: Vec<Symbol>,
    /// Declared on an unchanged line, with changed lines inside it.
    pub edited: Vec<Symbol>,
    /// How many symbols the three lists left out.
    pub more: usize,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Claim {
    /// The conventional-commit type in the title, such as fix or feat.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Description {
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
    /// Changed lines by kind of file.
    pub split: Split,
    pub areas: Vec<Area>,
    pub symbols: Symbols,
    pub tests_added: Vec<String>,
    pub claim: Claim,
    pub topics: Vec<TopicHit>,
    /// True when at least one watch topic hit.
    pub watch: bool,
}

fn declaration() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^\s*(?:export\s+)?(?:pub(?:\([^)]*\))?\s+)?(?:(?:public|private|protected|static|final|abstract)\s+)*(?:async\s+)?(?:func|fun|fn|defp?|defmacrop?|function|class|interface|struct|enum|trait|type)\s+(?:\([^)]*\)\s*)?([A-Za-z_][A-Za-z0-9_]*)",
        )
        .expect("declaration pattern")
    })
}

/// True for a line that declares a function or type, at any indent.
pub fn is_declaration(line: &str) -> bool {
    declaration().is_match(line)
}

fn declared(lines: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in lines {
        if let Some(c) = declaration().captures(line) {
            let name = c[1].to_string();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

fn area_of(path: &str, depth: usize) -> String {
    let dirs: Vec<&str> = path.split('/').collect();
    let dirs = &dirs[..dirs.len() - 1];
    if dirs.is_empty() {
        return ".".to_string();
    }
    dirs[..dirs.len().min(depth)].join("/")
}

/// The ticket a title names, if any.
pub fn ticket(title: &str) -> Option<String> {
    claim(title).ticket
}

fn claim(title: &str) -> Claim {
    static KIND: OnceLock<Regex> = OnceLock::new();
    static TICKET: OnceLock<Regex> = OnceLock::new();
    let kind =
        KIND.get_or_init(|| Regex::new(r"^\s*([a-z]+)(?:\([^)]*\))?!?:").expect("type pattern"));
    let ticket =
        TICKET.get_or_init(|| Regex::new(r"\b[A-Z][A-Z0-9]+-\d+\b").expect("ticket pattern"));
    Claim {
        kind: kind.captures(title).map(|c| c[1].to_string()),
        ticket: ticket.find(title).map(|m| m.as_str().to_string()),
    }
}

pub fn describe(title: &str, files: &[FileDiff], rules: &Rules) -> Description {
    let mut split = Split::default();
    let mut areas: BTreeMap<String, Area> = BTreeMap::new();
    let (mut added, mut removed, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    let mut edited = Vec::new();
    let mut tests_added = Vec::new();

    for f in files {
        let lines = f.added.len() + f.removed.len();
        let kind = rules.kind(&f.path);
        match kind {
            "generated" => split.generated += lines,
            "test" => split.tests += lines,
            "docs" => split.docs += lines,
            _ => split.code += lines,
        }
        let area = areas
            .entry(area_of(&f.path, rules.area_depth))
            .or_insert_with_key(|path| Area {
                path: path.clone(),
                files: 0,
                lines: 0,
                tests_only: true,
            });
        area.files += 1;
        area.lines += lines;
        area.tests_only &= kind == "test";

        let (new, old) = (declared(&f.added), declared(&f.removed));
        let symbol = |name: &String| Symbol {
            name: name.clone(),
            file: f.path.clone(),
        };
        match kind {
            "test" => tests_added.extend(new.iter().filter(|n| !old.contains(n)).cloned()),
            "code" => {
                changed.extend(new.iter().filter(|n| old.contains(n)).map(symbol));
                added.extend(new.iter().filter(|n| !old.contains(n)).map(symbol));
                removed.extend(old.iter().filter(|n| !new.contains(n)).map(symbol));
                edited.extend(
                    declared(&f.scopes)
                        .iter()
                        .filter(|n| !new.contains(n) && !old.contains(n))
                        .map(symbol),
                );
            }
            _ => {}
        }
    }

    let mut areas: Vec<Area> = areas.into_values().collect();
    areas.sort_by(|a, b| b.lines.cmp(&a.lines).then(a.path.cmp(&b.path)));
    let more = [&added, &removed, &changed, &edited]
        .iter()
        .map(|l| l.len().saturating_sub(MAX_SYMBOLS))
        .sum();
    for list in [&mut added, &mut removed, &mut changed, &mut edited] {
        list.truncate(MAX_SYMBOLS);
    }
    tests_added.truncate(MAX_TESTS);
    let topics = rules.hits(files);

    Description {
        files: files.len(),
        additions: files.iter().map(|f| f.added.len()).sum(),
        deletions: files.iter().map(|f| f.removed.len()).sum(),
        split,
        areas,
        symbols: Symbols {
            added,
            removed,
            changed,
            edited,
            more,
        },
        tests_added,
        claim: claim(title),
        watch: !topics.is_empty(),
        topics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff;
    use crate::watch::DEFAULT_CONFIG;

    const DIFF: &str = "\
diff --git a/billing/charge/capture.go b/billing/charge/capture.go
--- a/billing/charge/capture.go
+++ b/billing/charge/capture.go
@@ -1,6 +1,9 @@
-func capture(amount int) error {
+func capture(ctx context.Context, amount int) error {
 	return nil
 }
-func legacyRetry() {}
+func (c *Client) RetryBusy(n int) bool {
+	return n < 3
+}
+type CaptureResult struct {
diff --git a/billing/charge/capture_test.go b/billing/charge/capture_test.go
--- a/billing/charge/capture_test.go
+++ b/billing/charge/capture_test.go
@@ -1,1 +1,3 @@
+func TestRetryBusy(t *testing.T) {
+	t.Parallel()
+}
diff --git a/db/migrations/0007_add_busy_flag.sql b/db/migrations/0007_add_busy_flag.sql
new file mode 100644
--- /dev/null
+++ b/db/migrations/0007_add_busy_flag.sql
@@ -0,0 +1 @@
+ALTER TABLE captures ADD COLUMN busy BOOL;
diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1 +1,2 @@
+One more line.
";

    fn described(title: &str) -> Description {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        describe(title, &diff::parse(DIFF), &rules)
    }

    fn names(list: &[Symbol]) -> Vec<&str> {
        list.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn counts_lines_by_kind_of_file() {
        let d = described("fix: retry a busy capture");
        assert_eq!((d.files, d.additions, d.deletions), (4, 10, 2));
        assert_eq!(
            d.split,
            Split {
                code: 8,
                tests: 3,
                docs: 1,
                generated: 0
            }
        );
    }

    #[test]
    fn groups_files_into_areas_largest_first() {
        let d = described("fix: retry a busy capture");
        let paths: Vec<&str> = d.areas.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(paths, vec!["billing/charge", ".", "db/migrations"]);
        assert_eq!((d.areas[0].files, d.areas[0].lines), (2, 10));
        assert!(!d.areas[0].tests_only);
    }

    #[test]
    fn sorts_declarations_into_added_removed_and_changed() {
        let d = described("fix: retry a busy capture");
        assert_eq!(names(&d.symbols.added), vec!["RetryBusy", "CaptureResult"]);
        assert_eq!(names(&d.symbols.removed), vec!["legacyRetry"]);
        assert_eq!(names(&d.symbols.changed), vec!["capture"]);
        assert_eq!(d.symbols.more, 0);
        assert_eq!(d.tests_added, vec!["TestRetryBusy"]);
    }

    #[test]
    fn a_body_edit_lists_the_function_as_edited() {
        let files = diff::parse(
            "diff --git a/cart/add.go b/cart/add.go\n@@ -4,3 +4,4 @@ func Add(n int) int {\n \tkeep()\n+\tcheck(n)\n",
        );
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let d = describe("fix: check the count", &files, &rules);
        assert_eq!(names(&d.symbols.edited), vec!["Add"]);
        assert!(d.symbols.changed.is_empty());
    }

    #[test]
    fn an_indented_function_is_the_scope_of_the_lines_inside_it() {
        let files = diff::parse(
            "diff --git a/lib/cart.ex b/lib/cart.ex\n@@ -4,5 +4,6 @@ defmodule Cart do\n   defp total(items) do\n     keep()\n+    check(items)\n   end\n",
        );
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let d = describe("fix: check the items", &files, &rules);
        assert_eq!(names(&d.symbols.edited), vec!["total"]);
    }

    #[test]
    fn a_method_with_visibility_words_is_a_declaration() {
        for line in [
            "    public function refuse(Listing $l): bool",
            "    private static function total(array $items)",
            "    protected fun total(items: List<Item>): Int {",
        ] {
            assert!(is_declaration(line), "{line}");
        }
        assert!(!is_declaration("    public $total = 0;"));
    }

    #[test]
    fn reads_the_claim_from_the_title() {
        let d = described("fix(billing): PAY-142 retry a busy capture");
        assert_eq!(d.claim.kind.as_deref(), Some("fix"));
        assert_eq!(d.claim.ticket.as_deref(), Some("PAY-142"));
        let plain = described("Retry a busy capture");
        assert_eq!(plain.claim, Claim::default());
    }

    #[test]
    fn reports_the_watch_topics_that_hit() {
        let d = described("fix: retry a busy capture");
        assert!(d.watch);
        assert_eq!(d.topics.len(), 1);
        assert_eq!(d.topics[0].name, "schema");
        assert_eq!(
            d.topics[0].evidence[0].file,
            "db/migrations/0007_add_busy_flag.sql"
        );
    }

    #[test]
    fn output_keeps_its_field_names() {
        let v = serde_json::to_value(described("fix: PAY-1 x")).unwrap();
        for key in [
            "files",
            "additions",
            "deletions",
            "split",
            "areas",
            "symbols",
            "testsAdded",
            "claim",
            "topics",
            "watch",
        ] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
        assert_eq!(v["claim"]["type"], "fix");
        assert_eq!(v["areas"][0]["testsOnly"], false);
    }

    #[test]
    fn a_tests_only_area_is_marked() {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        let files = diff::parse(
            "diff --git a/cart/add_test.go b/cart/add_test.go\n@@ -1 +1,2 @@\n+func TestAdd(t *testing.T) {}\n",
        );
        let d = describe("test: cover add", &files, &rules);
        assert!(d.areas[0].tests_only);
        assert!(!d.watch);
    }
}
