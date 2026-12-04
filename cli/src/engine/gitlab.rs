//! A merge request's review on GitLab: threads, standing, verdicts, related
//! issues, and the pictures uploaded to the project. Parsing is pure and
//! tested; the requests use the token [`crate::gitlab::token`] finds.

use super::handoff::Handoff;
use super::placement::{self, Draft, FileOnHost};
use super::{
    Code, Failure, Host, Issue, Note, ReviewerState, Standing, Thread, Threads, Upload,
    http_failure,
};
use crate::forge::{self, DiffRefs, Project};
use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::{Value, json};

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 50;

pub struct GitLab {
    /// `https://gitlab.example`.
    origin: String,
    host: String,
    /// `group/sub/project`.
    project: String,
    iid: u64,
    description: String,
    token: String,
}

impl GitLab {
    /// The merge request the hand-off names, on the project its page is
    /// on; the clone's origin when the page does not say.
    pub fn new(handoff: &Handoff) -> Result<Self> {
        let merge_request = &handoff.merge_request;
        let (origin, project) = match handoff.web_parts() {
            Some((origin, parts)) if parts.iter().any(|part| part == "-") => {
                let project = parts
                    .iter()
                    .take_while(|part| *part != "-")
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("/");
                (origin, project)
            }
            _ => {
                let project = Project::discover(&merge_request.repo, merge_request.forge)?;
                (format!("https://{}", project.host), project.path)
            }
        };
        let host = origin
            .split_once("://")
            .map_or(&*origin, |(_, host)| host)
            .to_string();
        let token = crate::gitlab::token(&host).map_err(|error| {
            Failure::new(Code::Auth, format!("{error:#}")).hint(login_hint(&host))
        })?;
        Ok(Self {
            origin,
            host,
            project,
            iid: merge_request.iid,
            description: merge_request.description.clone().unwrap_or_default(),
            token,
        })
    }

    fn url(&self, endpoint: &str) -> String {
        format!(
            "{}/api/v4/projects/{}/{endpoint}",
            self.origin,
            urlencoding::encode(&self.project)
        )
    }

    fn mr(&self, rest: &str) -> String {
        let iid = self.iid;
        if rest.is_empty() {
            self.url(&format!("merge_requests/{iid}"))
        } else {
            self.url(&format!("merge_requests/{iid}/{rest}"))
        }
    }

    /// One REST request; `what` names it in an error.
    fn send(
        &self,
        method: &str,
        url: &str,
        body: Option<Value>,
        what: &str,
    ) -> Result<ureq::Response> {
        let request = forge::agent()
            .request(method, url)
            .set("PRIVATE-TOKEN", &self.token);
        let reply = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        reply.map_err(|error| {
            http_failure(
                crate::forge::Forge::Gitlab,
                &self.host,
                what,
                error,
                &login_hint(&self.host),
            )
            .into()
        })
    }

    fn json<T: for<'de> Deserialize<'de>>(&self, url: &str, what: &str) -> Result<T> {
        self.send("GET", url, None, what)?
            .into_json()
            .with_context(|| format!("{what}: the reply is not the expected JSON"))
    }

    fn graphql(&self, query: &str, what: &str) -> Result<Value> {
        forge::agent()
            .post(&format!("{}/api/graphql", self.origin))
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_json(json!({ "query": query }))
            .map_err(|error| {
                anyhow::Error::from(http_failure(
                    crate::forge::Forge::Gitlab,
                    &self.host,
                    what,
                    error,
                    &login_hint(&self.host),
                ))
            })?
            .into_json()
            .with_context(|| format!("{what}: the reply is not the expected JSON"))
    }
}

fn login_hint(host: &str) -> String {
    format!("Run `glab auth login --hostname {host}`, or set GITLAB_TOKEN.")
}

impl Host for GitLab {
    fn threads(&self) -> Result<Threads> {
        let mut threads = Threads::default();
        for page in 1..=MAX_PAGES {
            let url = self.mr(&format!("discussions?per_page={PAGE_SIZE}&page={page}"));
            let raw: Vec<RawDiscussion> = self.json(&url, "reading the threads")?;
            let count = raw.len();
            let parsed = threads_from(raw);
            threads.on_lines.extend(parsed.on_lines);
            threads.on_change.extend(parsed.on_change);
            if count < PAGE_SIZE {
                break;
            }
        }
        Ok(threads)
    }

