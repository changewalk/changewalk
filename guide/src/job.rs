//! Making one guide, step by step, with the editor doing every input and
//! output. The steps and their order are here, so each editor only needs
//! to run a program, post a request, and read or write a file.
//!
//! ```text
//! Start ─► commit of the base ─► list files ─► each file's lines
//!       ─► the diff the editor shows a guide of? ── yes ─► Done, no guide
//!       ─► cache hit? ── yes ─► Done
//!              │ no
//!              ▼
//!          read the last guide of this review, and keep what still holds
//!       ─► find a model ─► ask for the order ─► show it
//!                       ─► ask for the notes no file keeps ─► show each file's
//!                       ─► write the cache, and the last guide ─► Done
//! ```

use crate::{
    Error, GUIDE_VERSION, Guide, Last, Result, Review, error,
    git::{self, GitCommand, Listed},
    model::{self, ApiStream, ClaudeStream},
    prompt::ChangedFile,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// What the editor knows of the diff on its screen.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Request {
    /// What the diff is against: a branch, or a commit.
    pub base: String,
    /// Whether the diff shows files git does not track yet.
    #[serde(default)]
    pub untracked: bool,
    /// The change's title and description, when the editor has them.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// The clone's directory. With the title and description it names the
    /// review, so that a guide of its next diff can keep parts of this one.
    /// Empty: nothing is kept.
    #[serde(default)]
    pub repo: String,
    /// The `diff` of the guide the editor shows, when it asks again because
    /// the diff may have changed. A diff of that name is `Done` with no
    /// guide: the one on screen holds.
    #[serde(default)]
    pub shown: String,
    /// `macos`, `linux` or `windows`.
    pub os: String,
    /// The editor's environment: where the cache is, how a model is
    /// reached, and which model.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// What the editor reports back.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Nothing yet: the first step.
    Start,
    /// A program ran to its end. `stdout` is empty when its lines were
    /// streamed.
    Ran {
        code: i32,
        #[serde(default)]
        stdout: String,
        #[serde(default)]
        stderr: String,
    },
    /// One line of a streamed run or post, as it came.
    Line { text: String },
    /// Where the program is; nothing when no directory has it.
    Found {
        #[serde(default)]
        path: Option<String>,
    },
    /// A post ended. Its lines were streamed when the status is 200;
    /// otherwise `body` is all of what came back.
    Posted {
        status: u16,
        #[serde(default)]
        body: String,
    },
    /// The file's text; nothing when it cannot be read.
    Text {
        #[serde(default)]
        text: Option<String>,
    },
    /// The file was written, or could not be: the guide is made either way.
    Wrote,
    /// The editor could not do the step: no such program, no reply in
    /// time, no network.
    Failed { message: String },
}

/// What the editor does next. Each one but `More`, `Done` and `Fail` is
/// answered with the [`Event`] its comment names.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Next {
    /// Run `program` with `args`, extra `env` and `stdin`: in the clone
    /// when `in_repo`, else in a directory with no project files. With
    /// `lines`, report each line of stdout as [`Event::Line`] as it comes,
    /// and give up after `idle_secs` with none. Then [`Event::Ran`].
    Run {
        program: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        stdin: String,
        in_repo: bool,
        lines: bool,
        idle_secs: u64,
    },
    /// Look for the file `name` in `dirs`, in turn. Then [`Event::Found`].
    Find {
        name: String,
        dirs: Vec<String>,
    },
    /// Post `body` to `url`. On status 200 report each line of the reply
    /// as [`Event::Line`], giving up after `idle_secs` with none. Then
    /// [`Event::Posted`].
    Post {
        url: String,
        headers: Vec<(String, String)>,
        body: String,
        idle_secs: u64,
    },
    /// Read `file`. Then [`Event::Text`].
    Read {
        file: String,
    },
    /// Write `text` to `file`, making its directory. Then [`Event::Wrote`].
    Write {
        file: String,
        text: String,
    },
    /// Keep reporting the lines of the run or post under way.
    More,
    /// The guide; none when the diff has no files, or is the one the
    /// request says is `shown`. A `warning` says what is missing from it.
    /// `diff` names the diff, for the `shown` of a later request; empty
    /// when the diff has no files.
    Done {
        review: Option<Review>,
        warning: Option<String>,
        diff: String,
    },
    Fail {
        message: String,
    },
}

/// The answer to one event.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    /// What to draw now: `{"guide_version": …, "order": […]}` once the
    /// model has ordered the files, then `{"notes": {"path": …, "notes":
    /// […]}}` for each file as its notes are written.
    pub show: Vec<Value>,
    pub next: Next,
}

/// One guide being made. Call [`Job::step`] with [`Event::Start`], do what
/// each answer says, and report back until it is `Done` or `Fail`.
pub struct Job {
    request: Request,
    state: State,
    /// The commit the diff is against.
    base: String,
    guide: Option<Guide>,
    /// The name of the diff: of what the model is asked about it.
    diff: String,
    cache_file: Option<String>,
    /// Where the last guide of this review is kept.
    last_file: Option<String>,
    access: Option<Access>,
}

