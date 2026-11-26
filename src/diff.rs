//! Reads a unified diff into per-file added and removed lines.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    /// One of added, removed, renamed or modified.
    pub status: &'static str,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

pub fn parse(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    // A line such as "--- a/x" is a header before the first hunk and a removed line after it.
    let mut in_hunk = false;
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
        if line.starts_with("@@") {
            in_hunk = true;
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
            file.added.push(text.to_string());
        } else if let Some(text) = line.strip_prefix('-') {
            file.removed.push(text.to_string());
        }
    }
    files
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