    fn standing(&self) -> Result<Standing> {
        let approvals: Value = self.json(&self.mr("approvals"), "reading the approvals")?;
        let reviewers: Value = self.json(&self.mr("reviewers"), "reading the reviewers")?;
        let user: Value = self.json(
            &format!("{}/api/v4/user", self.origin),
            "asking GitLab who you are",
        )?;
        let username = user["username"].as_str().unwrap_or_default();
        let (approved_by, user_has_approved) = approvals_from(&approvals);
        Ok(Standing {
            // Threads name their authors by name, so the user is too.
            user_name: user["name"].as_str().unwrap_or(username).to_string(),
            approved_by,
            user_has_approved,
            reviewer_state: reviewer_state_from(&reviewers, username),
        })
    }

    fn issues(&self) -> Result<Vec<Issue>> {
        self.json(&self.mr("related_issues"), "reading the related issues")
    }

    fn reply(&self, thread: &str, body: &str) -> Result<Note> {
        let url = self.mr(&format!("discussions/{thread}/notes"));
        let note: RawNote = self
            .send("POST", &url, Some(json!({ "body": body })), "replying")?
            .into_json()
            .context("the reply note is not the expected JSON")?;
        Ok(note.into_note())
    }

    fn resolve(&self, thread: &str, resolved: bool) -> Result<()> {
        let url = self.mr(&format!("discussions/{thread}"));
        self.send(
            "PUT",
            &url,
            Some(json!({ "resolved": resolved })),
            "resolving the thread",
        )?;
        Ok(())
    }

    fn edit_note(&self, thread: &str, note: u64, body: &str) -> Result<()> {
        let url = self.mr(&format!("discussions/{thread}/notes/{note}"));
        self.send(
            "PUT",
            &url,
            Some(json!({ "body": body })),
            "editing the comment",
        )?;
        Ok(())
    }

    fn start_thread(&self, body: &str) -> Result<Thread> {
        let url = self.mr("discussions");
        let discussion: RawDiscussion = self
            .send(
                "POST",
                &url,
                Some(json!({ "body": body })),
                "starting a thread",
            )?
            .into_json()
            .context("the thread reply is not the expected JSON")?;
        let notes: Vec<Note> = discussion
            .notes
            .into_iter()
            .filter(|note| !note.system)
            .map(RawNote::into_note)
            .collect();
        let first = notes
            .first()
            .context("GitLab replied with a thread that has no note")?;
        // A thread started on the change can be resolved, and is open.
        Ok(Thread {
            id: discussion.id,
            resolvable: true,
            created_at: first.created_at.clone(),
            notes,
            ..Thread::default()
        })
    }

    fn comment(&self, body: &str) -> Result<()> {
        let url = self.mr("notes");
        self.send(
            "POST",
            &url,
            Some(json!({ "body": body })),
            "posting the comment",
        )?;
        Ok(())
    }

    fn place(&self, file: &FileOnHost, draft: &Draft, refs: &DiffRefs) -> Result<Value, String> {
        placement::place_gitlab(file, draft, refs)
    }

    fn post_draft(
        &self,
        draft: &Draft,
        _refs: &DiffRefs,
        position: Value,
    ) -> Result<(String, Option<u64>)> {
        let body = json!({ "body": draft.body, "position": position });
        let discussion: RawDiscussion = self
            .send(
                "POST",
                &self.mr("discussions"),
                Some(body),
                "posting the comment",
            )?
            .into_json()
            .context("the thread reply is not the expected JSON")?;
        let note = discussion.notes.first().and_then(|note| note.id);
        Ok((discussion.id, note))
    }

    fn set_approval(&self, approve: bool) -> Result<()> {
        let action = if approve { "approve" } else { "unapprove" };
        self.send(
            "POST",
            &self.mr(action),
            Some(json!({})),
            "giving the verdict",
        )?;
        Ok(())
    }

    /// The REST API has no call for this, so GraphQL. GitLab takes no body
    /// with it; a summary goes as its own comment.
    fn set_changes_requested(&self, requested: bool, _body: &str) -> Result<()> {
        let mutation = if requested {
            "mergeRequestRequestChanges"
        } else {
            "mergeRequestDestroyRequestedChanges"
        };
        let query = format!(
            "mutation {{ {mutation}(input: {{ projectPath: {}, iid: {} }}) {{ errors }} }}",
            json!(self.project),
            json!(self.iid.to_string())
        );
        let reply = self.graphql(&query, "requesting changes")?;
        let errors = graphql_errors(&reply, mutation);
        if !errors.is_empty() {
            return Err(Failure::new(Code::Host, errors.join("; ")).into());
        }
        Ok(())
    }

    fn uploads(&self) -> Vec<Upload> {
        uploads_in(&self.description)
            .into_iter()
            .filter(|upload| is_image(&upload.file_name))
            .collect()
    }