enum State {
    Start,
    /// Trying the base command of this index.
    Base(usize),
    List,
    Untracked {
        tracked: String,
    },
    /// Reading the lines of `listed[files.len()]`.
    Patch {
        listed: Vec<Listed>,
        files: Vec<ChangedFile>,
    },
    Cache,
    /// Reading the last guide of this review.
    Last,
    Find,
    Ask(Ask),
    Store(Review),
    StoreLast(Review),
    End,
}

/// How the model is reached.
enum Access {
    /// The Anthropic API, billed to this key.
    Api(String),
    /// The `claude` command at this path, on the account it is signed in
    /// with.
    Claude(String),
}

/// One question to the model, and what has come back of its answer.
struct Ask {
    /// The notes, after the order.
    notes: bool,
    model: String,
    reader: Reader,
    /// Which of [`model::THINKING`] the request used.
    thinking: usize,
    done: bool,
    error: Option<Error>,
}

enum Reader {
    Claude(ClaudeStream),
    Api(ApiStream),
}

impl Job {
    pub fn new(request: Request) -> Self {
        Self {
            request,
            state: State::Start,
            base: String::new(),
            guide: None,
            diff: String::new(),
            cache_file: None,
            last_file: None,
            access: None,
        }
    }

    /// Takes what the editor reports and says what to draw and do next.
    pub fn step(&mut self, event: Event) -> Step {
        let mut show = Vec::new();
        let next = self.advance(event, &mut show).unwrap_or_else(|error| {
            self.state = State::End;
            Next::Fail { message: error.0 }
        });
        if matches!(next, Next::Done { .. }) {
            self.state = State::End;
        }
        Step { show, next }
    }

    fn advance(&mut self, event: Event, show: &mut Vec<Value>) -> Result<Next> {
        match (std::mem::replace(&mut self.state, State::End), event) {
            (State::Start, Event::Start) => self.resolve_base(0),

            (State::Base(index), Event::Ran { code, stdout, .. }) => {
                let commit = stdout.trim();
                if code != 0 || commit.is_empty() {
                    return self.resolve_base(index + 1);
                }
                self.base = commit.to_string();
                self.state = State::List;
                Ok(run_git(git::list_command(&self.base)))
            }

            (
                State::List,
                Event::Ran {
                    code,
                    stdout,
                    stderr,
                },
            ) => {
                check_git(&git::list_command(&self.base), code, &stderr)?;
                if self.request.untracked {
                    self.state = State::Untracked { tracked: stdout };
                    return Ok(run_git(git::untracked_command()));
                }
                self.read_patches(git::listed(&stdout, None), Vec::new())
            }

            (
                State::Untracked { tracked },
                Event::Ran {
                    code,
                    stdout,
                    stderr,
                },
            ) => {
                check_git(&git::untracked_command(), code, &stderr)?;
                self.read_patches(git::listed(&tracked, Some(&stdout)), Vec::new())
            }

            (
                State::Patch { listed, mut files },
                Event::Ran {
                    code,
                    stdout,
                    stderr,
                },
            ) => {
                let file = &listed[files.len()];
                check_git(&git::patch_command(&self.base, file), code, &stderr)?;
                files.push(ChangedFile::new(file, &stdout));
                self.read_patches(listed, files)
            }

            (State::Cache, Event::Text { text }) => {
                let cached = text
                    .and_then(|text| serde_json::from_str::<Review>(&text).ok())
                    .filter(|review| review.guide_version == GUIDE_VERSION);
                match cached {
                    Some(review) => Ok(self.done(Some(review), None)),
                    None => self.read_last(),
                }
            }
            (State::Cache, Event::Failed { .. }) => self.read_last(),

            (State::Last, Event::Text { text }) => {
                let last = text.and_then(|text| serde_json::from_str::<Last>(&text).ok());
                if let (Some(last), Some(guide)) = (last, &mut self.guide) {
                    guide.keep_from(&last);
                }
                self.find_model()
            }
            (State::Last, Event::Failed { .. }) => self.find_model(),

            (State::Find, Event::Found { path: Some(path) }) => {
                self.access = Some(Access::Claude(path));
                self.ask(false, 0)
            }
            (State::Find, Event::Found { path: None }) => {
                error("no model: set ANTHROPIC_API_KEY, or install and sign in to `claude`")
            }

            (State::Ask(mut ask), Event::Line { text }) => {
                if !ask.done && ask.error.is_none() {
                    // Only the notes are drawn piece by piece.
                    let mut guide = self.guide.as_mut().filter(|_| ask.notes);
                    let mut on_text = |chunk: &str| {
                        if let Some(guide) = guide.as_deref_mut() {
                            for (path, notes) in guide.notes_chunk(chunk) {
                                show.push(json!({ "notes": { "path": path, "notes": notes } }));
                            }
                        }
                    };
                    let read = match &mut ask.reader {
                        Reader::Claude(stream) => stream.push(&text, &mut on_text),
                        Reader::Api(stream) => stream.push(&text, &mut on_text),
                    };
                    match read {
                        Ok(done) => ask.done = done,
                        Err(error) => ask.error = Some(error),
                    }
                }
                self.state = State::Ask(ask);
                Ok(Next::More)
            }

            // `claude` ended.
            (State::Ask(ask), Event::Ran { stderr, .. }) => {
                let reply = match (&ask.error, &ask.reader) {
                    (Some(error), _) => Err(model::claude_failure(&error.0, &stderr)),
                    (None, Reader::Claude(stream)) if ask.done => Ok(stream.text()),
                    _ => Err(model::claude_failure(model::CLAUDE_SILENT, &stderr)),
                };
                let through = format!("asking {} through claude", ask.model);
                self.replied(
                    ask.notes,
                    reply.map_err(|why| Error(format!("{through}: {why}"))),
                    show,
                )
            }

            // The API's reply ended.
            (State::Ask(ask), Event::Posted { status, body }) => {
                let asking = format!("asking {}", ask.model);
                let reply = if status != 200 {
                    let refusal = model::api_refusal(status, &body);
                    let other = ask.thinking + 1;
                    if refusal.contains(model::THINKING[1]) && other < model::THINKING.len() {
                        return self.ask(ask.notes, other);
                    }
                    Err(refusal)
                } else {
                    match (ask.error, &ask.reader) {
                        (Some(error), _) => Err(error.0),
                        (None, Reader::Api(stream)) => stream.finish().map_err(|error| error.0),
                        (None, Reader::Claude(_)) => Err("no reply".to_string()),
                    }
                };
                self.replied(
                    ask.notes,
                    reply.map_err(|why| Error(format!("{asking}: {why}"))),
                    show,
                )
            }

            (State::Ask(ask), Event::Failed { message }) => {
                let reply = Err(Error(format!("asking {}: {message}", ask.model)));
                self.replied(ask.notes, reply, show)
            }

            (State::Store(review), Event::Wrote | Event::Failed { .. }) => {
                match (&self.last_file, &self.guide) {
                    (Some(file), Some(guide)) => {
                        let text = serde_json::to_string(&guide.last(&review)).unwrap_or_default();
                        let file = file.clone();
                        self.state = State::StoreLast(review);
                        Ok(Next::Write { file, text })
                    }
                    _ => Ok(self.done(Some(review), None)),
                }
            }
            (State::StoreLast(review), Event::Wrote | Event::Failed { .. }) => {
                Ok(self.done(Some(review), None))
            }

            (_, Event::Failed { message }) => error(message),
            _ => error("the editor reported a step the guide did not ask for"),
        }
    }

