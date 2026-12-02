//! Reads a unified diff into per-file added and removed lines.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    /// One of added, removed, renamed or modified.
    pub status: &'static str,
    pub added: Vec<String>,
    /// The new-file line of each entry in `added`, in the same order.
    pub added_at: Vec<u32>,
    pub removed: Vec<String>,
    /// The top-level lines that enclose a changed line, such as a function header, each once.
    pub scopes: Vec<String>,
}

/// What one file changed between the diff a review saw and the diff at the head.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Since {
    pub path: String,
    /// Changed lines on both sides: lines new since the review, and lines the review saw that are gone.
    pub lines: usize,
    /// Runs of new-file lines at the head that the review did not see, as `[first, last]`.
    pub new_lines: Vec<[u32; 2]>,
}

/// Sorted line numbers as runs of consecutive lines.
fn runs(lines: impl IntoIterator<Item = u32>) -> Vec<[u32; 2]> {
    let mut out: Vec<[u32; 2]> = Vec::new();
    for n in lines {
        match out.last_mut() {
            Some(run) if run[1] + 1 == n => run[1] = n,
            _ => out.push([n, n]),
        }
    }
    out
}

/// The files whose change differs between the review's diff and the head's diff, both
/// against the base. Lines are matched in order by their text, so a rebase that only
/// moves them leaves nothing.
pub fn since_review(then: &[FileDiff], now: &[FileDiff]) -> Vec<Since> {
    let empty = FileDiff::default();
    let only_then = then
        .iter()
        .filter(|g| !now.iter().any(|f| f.path == g.path));
    now.iter()
        .chain(only_then)
        .filter_map(|f| {
            let (old, cur) = (find(then, &f.path, &empty), find(now, &f.path, &empty));
            let (gone, new) = unmatched(&old.added, &cur.added);
            let (kept, dropped) = unmatched(&old.removed, &cur.removed);
            let lines = gone.len() + new.len() + kept.len() + dropped.len();
            (lines > 0).then(|| Since {
                path: f.path.clone(),
                lines,
                new_lines: runs(new.iter().filter_map(|&j| cur.added_at.get(j).copied())),
            })
        })
        .collect()
}

/// The file at `path`, or `empty` when the diff does not touch it.
fn find<'a>(files: &'a [FileDiff], path: &str, empty: &'a FileDiff) -> &'a FileDiff {
    files.iter().find(|f| f.path == path).unwrap_or(empty)
}

/// Past this many cells the middle of two line lists is not matched line by line:
/// every line there counts as changed, which overstates the change but stays bounded.
const MAX_CELLS: usize = 4_000_000;

/// The indexes in `a` and in `b` that a longest in-order match of equal lines leaves out.
/// The common start and end are trimmed first, which is all a rebase leaves.
fn unmatched(a: &[String], b: &[String]) -> (Vec<usize>, Vec<usize>) {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[pre..], &b[pre..]);
    let suf = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (out_a, out_b) = unmatched_middle(&a[..a.len() - suf], &b[..b.len() - suf]);
    let shift = |v: Vec<usize>| v.into_iter().map(|i| i + pre).collect();
    (shift(out_a), shift(out_b))
}

