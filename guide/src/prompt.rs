//! What the model is shown of a diff: each file's changed lines, cut to a
//! budget, under the prompt's instructions.

use crate::git::Listed;
use std::fmt::Write as _;

const MAX_EXCERPT_BYTES_PER_FILE: usize = 6_000;
const MAX_EXCERPT_BYTES_TOTAL: usize = 60_000;
/// How much of a change's title and description a prompt carries.
pub const MAX_CONTEXT_BYTES: usize = 6_000;

/// One changed file as the prompts describe it.
pub(crate) struct ChangedFile {
    pub path: String,
    status: &'static str,
    added_lines: usize,
    removed_lines: usize,
    /// `-` and `+` lines, the added ones numbered, capped per file.
    excerpt: String,
}

impl ChangedFile {
    /// `file` with the lines of `patch`, its diff with no context lines.
    pub fn new(file: &Listed, patch: &str) -> Self {
        let status = match file.status.as_str() {
            "A" | "?" => "added",
            "D" => "deleted",
            "U" => "conflicted",
            _ => "modified",
        };
        let (excerpt, added_lines, removed_lines) = excerpt_of(patch);
        Self {
            path: file.path.clone(),
            status,
            added_lines,
            removed_lines,
            excerpt,
        }
    }
}

/// The changed lines of a unified diff with no context, as `-     |text`
/// and `+   42 |text`, with the counts of each.
fn excerpt_of(patch: &str) -> (String, usize, usize) {
    let mut excerpt = String::new();
    let mut added = 0;
    let mut removed = 0;
    let mut new_line = 0usize;
    for line in patch.lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`: the new side starts at c.
            new_line = header
                .split_whitespace()
                .nth(1)
                .and_then(|plus| plus.strip_prefix('+'))
                .and_then(|range| range.split(',').next())
                .and_then(|start| start.parse().ok())
                .unwrap_or(0);
            continue;
        }
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if let Some(text) = line.strip_prefix('-') {
            removed += 1;
            if excerpt.len() < MAX_EXCERPT_BYTES_PER_FILE {
                writeln!(excerpt, "-     |{text}").ok();
            }
        } else if let Some(text) = line.strip_prefix('+') {
            added += 1;
            if excerpt.len() < MAX_EXCERPT_BYTES_PER_FILE {
                writeln!(excerpt, "+{new_line:>5} |{text}").ok();
            }
            new_line += 1;
        }
    }
    (excerpt, added, removed)
}

/// What the prompts show of each file, in turn: its heading, then its
/// changed lines while the budget lasts. A file's part depends on the files
/// before it, which use the budget first.
pub(crate) fn sections(files: &[ChangedFile]) -> Vec<String> {
    let mut budget = MAX_EXCERPT_BYTES_TOTAL;
    files
        .iter()
        .map(|file| {
            let mut section = format!(
                "### {} ({}, +{} -{})\n",
                file.path, file.status, file.added_lines, file.removed_lines
            );
            if budget > 0 && !file.excerpt.is_empty() {
                let excerpt =
                    truncate_to_lines(&file.excerpt, budget.min(MAX_EXCERPT_BYTES_PER_FILE));
                budget = budget.saturating_sub(excerpt.len());
                writeln!(section, "```diff\n{excerpt}\n```").ok();
            }
            section
        })
        .collect()
}

/// `template`, then the change's title and description when there are any,
/// then every file's section.
pub(crate) fn build_prompt(template: &str, context: &str, sections: &[String]) -> String {
    let mut prompt = template.to_string();
    let context = context.trim();
    if !context.is_empty() {
        let context = truncate_to_lines(context, MAX_CONTEXT_BYTES);
        write!(prompt, "\nAbout the merge request:\n{context}\n").ok();
    }
    writeln!(prompt, "\nChanged files ({}):", sections.len()).ok();
    for section in sections {
        write!(prompt, "\n{section}").ok();
    }
    prompt
}

/// `text` cut at the last line break within `max_bytes`.
pub fn truncate_to_lines(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text.trim_end();
    }
    // The limit may fall inside a multi-byte character; back up to the
    // start of it before looking for the line break.
    let mut boundary = max_bytes;
    while !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let cut = text[..boundary].rfind('\n').unwrap_or(0);
    text[..cut].trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_never_splits_a_character() {
        let text = "first line\nsecond — dash\nthird";
        // Byte 19 is inside the em dash.
        let cut = truncate_to_lines(text, 19);
        assert_eq!(cut, "first line");
        assert_eq!(truncate_to_lines("short", 100), "short");
    }

    #[test]
    fn an_excerpt_numbers_added_lines_and_counts_both_sides() {
        let patch =
            "--- a/x\n+++ b/x\n@@ -3,2 +3,3 @@\n-old\n+new one\n+new two\n@@ -9,0 +11 @@\n+late\n";
        let (excerpt, added, removed) = excerpt_of(patch);
        assert_eq!(
            excerpt,
            "-     |old\n+    3 |new one\n+    4 |new two\n+   11 |late\n"
        );
        assert_eq!((added, removed), (3, 1));
    }

    #[test]
    fn a_prompt_lists_every_file_with_its_status_and_lines() {
        let file = ChangedFile::new(
            &Listed {
                status: "?".into(),
                path: "new.rs".into(),
            },
            "@@ -0,0 +1 @@\n+fn main() {}\n",
        );
        let prompt = build_prompt("Rules.\n", "", &sections(&[file]));
        assert_eq!(
            prompt,
            "Rules.\n\nChanged files (1):\n\n### new.rs (added, +1 -0)\n\
             ```diff\n+    1 |fn main() {}\n```\n"
        );
    }
}
