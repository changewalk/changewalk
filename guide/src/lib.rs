//! The reading guide of a diff: the order to read its files in, the reason
//! for each file's place, and a few notes on its lines.
//!
//! This crate is the one implementation. Zed compiles it in, and the VS Code
//! and Cursor extension loads it as WebAssembly, so no editor has a copy of
//! the prompts, the parsing, or the steps.
//!
//! It does no input or output. A [`Job`] says what to do next (run git, ask
//! the model, read the cache) and the editor does it and reports back:
//!
//! ```text
//! editor                         Job
//!   │  step(Start)                │
//!   │ ──────────────────────────► │
//!   │  Run git merge-base …       │
//!   │ ◄────────────────────────── │
//!   │  step(Ran { stdout })       │
//!   │ ──────────────────────────► │
//!   │  …                          │
//!   │  Done { review }            │
//!   │ ◄────────────────────────── │
//! ```

mod git;
mod job;
pub mod model;
mod pinned;
mod prompt;
mod reply;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use job::{Event, Job, Next, Request, Step};
pub use prompt::{MAX_CONTEXT_BYTES, truncate_to_lines};

use prompt::{ChangedFile, build_prompt};
use reply::NotesStream;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt};

/// Identifies the rules a guide was made by. A cached guide of another
/// version is made again.
pub const GUIDE_VERSION: u64 = 1;

const ORDER_PROMPT: &str = include_str!("../prompts/order.txt");
const NOTES_PROMPT: &str = include_str!("../prompts/notes.txt");

/// Why a step could not be done, as one line for a person.
#[derive(Clone, Debug, PartialEq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn error<T>(message: impl Into<String>) -> Result<T> {
    Err(Error(message.into()))
}

/// A note that guides the reader through part of a file.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Note {
    /// One-based line in the new version of the file.
    pub line: u32,
    pub text: String,
}

/// One file in the reading order.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub path: String,
    /// What the file changes, in one sentence. May be empty.
    pub reason: String,
    pub notes: Vec<Note>,
}

/// A whole guide, as editors draw it and as the cache keeps it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Review {
    pub guide_version: u64,
    pub order: Vec<Entry>,
}

/// The guide of one diff while it is made: the prompts to send, and what
/// the replies say.
struct Guide {
    /// The change's title and description; empty when the editor has none.
    context: String,
    files: Vec<ChangedFile>,
    known: Vec<String>,
    /// The files the description says to read first, in its order.
    pinned: Vec<String>,
    entries: Vec<Entry>,
    stream: NotesStream,
}

impl Guide {
    fn new(title: &str, description: &str, mut files: Vec<ChangedFile>) -> Self {
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let known: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let (title, description) = (title.trim(), description.trim());
        let context = if title.is_empty() && description.is_empty() {
            String::new()
        } else {
            format!("Title: {title}\nDescription:\n{description}\n")
        };
        Self {
            pinned: pinned::order_from_description(description, &known),
            context,
            files,
            known,
            entries: Vec::new(),
            stream: NotesStream::default(),
        }
    }

    fn order_prompt(&self) -> String {
        build_prompt(ORDER_PROMPT, &self.context, &self.files)
    }

    fn notes_prompt(&self) -> String {
        build_prompt(NOTES_PROMPT, &self.context, &self.files)
    }

    /// The cache file of this guide. It names what the model is asked, so
    /// the same diff with the same description gives the same file, and a
    /// changed prompt or diff gives another.
    fn cache_name(&self) -> String {
        let key = format!(
            "{GUIDE_VERSION}\n{}\n{}",
            self.order_prompt(),
            self.notes_prompt()
        );
        format!("guide-{:032x}.json", fnv1a_128(key.as_bytes()))
    }

    /// Reads the model's order. The files the description pins come first.
    fn order(&mut self, reply: &str) -> Result<Review> {
        let entries = reply::parse_entries(reply, &self.known)?;
        if entries.is_empty() {
            return error("the order reply names no file from this diff");
        }
        let entries = entries
            .into_iter()
            .map(|(path, raw)| Entry {
                path,
                reason: raw.reason.trim().to_string(),
                notes: Vec::new(),
            })
            .collect();
        self.entries = pinned::with_pinned_first(entries, &self.pinned);
        Ok(self.review())
    }

    /// Adds a piece of the notes reply; gives the files whose notes are now
    /// complete.
    fn notes_chunk(&mut self, chunk: &str) -> Vec<(String, Vec<Note>)> {
        self.stream.push(chunk, &self.known)
    }

    /// Puts the whole notes reply on the order. A reply that cannot be read
    /// leaves the order without notes, and says so.
    fn finish(&mut self, notes_reply: &str) -> (Review, Option<String>) {
        let (mut notes, warning): (BTreeMap<String, Vec<Note>>, _) =
            match reply::parse_entries(notes_reply, &self.known) {
                Ok(entries) => (
                    entries
                        .into_iter()
                        .map(|(path, raw)| (path, reply::notes_of(raw)))
                        .collect(),
                    None,
                ),
                Err(error) => (
                    BTreeMap::new(),
                    Some(format!("the reading order has no notes: {error}")),
                ),
            };
        for entry in &mut self.entries {
            entry.notes = notes.remove(&entry.path).unwrap_or_default();
        }
        (self.review(), warning)
    }

    fn review(&self) -> Review {
        Review {
            guide_version: GUIDE_VERSION,
            order: self.entries.clone(),
        }
    }
}

/// FNV-1a, 128 bits: a name for a cache file, with no dependency to hash it.
fn fnv1a_128(bytes: &[u8]) -> u128 {
    const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013b;
    bytes.iter().fold(OFFSET, |hash, byte| {
        (hash ^ u128::from(*byte)).wrapping_mul(PRIME)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::Listed;

    fn file(path: &str, patch: &str) -> ChangedFile {
        ChangedFile::new(
            &Listed {
                status: "M".into(),
                path: path.into(),
            },
            patch,
        )
    }

    #[test]
    fn a_prompt_has_no_change_section_when_the_editor_knows_no_change() {
        let files = || vec![file("a.rs", "@@ -1 +1 @@\n-old\n+new\n")];
        let bare = Guide::new("", " ", files());
        assert!(!bare.order_prompt().contains("About the merge request"));
        let told = Guide::new("Retry requests", "", files());
        assert!(
            told.order_prompt()
                .contains("About the merge request:\nTitle: Retry requests")
        );
        // What the model is asked names the cache file.
        assert_ne!(bare.cache_name(), told.cache_name());
        assert_eq!(bare.cache_name(), Guide::new("", "", files()).cache_name());
    }

    #[test]
    fn the_order_puts_the_descriptions_files_first_and_takes_notes_last() {
        let mut guide = Guide::new(
            "T",
            "Review order: `b.rs` then the rest.",
            vec![file("a.rs", ""), file("b.rs", "")],
        );
        let review = guide
            .order(r#"[{"path": "a.rs", "reason": " First. "}, {"path": "b.rs", "reason": "Second."}]"#)
            .unwrap();
        let paths: Vec<_> = review.order.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["b.rs", "a.rs"]);
        assert_eq!(review.order[1].reason, "First.");

        let (review, warning) =
            guide.finish(r#"[{"path": "a.rs", "notes": [{"line": 3, "note": "N"}]}]"#);
        assert_eq!(warning, None);
        assert_eq!(review.order[1].notes[0].line, 3);
        let (review, warning) = guide.finish("no list");
        assert!(warning.unwrap().contains("no notes"));
        assert!(review.order[1].notes.is_empty());
    }
}
