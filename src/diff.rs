//! Reads a unified diff into per-file added and removed lines.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    /// One of added, removed, renamed or modified.
    pub status: &'static str,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// The top-level lines that enclose a changed line, such as a function header, each once.
    pub scopes: Vec<String>,
}

pub fn parse(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    // A line such as "--- a/x" is a header before the first hunk and a removed line after it.
    let mut in_hunk = false;
    let mut scope: Option<String> = None;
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
        } else if let Some(text) = line.strip_prefix('-') {
            if opens_scope(text) {
                scope = Some(text.to_string());
            }
            note_scope(file, &scope, text);
            file.removed.push(text.to_string());
        } else if let Some(text) = line.strip_prefix(' ') {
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
}
