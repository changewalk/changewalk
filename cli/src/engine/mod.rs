//! The engine the editors call: one subcommand per thing a review reads
//! from or writes to its host or the model, each taking the hand-off file
//! and answering in JSON. See `docs/design/engine.md`.
//!
//! The editors only render. Host auth, the GitLab and GitHub clients,
//! comment placement, model access, prompts, and the review cache are all
//! here, so no editor carries a copy.

mod ask;
mod github;
mod gitlab;
pub mod handoff;
mod placement;

use crate::forge::Forge;
use anyhow::Result;
use clap::{Args, Subcommand};
use handoff::Handoff;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fmt, io::Read as _, path::PathBuf};

/// What every engine subcommand is pointed at.
#[derive(Args, Clone, Debug)]
pub struct Target {
    /// The hand-off file the CLI wrote for the editor.
    #[arg(long, value_name = "FILE")]
    handoff: PathBuf,

    /// The clone to read and place comments in, when not the hand-off's.
    #[arg(long, value_name = "DIR")]
    repo: Option<PathBuf>,

    /// Print the reply on one line, for editors. Without it the reply is
    /// pretty-printed; it is JSON either way.
    #[arg(long)]
    json: bool,
}

/// The engine's subcommands, flattened into the CLI's own.
#[derive(Subcommand, Clone, Debug)]
pub enum Command {
    /// The reading order and notes, made with the model when none is cached.
    Review {
        #[command(flatten)]
        target: Target,
        /// Only the cached order; never ask the model.
        #[arg(long)]
        cached: bool,
        /// Write each step as a JSON line as it is made (see `docs/design/engine.md`).
        #[arg(long)]
        stream: bool,
    },
    /// The threads on the change's lines and on the change itself.
    Threads {
        #[command(flatten)]
        target: Target,
    },
    /// Who approved, and where the user stands as a reviewer.
    Standing {
        #[command(flatten)]
        target: Target,
    },
    /// The issues the change is related to or closes.
    Issues {
        #[command(flatten)]
        target: Target,
    },
    /// Replies to a thread; the body is `{"body": …}` on stdin.
    Reply {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        thread: String,
    },
    /// Resolves a thread, or reopens it.
    Resolve {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        thread: String,
        #[arg(long)]
        reopen: bool,
    },
    /// Replaces a note's text; the body is `{"body": …}` on stdin.
    EditNote {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        thread: String,
        #[arg(long)]
        note: u64,
    },
    /// Starts a thread on the change itself; `{"body": …}` on stdin.
    StartThread {
        #[command(flatten)]
        target: Target,
    },
    /// Posts a plain comment on the change; `{"body": …}` on stdin.
    Comment {
        #[command(flatten)]
        target: Target,
    },
    /// Places and posts draft comments; `{"drafts": […]}` on stdin.
    Post {
        #[command(flatten)]
        target: Target,
    },
    /// Approves the change, or withdraws the approval.
    Approve {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        withdraw: bool,
    },
    /// Requests changes, or withdraws the request; an optional
    /// `{"body": …}` on stdin.
    RequestChanges {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        withdraw: bool,
    },
    /// The pictures uploaded to the host that the description shows.
    Uploads {
        #[command(flatten)]
        target: Target,
    },
    /// Downloads one upload to a file.
    Upload {
        #[command(flatten)]
        target: Target,
        /// The upload's key, `/uploads/<secret>/<name>`, as `uploads` gives it.
        #[arg(long)]
        key: String,
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// Asks the model for a draft; the context is JSON on stdin.
    Ask {
        #[command(flatten)]
        target: Target,
        #[arg(value_enum)]
        kind: ask::Kind,
        /// Write the reply as JSON lines of `{"delta": …}` as it comes.
        #[arg(long)]
        stream: bool,
    },
}

impl Command {
    fn target(&self) -> &Target {
        match self {
            Command::Review { target, .. }
            | Command::Threads { target }
            | Command::Standing { target }
            | Command::Issues { target }
            | Command::Reply { target, .. }
            | Command::Resolve { target, .. }
            | Command::EditNote { target, .. }
            | Command::StartThread { target }
            | Command::Comment { target }
            | Command::Post { target }
            | Command::Approve { target, .. }
            | Command::RequestChanges { target, .. }
            | Command::Uploads { target }
            | Command::Upload { target, .. }
            | Command::Ask { target, .. } => target,
        }
    }
}

/// The machine-readable half of an error, for the editor to act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Usage,
    Handoff,
    Schema,
    Local,
    Auth,
    NotFound,
    Host,
    Network,
    Git,
    ModelUnavailable,
    Model,
    Internal,
}

