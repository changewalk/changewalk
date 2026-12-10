//! Places a draft comment on the change's own diff, as the host needs it.
//!
//! A host takes a comment only on a line of its diff (`base_sha..head_sha`).
//! The file on disk can be ahead of, behind, or edited since `head_sha`, so
//! each line is first mapped onto `head_sha`, then looked up in the diff to
//! learn whether it is added or unchanged. A draft on lines the change
//! removed is mapped onto `base_sha` the same way, from the old text the
//! editor showed. Pure, but for [`load`].

use super::{Code, Failure};
use crate::forge::{DiffRefs, git};
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use sha1::{Digest as _, Sha1};
use std::{collections::HashMap, path::Path};

/// A comment the reviewer drafted on lines of the file on disk, or on lines
/// the change removed.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "WireDraft")]
pub struct Draft {
    /// The editor's id for the draft, so it can drop it once posted.
    pub id: String,
    pub path: String,
    /// On removed lines: `start_line` and `line` count in the old text the
    /// editor showed, not in the file on disk.
    pub old_side: bool,
    pub start_line: u64,
    pub line: u64,
    pub body: String,
}

impl Draft {
    /// The draft's last line, as an error names it.
    pub fn place(&self) -> String {
        self.place_of(self.line)
    }

    fn place_of(&self, line: u64) -> String {
        let removed = if self.old_side { " (removed)" } else { "" };
        format!("{}:{line}{removed}", self.path)
    }
}

/// A draft as an editor writes it: `start_line` and `line` on the file on
/// disk, or `old_start_line` and `old_line` on removed lines. The second
/// pair has names of its own so that a CLI from before it refuses the
/// draft; it would read a flag beside `line` as a line of the new file.
#[derive(Deserialize)]
struct WireDraft {
    id: String,
    path: String,
    start_line: Option<u64>,
    line: Option<u64>,
    old_start_line: Option<u64>,
    old_line: Option<u64>,
    body: String,
}

impl TryFrom<WireDraft> for Draft {
    type Error = String;

