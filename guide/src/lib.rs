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
//!
//! When the diff changes under an open review, the editor asks again. The
//! order is asked of the whole new diff. A file keeps its reason and notes
//! when the prompts show the same of it as they did for the last guide of
//! the review, so the model writes notes only for the files that changed.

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
use std::{collections::BTreeMap, fmt, fmt::Write as _};

/// Identifies the rules a guide was made by. A cached guide of another
/// version is made again.
pub const GUIDE_VERSION: u64 = 1;

/// How long the diff of an open review must hold still before its editor
/// asks for the guide again. Work in progress changes a diff many times,
/// and each guide of a changed diff asks the model.
pub const REFRESH_QUIET_SECS: u64 = 20;
/// How long after a change the editor asks again at the latest, when the
/// diff does not hold still.
pub const REFRESH_LATEST_SECS: u64 = 120;

const ORDER_PROMPT: &str = include_str!("../prompts/order.txt");
const NOTES_PROMPT: &str = include_str!("../prompts/notes.txt");
/// Ends the notes prompt when some files keep their notes; the files to
/// write notes for follow it.
const NOTES_ONLY_FOR: &str = "Write notes for these files only. The other files have their \
     notes already; they are listed so that a note can say how a part connects to them.";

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

/// The last guide of a review, and what the prompts showed of each file
/// when it was made. The next guide of the review keeps the parts of it
/// that are about lines the model would be shown again unchanged.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct Last {
    review: Review,
    /// The digest of each file's section of the prompts.
    shown: BTreeMap<String, String>,
}

/// The guide of one diff while it is made: the prompts to send, and what
/// the replies say.
struct Guide {
    /// The change's title and description; empty when the editor has none.
    context: String,
    /// What the prompts show of each file, in the order of `known`.
    sections: Vec<String>,
    known: Vec<String>,
    /// The files the description says to read first, in its order.
    pinned: Vec<String>,
    /// The files the last guide of this review still describes, as it
    /// describes them. The model writes no notes for these.
    kept: BTreeMap<String, Entry>,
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
            sections: prompt::sections(&files),
            known,
            kept: BTreeMap::new(),
            entries: Vec::new(),
            stream: NotesStream::default(),
        }
    }

    fn order_prompt(&self) -> String {
        build_prompt(ORDER_PROMPT, &self.context, &self.sections)
    }

    /// The notes prompt of the whole diff, as a guide with nothing kept
    /// sends it.
    fn whole_notes_prompt(&self) -> String {
        build_prompt(NOTES_PROMPT, &self.context, &self.sections)
    }

    /// The notes prompt to send. It shows the whole diff, and asks for the
    /// notes of the files that keep none.
    fn notes_prompt(&self) -> String {
        let mut prompt = self.whole_notes_prompt();
        if !self.kept.is_empty() {
            writeln!(prompt, "\n{NOTES_ONLY_FOR}").ok();
            for path in self
                .known
                .iter()
                .filter(|path| !self.kept.contains_key(*path))
            {
                writeln!(prompt, "- {path}").ok();
            }
        }
        prompt
    }

    /// Whether a file has no notes yet, so the model must be asked.
    fn wants_notes(&self) -> bool {
        self.known.iter().any(|path| !self.kept.contains_key(path))
    }

    /// The name of this diff, which is also its guide's cache file. It
    /// names what the model is asked of the whole diff, so the same diff
    /// with the same description gives the same name, and a changed prompt
    /// or diff gives another.
    fn cache_name(&self) -> String {
        let key = format!(
            "{GUIDE_VERSION}\n{}\n{}",
            self.order_prompt(),
            self.whole_notes_prompt()
        );
        format!("guide-{:032x}.json", fnv1a_128(key.as_bytes()))
    }

    /// The file that keeps the last guide of this review: of the change
    /// with this title and description, in the clone at `repo`. The diff
    /// is not part of the name, so the file is found when the diff changed.
    fn last_name(&self, repo: &str) -> String {
        let key = format!("{GUIDE_VERSION}\n{repo}\n{}", self.context);
        format!("last-{:032x}.json", fnv1a_128(key.as_bytes()))
    }

    fn digests(&self) -> BTreeMap<String, String> {
        let digest = |section: &String| format!("{:032x}", fnv1a_128(section.as_bytes()));
        self.known
            .iter()
            .cloned()
            .zip(self.sections.iter().map(digest))
            .collect()
    }

    /// `review`, the guide of this diff, as the next guide of the review
    /// reads it.
    fn last(&self, review: &Review) -> Last {
        Last {
            review: review.clone(),
            shown: self.digests(),
        }
    }

    /// Keeps what `last` says of each file the prompts show now as they
    /// did then. A file whose text names a file that changed or left the
    /// diff is not kept: what it says of that file may no longer hold.
    fn keep_from(&mut self, last: &Last) {
        if last.review.guide_version != GUIDE_VERSION {
            return;
        }
        let digests = self.digests();
        let same = |path: &str| {
            digests
                .get(path)
                .is_some_and(|now| last.shown.get(path) == Some(now))
        };
        let moved: Vec<&str> = last
            .shown
            .keys()
            .map(String::as_str)
            .filter(|path| !same(path))
            .collect();
        self.kept = last
            .review
            .order
            .iter()
            .filter(|entry| same(&entry.path) && !names_any(entry, &moved))
            .map(|entry| (entry.path.clone(), entry.clone()))
            .collect();
    }

    /// Reads the model's order. The files the description pins come first.
    /// A kept file comes with its notes, and with its reason when it has one.
    fn order(&mut self, reply: &str) -> Result<Review> {
        let entries = reply::parse_entries(reply, &self.known)?;
        if entries.is_empty() {
            return error("the order reply names no file from this diff");
        }
        let entries = entries
            .into_iter()
            .map(|(path, raw)| {
                let reason = raw.reason.trim().to_string();
                match self.kept.get(&path) {
                    Some(kept) if kept.reason.is_empty() => Entry {
                        reason,
                        ..kept.clone()
                    },
                    Some(kept) => kept.clone(),
                    None => Entry {
                        path,
                        reason,
                        notes: Vec::new(),
                    },
                }
            })
            .collect();
        self.entries = pinned::with_pinned_first(entries, &self.pinned);
        Ok(self.review())
    }

    /// Adds a piece of the notes reply; gives the files whose notes are now
    /// complete. Notes for a kept file are not taken.
    fn notes_chunk(&mut self, chunk: &str) -> Vec<(String, Vec<Note>)> {
        let mut complete = self.stream.push(chunk, &self.known);
        complete.retain(|(path, _)| !self.kept.contains_key(path));
        complete
    }

    /// Puts the whole notes reply on the order. A reply that cannot be read
    /// leaves the files it was asked about without notes, and says so.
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
            if !self.kept.contains_key(&entry.path) {
                entry.notes = notes.remove(&entry.path).unwrap_or_default();
            }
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

/// Whether the reason or a note of `entry` names one of `paths`, in full
/// or by its file name alone.
fn names_any(entry: &Entry, paths: &[&str]) -> bool {
    let notes = entry.notes.iter().map(|note| note.text.as_str());
    std::iter::once(entry.reason.as_str())
        .chain(notes)
        .any(|text| {
            paths
                .iter()
                .any(|path| text.contains(path.rsplit('/').next().unwrap_or(path)))
        })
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
