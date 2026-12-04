//! Places a draft comment on the change's own diff, as the host needs it.
//!
//! A host takes a comment only on a line of its diff (`base_sha..head_sha`).
//! The file on disk can be ahead of, behind, or edited since `head_sha`, so
//! each line is first mapped onto `head_sha`, then looked up in the diff to
//! learn whether it is added or unchanged. Pure, but for [`load`].

use super::{Code, Failure};
use crate::forge::{DiffRefs, git};
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use std::{collections::HashMap, path::Path};

/// A comment the reviewer drafted on lines of the file on disk.
#[derive(Clone, Debug, Deserialize)]
pub struct Draft {
    /// The editor's id for the draft, so it can drop it once posted.
    pub id: String,
    pub path: String,
    pub start_line: u64,
    pub line: u64,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hunk {
    pub old_start: u64,
    pub old_len: u64,
    pub new_start: u64,
    pub new_len: u64,
}

/// A line of the change's diff, keyed by its number in the new file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffLine {
    /// The line's number in the old file when unchanged; None when added.
    pub old_line: Option<u64>,
    /// The old side's counter when the diff reached this line.
    pub old_position: u64,
}

/// The lines of one file that the host's diff of the change shows.
#[derive(Clone, Debug, Default)]
pub struct DiffFile {
    pub old_path: Option<String>,
    pub lines: HashMap<u64, DiffLine>,
}

/// One file as the host holds it, next to how the file on disk differs.
#[derive(Clone, Debug)]
pub struct FileOnHost {
    pub path: String,
    pub diff: DiffFile,
    /// Changes from `head_sha` to the file on disk, with no context lines.
    pub since_head: Vec<Hunk>,
}