fn unmatched_middle(a: &[String], b: &[String]) -> (Vec<usize>, Vec<usize>) {
    let (n, m) = (a.len(), b.len());
    if n.saturating_mul(m) > MAX_CELLS {
        return ((0..n).collect(), (0..m).collect());
    }
    // t[i][j] is the length of the longest match of a[i..] and b[j..].
    let w = m + 1;
    let mut t = vec![0u32; (n + 1) * w];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i * w + j] = if a[i] == b[j] {
                t[(i + 1) * w + j + 1] + 1
            } else {
                t[(i + 1) * w + j].max(t[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let (mut out_a, mut out_b) = (Vec::new(), Vec::new());
    while i < n && j < m {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else if t[(i + 1) * w + j] >= t[i * w + j + 1] {
            out_a.push(i);
            i += 1;
        } else {
            out_b.push(j);
            j += 1;
        }
    }
    out_a.extend(i..n);
    out_b.extend(j..m);
    (out_a, out_b)
}

pub fn parse(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    // A line such as "--- a/x" is a header before the first hunk and a removed line after it.
    let mut in_hunk = false;
    let mut scope: Option<String> = None;
    let mut new_line: u32 = 0;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map_or(rest, |(_, p)| p).to_string();
            files.push(FileDiff {
                path,
                status: "modified",
                ..FileDiff::default()
            });
            in_hunk = false;
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if let Some(header) = line.strip_prefix("@@") {
            in_hunk = true;
            new_line = hunk_start(header).unwrap_or(0);
            // Git puts the enclosing top-level line after the second "@@".
            scope = header
                .split_once("@@")
                .map(|(_, rest)| rest.trim().to_string())
                .filter(|rest| !rest.is_empty());
        } else if !in_hunk {
            if line.starts_with("new file mode") {
                file.status = "added";
            } else if line.starts_with("deleted file mode") {
                file.status = "removed";
            } else if let Some(old) = line.strip_prefix("rename from ") {
                file.status = "renamed";
                file.old_path = Some(old.to_string());
            }
        } else if let Some(text) = line.strip_prefix('+') {
            if opens_scope(text) {
                scope = Some(text.to_string());
            }
            note_scope(file, &scope, text);
            file.added.push(text.to_string());
            file.added_at.push(new_line);
            new_line += 1;
        } else if let Some(text) = line.strip_prefix('-') {
            if opens_scope(text) {
                scope = Some(text.to_string());
            }
            note_scope(file, &scope, text);
            file.removed.push(text.to_string());
        } else if let Some(text) = line.strip_prefix(' ') {
            new_line += 1;
            if opens_scope(text) {
                scope = Some(text.to_string());
            }
        }
    }
    files
}

/// The diff without the files `drop` names. A file's section runs from its
/// "diff --git" line to the next one.
pub fn without(diff: &str, drop: impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(diff.len());
    let mut keep = true;
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let rest = rest.trim_end();
            keep = !drop(rest.rsplit_once(" b/").map_or(rest, |(_, p)| p));
        }
        if keep {
            out.push_str(line);
        }
    }
    out
}

/// The first new-file line of a hunk, from the text after "@@" such as " -10,3 +12,4 @@".
fn hunk_start(header: &str) -> Option<u32> {
    let plus = header.split_whitespace().find(|w| w.starts_with('+'))?;
    plus[1..].split(',').next()?.parse().ok()
}

/// Git's own rule for a hunk header, a line that starts with a letter, "_" or "$",
/// plus an indented declaration, so a method inside a module or class is a scope.
fn opens_scope(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
        || crate::describe::is_declaration(text)
}

