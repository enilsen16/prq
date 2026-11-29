//! Facts about what a pull request changes, read from its diff alone.

use crate::diff::FileDiff;
use crate::literals::Literals;
use crate::watch::{Rules, TopicHit};
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Each symbol list stops here, so one huge change cannot flood the output.
const MAX_SYMBOLS: usize = 20;
/// Only the first changed symbols carry their old and new line, so a large change stays small.
const MAX_WITH_LINES: usize = 6;
const MAX_TESTS: usize = 30;
const MAX_LINE: usize = 120;
/// A test title longer than this is cut, so a long list of tests stays readable.
const MAX_TITLE: usize = 90;
const MAX_TESTS_EDITED: usize = 15;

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
    /// The old and new declaration line, when one line of each declares the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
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
    /// Tests declared on an unchanged line, with changed lines inside them.
    pub tests_edited: Vec<String>,
    /// Values inside function bodies of code files. Left out when none is found.
    #[serde(skip_serializing_if = "Literals::is_empty")]
    pub literals: Literals,
    pub claim: Claim,
    pub topics: Vec<TopicHit>,
    /// True when at least one watch topic hit.
    pub watch: bool,
}

fn declaration() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^\s*(?:export\s+)?(?:pub(?:\([^)]*\))?\s+)?(?:(?:public|private|protected|static|final|abstract)\s+)*(?:async\s+)?(?:func|fun|fn|defp?|defmacrop?|function|class|interface|struct|enum|trait|type)\s+(?:\([^)]*\)\s*)?([A-Za-z_][A-Za-z0-9_]*[?!]?)",
        )
        .expect("declaration pattern")
    })
}

/// A top-level binding. Only column 0 counts, so locals inside a function do not.
fn binding() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:export\s+)?(?:pub(?:\([^)]*\))?\s+)?(?:const|var|let|static)\s+(?:mut\s+)?([A-Za-z_$][A-Za-z0-9_$]*)",
        )
        .expect("binding pattern")
    })
}

/// A test named by a string, as in `it('...')` or `test "..." do`.
fn test_title() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^\s*(?:it|test)(?:\.[a-z]+)*\s*\(?\s*(?:'([^']+)'|"([^"]+)"|`([^`]+)`)"#)
            .expect("test title pattern")
    })
}

/// A method of a class or an object, which has no keyword: `private async pay(order) {`.
/// It is indented, and ends in an opening brace or, with a modifier, an opening parenthesis.
fn method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let modifier = r"(?:public|private|protected|static|readonly|override|async|abstract|get|set)\s+";
        let name = r"([A-Za-z_$][A-Za-z0-9_$]*)";
        Regex::new(&format!(
            r"^\s+(?:(?:{modifier})*{name}\s*(?:<[^<>()]*>)?\([^()]*\)\s*(?::\s*[^{{=;]+?)?\s*\{{\s*$|(?:{modifier})+{name}\s*(?:<[^<>()]*>)?\(\s*$)"
        ))
        .expect("method pattern")
    })
}

/// Words that open a block the way a method does.
const NOT_METHODS: [&str; 16] = [
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "function",
    "return",
    "else",
    "do",
    "try",
    "with",
    "match",
    "when",
    "unless",
    "foreach",
    "synchronized",
];

fn method_on(line: &str) -> Option<String> {
    let c = method().captures(line)?;
    let name = c.get(1).or(c.get(2))?.as_str();
    // A query field inside a template string has the same shape, with variables or
    // constants for arguments: `product(id: $id) {`, `price(context: { country: US }) {`.
    static QUERY: OnceLock<Regex> = OnceLock::new();
    let query = QUERY
        .get_or_init(|| Regex::new(r":\s*\$|:\s*\{[^}]*:\s*[A-Z_]+\s*\}").expect("query pattern"));
    (!NOT_METHODS.contains(&name) && !query.is_match(line)).then(|| name.to_string())
}