    fn try_from(wire: WireDraft) -> std::result::Result<Self, String> {
        let (old_side, start_line, line) = match (wire.line, wire.old_line) {
            (Some(line), None) => (false, wire.start_line, line),
            (None, Some(line)) => (true, wire.old_start_line, line),
            _ => {
                return Err(format!(
                    "draft {} needs either `line` or `old_line`",
                    wire.id
                ));
            }
        };
        Ok(Self {
            id: wire.id,
            path: wire.path,
            old_side,
            start_line: start_line.unwrap_or(line),
            line,
            body: wire.body,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hunk {
    pub old_start: u64,
    pub old_len: u64,
    pub new_start: u64,
    pub new_len: u64,
}

/// A line of the change's diff.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffLine {
    /// The line's number in the old file; None when added.
    pub old_line: Option<u64>,
    /// The line's number in the new file; None when removed.
    pub new_line: Option<u64>,
    /// Each side's counter when the diff reached this line: the line's own
    /// number on a side it is on, the next line's on a side it is not.
    pub old_position: u64,
    pub new_position: u64,
}

/// The lines of one file that the host's diff of the change shows.
#[derive(Clone, Debug, Default)]
pub struct DiffFile {
    pub old_path: Option<String>,
    /// The added and unchanged lines, by their number in the new file.
    pub lines: HashMap<u64, DiffLine>,
    /// The removed and unchanged lines, by their number in the old file.
    pub old_lines: HashMap<u64, DiffLine>,
}

/// One file as the host holds it, next to how the editor's copies differ.
#[derive(Clone, Debug)]
pub struct FileOnHost {
    pub path: String,
    pub diff: DiffFile,
    /// Changes from `head_sha` to the file on disk, with no context lines.
    pub since_head: Vec<Hunk>,
    /// Changes from `base_sha` to the old text the editor showed, likewise.
    pub since_base: Vec<Hunk>,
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
        let mut diff_line = DiffLine {
            old_line: Some(old),
            new_line: Some(next),
            old_position: old,
            new_position: next,
        };
        match line.chars().next() {
            Some('+') => {
                diff_line.old_line = None;
                file.lines.insert(next, diff_line);
                next += 1;
            }
            Some('-') => {
                diff_line.new_line = None;
                file.old_lines.insert(old, diff_line);
                old += 1;
            }
            Some(' ') => {
                file.lines.insert(next, diff_line);
                file.old_lines.insert(old, diff_line);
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
/// unchanged between the two. None when the line itself was changed. The
/// same for a line of the editor's old text and `base_sha`.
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

/// GitLab's line code: SHA-1 of the path, then each side's counter.
fn line_code(path: &str, line: DiffLine) -> String {
    format!(
        "{:x}_{}_{}",
        Sha1::digest(path.as_bytes()),
        line.old_position,
        line.new_position
    )
}

/// The diff's lines at the first and last line of a draft on removed
/// lines, or why the host would not take it there. `change` and `host`
/// word the reason.
fn removed_lines(
    file: &FileOnHost,
    draft: &Draft,
    refs: &DiffRefs,
    change: &str,
    host: &str,
) -> std::result::Result<(DiffLine, DiffLine), String> {
    let base = short(&refs.base_sha);
    let on_diff = |local: u64| {
        let place = draft.place_of(local);
        let line = line_in_head(&file.since_base, local).ok_or_else(|| {
            format!(
                "{place} is not in the {change}'s base commit {base}; the editor compared with \
                 another base, so open the review again and place the comment again"
            )
        })?;
        file.diff.old_lines.get(&line).copied().ok_or_else(|| {
            format!(
                "{place} is outside the {change}'s diff on {host}, which only takes comments on \
                 changed lines and the lines around them"
            )
        })
    };
    let end = on_diff(draft.line)?;
    let start = on_diff(draft.start_line.min(draft.line))?;
    Ok((start, end))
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
    let (start, end) = if draft.old_side {
        removed_lines(file, draft, refs, "merge request", "GitLab")?
    } else {
        let line = in_head(draft.line)?;
        let start_line = in_head(draft.start_line.min(draft.line))?;
        let end = on_diff(line)?;
        (on_diff(start_line)?, end)
    };

    // GitLab takes the line by the sides it is on: both when unchanged.
    let mut position = json!({
        "position_type": "text",
        "base_sha": refs.base_sha,
        "head_sha": refs.head_sha,
        "start_sha": refs.start_sha,
        "new_path": file.path,
        "old_path": file.diff.old_path.as_deref().unwrap_or(&file.path),
    });
    if let Some(new_line) = end.new_line {
        position["new_line"] = json!(new_line);
    }
    if let Some(old_line) = end.old_line {
        position["old_line"] = json!(old_line);
    }
    if start != end {
        let range_end = |line: DiffLine| {
            let side = match (line.old_line, line.new_line) {
                (None, _) => json!("new"),
                (_, None) => json!("old"),
                _ => Value::Null,
            };
            json!({
                "line_code": line_code(&file.path, line),
                "type": side,
                "old_line": line.old_line,
                "new_line": line.new_line,
            })
        };
        position["line_range"] = json!({
            "start": range_end(start),
            "end": range_end(end),
        });
    }
    Ok(position)
}

/// The fields GitHub takes beside the body for `draft`, or why it would
/// not take it. GitHub comments on the head commit's diff: the right side,
/// or the left side for removed lines.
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
    let (side, start_line, line) = if draft.old_side {
        let (start, end) = removed_lines(file, draft, refs, "pull request", "GitHub")?;
        ("LEFT", start.old_position, end.old_position)
    } else {
        let line = to_head(draft.line)?;
        ("RIGHT", to_head(draft.start_line.min(draft.line))?, line)
    };
    let mut comment = json!({ "path": file.path, "line": line, "side": side });
    if start_line < line {
        comment["start_line"] = json!(start_line);
        comment["start_side"] = json!(side);
    }
    Ok(comment)
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

/// What the host holds for one file of the change, and how the file on
/// disk differs from `head_sha`. Fetches either commit the clone lacks.
/// `editor_base` is the commit the editor took its old text from, for
/// drafts on removed lines; without it that is taken to be `base_sha`.
pub fn load(
    repo: &Path,
    refs: &DiffRefs,
    path: &str,
    editor_base: Option<&str>,
) -> Result<FileOnHost> {
    ensure_commits(repo, &[&refs.base_sha, &refs.head_sha])?;
    let run = |args: &[&str]| {
        git(repo, args).map_err(|error| Failure::new(Code::Git, format!("{error:#}")))
    };
    let diff = run(&["diff", "-U3", &refs.base_sha, &refs.head_sha, "--", path])?;
    let since_head = run(&["diff", "-U0", &refs.head_sha, "--", path])?;
    let since_base = match editor_base {
        Some(base) if base != refs.base_sha => {
            run(&["diff", "-U0", &refs.base_sha, base, "--", path])?
        }
        _ => String::new(),
    };
    Ok(FileOnHost {
        path: path.to_string(),
        diff: parse_diff_file(&diff),
        since_head: parse_hunks(&since_head),
        since_base: parse_hunks(&since_base),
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
            since_base: Vec::new(),
        }
    }

    /// Old lines 6 and 7 are removed, and new line 6 takes their place.
    fn rewrite(since_base: &str) -> FileOnHost {
        let diff = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -5,4 +5,3 @@\n keep\n-gone one\n-gone two\n+fresh\n keep too\n";
        FileOnHost {
            path: "src/a.rs".into(),
            diff: parse_diff_file(diff),
            since_head: Vec::new(),
            since_base: parse_hunks(since_base),
        }
    }

    fn draft(path: &str, start_line: u64, line: u64) -> Draft {
        Draft {
            id: "1".into(),
            path: path.into(),
            old_side: false,
            start_line,
            line,
            body: "Why?".into(),
        }
    }

    fn removed(path: &str, start_line: u64, line: u64) -> Draft {
        Draft {
            old_side: true,
            ..draft(path, start_line, line)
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
        // The old side: line 39 was removed where new line 39 now starts,
        // and old line 40 is the unchanged line 41.
        let gone = file.old_lines[&39];
        assert_eq!((gone.new_line, gone.new_position), (None, 39));
        assert_eq!(file.old_lines[&40], file.lines[&41]);
        assert!(!file.old_lines.contains_key(&42), "past the diff");
    }

    #[test]
    fn a_draft_reads_its_side_from_the_names_of_its_lines() {
        let draft = |lines: Value| {
            let mut draft = json!({"id": "1", "path": "a.rs", "body": "Why?"});
            for (name, line) in lines.as_object().unwrap() {
                draft[name] = line.clone();
            }
            serde_json::from_value::<Draft>(draft)
        };
        let new = draft(json!({"start_line": 3, "line": 4})).unwrap();
        assert_eq!((new.old_side, new.start_line, new.line), (false, 3, 4));
        assert_eq!(new.place(), "a.rs:4");
        let old = draft(json!({"old_start_line": 7, "old_line": 8})).unwrap();
        assert_eq!((old.old_side, old.start_line, old.line), (true, 7, 8));
        assert_eq!(old.place(), "a.rs:8 (removed)");
        // One line needs no start.
        assert_eq!(draft(json!({"old_line": 8})).unwrap().start_line, 8);
        for lines in [json!({}), json!({"line": 4, "old_line": 8})] {
            let error = draft(lines).unwrap_err().to_string();
            assert!(error.contains("either `line` or `old_line`"), "{error}");
        }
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
    fn a_gitlab_comment_on_a_removed_line_goes_to_the_old_side() {
        let position =
            place_gitlab(&readme(""), &removed("docs/README.md", 39, 39), &refs()).unwrap();
        assert_eq!(position["old_line"], json!(39));
        assert!(position.get("new_line").is_none());
        assert!(position.get("line_range").is_none());
        // On an unchanged line, an old line still carries both sides.
        let kept = place_gitlab(&readme(""), &removed("docs/README.md", 40, 40), &refs()).unwrap();
        assert_eq!(
            (&kept["old_line"], &kept["new_line"]),
            (&json!(40), &json!(41))
        );
    }

    #[test]
    fn a_gitlab_comment_on_removed_lines_spans_with_old_line_codes() {
        let position = place_gitlab(&rewrite(""), &removed("src/a.rs", 6, 7), &refs()).unwrap();
        assert_eq!(position["old_line"], json!(7));
        assert!(position.get("new_line").is_none());
        let range = &position["line_range"];
        for (end, old_line) in [("start", 6), ("end", 7)] {
            assert_eq!(range[end]["type"], json!("old"));
            assert_eq!(range[end]["old_line"], json!(old_line));
            assert_eq!(range[end]["new_line"], Value::Null);
            // Both lines sit where new line 6 now starts.
            let code = range[end]["line_code"].as_str().unwrap();
            assert!(code.ends_with(&format!("_{old_line}_6")), "{code}");
        }
    }

    #[test]
    fn a_removed_line_maps_onto_the_base_commit_from_the_editors_base() {
        // The editor's old text has one line more above: its line 8 is line 7.
        let ahead = rewrite("@@ -2,0 +3 @@");
        let position = place_gitlab(&ahead, &removed("src/a.rs", 8, 8), &refs()).unwrap();
        assert_eq!(position["old_line"], json!(7));
        // That added line itself is not in the base commit.
        let added = place_gitlab(&ahead, &removed("src/a.rs", 3, 3), &refs()).unwrap_err();
        assert!(
            added.starts_with("src/a.rs:3 (removed) is not in the merge request's base commit"),
            "{added}"
        );
        let off = place_gitlab(&rewrite(""), &removed("src/a.rs", 2, 2), &refs()).unwrap_err();
        assert!(off.contains("outside the merge request's diff"), "{off}");
        let past = place_github(&rewrite(""), &removed("src/a.rs", 9, 9), &refs()).unwrap_err();
        assert!(past.contains("outside the pull request's diff"), "{past}");
    }

    /// The editor's old text can come from a later commit than `base_sha`,
    /// where the lines above have moved: the diffs are read from a clone.
    #[test]
    fn a_file_loads_with_how_the_editors_base_differs_from_the_base_commit() {
        let repo = std::env::temp_dir().join(format!("changewalk-place-{}", std::process::id()));
        std::fs::remove_dir_all(&repo).ok();
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str]| git(&repo, args).unwrap();
        run(&["init", "-q", "-b", "main"]);
        let commit = |text: &str| {
            std::fs::write(repo.join("a.txt"), text).unwrap();
            run(&["add", "."]);
            let author = ["-c", "user.name=Test", "-c", "user.email=t@example.com"];
            run(&[&author[..], &["commit", "-q", "-m", "change"]].concat());
            run(&["rev-parse", "HEAD"])
        };
        // The host compares from `base`; the editor from a commit after it,
        // which has one line more at the top. The change removes `two`.
        let base = commit("one\ntwo\nthree\nfour\n");
        let editor_base = commit("zero\none\ntwo\nthree\nfour\n");
        let head = commit("zero\none\nthree\nfour\n");
        let refs = DiffRefs {
            start_sha: base.clone(),
            base_sha: base,
            head_sha: head,
        };

        // `two` is line 3 of the editor's old text, and line 2 on the host.
        let file = load(&repo, &refs, "a.txt", Some(&editor_base)).unwrap();
        let position = place_gitlab(&file, &removed("a.txt", 3, 3), &refs).unwrap();
        assert_eq!(position["old_line"], json!(2));
        assert!(position.get("new_line").is_none());
        // With no base of its own, the editor's old text is the host's.
        let file = load(&repo, &refs, "a.txt", None).unwrap();
        let position = place_gitlab(&file, &removed("a.txt", 2, 2), &refs).unwrap();
        assert_eq!(position["old_line"], json!(2));
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn a_github_comment_on_removed_lines_goes_to_the_left_side() {
        let one = place_github(&rewrite(""), &removed("src/a.rs", 7, 7), &refs()).unwrap();
        assert_eq!(one, json!({"path": "src/a.rs", "line": 7, "side": "LEFT"}));
        let span = place_github(&rewrite(""), &removed("src/a.rs", 6, 7), &refs()).unwrap();
        assert_eq!(
            span,
            json!({"path": "src/a.rs", "line": 7, "side": "LEFT", "start_line": 6, "start_side": "LEFT"})
        );
    }

    #[test]
    fn a_github_comment_maps_onto_the_head_line_on_the_right_side() {
        let diff = "--- /dev/null\n+++ b/src/a.ts\n@@ -0,0 +1,3 @@\n+one\n+two\n+three\n";
        let file = FileOnHost {
            path: "src/a.ts".into(),
            diff: parse_diff_file(diff),
            since_head: parse_hunks(""),
            since_base: Vec::new(),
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