/// Reads `@@ -a,b +c,d @@`; a range without a count covers one line.
pub fn parse_hunk_header(line: &str) -> Option<Hunk> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| -> Option<(u64, u64)> {
        match text.split_once(',') {
            Some((start, len)) => Some((start.parse().ok()?, len.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (old_start, old_len) = range(old)?;
    let (new_start, new_len) = range(new)?;
    Some(Hunk {
        old_start,
        old_len,
        new_start,
        new_len,
    })
}

/// The lines a unified diff of one file shows, as `git diff -U3` prints it.
pub fn parse_diff_file(text: &str) -> DiffFile {
    let mut file = DiffFile::default();
    let mut in_hunk = false;
    let (mut old, mut next) = (0, 0);
    for line in text.split('\n') {
        if let Some(hunk) = parse_hunk_header(line) {
            in_hunk = true;
            old = hunk.old_start;
            next = hunk.new_start;
            continue;
        }
        if !in_hunk {
            if let Some(path) = line.strip_prefix("--- a/") {
                file.old_path = Some(path.to_string());
            }
            continue;
        }
        match line.chars().next() {
            Some('+') => {
                file.lines.insert(
                    next,
                    DiffLine {
                        old_line: None,
                        old_position: old,
                    },
                );
                next += 1;
            }
            Some('-') => old += 1,
            Some(' ') => {
                file.lines.insert(
                    next,
                    DiffLine {
                        old_line: Some(old),
                        old_position: old,
                    },
                );
                old += 1;
                next += 1;
            }
            // "\ No newline at end of file", or the header of another file.
            _ => {}
        }
    }
    file
}

/// The hunks of `git diff -U0 head -- path`.
pub fn parse_hunks(text: &str) -> Vec<Hunk> {
    text.split('\n').filter_map(parse_hunk_header).collect()
}

/// Where line `local` of the file on disk sits in `head_sha`, if it is
/// unchanged between the two. None when the line itself was changed.
pub fn line_in_head(hunks: &[Hunk], local: u64) -> Option<u64> {
    let mut shift: i64 = 0;
    for hunk in hunks {
        if hunk.new_len > 0 && local >= hunk.new_start && local < hunk.new_start + hunk.new_len {
            return None;
        }
        let hunk_end = if hunk.new_len == 0 {
            hunk.new_start
        } else {
            hunk.new_start + hunk.new_len - 1
        };
        if local > hunk_end {
            shift += hunk.old_len as i64 - hunk.new_len as i64;
        }
    }
    let head = local as i64 + shift;
    (head >= 1).then_some(head as u64)
}

/// GitLab's line code: SHA-1 of the path, then the old and new line numbers.
fn line_code(path: &str, old_position: u64, new_line: u64) -> String {
    format!(
        "{:x}_{old_position}_{new_line}",
        Sha1::digest(path.as_bytes())
    )
}

/// The `position` GitLab takes for `draft`, or why it would not take it.
pub fn place_gitlab(
    file: &FileOnHost,
    draft: &Draft,
    refs: &DiffRefs,
) -> std::result::Result<Value, String> {
    let head = short(&refs.head_sha);
    let in_head = |local: u64| {
        line_in_head(&file.since_head, local).ok_or_else(|| {
            format!(
                "{}:{local} is not in the merge request's head commit {head}; the file on disk \
                 differs from what GitLab has, so update or push the branch and place the comment again",
                file.path
            )
        })
    };
    let on_diff = |new_line: u64| {
        file.diff.lines.get(&new_line).copied().ok_or_else(|| {
            format!(
                "{}:{new_line} is outside the merge request's diff on GitLab, which only takes \
                 comments on changed lines and the three lines around them",
                file.path
            )
        })
    };
    let line = in_head(draft.line)?;
    let start_line = in_head(draft.start_line.min(draft.line))?;
    let end = on_diff(line)?;
    let start = on_diff(start_line)?;

    let mut position = json!({
        "position_type": "text",
        "base_sha": refs.base_sha,
        "head_sha": refs.head_sha,
        "start_sha": refs.start_sha,
        "new_path": file.path,
        "old_path": file.diff.old_path.as_deref().unwrap_or(&file.path),
        "new_line": line,
    });
    if let Some(old_line) = end.old_line {
        position["old_line"] = json!(old_line);
    }
    if start_line < line {
        let range_end = |new_line: u64, diff_line: DiffLine| {
            json!({
                "line_code": line_code(&file.path, diff_line.old_position, new_line),
                "type": if diff_line.old_line.is_none() { json!("new") } else { Value::Null },
                "old_line": diff_line.old_line,
                "new_line": new_line,
            })
        };
        position["line_range"] = json!({
            "start": range_end(start_line, start),
            "end": range_end(line, end),
        });
    }
    Ok(position)
}

/// The fields GitHub takes beside the body for `draft`, or why it would
/// not take it. GitHub comments on the head commit's diff, right side.
pub fn place_github(
    file: &FileOnHost,
    draft: &Draft,
    refs: &DiffRefs,
) -> std::result::Result<Value, String> {
    let head = short(&refs.head_sha);
    let to_head = |local: u64| {
        let line = line_in_head(&file.since_head, local).ok_or_else(|| {
            format!(
                "{}:{local} is not in the pull request's head commit {head}; the file on disk differs \
                 from what GitHub has, so push the branch and place the comment again",
                file.path
            )
        })?;
        if !file.diff.lines.contains_key(&line) {
            return Err(format!(
                "{}:{local} is outside the pull request's diff on GitHub, which only takes comments on \
                 changed lines and the lines around them",
                file.path
            ));
        }
        Ok(line)
    };
    let line = to_head(draft.line)?;
    let start_line = to_head(draft.start_line.min(draft.line))?;
    let mut comment = json!({ "path": file.path, "line": line, "side": "RIGHT" });
    if start_line < line {
        comment["start_line"] = json!(start_line);
        comment["start_side"] = json!("RIGHT");
    }
    Ok(comment)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// What the host holds for one file of the change, and how the file on
/// disk differs from `head_sha`. Fetches either commit the clone lacks.
pub fn load(repo: &Path, refs: &DiffRefs, path: &str) -> Result<FileOnHost> {
    ensure_commits(repo, &[&refs.base_sha, &refs.head_sha])?;
    let run = |args: &[&str]| {
        git(repo, args).map_err(|error| Failure::new(Code::Git, format!("{error:#}")))
    };
    let diff = run(&["diff", "-U3", &refs.base_sha, &refs.head_sha, "--", path])?;
    let since_head = run(&["diff", "-U0", &refs.head_sha, "--", path])?;
    Ok(FileOnHost {
        path: path.to_string(),
        diff: parse_diff_file(&diff),
        since_head: parse_hunks(&since_head),
    })
}

fn ensure_commits(repo: &Path, shas: &[&str]) -> Result<()> {
    for sha in shas {
        if git(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok() {
            continue;
        }
        git(repo, &["fetch", "--quiet", "origin", sha]).map_err(|_| {
            Failure::new(
                Code::Git,
                format!("the change's commit {sha} is not in this clone"),
            )
            .hint("Fetch the clone, or open the review again from the CLI.")
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const README_DIFF: &str = "diff --git a/docs/README.md b/docs/README.md
index 1111111..2222222 100644
--- a/docs/README.md
+++ b/docs/README.md
@@ -38,4 +38,6 @@ Intro
 context one
-gone
+fresh one
+fresh two
 context two
 context three
";

    fn refs() -> DiffRefs {
        DiffRefs {
            base_sha: "b".repeat(40),
            head_sha: "h".repeat(40),
            start_sha: "s".repeat(40),
        }
    }

    fn readme(since_head: &str) -> FileOnHost {
        FileOnHost {
            path: "docs/README.md".into(),
            diff: parse_diff_file(README_DIFF),
            since_head: parse_hunks(since_head),
        }
    }

    fn draft(path: &str, start_line: u64, line: u64) -> Draft {
        Draft {
            id: "1".into(),
            path: path.into(),
            start_line,
            line,
            body: "Why?".into(),
        }
    }

    #[test]
    fn hunk_headers_parse_with_and_without_a_count() {
        assert_eq!(
            parse_hunk_header("@@ -38,4 +38,6 @@ Intro"),
            Some(Hunk {
                old_start: 38,
                old_len: 4,
                new_start: 38,
                new_len: 6
            })
        );
        assert_eq!(
            parse_hunk_header("@@ -5 +7 @@"),
            Some(Hunk {
                old_start: 5,
                old_len: 1,
                new_start: 7,
                new_len: 1
            })
        );
        assert_eq!(parse_hunk_header("not a hunk"), None);
    }

    #[test]
    fn a_diff_file_tells_added_lines_from_unchanged_ones() {
        let file = parse_diff_file(README_DIFF);
        assert_eq!(file.old_path.as_deref(), Some("docs/README.md"));
        assert_eq!(file.lines[&39].old_line, None, "line 39 was added");
        assert_eq!(file.lines[&41].old_line, Some(40), "line 41 is unchanged");
    }

    #[test]
    fn lines_map_onto_head_around_local_changes() {
        // One line added at new line 10: lines after it shift up by one.
        let hunks = parse_hunks("@@ -9,0 +10 @@\n@@ -20 +21,0 @@");
        assert_eq!(line_in_head(&hunks, 5), Some(5));
        assert_eq!(
            line_in_head(&hunks, 10),
            None,
            "the added line is not in head"
        );
        assert_eq!(line_in_head(&hunks, 15), Some(14));
    }

    #[test]
    fn a_gitlab_comment_on_an_added_line_goes_to_the_new_side() {
        let position =
            place_gitlab(&readme(""), &draft("docs/README.md", 39, 39), &refs()).unwrap();
        assert_eq!(position["new_line"], json!(39));
        assert!(position.get("old_line").is_none());
    }

    #[test]
    fn a_gitlab_comment_on_an_unchanged_line_carries_both_sides() {
        let position =
            place_gitlab(&readme(""), &draft("docs/README.md", 41, 41), &refs()).unwrap();
        assert_eq!(position["new_line"], json!(41));
        assert_eq!(position["old_line"], json!(40));
    }

    #[test]
    fn a_multi_line_gitlab_comment_spans_with_line_codes() {
        let position =
            place_gitlab(&readme(""), &draft("docs/README.md", 39, 41), &refs()).unwrap();
        let range = &position["line_range"];
        assert_eq!(range["start"]["new_line"], json!(39));
        assert_eq!(range["start"]["type"], json!("new"));
        assert_eq!(range["end"]["new_line"], json!(41));
        assert_eq!(range["end"]["type"], Value::Null);
        let code = range["end"]["line_code"].as_str().unwrap();
        assert!(code.ends_with("_40_41"), "{code}");
        assert_eq!(code.len(), 40 + "_40_41".len());
    }

    #[test]
    fn a_gitlab_comment_off_the_diff_or_on_an_edited_line_says_why() {
        let off = place_gitlab(&readme(""), &draft("docs/README.md", 2, 2), &refs()).unwrap_err();
        assert!(off.contains("outside the merge request's diff"), "{off}");
        // A local edit at new line 39 means that line is not in head.
        let edited = place_gitlab(
            &readme("@@ -39 +39 @@"),
            &draft("docs/README.md", 39, 39),
            &refs(),
        )
        .unwrap_err();
        assert!(
            edited.contains("not in the merge request's head commit"),
            "{edited}"
        );
    }

    #[test]
    fn a_github_comment_maps_onto_the_head_line_on_the_right_side() {
        let diff = "--- /dev/null\n+++ b/src/a.ts\n@@ -0,0 +1,3 @@\n+one\n+two\n+three\n";
        let file = FileOnHost {
            path: "src/a.ts".into(),
            diff: parse_diff_file(diff),
            since_head: parse_hunks(""),
        };
        let placed = place_github(&file, &draft("src/a.ts", 2, 2), &refs()).unwrap();
        assert_eq!(
            placed,
            json!({"path": "src/a.ts", "line": 2, "side": "RIGHT"})
        );

        // A multi-line draft carries the start line on the same side.
        let span = place_github(&file, &draft("src/a.ts", 1, 3), &refs()).unwrap();
        assert_eq!(span["start_line"], json!(1));
        assert_eq!(span["start_side"], json!("RIGHT"));

        // A line outside the diff is reported, not placed.
        let off = place_github(&file, &draft("src/a.ts", 9, 9), &refs()).unwrap_err();
        assert!(off.contains("outside the pull request's diff"), "{off}");
    }
}