/// A changed comment or blank line does not make its function an edited one.
fn note_scope(file: &mut FileDiff, scope: &Option<String>, text: &str) {
    let t = text.trim_start();
    if t.is_empty()
        || ["//", "#", "/*", "*", "--"]
            .iter()
            .any(|c| t.starts_with(c))
    {
        return;
    }
    if let Some(s) = scope {
        if !file.scopes.contains(s) {
            file.scopes.push(s.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
diff --git a/billing/charge.go b/billing/charge.go
index 111..222 100644
--- a/billing/charge.go
+++ b/billing/charge.go
@@ -10,3 +10,4 @@ func Charge(amount int) error {
 	keep()
-	return old(amount)
+	check(amount)
+	return fresh(amount)
diff --git a/docs/notes.md b/docs/notes.md
new file mode 100644
--- /dev/null
+++ b/docs/notes.md
@@ -0,0 +1 @@
+--- a heading that looks like a header
diff --git a/old/name.go b/new/name.go
similarity index 100%
rename from old/name.go
rename to new/name.go
";

    #[test]
    fn a_changed_line_belongs_to_the_nearest_top_level_line_above_it() {
        let files = parse(
            "diff --git a/a.go b/a.go\n@@ -1,9 +1,10 @@ func First() {\n \tkeep()\n }\n \n func Second() {\n+\tadded()\n }\n",
        );
        assert_eq!(files[0].scopes, vec!["func Second() {"]);
    }

    #[test]
    fn a_changed_comment_names_no_scope() {
        let files = parse(
            "diff --git a/a.go b/a.go\n@@ -1,3 +1,3 @@ func First() {\n-\t// old\n+\t// new\n",
        );
        assert!(files[0].scopes.is_empty());
    }

    #[test]
    fn without_drops_whole_file_sections() {
        let kept = without(SAMPLE, |p| p.ends_with(".md"));
        let paths: Vec<String> = parse(&kept).into_iter().map(|f| f.path).collect();
        assert_eq!(paths, vec!["billing/charge.go", "new/name.go"]);
        assert!(!kept.contains("a heading that looks like a header"));
    }

    #[test]
    fn splits_files_and_changed_lines() {
        let files = parse(SAMPLE);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].path, "billing/charge.go");
        assert_eq!(files[0].status, "modified");
        assert_eq!(
            files[0].added,
            vec!["\tcheck(amount)", "\treturn fresh(amount)"]
        );
        assert_eq!(files[0].removed, vec!["\treturn old(amount)"]);
        assert_eq!(files[0].scopes, vec!["func Charge(amount int) error {"]);
    }

    #[test]
    fn keeps_content_lines_that_look_like_headers() {
        let files = parse(SAMPLE);
        assert_eq!(files[1].status, "added");
        assert_eq!(
            files[1].added,
            vec!["--- a heading that looks like a header"]
        );
    }

    #[test]
    fn reads_renames() {
        let files = parse(SAMPLE);
        assert_eq!(files[2].status, "renamed");
        assert_eq!(files[2].path, "new/name.go");
        assert_eq!(files[2].old_path.as_deref(), Some("old/name.go"));
    }

    #[test]
    fn added_lines_carry_their_line_in_the_new_file() {
        let files = parse(SAMPLE);
        assert_eq!(files[0].added_at, vec![11, 12]);
        assert_eq!(files[1].added_at, vec![1]);
    }

    /// One file's diff with its hunks starting at the given new-file lines.
    fn one(path: &str, hunks: &[(u32, &str)]) -> Vec<FileDiff> {
        let mut text = format!("diff --git a/{path} b/{path}\n");
        for (at, body) in hunks {
            text.push_str(&format!("@@ -{at},9 +{at},9 @@\n{body}"));
        }
        parse(&text)
    }

    #[test]
    fn a_rebase_that_only_moves_the_change_leaves_nothing_since_the_review() {
        let then = one("a.go", &[(10, " x\n+check()\n-old()\n")]);
        let now = one("a.go", &[(40, " x\n+check()\n-old()\n")]);
        assert_eq!(since_review(&then, &now), Vec::new());
    }

    #[test]
    fn a_new_line_is_named_by_its_line_at_the_head() {
        let then = one("a.go", &[(10, " x\n+check()\n")]);
        let now = one("a.go", &[(10, " x\n+check()\n+log()\n")]);
        let since = since_review(&then, &now);
        assert_eq!(
            since,
            vec![Since {
                path: "a.go".into(),
                lines: 1,
                new_lines: vec![[12, 12]],
            }]
        );
    }

    #[test]
    fn a_line_the_review_saw_that_is_gone_counts_with_no_place_at_the_head() {
        let then = one("a.go", &[(10, "+check()\n+log()\n")]);
        let now = one("a.go", &[(10, "+check()\n")]);
        let since = since_review(&then, &now);
        assert_eq!(since[0].lines, 1);
        assert!(since[0].new_lines.is_empty());
    }

    #[test]
    fn repeated_lines_are_matched_in_order() {
        let then = one("a.go", &[(1, "+}\n+a\n+}\n")]);
        let now = one("a.go", &[(1, "+}\n+a\n+b\n+}\n")]);
        assert_eq!(since_review(&then, &now)[0].new_lines, vec![[3, 3]]);
    }

    #[test]
    fn new_lines_come_as_runs_and_a_rename_alone_is_no_change() {
        let then = one("a.go", &[(1, "+a\n")]);
        let now = one("a.go", &[(1, "+a\n+b\n+c\n x\n+d\n")]);
        assert_eq!(since_review(&then, &now)[0].new_lines, vec![[2, 3], [5, 5]]);
        let renamed = parse("diff --git a/x.go b/y.go\nsimilarity index 100%\n");
        assert_eq!(since_review(&renamed, &[]), Vec::new());
    }

    #[test]
    fn a_file_on_one_side_only_counts_all_its_lines() {
        let then = one("gone.go", &[(1, "+a\n-b\n")]);
        let now = one("new.go", &[(5, "+c\n")]);
        let since = since_review(&then, &now);
        let lines: Vec<(&str, usize)> = since.iter().map(|s| (s.path.as_str(), s.lines)).collect();
        assert_eq!(lines, vec![("new.go", 1), ("gone.go", 2)]);
        assert_eq!(since[0].new_lines, vec![[5, 5]]);
    }
}
