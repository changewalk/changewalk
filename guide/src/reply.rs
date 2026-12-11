//! Reading the model's replies: a JSON array of files, whole or as it
//! streams in.

use crate::{Error, Note, Result, error};
use serde::Deserialize;
use std::collections::HashSet;

const MAX_NOTES_PER_FILE: usize = 3;

#[derive(Deserialize)]
pub(crate) struct RawEntry {
    path: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    notes: Vec<RawNote>,
}

#[derive(Deserialize)]
struct RawNote {
    #[serde(default)]
    line: u32,
    #[serde(default)]
    note: String,
}

/// The entries of a reply that name a file of the diff, each file once.
pub(crate) fn parse_entries(text: &str, known: &[String]) -> Result<Vec<(String, RawEntry)>> {
    let preview: String = text.chars().take(160).collect();
    let no_array = || Error(format!("the reply has no JSON array: {preview:?}"));
    let start = text.find('[').ok_or_else(no_array)?;
    let end = text.rfind(']').ok_or_else(no_array)?;
    if end < start {
        return error("the reply has no JSON array");
    }
    let raw: Vec<RawEntry> = serde_json::from_str(&strip_trailing_commas(&text[start..=end]))
        .map_err(|error| Error(format!("the reply is not a JSON array: {error}")))?;
    let mut seen = HashSet::new();
    let entries: Vec<(String, RawEntry)> = raw
        .into_iter()
        .filter_map(|entry| {
            let path = entry.path.trim().trim_start_matches("./").to_string();
            known.contains(&path).then_some(())?;
            seen.insert(path.clone()).then_some((path, entry))
        })
        .collect();
    if entries.is_empty() && !raw_is_empty(text) {
        return error(format!(
            "the reply names no file from this diff: {preview:?}"
        ));
    }
    Ok(entries)
}

/// Whether the reply's array is `[]`: nothing to say, which is allowed for
/// notes.
fn raw_is_empty(text: &str) -> bool {
    let start = text.find('[').unwrap_or(0);
    let end = text.rfind(']').unwrap_or(text.len());
    text[start..end.max(start)]
        .trim_start_matches('[')
        .trim()
        .is_empty()
}

/// JSON with any comma that sits right before a `]` or `}` removed, since
/// models write lists that way and the parser refuses them. Commas inside
/// strings are left alone.
fn strip_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    let chars: Vec<char> = text.chars().collect();
    for (index, &c) in chars.iter().enumerate() {
        if in_string {
            out.push(c);
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            ',' => {
                let next = chars[index + 1..].iter().find(|c| !c.is_whitespace());
                if !matches!(next, Some(']') | Some('}')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Reads a notes reply as it streams in, giving out each file's notes as
/// soon as its JSON object is complete.
#[derive(Default)]
pub(crate) struct NotesStream {
    buffer: String,
    /// Where the next unread object can start.
    offset: usize,
    in_array: bool,
    seen: HashSet<String>,
}

impl NotesStream {
    /// Adds `chunk` and returns the files whose notes are now complete.
    pub fn push(&mut self, chunk: &str, known: &[String]) -> Vec<(String, Vec<Note>)> {
        self.buffer.push_str(chunk);
        let mut ready = Vec::new();
        loop {
            if !self.in_array {
                match self.buffer[self.offset..].find('[') {
                    Some(index) => {
                        self.offset += index + 1;
                        self.in_array = true;
                    }
                    None => return ready,
                }
            }
            let Some((start, end)) = next_object(&self.buffer[self.offset..]) else {
                return ready;
            };
            let object = &self.buffer[self.offset + start..self.offset + end];
            self.offset += end;
            if let Ok(entry) = serde_json::from_str::<RawEntry>(object) {
                let path = entry.path.trim().trim_start_matches("./").to_string();
                if known.contains(&path) && self.seen.insert(path.clone()) {
                    let notes = notes_of(entry);
                    if !notes.is_empty() {
                        ready.push((path, notes));
                    }
                }
            }
        }
    }
}

/// The byte range of the first complete `{…}` object in `text`, if one is
/// there, skipping braces inside strings.
fn next_object(text: &str) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    let mut start = None;
    let mut in_string = false;
    let mut escaped = false;
    for (index, c) in text.char_indices() {
        if in_string {
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(start) = start
                {
                    return Some((start, index + c.len_utf8()));
                }
            }
            _ => {}
        }
    }
    None
}

/// A file's notes: one per line, none empty, a few at most.
pub(crate) fn notes_of(entry: RawEntry) -> Vec<Note> {
    let mut lines = HashSet::new();
    entry
        .notes
        .into_iter()
        .filter(|note| note.line > 0 && !note.note.trim().is_empty())
        .filter(|note| lines.insert(note.line))
        .take(MAX_NOTES_PER_FILE)
        .map(|note| Note {
            line: note.line,
            text: note.note.trim().to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_stream_gives_each_file_as_its_object_completes() {
        let known = vec!["a.rs".to_string(), "b.rs".to_string()];
        let mut stream = NotesStream::default();
        assert!(
            stream
                .push(
                    "Sure:\n[\n  {\"path\": \"a.rs\", \"notes\": [{\"line\": 3, \"no",
                    &known
                )
                .is_empty()
        );
        let first = stream.push("te\": \"A } brace in text\"}]},\n  {\"path\": \"b.", &known);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, "a.rs");
        assert_eq!(first[0].1[0].text, "A } brace in text");
        let second = stream.push(
            "rs\", \"notes\": [{\"line\": 9, \"note\": \"B\"}]}\n]",
            &known,
        );
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].0, "b.rs");
        assert!(stream.push("", &known).is_empty());
    }

    #[test]
    fn trailing_commas_are_forgiven_outside_strings() {
        let fixed = strip_trailing_commas("[{\"a\": \"x, ]\", \"b\": 1,}, ]");
        assert_eq!(fixed, "[{\"a\": \"x, ]\", \"b\": 1} ]");
        assert!(serde_json::from_str::<serde_json::Value>(&fixed).is_ok());
    }

    #[test]
    fn a_reply_names_each_known_file_once_and_an_empty_list_is_allowed() {
        let known = vec!["a.rs".to_string()];
        let entries = parse_entries(
            r#"Here: [{"path": "./a.rs", "reason": "R"}, {"path": "a.rs"}, {"path": "x.rs"},]"#,
            &known,
        )
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1.reason, "R");
        assert!(parse_entries("[]", &known).unwrap().is_empty());
        assert!(parse_entries(r#"[{"path": "x.rs"}]"#, &known).is_err());
        assert!(parse_entries("no list", &known).is_err());
    }
}