/// An error with its code and a hint, carried inside an [`anyhow::Error`]
/// so the usual `?` and `context` work; [`run`] finds it in the chain.
#[derive(Debug)]
pub struct Failure {
    pub code: Code,
    pub message: String,
    pub hint: Option<String>,
}

impl Failure {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
        }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// The error JSON for `error`: the code and hint of the first [`Failure`]
/// in its chain, `internal` when there is none, and the whole chain as the
/// message.
pub fn error_json(error: &anyhow::Error) -> Value {
    // A failure added as context is found by `downcast_ref`, one at the
    // root by walking the chain.
    let failure = error.downcast_ref::<Failure>().or_else(|| {
        error
            .chain()
            .find_map(|cause| cause.downcast_ref::<Failure>())
    });
    let mut body = json!({
        "code": failure.map_or(Code::Internal, |failure| failure.code),
        "message": format!("{error:#}"),
    });
    if let Some(hint) = failure.and_then(|failure| failure.hint.as_ref()) {
        body["hint"] = json!(hint);
    }
    json!({ "error": body })
}

/// Runs one engine subcommand, prints its reply or its error as JSON, and
/// returns the exit code.
pub fn main(command: Command) -> i32 {
    widen_path();
    // A stream is JSON lines, so each document is on one line.
    let streaming = matches!(
        command,
        Command::Review { stream: true, .. } | Command::Ask { stream: true, .. }
    );
    let compact = command.target().json || streaming;
    let mut emit = |value: Value| {
        if streaming {
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            writeln!(out, "{value}").ok();
            out.flush().ok();
        }
    };
    let (reply, code) = match run(command, &mut emit) {
        Ok(reply) => (reply, 0),
        Err(error) => (error_json(&error), 1),
    };
    let text = if compact {
        serde_json::to_string(&reply)
    } else {
        serde_json::to_string_pretty(&reply)
    };
    println!("{}", text.unwrap_or_default());
    code
}

/// Runs `command`; a streaming one hands its steps to `emit` as it goes,
/// and its final document is the reply all the same.
fn run(command: Command, emit: &mut dyn FnMut(Value)) -> Result<Value> {
    let target = command.target().clone();
    let handoff = Handoff::read(&target.handoff, target.repo.as_deref())?;
    match command {
        Command::Review { cached, .. } => {
            if !cached && crate::model::ModelAccess::find().is_none() {
                // A cached order still answers without a model.
                if let Some(review) = crate::warm::review(&handoff.merge_request, false)? {
                    return Ok(json!({ "review": review }));
                }
                return Err(no_model().into());
            }
            let review = crate::warm::review_streaming(&handoff.merge_request, !cached, emit);
            let review = if cached {
                review?
            } else {
                review.map_err(|error| {
                    error.context(Failure::new(Code::Model, "making the reading order"))
                })?
            };
            Ok(json!({ "review": review }))
        }
        Command::Ask { kind, .. } => {
            let context: Value = read_stdin()?;
            let text = ask::ask(kind, &context, &mut |delta| emit(json!({ "delta": delta })))?;
            Ok(json!({ "text": text }))
        }
        command => host_command(&handoff, command),
    }
}