    fn resolve_base(&mut self, index: usize) -> Result<Next> {
        let Some(command) = git::base_commands(&self.request.base)
            .into_iter()
            .nth(index)
        else {
            return error(format!(
                "git does not know {}; fetch it, then try again",
                self.request.base
            ));
        };
        self.state = State::Base(index);
        Ok(run_git(command))
    }

    /// Reads the next file's lines, or goes on once every file is read.
    fn read_patches(&mut self, listed: Vec<Listed>, files: Vec<ChangedFile>) -> Result<Next> {
        if let Some(file) = listed.get(files.len()) {
            let command = git::patch_command(&self.base, file);
            self.state = State::Patch { listed, files };
            return Ok(run_git(command));
        }
        if files.is_empty() {
            return Ok(self.done(None, None));
        }
        let guide = Guide::new(&self.request.title, &self.request.description, files);
        self.diff = guide.cache_name();
        if self.diff == self.request.shown {
            // The editor shows the guide of this very diff.
            return Ok(self.done(None, None));
        }
        let dir = cache_dir(&self.request.os, &self.request.env);
        let separator = if self.request.os == "windows" {
            '\\'
        } else {
            '/'
        };
        let file = |name: String| dir.as_ref().map(|dir| format!("{dir}{separator}{name}"));
        self.cache_file = file(self.diff.clone());
        self.last_file = Some(&self.request.repo)
            .filter(|repo| !repo.is_empty())
            .and_then(|repo| file(guide.last_name(repo)));
        self.guide = Some(guide);
        match &self.cache_file {
            Some(file) => {
                self.state = State::Cache;
                Ok(Next::Read { file: file.clone() })
            }
            None => self.find_model(),
        }
    }

    /// Reads the last guide of this review, to keep what still holds of it.
    fn read_last(&mut self) -> Result<Next> {
        match &self.last_file {
            Some(file) => {
                self.state = State::Last;
                Ok(Next::Read { file: file.clone() })
            }
            None => self.find_model(),
        }
    }

    fn done(&self, review: Option<Review>, warning: Option<String>) -> Next {
        Next::Done {
            review,
            warning,
            diff: self.diff.clone(),
        }
    }