fn name_on(line: &str) -> Option<String> {
    declaration()
        .captures(line)
        .or_else(|| binding().captures(line))
        .map(|c| c[1].to_string())
        .or_else(|| method_on(line))
}

fn title_on(line: &str) -> Option<String> {
    let c = test_title().captures(line)?;
    let m = c.get(1).or(c.get(2)).or(c.get(3))?;
    Some(m.as_str().chars().take(MAX_TITLE).collect())
}

/// The tests a test file's lines declare. Helpers are left out where the language
/// marks a test: a name prefix in Go, a string title in the script languages.
fn tests_in(path: &str, lines: &[String]) -> Vec<String> {
    let ext = path.rsplit('.').next().unwrap_or("");
    let titled = matches!(
        ext,
        "exs" | "ex" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "rb"
    );
    let mut names: Vec<String> = Vec::new();
    for line in lines {
        let name = title_on(line).or_else(|| {
            let name = name_on(line)?;
            let go_test = ["Test", "Benchmark", "Fuzz", "Example"]
                .iter()
                .any(|p| name.starts_with(p));
            (!titled && (ext != "go" || go_test)).then_some(name)
        });
        if let Some(name) = name {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// The one line among `lines` that declares `name`, cut to a readable length.
fn line_of(name: &str, lines: &[String]) -> Option<String> {
    let mut hits = lines.iter().filter(|l| name_on(l).as_deref() == Some(name));
    let line = hits.next()?;
    if hits.next().is_some() {
        return None;
    }
    Some(line.trim().chars().take(MAX_LINE).collect())
}

/// True for a line that declares a function, a type or a titled test, at any indent.
pub fn is_declaration(line: &str) -> bool {
    declaration().is_match(line) || test_title().is_match(line) || method_on(line).is_some()
}

fn declared(lines: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in lines {
        if let Some(name) = name_on(line) {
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
    let kind = KIND.get_or_init(|| {
        Regex::new(r"^\s*(?:\[[^\]]*\]\s*)*([a-z]+)(?:\([^)]*\))?!?:").expect("type pattern")
    });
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
    let (mut tests_added, mut tests_edited) = (Vec::new(), Vec::new());
    let mut code = Vec::new();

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
            before: None,
            after: None,
        };
        let rewritten = |name: &String| Symbol {
            before: line_of(name, &f.removed),
            after: line_of(name, &f.added),
            ..symbol(name)
        };
        match kind {
            "test" => {
                let (new, old) = (tests_in(&f.path, &f.added), tests_in(&f.path, &f.removed));
                tests_edited.extend(
                    tests_in(&f.path, &f.scopes)
                        .into_iter()
                        .filter(|n| !new.contains(n) && !old.contains(n)),
                );
                tests_added.extend(new.into_iter().filter(|n| !old.contains(n)));
            }
            "code" => {
                code.push((f.path.as_str(), f.added.as_slice(), f.removed.as_slice()));
                changed.extend(new.iter().filter(|n| old.contains(n)).map(rewritten));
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
    // A change that fills every list gets shorter lists, so its output stays small.
    let total: usize = [&added, &removed, &changed, &edited]
        .iter()
        .map(|l| l.len())
        .sum();
    let cap = if total > 2 * MAX_SYMBOLS {
        MAX_SYMBOLS / 2
    } else {
        MAX_SYMBOLS
    };
    let more = [&added, &removed, &changed, &edited]
        .iter()
        .map(|l| l.len().saturating_sub(cap))
        .sum();
    for list in [&mut added, &mut removed, &mut changed, &mut edited] {
        list.truncate(cap);
    }
    if total > 2 * MAX_SYMBOLS {
        tests_added.truncate(MAX_TESTS / 2);
    }
    for c in changed.iter_mut().skip(MAX_WITH_LINES) {
        (c.before, c.after) = (None, None);
    }
    tests_added.truncate(MAX_TESTS);
    tests_edited.truncate(MAX_TESTS_EDITED);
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
        tests_edited,
        literals: crate::literals::read(&code),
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

    fn from(diff: &str) -> Description {
        let rules = Rules::from_toml(DEFAULT_CONFIG).unwrap();
        describe("fix: a change", &diff::parse(diff), &rules)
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
    fn a_class_method_without_a_keyword_is_a_declaration() {
        for (line, name) in [
            (
                "  private async addFees(order: Order): Promise<void> {",
                "addFees",
            ),
            ("  total(items) {", "total"),
            ("  static of<T>(value: T): Box<T> {", "of"),
            ("  private async addFeesAndMarkPaid(", "addFeesAndMarkPaid"),
            ("  constructor(private readonly db: Db) {", "constructor"),
            ("  retry(opts: { times: number }) {", "retry"),
        ] {
            assert_eq!(name_on(line).as_deref(), Some(name), "{line}");
        }
        for line in [
            "    if (ready) {",
            "    } else if (ready) {",
            "    for (const x of xs) {",
            "    describe('cart', () => {",
            "    await save(order);",
            "    save(",
            "total(items) {",
            "        product(id: $id) {",
            "              contextualPricing(context: { country: US }) {",
            "    go func() {",
        ] {
            assert_eq!(name_on(line), None, "{line}");
        }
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

    #[test]
    fn a_changed_top_level_binding_carries_both_lines() {
        let d = from("diff --git a/offer/limits.go b/offer/limits.go\n@@ -9,3 +9,3 @@ func Floor() int {\n // floor\n-var wireFloor = money.New(1_000_000)\n+var wireFloor = money.New(100_000)\n",
        );
        assert!(d.symbols.edited.is_empty());
        let c = &d.symbols.changed[0];
        assert_eq!(c.name, "wireFloor");
        assert_eq!(
            c.before.as_deref(),
            Some("var wireFloor = money.New(1_000_000)")
        );
        assert_eq!(
            c.after.as_deref(),
            Some("var wireFloor = money.New(100_000)")
        );
    }

    #[test]
    fn a_local_binding_is_not_a_symbol() {
        let d = from(
            "diff --git a/a.ts b/a.ts\n@@ -1,2 +1,2 @@\n-  const total = 1;\n+  const total = 2;\n",
        );
        assert!(d.symbols.changed.is_empty());
    }

    #[test]
    fn titled_tests_are_named_and_helpers_are_not() {
        let d = from("diff --git a/test/pay_test.exs b/test/pay_test.exs\n@@ -1,2 +1,6 @@\n+  defp won_unit!(shop) do\n+  end\n+  test \"prices the unit at its bid\", %{shop: shop} do\n+  end\ndiff --git a/src/a.test.ts b/src/a.test.ts\n@@ -1,2 +1,4 @@\n+    it('hands the sink only new products', async () => {\n+    });\n",
        );
        assert_eq!(
            d.tests_added,
            vec![
                "prices the unit at its bid",
                "hands the sink only new products"
            ]
        );
    }

    #[test]
    fn go_helpers_in_a_test_file_are_not_tests() {
        let d = from("diff --git a/a_test.go b/a_test.go\n@@ -1,2 +1,6 @@\n+func request() *Req {\n+}\n+func TestClear(t *testing.T) {\n+}\n@@ -40,3 +44,3 @@ func TestOld(t *testing.T) {\n-\twant := 1\n+\twant := 2\n",
        );
        assert_eq!(d.tests_added, vec!["TestClear"]);
        assert_eq!(d.tests_edited, vec!["TestOld"]);
    }

    #[test]
    fn the_type_is_read_after_a_leading_tag() {
        assert_eq!(
            claim("[stack 2/3] refactor(pay): split").kind.as_deref(),
            Some("refactor")
        );
    }

    #[test]
    fn a_predicate_keeps_its_mark() {
        let d = from(
            "diff --git a/lib/a.ex b/lib/a.ex\n@@ -1,2 +1,4 @@\n+  def enabled?(user) do\n+  end\n",
        );
        assert_eq!(d.symbols.added[0].name, "enabled?");
    }
}