    fn upload(&self, key: &str) -> Result<Vec<u8>> {
        let (secret, file_name) = key
            .strip_prefix("/uploads/")
            .and_then(|rest| rest.split_once('/'))
            .ok_or_else(|| Failure::new(Code::Usage, format!("{key} is not an upload key")))?;
        // The name is as the description links it, so already URL-safe.
        let url = self.url(&format!("uploads/{secret}/{file_name}"));
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut self
                .send("GET", &url, None, "fetching the picture")?
                .into_reader(),
            &mut bytes,
        )
        .context("reading the picture")?;
        Ok(bytes)
    }
}

#[derive(Deserialize)]
struct RawDiscussion {
    id: String,
    #[serde(default)]
    notes: Vec<RawNote>,
}

#[derive(Deserialize)]
struct RawNote {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    system: bool,
    #[serde(default)]
    resolved: bool,
    #[serde(default)]
    resolvable: bool,
    #[serde(default)]
    author: Option<RawAuthor>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    position: Option<RawPosition>,
}

impl RawNote {
    fn into_note(self) -> Note {
        Note {
            id: self.id,
            author: self.author.map(|author| author.name).unwrap_or_default(),
            body: self.body,
            created_at: self.created_at,
        }
    }
}

#[derive(Deserialize)]
struct RawAuthor {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct RawPosition {
    head_sha: Option<String>,
    new_path: Option<String>,
    old_path: Option<String>,
    new_line: Option<u64>,
    old_line: Option<u64>,
    line_range: Option<RawRange>,
}

#[derive(Deserialize)]
struct RawRange {
    start: Option<RawRangeEnd>,
}

#[derive(Deserialize)]
struct RawRangeEnd {
    new_line: Option<u64>,
    old_line: Option<u64>,
}

/// Threads from one page of GitLab's discussion list, system notes left
/// out. A thread on the change itself is kept only when it can be
/// resolved; a plain comment cannot.
fn threads_from(raw: Vec<RawDiscussion>) -> Threads {
    let mut threads = Threads::default();
    for discussion in raw {
        let notes: Vec<RawNote> = discussion
            .notes
            .into_iter()
            .filter(|note| !note.system)
            .collect();
        let Some(first) = notes.first() else {
            continue;
        };
        let mut thread = Thread {
            id: discussion.id.clone(),
            resolved: first.resolved,
            resolvable: first.resolvable,
            created_at: first.created_at.clone(),
            head_sha: first
                .position
                .as_ref()
                .and_then(|position| position.head_sha.clone()),
            ..Thread::default()
        };
        let place = first.position.as_ref().map(|position| {
            let start = position
                .line_range
                .as_ref()
                .and_then(|range| range.start.as_ref());
            // A line the change kept or added has a new line; a removed one only an old one.
            match (position.new_line, &position.new_path, position.old_line) {
                (Some(line), Some(path), _) => Some((
                    path.clone(),
                    line,
                    start
                        .and_then(|start| start.new_line)
                        .unwrap_or(line)
                        .min(line),
                    false,
                )),
                (_, _, Some(line)) => position
                    .old_path
                    .clone()
                    .or_else(|| position.new_path.clone())
                    .map(|path| {
                        (
                            path,
                            line,
                            start
                                .and_then(|start| start.old_line)
                                .unwrap_or(line)
                                .min(line),
                            true,
                        )
                    }),
                _ => None,
            }
        });
        thread.notes = notes.into_iter().map(RawNote::into_note).collect();
        match place {
            None if thread.resolvable => threads.on_change.push(thread),
            None | Some(None) => {}
            Some(Some((path, line, start_line, old_side))) => {
                thread.path = Some(path);
                thread.line = Some(line);
                thread.start_line = Some(start_line);
                thread.old_side = old_side;
                threads.on_lines.push(thread);
            }
        }
    }
    threads
}

/// Who approved, by name, and whether the user is one of them.
fn approvals_from(raw: &Value) -> (Vec<String>, bool) {
    let names = raw["approved_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|approver| approver["user"]["name"].as_str().map(str::to_string))
        .collect();
    (names, raw["user_has_approved"].as_bool().unwrap_or(false))
}

fn reviewer_state_from(reviewers: &Value, username: &str) -> ReviewerState {
    let mine = reviewers
        .as_array()
        .into_iter()
        .flatten()
        .find(|reviewer| reviewer["user"]["username"].as_str() == Some(username));
    match mine.and_then(|reviewer| reviewer["state"].as_str()) {
        Some("reviewed") => ReviewerState::Reviewed,
        Some("requested_changes") => ReviewerState::RequestedChanges,
        Some("approved") => ReviewerState::Approved,
        _ => ReviewerState::Unreviewed,
    }
}

fn graphql_errors(reply: &Value, mutation: &str) -> Vec<String> {
    let mut errors: Vec<String> = reply["data"][mutation]["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|error| error.as_str().map(str::to_string))
        .collect();
    errors.extend(
        reply["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|error| error["message"].as_str().map(str::to_string)),
    );
    errors
}

const UPLOADS: &str = "/uploads/";

/// Reads `<secret>/<name>` off the front of `text`, and how long it was.
fn parse_upload(text: &str) -> Option<(Upload, usize)> {
    let (secret, after) = text.split_once('/')?;
    if secret.len() < 16 || !secret.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let end = after
        .find(|c: char| c.is_whitespace() || ")\"'<>".contains(c))
        .unwrap_or(after.len());
    let file_name = &after[..end];
    if file_name.is_empty() || file_name.contains('/') || file_name == "." || file_name == ".." {
        return None;
    }
    let cache_name: String = file_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some((
        Upload {
            key: format!("{UPLOADS}{secret}/{file_name}"),
            file_name: file_name.to_string(),
            cache_name: format!("{secret}-{cache_name}"),
        },
        secret.len() + 1 + file_name.len(),
    ))
}

/// Every upload linked in `text`, each once, in order.
fn uploads_in(text: &str) -> Vec<Upload> {
    let mut uploads: Vec<Upload> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(UPLOADS) {
        rest = &rest[start + UPLOADS.len()..];
        if let Some((upload, length)) = parse_upload(rest) {
            rest = &rest[length..];
            if !uploads.contains(&upload) {
                uploads.push(upload);
            }
        }
    }
    uploads
}

/// Pictures can be drawn; a video keeps its link text.
fn is_image(file_name: &str) -> bool {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"].contains(&extension.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_threads_and_change_threads_are_split_and_system_notes_dropped() {
        let raw: Vec<RawDiscussion> = serde_json::from_value(json!([
            {"id": "a", "notes": [{"body": "on a line", "author": {"name": "Ada"}, "resolvable": true,
                "position": {"new_path": "a.ts", "new_line": 12, "line_range": {"start": {"new_line": 10}}}}]},
            {"id": "b", "notes": [{"body": "on a removed line", "author": {"name": "Bo"},
                "position": {"old_path": "a.ts", "old_line": 7}}]},
            {"id": "c", "notes": [{"body": "on the change", "author": {"name": "Cy"}, "resolvable": true}]},
            {"id": "d", "notes": [{"body": "pushed a commit", "system": true}]},
            {"id": "e", "notes": [{"body": "plain comment", "author": {"name": "Em"}}]},
        ]))
        .unwrap();
        let threads = threads_from(raw);
        let lines: Vec<_> = threads
            .on_lines
            .iter()
            .map(|t| (t.id.as_str(), t.line, t.start_line, t.old_side))
            .collect();
        assert_eq!(
            lines,
            [
                ("a", Some(12), Some(10), false),
                ("b", Some(7), Some(7), true)
            ]
        );
        let change: Vec<_> = threads.on_change.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(
            change,
            ["c"],
            "a plain comment and a system note are left out"
        );
        assert_eq!(threads.on_lines[0].notes[0].author, "Ada");
    }

    #[test]
    fn approvals_and_standing_read_names_and_the_users_state() {
        let (names, mine) = approvals_from(
            &json!({"approved_by": [{"user": {"name": "Ada"}}], "user_has_approved": true}),
        );
        assert_eq!((names, mine), (vec!["Ada".to_string()], true));
        let reviewers = json!([{"user": {"username": "me"}, "state": "requested_changes"}]);
        assert_eq!(
            reviewer_state_from(&reviewers, "me"),
            ReviewerState::RequestedChanges
        );
        assert_eq!(
            reviewer_state_from(&reviewers, "someone"),
            ReviewerState::Unreviewed
        );
    }

    #[test]
    fn uploads_are_found_once_each_with_safe_cache_names() {
        let secret = "d2e7a29c38a866c962c5cab82b22f0c9";
        let text = format!(
            "| ![a](/uploads/{secret}/a.png) | ![b](https://gitlab.example/g/p/uploads/{secret}/b%20c.png) | \
             ![a](/uploads/{secret}/a.png) [x](/uploads/short/x.png)"
        );
        let uploads = uploads_in(&text);
        assert_eq!(
            uploads.iter().map(|u| u.key.as_str()).collect::<Vec<_>>(),
            [
                format!("/uploads/{secret}/a.png"),
                format!("/uploads/{secret}/b%20c.png")
            ]
        );
        assert_eq!(uploads[1].cache_name, format!("{secret}-b_20c.png"));
        assert!(is_image("a.PNG"));
        assert!(!is_image("clip.mp4"));
    }

    #[test]
    fn graphql_errors_are_gathered_from_both_places() {
        let reply =
            json!({"data": {"m": {"errors": ["not allowed"]}}, "errors": [{"message": "bad"}]});
        assert_eq!(graphql_errors(&reply, "m"), ["not allowed", "bad"]);
    }
}