    /// The key when `ANTHROPIC_API_KEY` is set, else the `claude` command.
    /// The key comes first because `claude` itself puts it first.
    fn find_model(&mut self) -> Result<Next> {
        if let Some(key) = self.env(model::API_KEY_VAR) {
            self.access = Some(Access::Api(key.to_string()));
            return self.ask(false, 0);
        }
        let windows = self.request.os == "windows";
        let mut dirs: Vec<String> = self
            .env("PATH")
            .unwrap_or_default()
            .split(if windows { ';' } else { ':' })
            .filter(|dir| !dir.is_empty())
            .map(str::to_string)
            .collect();
        dirs.extend(model::usual_bin_dirs(self.env("HOME")));
        self.state = State::Find;
        Ok(Next::Find {
            name: format!("claude{}", if windows { ".exe" } else { "" }),
            dirs,
        })
    }

    /// Asks for the order, or for the notes.
    fn ask(&mut self, notes: bool, thinking: usize) -> Result<Next> {
        let guide = self.guide.as_ref().ok_or(Error("no diff is read".into()))?;
        let (var, prompt) = if notes {
            (model::NOTES_MODEL_VAR, guide.notes_prompt())
        } else {
            (model::ORDER_MODEL_VAR, guide.order_prompt())
        };
        let model = model::model_from(self.env(var), self.env(model::MODEL_VAR));
        let (reader, next) = match &self.access {
            Some(Access::Claude(claude)) => (
                Reader::Claude(ClaudeStream::default()),
                Next::Run {
                    program: claude.clone(),
                    args: model::claude_args(&model),
                    env: model::CLAUDE_ENV
                        .iter()
                        .map(|(name, value)| (name.to_string(), value.to_string()))
                        .collect(),
                    stdin: prompt,
                    in_repo: false,
                    lines: true,
                    idle_secs: model::IDLE_SECS,
                },
            ),
            Some(Access::Api(key)) => (
                Reader::Api(ApiStream::default()),
                Next::Post {
                    url: model::API_URL.to_string(),
                    headers: vec![
                        ("x-api-key".to_string(), key.clone()),
                        (
                            "anthropic-version".to_string(),
                            model::API_VERSION.to_string(),
                        ),
                        ("content-type".to_string(), "application/json".to_string()),
                    ],
                    body: model::api_body(&model, &prompt, model::THINKING[thinking]).to_string(),
                    idle_secs: model::IDLE_SECS,
                },
            ),
            None => return error("no model is found"),
        };
        self.state = State::Ask(Ask {
            notes,
            model,
            reader,
            thinking,
            done: false,
            error: None,
        });
        Ok(next)
    }

    /// Takes the model's whole reply: the order, then the notes.
    fn replied(
        &mut self,
        notes: bool,
        reply: Result<String>,
        show: &mut Vec<Value>,
    ) -> Result<Next> {
        let guide = self.guide.as_mut().ok_or(Error("no diff is read".into()))?;
        if !notes {
            let review = guide.order(&reply?)?;
            show.push(json!(review));
            if guide.wants_notes() {
                return self.ask(true, 0);
            }
            // Every file keeps its notes: the model is not asked for any.
            return Ok(self.store(review, None));
        }
        // An order without notes still guides, so a failed notes request is
        // a warning. Such a guide is not cached: the next one may have them.
        let (review, warning) = match reply {
            Ok(reply) => guide.finish(&reply),
            Err(error) => (
                guide.review(),
                Some(format!("the reading order has no notes: {error}")),
            ),
        };
        Ok(self.store(review, warning))
    }

    /// Writes a whole guide to the cache, or ends with one that is not.
    fn store(&mut self, review: Review, warning: Option<String>) -> Next {
        match (&self.cache_file, &warning) {
            (Some(file), None) => {
                let text = serde_json::to_string(&review).unwrap_or_default();
                let file = file.clone();
                self.state = State::Store(review);
                Next::Write { file, text }
            }
            _ => self.done(Some(review), warning),
        }
    }

    /// A variable of the editor's environment, when it is set to something.
    fn env(&self, name: &str) -> Option<&str> {
        self.request
            .env
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }
}

fn run_git(command: GitCommand) -> Next {
    Next::Run {
        program: "git".to_string(),
        args: command.args,
        env: Vec::new(),
        stdin: String::new(),
        in_repo: true,
        lines: false,
        idle_secs: 0,
    }
}

fn check_git(command: &GitCommand, code: i32, stderr: &str) -> Result<()> {
    if command.ok_codes.contains(&code) {
        return Ok(());
    }
    let why = stderr.lines().find(|line| !line.trim().is_empty());
    error(format!(
        "git {} failed: {}",
        command.args.first().map_or("", String::as_str),
        why.unwrap_or("no reason given").trim()
    ))
}