/// The subcommands that talk to the change's host.
fn host_command(handoff: &Handoff, command: Command) -> Result<Value> {
    let ok = json!({ "ok": true });
    if handoff.merge_request.local {
        return local_command(command);
    }
    let host: Box<dyn Host> = match handoff.merge_request.forge {
        Forge::Gitlab => Box::new(gitlab::GitLab::new(handoff)?),
        Forge::Github => Box::new(github::GitHub::new(handoff)?),
    };
    Ok(match command {
        Command::Threads { .. } => serde_json::to_value(host.threads()?)?,
        Command::Standing { .. } => serde_json::to_value(host.standing()?)?,
        Command::Issues { .. } => json!({ "issues": host.issues()? }),
        Command::Reply { thread, .. } => json!({ "note": host.reply(&thread, &read_body()?)? }),
        Command::Resolve { thread, reopen, .. } => {
            host.resolve(&thread, !reopen)?;
            ok
        }
        Command::EditNote { thread, note, .. } => {
            host.edit_note(&thread, note, &read_body()?)?;
            ok
        }
        Command::StartThread { .. } => json!({ "thread": host.start_thread(&read_body()?)? }),
        Command::Comment { .. } => {
            host.comment(&read_body()?)?;
            ok
        }
        Command::Post { .. } => {
            #[derive(Deserialize)]
            struct Input {
                drafts: Vec<placement::Draft>,
            }
            let input: Input = read_stdin()?;
            serde_json::to_value(post(handoff, host.as_ref(), &input.drafts)?)?
        }
        Command::Approve { withdraw, .. } => {
            host.set_approval(verdict_head(handoff, withdraw)?)?;
            ok
        }
        Command::RequestChanges { withdraw, .. } => {
            #[derive(Deserialize, Default)]
            struct Input {
                #[serde(default)]
                body: String,
            }
            let input: Input = read_stdin_or_default()?;
            host.set_changes_requested(verdict_head(handoff, withdraw)?, input.body.trim())?;
            ok
        }
        Command::Uploads { .. } => json!({ "uploads": host.uploads() }),
        Command::Upload { key, out, .. } => {
            let bytes = host.upload(&key)?;
            let partial = out.with_extension("part");
            std::fs::write(&partial, bytes)
                .and_then(|()| std::fs::rename(&partial, &out))
                .map_err(|error| {
                    Failure::new(
                        Code::Internal,
                        format!("writing {}: {error}", out.display()),
                    )
                })?;
            json!({ "path": out })
        }
        Command::Review { .. } | Command::Ask { .. } => unreachable!("answered in run"),
    })
}

fn verdict_head(handoff: &Handoff, withdraw: bool) -> Result<Option<&str>> {
    if withdraw {
        return Ok(None);
    }
    let change = &handoff.merge_request;
    let head = change
        .diff_refs
        .as_ref()
        .map(|refs| refs.head_sha.as_str())
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| {
            Failure::new(
                Code::Handoff,
                "the reviewed commit is missing; reopen the review",
            )
        })?;
    if crate::forge::git(&change.repo, &["rev-parse", "HEAD"])? != head {
        return Err(Failure::new(
            Code::Git,
            "the checkout changed; reopen the review before posting a verdict",
        )
        .into());
    }
    Ok(Some(head))
}

/// A local branch has no change on a host: reads are empty, writes fail.
fn local_command(command: Command) -> Result<Value> {
    Ok(match command {
        Command::Threads { .. } => serde_json::to_value(Threads::default())?,
        Command::Standing { .. } => serde_json::to_value(Standing::default())?,
        Command::Issues { .. } => json!({ "issues": [] }),
        Command::Uploads { .. } => json!({ "uploads": [] }),
        _ => {
            return Err(Failure::new(
                Code::Local,
                "this is a local branch, with no change on the host yet",
            )
            .hint("Push the branch and open a merge or pull request first.")
            .into());
        }
    })
}

/// Places each draft on the change's own diff and posts it. A draft that
/// cannot be placed, or that the host refuses, is reported with why, and
/// the rest still post.
fn post(handoff: &Handoff, host: &dyn Host, drafts: &[placement::Draft]) -> Result<Posted> {
    let refs = handoff.merge_request.diff_refs.clone().ok_or_else(|| {
        Failure::new(Code::Usage, "the change has no diff refs yet")
            .hint("Push the branch, then open the review again from the CLI.")
    })?;
    let repo = &handoff.merge_request.repo;
    // Removed lines count in the old text the editor showed, which it took
    // from the review's base; without one, from the change's own base.
    let editor_base = drafts
        .iter()
        .any(|draft| draft.old_side)
        .then(|| crate::launch::resolved_base(&handoff.merge_request, "HEAD").ok())
        .flatten();
    let mut files = std::collections::HashMap::new();
    let mut posted = Posted::default();
    for draft in drafts {
        if !files.contains_key(&draft.path) {
            let file = placement::load(repo, &refs, &draft.path, editor_base.as_deref())
                .map_err(|error| format!("{error:#}"));
            files.insert(draft.path.clone(), file);
        }
        let placed = match &files[&draft.path] {
            Ok(file) => host.place(file, draft, &refs),
            Err(error) => Err(error.clone()),
        };
        let result = placed.and_then(|position| {
            host.post_draft(draft, &refs, position)
                .map_err(|error| format!("{}: {error:#}", draft.place()))
        });
        match result {
            Ok((thread_id, note_id)) => posted.posted.push(PostedDraft {
                id: draft.id.clone(),
                thread_id,
                note_id,
            }),
            Err(error) => posted.failed.push(PostFailure {
                id: draft.id.clone(),
                error,
            }),
        }
    }
    Ok(posted)
}

