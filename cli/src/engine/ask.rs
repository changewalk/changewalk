//! The drafts an editor asks the model for while a review is open: a reply
//! to a thread on a line, a reply to a thread on the change, and the
//! review's summary. The prompts are the CLI's, so every editor asks the
//! same way.

use super::{Code, Failure, no_model};
use crate::model::{self, ModelAccess};
use crate::warm::{MAX_CONTEXT_BYTES, truncate_to_lines};
use anyhow::Result;
use serde::Deserialize;
use serde_json::Value;
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Kind {
    /// A reply to a thread on lines of the diff.
    Reply,
    /// A reply to a thread on the change as a whole.
    GeneralReply,
    /// The summary comment, from the reviewer's inline comments.
    Summary,
}

#[derive(Deserialize, Default)]
struct Input {
    /// The change's title and description.
    #[serde(default)]
    context: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    code: String,
    /// How the reviewer appears in the thread, so the model knows which
    /// side it writes for.
    #[serde(default)]
    own_name: String,
    #[serde(default)]
    notes: Vec<ThreadNote>,
    #[serde(default)]
    comments: Vec<SummaryComment>,
}

#[derive(Deserialize)]
struct ThreadNote {
    author: String,
    body: String,
}

#[derive(Deserialize)]
struct SummaryComment {
    path: String,
    line: u64,
    text: String,
}

/// The model's draft for `kind`, given its context as JSON, handing each
/// piece to `on_text` as it comes.
pub fn ask(kind: Kind, context: &Value, on_text: &mut dyn FnMut(&str)) -> Result<String> {
    let input: Input = serde_json::from_value(context.clone()).map_err(|error| {
        Failure::new(
            Code::Usage,
            format!("the context is not the expected JSON: {error}"),
        )
    })?;
    let access = ModelAccess::find().ok_or_else(no_model)?;
    let text = model::ask_streaming(
        &access,
        &model::model_from(None),
        &prompt(kind, &input),
        on_text,
    )
    .map_err(|error| Failure::new(Code::Model, format!("{error:#}")))?;
    Ok(text.trim().to_string())
}

fn prompt(kind: Kind, input: &Input) -> String {
    let mut prompt = match kind {
        Kind::Reply => include_str!("../review_reply_prompt.txt"),
        Kind::GeneralReply => include_str!("../review_general_reply_prompt.txt"),
        Kind::Summary => include_str!("../review_summary_prompt.txt"),
    }
    .to_string();
    let context = input.context.trim();
    if !context.is_empty() {
        let context = truncate_to_lines(context, MAX_CONTEXT_BYTES);
        write!(prompt, "\nAbout the merge request:\n{context}\n").ok();
    }
    match kind {
        Kind::Summary => {
            writeln!(
                prompt,
                "\nThe reviewer's inline comments ({}):",
                input.comments.len()
            )
            .ok();
            for comment in &input.comments {
                writeln!(
                    prompt,
                    "\n{}:{}\n{}",
                    comment.path,
                    comment.line,
                    comment.text.trim()
                )
                .ok();
            }
        }
        Kind::Reply | Kind::GeneralReply => {
            writeln!(prompt, "\nYou write as {}.", input.own_name).ok();
            if let Kind::Reply = kind {
                writeln!(
                    prompt,
                    "\nThe code the thread is on, in {}:\n```\n{}\n```",
                    input.path,
                    input.code.trim_end()
                )
                .ok();
            }
            writeln!(prompt, "\nThe thread so far:").ok();
            for note in &input.notes {
                writeln!(prompt, "\n{}:\n{}", note.author, note.body.trim()).ok();
            }
        }
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(value: Value) -> Input {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_general_reply_carries_the_thread_and_no_code() {
        let text = prompt(
            Kind::GeneralReply,
            &input(json!({"context": "Title: X", "own_name": "Bob",
                "notes": [{"author": "Ada", "body": "Is there a recording?\n"}]})),
        );
        assert!(text.starts_with("You draft a reply"));
        assert!(text.contains("About the merge request:\nTitle: X"));
        assert!(text.contains("You write as Bob."));
        assert!(text.contains("\nAda:\nIs there a recording?\n"));
        assert!(!text.contains("```"));
    }

    #[test]
    fn a_reply_carries_the_code_and_a_summary_the_comments() {
        let reply = prompt(
            Kind::Reply,
            &input(json!({"path": "a.rs", "code": "fn a() {}\n", "own_name": "Bob", "notes": []})),
        );
        assert!(reply.contains("The code the thread is on, in a.rs:\n```\nfn a() {}\n```"));
        let summary = prompt(
            Kind::Summary,
            &input(json!({"comments": [{"path": "a.rs", "line": 3, "text": "why?"}]})),
        );
        assert!(summary.contains("The reviewer's inline comments (1):\n\na.rs:3\nwhy?"));
    }
}