/// Where the guides are cached: `review` in the changewalk CLI's cache
/// directory, so every editor shares them and `changewalk --reset-cache`
/// clears them. None when the environment does not say where that is.
fn cache_dir(os: &str, env: &BTreeMap<String, String>) -> Option<String> {
    let get = |name: &str| env.get(name).filter(|value| !value.is_empty());
    Some(match os {
        "macos" => format!("{}/Library/Caches/changewalk/review", get("HOME")?),
        "windows" => format!("{}\\changewalk\\review", get("LOCALAPPDATA")?),
        _ => match get("XDG_CACHE_HOME").filter(|dir| dir.starts_with('/')) {
            Some(dir) => format!("{dir}/changewalk/review"),
            None => format!("{}/.cache/changewalk/review", get("HOME")?),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor that answers from a script, and keeps what it was told.
    #[derive(Default)]
    struct Editor {
        api_key: bool,
        /// The files the editor has written, by name: the cache.
        files: BTreeMap<String, String>,
        /// The tracked files that differ, each with its lines; `b.rs` with
        /// one changed line when empty. `a.rs` is new in every diff.
        changed: Vec<(&'static str, &'static str)>,
        /// The diff the editor says it shows a guide of.
        on_screen: String,
        /// The lines `claude` or the API writes for the order, then the notes.
        replies: Vec<Vec<String>>,
        /// The status of each post, in turn; 200 when none is left.
        statuses: Vec<u16>,
        shown: Vec<Value>,
        asked: Vec<Next>,
    }

    fn claude_line(text: &str) -> String {
        json!({"type": "stream_event", "event": {"delta": {"text": text}}}).to_string()
    }

    fn claude_end() -> String {
        json!({"type": "result", "result": "", "stop_reason": "end_turn"}).to_string()
    }

    impl Editor {
        fn request(&self) -> Request {
            let mut env = BTreeMap::from([
                ("HOME".to_string(), "/home/ada".to_string()),
                ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ]);
            if self.api_key {
                env.insert("ANTHROPIC_API_KEY".into(), "key".into());
            }
            Request {
                base: "origin/main".into(),
                untracked: true,
                title: "Retry requests".into(),
                description: String::new(),
                repo: "/clone".into(),
                shown: self.on_screen.clone(),
                os: "linux".into(),
                env,
            }
        }

        /// The tracked files that differ, each with its lines.
        fn changed(&self) -> Vec<(&'static str, &'static str)> {
            if self.changed.is_empty() {
                vec![("b.rs", "@@ -4 +4 @@\n-old\n+new\n")]
            } else {
                self.changed.clone()
            }
        }

        /// The one file of the cache whose name starts with `prefix`.
        fn file(&self, prefix: &str) -> (&String, &String) {
            let mut files = self.files.iter().filter(|(name, _)| {
                name.rsplit('/')
                    .next()
                    .is_some_and(|name| name.starts_with(prefix))
            });
            let file = files.next().expect("no such file is written");
            assert!(files.next().is_none(), "more than one {prefix} file");
            file
        }

        /// What `claude` was given on stdin, for each time it was asked.
        fn prompts(&self) -> Vec<&str> {
            self.asked
                .iter()
                .map(|next| match next {
                    Next::Run { stdin, .. } => stdin.as_str(),
                    _ => panic!("the model was not asked through claude"),
                })
                .collect()
        }

        /// Makes a guide of the diff: `changed`, and `a.rs` new.
        fn make(&mut self) -> Next {
            let mut job = Job::new(self.request());
            let mut step = job.step(Event::Start);
            loop {
                self.shown.append(&mut step.show);
                let event = match step.next.clone() {
                    Next::Run { program, args, .. } if program == "git" => {
                        let ran = |stdout: &str| Event::Ran {
                            code: 0,
                            stdout: stdout.into(),
                            stderr: String::new(),
                        };
                        let changed = self.changed();
                        match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                            ["merge-base", "origin/main", "HEAD"] => ran("abc123\n"),
                            ["diff", "--name-status", .., "abc123", "--"] => {
                                let list = changed.iter().map(|(path, _)| format!("M\0{path}\0"));
                                ran(&list.collect::<String>())
                            }
                            ["ls-files", ..] => ran("a.rs\0"),
                            [.., "abc123", "--", path] => {
                                let file = changed.iter().find(|(name, _)| *name == path);
                                ran(file.unwrap_or_else(|| panic!("unexpected file {path}")).1)
                            }
                            [.., "/dev/null", "a.rs"] => Event::Ran {
                                code: 1,
                                stdout: "@@ -0,0 +1 @@\n+fn a() {}\n".into(),
                                stderr: String::new(),
                            },
                            _ => panic!("unexpected git {args:?}"),
                        }
                    }
                    Next::Read { file } => Event::Text {
                        text: self.files.get(&file).cloned(),
                    },
                    Next::Find { name, dirs } => {
                        assert_eq!(name, "claude");
                        assert_eq!(dirs[..2], ["/usr/bin", "/bin"]);
                        assert!(dirs.contains(&"/home/ada/.claude/local".to_string()));
                        Event::Found {
                            path: Some("/bin/claude".into()),
                        }
                    }
                    Next::Run { .. } => {
                        self.asked.push(step.next.clone());
                        for line in self.replies.remove(0) {
                            let streamed = job.step(Event::Line { text: line });
                            assert_eq!(streamed.next, Next::More);
                            self.shown.extend(streamed.show);
                        }
                        Event::Ran {
                            code: 0,
                            stdout: String::new(),
                            stderr: String::new(),
                        }
                    }
                    Next::Post { .. } => {
                        self.asked.push(step.next.clone());
                        let status = if self.statuses.is_empty() {
                            200
                        } else {
                            self.statuses.remove(0)
                        };
                        if status != 200 {
                            Event::Posted {
                                status,
                                body: "thinking.type: use between_tools".into(),
                            }
                        } else {
                            for line in self.replies.remove(0) {
                                self.shown.extend(job.step(Event::Line { text: line }).show);
                            }
                            Event::Posted {
                                status,
                                body: String::new(),
                            }
                        }
                    }
                    Next::Write { file, text } => {
                        self.files.insert(file, text);
                        Event::Wrote
                    }
                    Next::More => panic!("More outside a stream"),
                    done => return done,
                };
                step = job.step(event);
            }
        }
    }

    fn order_reply() -> Vec<String> {
        vec![
            claude_line(r#"[{"path": "b.rs", "reason": "Retries."},"#),
            claude_line(r#" {"path": "a.rs", "reason": "Helps."}]"#),
            claude_end(),
        ]
    }

    #[test]
    fn a_guide_is_made_through_claude_shown_as_it_comes_and_cached() {
        let mut editor = Editor {
            replies: vec![
                order_reply(),
                vec![
                    claude_line(r#"[{"path": "b.rs", "notes": [{"line": 4, "note": "N"}]}"#),
                    claude_line("]"),
                    claude_end(),
                ],
            ],
            ..Editor::default()
        };
        let Next::Done {
            review: Some(review),
            warning: None,
            diff,
        } = editor.make()
        else {
            panic!("no guide");
        };
        let paths: Vec<_> = review.order.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["b.rs", "a.rs"]);
        assert_eq!(review.order[0].notes[0].text, "N");

        // The order is shown before the notes are asked for, then each
        // file's notes as soon as they are whole.
        assert_eq!(editor.shown.len(), 2);
        assert_eq!(editor.shown[0]["order"][1]["reason"], json!("Helps."));
        assert_eq!(editor.shown[1]["notes"]["path"], json!("b.rs"));

        // `claude` runs outside the clone, with the prompt on stdin.
        let Next::Run {
            program,
            stdin,
            in_repo,
            lines,
            ..
        } = &editor.asked[0]
        else {
            panic!("the model was not asked through claude");
        };
        assert_eq!(program, "/bin/claude");
        assert!(stdin.contains("### a.rs (added, +1 -0)"), "{stdin}");
        assert!(stdin.contains("Title: Retry requests"), "{stdin}");
        assert!(!in_repo && *lines);

        // The cache file has the diff's name, and the last guide of the
        // review is kept beside it.
        let (file, text) = editor.file("guide-");
        assert_eq!(file, &format!("/home/ada/.cache/changewalk/review/{diff}"));
        assert_eq!(serde_json::from_str::<Review>(text).unwrap(), review);
        assert_eq!(editor.files.len(), 2);
        editor.file("last-");

        // The same diff again is read from that file, and no model is asked.
        let mut again = Editor {
            files: editor.files.clone(),
            ..Editor::default()
        };
        let cached = Next::Done {
            review: Some(review),
            warning: None,
            diff: diff.clone(),
        };
        assert_eq!(again.make(), cached);
        assert!(again.asked.is_empty() && again.shown.is_empty());

        // An editor that shows the guide of this diff is told that it
        // holds, and nothing is read.
        let mut on_screen = Editor {
            on_screen: diff.clone(),
            ..Editor::default()
        };
        let holds = Next::Done {
            review: None,
            warning: None,
            diff,
        };
        assert_eq!(on_screen.make(), holds);
    }

    fn notes_reply(json: &str) -> Vec<String> {
        vec![claude_line(json), claude_end()]
    }

    /// A guide of the usual diff, with a note on each file.
    fn editor_with_a_guide() -> Editor {
        let mut editor = Editor {
            replies: vec![
                order_reply(),
                notes_reply(
                    r#"[{"path": "a.rs", "notes": [{"line": 1, "note": "Defines the helper."}]},
                        {"path": "b.rs", "notes": [{"line": 4, "note": "Retries once."}]}]"#,
                ),
            ],
            ..Editor::default()
        };
        assert!(matches!(editor.make(), Next::Done { warning: None, .. }));
        editor.asked.clear();
        editor.shown.clear();
        editor
    }

    #[test]
    fn a_changed_diff_is_ordered_whole_and_only_its_changed_files_get_new_notes() {
        let mut editor = editor_with_a_guide();
        let whole_notes_prompt = |editor: &Editor| editor.prompts()[1].to_string();

        // `b.rs` changes; `a.rs` does not.
        editor.changed = vec![("b.rs", "@@ -4 +4,2 @@\n-old\n+new\n+newer\n")];
        editor.replies = vec![
            vec![
                claude_line(r#"[{"path": "a.rs", "reason": "Other words."},"#),
                claude_line(r#" {"path": "b.rs", "reason": "Retries twice."}]"#),
                claude_end(),
            ],
            // Notes the model writes for a kept file are not taken.
            notes_reply(
                r#"[{"path": "a.rs", "notes": [{"line": 1, "note": "Again."}]},
                    {"path": "b.rs", "notes": [{"line": 5, "note": "Retries twice."}]}]"#,
            ),
        ];
        let Next::Done {
            review: Some(review),
            warning: None,
            ..
        } = editor.make()
        else {
            panic!("no guide");
        };

        // The order is asked of the whole diff, as for a first guide.
        let prompts = editor.prompts();
        assert!(
            prompts[0].contains("### a.rs (added, +1 -0)"),
            "{}",
            prompts[0]
        );
        assert!(prompts[0].contains("+    5 |newer"), "{}", prompts[0]);
        assert!(!prompts[0].contains("these files only"));
        // The notes prompt shows the whole diff too, and asks for `b.rs`.
        assert!(prompts[1].contains("+    1 |fn a() {}"), "{}", prompts[1]);
        assert!(prompts[1].ends_with("these files only. The other files have their notes already; they are listed so that a note can say how a part connects to them.\n- b.rs\n"), "{}", prompts[1]);

        // The model orders the files anew; `a.rs` keeps its reason and note.
        let paths: Vec<_> = review.order.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["a.rs", "b.rs"]);
        assert_eq!(review.order[0].reason, "Helps.");
        assert_eq!(review.order[0].notes[0].text, "Defines the helper.");
        assert_eq!(review.order[1].reason, "Retries twice.");
        assert_eq!(review.order[1].notes[0].line, 5);
        // The order is shown with the kept note on it, then the new notes.
        assert_eq!(editor.shown.len(), 2);
        assert_eq!(
            editor.shown[0]["order"][0]["notes"][0]["text"],
            json!("Defines the helper.")
        );
        assert_eq!(editor.shown[1]["notes"]["path"], json!("b.rs"));

        // The new guide is now the last of the review, and the cache has both.
        assert_eq!(editor.files.len(), 3);
        let last: Last = serde_json::from_str(editor.file("last-").1).unwrap();
        assert_eq!(
            serde_json::to_value(&last).unwrap()["review"],
            json!(review)
        );

        // With no last guide, the same diff asks for every file's notes.
        let mut fresh = Editor {
            changed: editor.changed.clone(),
            replies: vec![order_reply(), notes_reply("[]")],
            ..Editor::default()
        };
        fresh.make();
        assert_eq!(
            format!(
                "{}\n{}\n- b.rs\n",
                whole_notes_prompt(&fresh),
                crate::NOTES_ONLY_FOR
            ),
            prompts[1]
        );
    }

    #[test]
    fn text_that_names_a_changed_file_is_not_kept() {
        let mut editor = Editor {
            replies: vec![
                order_reply(),
                notes_reply(
                    r#"[{"path": "a.rs", "notes": [{"line": 1, "note": "Called from b.rs to retry."}]}]"#,
                ),
            ],
            ..Editor::default()
        };
        editor.make();
        editor.asked.clear();

        editor.changed = vec![("b.rs", "@@ -4 +4 @@\n-old\n+no retry\n")];
        editor.replies = vec![order_reply(), notes_reply("[]")];
        let Next::Done {
            review: Some(review),
            ..
        } = editor.make()
        else {
            panic!("no guide");
        };
        // The note on `a.rs` says what `b.rs` did, so both are asked again.
        assert!(!editor.prompts()[1].contains("these files only"));
        assert!(review.order.iter().all(|entry| entry.notes.is_empty()));
    }

    #[test]
    fn a_diff_that_only_lost_a_file_asks_for_no_notes() {
        let both = vec![
            ("b.rs", "@@ -4 +4 @@\n-old\n+new\n"),
            ("c.rs", "@@ -1 +1 @@\n-x\n+y\n"),
        ];
        let mut editor = Editor {
            changed: both,
            replies: vec![
                vec![
                    claude_line(
                        r#"[{"path": "b.rs", "reason": "Retries."}, {"path": "c.rs", "reason": "Sets y."},"#,
                    ),
                    claude_line(r#" {"path": "a.rs", "reason": "Helps."}]"#),
                    claude_end(),
                ],
                notes_reply(r#"[{"path": "b.rs", "notes": [{"line": 4, "note": "N"}]}]"#),
            ],
            ..Editor::default()
        };
        editor.make();
        editor.asked.clear();

        // `c.rs` is reverted. The order is asked; every note is kept.
        editor.changed = vec![("b.rs", "@@ -4 +4 @@\n-old\n+new\n")];
        editor.replies = vec![order_reply()];
        let Next::Done {
            review: Some(review),
            warning: None,
            ..
        } = editor.make()
        else {
            panic!("no guide");
        };
        assert_eq!(editor.prompts().len(), 1);
        assert_eq!(review.order.len(), 2);
        assert_eq!(review.order[0].notes[0].text, "N");
        // Its guide is cached beside the first one.
        assert_eq!(editor.files.len(), 3);
    }

    #[test]
    fn a_key_asks_the_api_and_tries_the_other_way_to_turn_thinking_off() {
        let data = |text: &str| {
            let event = json!({"type": "content_block_delta", "delta": {"text": text}});
            format!("data: {event}")
        };
        let mut editor = Editor {
            api_key: true,
            statuses: vec![400],
            replies: vec![
                vec![data(r#"[{"path": "a.rs", "reason": "R"}]"#)],
                vec![data("[]")],
            ],
            ..Editor::default()
        };
        let Next::Done {
            review: Some(review),
            warning: None,
            ..
        } = editor.make()
        else {
            panic!("no guide");
        };
        assert_eq!(review.order[0].path, "a.rs");
        let thinking: Vec<_> = editor
            .asked
            .iter()
            .map(|next| {
                let Next::Post { body, headers, .. } = next else {
                    panic!("not a post");
                };
                assert_eq!(headers[0], ("x-api-key".to_string(), "key".to_string()));
                serde_json::from_str::<Value>(body).unwrap()["thinking"]["type"].clone()
            })
            .collect();
        assert_eq!(thinking, ["disabled", "between_tools", "disabled"]);
    }

    #[test]
    fn failed_notes_leave_the_order_with_a_warning_and_no_cache() {
        let mut editor = Editor {
            replies: vec![
                order_reply(),
                vec![
                    json!({"type": "result", "is_error": true, "result": "Overloaded"}).to_string(),
                ],
            ],
            ..Editor::default()
        };
        let Next::Done {
            review: Some(review),
            warning: Some(warning),
            ..
        } = editor.make()
        else {
            panic!("no guide");
        };
        assert_eq!(review.order.len(), 2);
        assert!(warning.contains("no notes"), "{warning}");
        assert!(warning.contains("Overloaded"), "{warning}");
        assert!(editor.files.is_empty());
    }

    #[test]
    fn what_cannot_be_done_is_said_in_one_line() {
        // No order: the whole guide fails.
        let mut editor = Editor {
            replies: vec![vec![]],
            ..Editor::default()
        };
        let Next::Fail { message } = editor.make() else {
            panic!("a guide with no order");
        };
        assert!(message.contains("claude gave no reply"), "{message}");

        // No `claude` and no key.
        let mut job = Job::new(Request {
            base: "main".into(),
            os: "macos".into(),
            ..Request::default()
        });
        job.step(Event::Start);
        let ran = |stdout: &str| Event::Ran {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        };
        job.step(ran("abc\n"));
        job.step(ran("M\0a.rs\0"));
        // No HOME, so no cache: the model is looked for straight away.
        assert!(matches!(job.step(ran("+x\n")).next, Next::Find { .. }));
        let Next::Fail { message } = job.step(Event::Found { path: None }).next else {
            panic!("a model from nowhere");
        };
        assert!(message.contains("no model"), "{message}");

        // A base git does not know, and a diff with no files.
        let mut job = Job::new(Request::default());
        job.step(Event::Start);
        let failed = || Event::Ran {
            code: 128,
            stdout: String::new(),
            stderr: "fatal".into(),
        };
        assert!(matches!(job.step(failed()).next, Next::Run { .. }));
        assert!(matches!(job.step(failed()).next, Next::Fail { .. }));
        let mut job = Job::new(Request::default());
        job.step(Event::Start);
        job.step(ran("abc\n"));
        assert_eq!(
            job.step(ran("")).next,
            Next::Done {
                review: None,
                warning: None,
                diff: String::new(),
            }
        );
    }

    #[test]
    fn the_cache_is_the_clis_on_each_system() {
        let env = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            cache_dir("macos", &env(&[("HOME", "/Users/ada")])).unwrap(),
            "/Users/ada/Library/Caches/changewalk/review"
        );
        assert_eq!(
            cache_dir("linux", &env(&[("HOME", "/h"), ("XDG_CACHE_HOME", "/c")])).unwrap(),
            "/c/changewalk/review"
        );
        assert_eq!(
            cache_dir("windows", &env(&[("LOCALAPPDATA", "C:\\L")])).unwrap(),
            "C:\\L\\changewalk\\review"
        );
        assert_eq!(cache_dir("linux", &env(&[])), None);
    }
}