/// What one host answers. The two implementations are in `gitlab.rs` and
/// `github.rs`; the subcommands above cannot tell them apart.
trait Host {
    fn threads(&self) -> Result<Threads>;
    fn standing(&self) -> Result<Standing>;
    fn issues(&self) -> Result<Vec<Issue>>;
    /// Returns the note as the host stored it.
    fn reply(&self, thread: &str, body: &str) -> Result<Note>;
    fn resolve(&self, thread: &str, resolved: bool) -> Result<()>;
    fn edit_note(&self, thread: &str, note: u64, body: &str) -> Result<()>;
    /// Returns the thread as the host stored it.
    fn start_thread(&self, body: &str) -> Result<Thread>;
    fn comment(&self, body: &str) -> Result<()>;
    /// What the host wants beside the body to put `draft` on its diff, or
    /// why it would not take it.
    fn place(
        &self,
        file: &placement::FileOnHost,
        draft: &placement::Draft,
        refs: &crate::forge::DiffRefs,
    ) -> std::result::Result<Value, String>;
    fn post_draft(
        &self,
        draft: &placement::Draft,
        refs: &crate::forge::DiffRefs,
        position: Value,
    ) -> Result<(String, Option<u64>)>;
    fn set_approval(&self, head: Option<&str>) -> Result<()>;
    fn set_changes_requested(&self, head: Option<&str>, body: &str) -> Result<()>;
    fn uploads(&self) -> Vec<Upload>;
    fn upload(&self, key: &str) -> Result<Vec<u8>>;
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Note {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub author: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// A thread the host holds: on a line when `line` is set, else on the
/// change as a whole.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Thread {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    /// On lines the change removed: the numbers count in the old file.
    pub old_side: bool,
    /// The tip of the branch when the thread was opened, when the host says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub resolved: bool,
    pub resolvable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub notes: Vec<Note>,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Threads {
    pub on_lines: Vec<Thread>,
    pub on_change: Vec<Thread>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerState {
    #[default]
    Unreviewed,
    Reviewed,
    RequestedChanges,
    Approved,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Standing {
    /// How the user appears in threads, so a drafted reply knows its side.
    pub user_name: String,
    pub approved_by: Vec<String>,
    pub user_has_approved: bool,
    pub reviewer_state: ReviewerState,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Issue {
    pub iid: u64,
    pub title: String,
    pub web_url: String,
    /// What the issue asks for, to tell the model what the change is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct Posted {
    posted: Vec<PostedDraft>,
    failed: Vec<PostFailure>,
}

/// A draft that reached the host: the thread it opened, and the note it
/// became, which editing needs.
#[derive(Debug, Serialize)]
struct PostedDraft {
    id: String,
    thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note_id: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PostFailure {
    id: String,
    error: String,
}

/// A picture uploaded to the host, which needs the user's login to fetch.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Upload {
    /// `/uploads/<secret>/<name>`, which is how the description links it.
    pub key: String,
    pub file_name: String,
    /// A name for the fetched file that is safe on every file system.
    pub cache_name: String,
}

fn no_model() -> Failure {
    Failure::new(Code::ModelUnavailable, "no model to ask")
        .hint("Set ANTHROPIC_API_KEY, or install Claude Code (`claude`) and sign in.")
}

/// The body of a write, `{"body": …}` on stdin. An empty body is refused,
/// since no host takes one.
fn read_body() -> Result<String> {
    #[derive(Deserialize)]
    struct Input {
        body: String,
    }
    let input: Input = read_stdin()?;
    let body = input.body.trim().to_string();
    if body.is_empty() {
        return Err(Failure::new(Code::Usage, "the body is empty").into());
    }
    Ok(body)
}

fn read_stdin<T: for<'de> Deserialize<'de>>() -> Result<T> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| Failure::new(Code::Usage, format!("reading stdin: {error}")))?;
    serde_json::from_str(&text).map_err(|error| {
        Failure::new(
            Code::Usage,
            format!("stdin is not the expected JSON: {error}"),
        )
        .into()
    })
}

/// Like [`read_stdin`], but nothing on stdin is the default.
fn read_stdin_or_default<T: for<'de> Deserialize<'de> + Default>() -> Result<T> {
    use std::io::IsTerminal as _;
    if std::io::stdin().is_terminal() {
        return Ok(T::default());
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).ok();
    if text.trim().is_empty() {
        return Ok(T::default());
    }
    serde_json::from_str(&text).map_err(|error| {
        Failure::new(
            Code::Usage,
            format!("stdin is not the expected JSON: {error}"),
        )
        .into()
    })
}

/// Adds the usual install directories to the PATH, so `git`, `glab`, `gh`
/// and `claude` are found when an editor started from the Dock runs this
/// with a short PATH.
fn widen_path() {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for dir in crate::model::usual_bin_dirs() {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        // SAFETY: called first thing in the engine's main, before any
        // thread is started.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// The failure for a request the host refused or never answered: a 401 or
/// 403 is a login problem, a 404 a missing thing, and no reply a network
/// one. `what` says what was being done; `login` how to log in.
pub(crate) fn http_failure(
    forge: Forge,
    host: &str,
    what: &str,
    error: ureq::Error,
    login: &str,
) -> Failure {
    match error {
        ureq::Error::Status(status, response) => {
            let body = response.into_string().unwrap_or_default();
            let body: String = body.trim().chars().take(300).collect();
            let message = if body.is_empty() {
                format!("{what}: HTTP {status}")
            } else {
                format!("{what}: HTTP {status}: {body}")
            };
            match status {
                401 | 403 => Failure::new(Code::Auth, message).hint(login.to_string()),
                404 => Failure::new(Code::NotFound, message),
                409 if what == "giving the verdict" => Failure::new(Code::Host, message)
                    .hint("The change moved. Reopen the review before approving."),
                _ => Failure::new(Code::Host, message),
            }
        }
        transport @ ureq::Error::Transport(_) => Failure::new(
            Code::Network,
            format!(
                "{what}: {}",
                crate::forge::describe(forge, host, &transport)
            ),
        )
        .hint("Check the network connection and the host's address."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;

    /// The code and hint come from the failure wherever it sits in the
    /// chain; the message keeps every layer.
    #[test]
    fn an_error_reads_as_code_message_and_hint() {
        let error = Err::<(), _>(Failure::new(Code::Auth, "no token").hint("log in"))
            .context("reading threads")
            .unwrap_err();
        assert_eq!(
            error_json(&error),
            json!({"error": {"code": "auth", "message": "reading threads: no token", "hint": "log in"}})
        );
        let wrapped = Err::<(), _>(anyhow::anyhow!("the model said no"))
            .context(Failure::new(Code::Model, "making the reading order"))
            .unwrap_err();
        assert_eq!(error_json(&wrapped)["error"]["code"], json!("model"));
        assert_eq!(
            error_json(&wrapped)["error"]["message"],
            json!("making the reading order: the model said no")
        );
        let plain = anyhow::anyhow!("something broke");
        assert_eq!(
            error_json(&plain),
            json!({"error": {"code": "internal", "message": "something broke"}})
        );
    }

    #[test]
    fn a_thread_is_written_in_snake_case_without_empty_fields() {
        let thread = Thread {
            id: "a".into(),
            notes: vec![Note {
                author: "Ada".into(),
                body: "hi".into(),
                ..Note::default()
            }],
            ..Thread::default()
        };
        assert_eq!(
            serde_json::to_value(&thread).unwrap(),
            json!({"id": "a", "old_side": false, "resolved": false, "resolvable": false,
                   "notes": [{"author": "Ada", "body": "hi"}]})
        );
        assert_eq!(
            serde_json::to_value(ReviewerState::RequestedChanges).unwrap(),
            json!("requested_changes")
        );
    }
}
