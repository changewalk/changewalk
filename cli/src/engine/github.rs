//! A pull request's review on GitHub, answering what [`super::gitlab`]
//! does. Two differences shape it:
//!
//! - A line thread is a review thread, known by its GraphQL node id; a
//!   comment on the pull request itself is an issue comment, which cannot
//!   be resolved, and goes by `issue:<id>`. The engine works out from the
//!   id which API a write goes to, so editors keep no routing of their own.
//! - Approval is not a flag but the last of a reviewer's reviews.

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
use std::collections::HashMap;

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 50;

pub struct GitHub {
    host: String,
    owner: String,
    name: String,
    number: u64,
    token: String,
}

impl GitHub {
    /// The pull request the hand-off names, in the repository its page is
    /// in; the clone's origin when the page does not say.
    pub fn new(handoff: &Handoff) -> Result<Self> {
        let merge_request = &handoff.merge_request;
        let (host, owner, name) = match handoff.web_parts() {
            Some((origin, parts)) if parts.len() >= 2 => {
                let host = origin.split_once("://").map_or(&*origin, |(_, host)| host);
                (host.to_string(), parts[0].clone(), parts[1].clone())
            }
            _ => {
                let project = Project::discover(&merge_request.repo, merge_request.forge)?;
                let (owner, name) = project.owner_and_name()?;
                (project.host.clone(), owner.to_string(), name.to_string())
            }
        };
        let token = crate::github::token(&host).map_err(|error| {
            Failure::new(Code::Auth, format!("{error:#}")).hint(login_hint(&host))
        })?;
        Ok(Self {
            host,
            owner,
            name,
            number: merge_request.iid,
            token,
        })
    }

    fn repo_url(&self, rest: &str) -> String {
        format!(
            "{}/repos/{}/{}/{rest}",
            crate::github::api_root(&self.host),
            self.owner,
            self.name
        )
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        body: Option<Value>,
        what: &str,
    ) -> Result<ureq::Response> {
        let request = forge::agent()
            .request(method, url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Accept", "application/vnd.github+json")
            .set("X-GitHub-Api-Version", "2022-11-28");
        let reply = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        reply.map_err(|error| {
            http_failure(
                crate::forge::Forge::Github,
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

    /// Every page of a REST list.
    fn pages<T: for<'de> Deserialize<'de>>(&self, rest: &str, what: &str) -> Result<Vec<T>> {
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let url = self.repo_url(&format!("{rest}?per_page={PAGE_SIZE}&page={page}"));
            let batch: Vec<T> = self.json(&url, what)?;
            let count = batch.len();
            all.extend(batch);
            if count < PAGE_SIZE {
                break;
            }
        }
        Ok(all)
    }

    /// A GraphQL request. GitHub answers a refused query with 200 and an
    /// `errors` list, which is an error here.
    fn graphql(&self, query: &str, variables: Value, what: &str) -> Result<Value> {
        let body = json!({ "query": query, "variables": variables });
        let reply: Value = self
            .send(
                "POST",
                &crate::github::graphql_url(&self.host),
                Some(body),
                what,
            )?
            .into_json()
            .with_context(|| format!("{what}: the reply is not the expected JSON"))?;
        let errors: Vec<&str> = reply["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|error| error["message"].as_str())
            .collect();
        if !errors.is_empty() {
            return Err(Failure::new(Code::Host, format!("{what}: {}", errors.join("; "))).into());
        }
        Ok(reply)
    }

    fn variables(&self) -> Value {
        json!({ "owner": self.owner, "name": self.name, "number": self.number })
    }

    fn login(&self) -> Result<String> {
        forge::username(&self.host, &self.token, || {
            #[derive(Deserialize)]
            struct User {
                login: String,
            }
            let url = format!("{}/user", crate::github::api_root(&self.host));
            let user: User = self.json(&url, "asking GitHub who you are")?;
            Ok(user.login)
        })
    }

    fn reviews(&self) -> Result<Vec<RawReview>> {
        self.pages(
            &format!("pulls/{}/reviews", self.number),
            "reading the reviews",
        )
    }

    /// Withdraws a verdict by dismissing the user's latest review in
    /// `state`. Nothing to withdraw is not an error.
    fn dismiss_my_latest(&self, state: &str, message: &str) -> Result<()> {
        let me = self.login()?;
        let reviews = self.reviews()?;
        let Some(last) = reviews
            .iter()
            .rev()
            .find(|review| {
                review.login() == Some(me.as_str()) && review.state.as_deref() == Some(state)
            })
            .and_then(|review| review.id)
        else {
            return Ok(());
        };
        let url = self.repo_url(&format!("pulls/{}/reviews/{last}/dismissals", self.number));
        let body = json!({ "message": message, "event": "DISMISS" });
        self.send("PUT", &url, Some(body), "withdrawing the verdict")?;
        Ok(())
    }

    fn review(&self, event: &str, body: Option<&str>, what: &str) -> Result<()> {
        let url = self.repo_url(&format!("pulls/{}/reviews", self.number));
        let mut payload = json!({ "event": event });
        if let Some(body) = body {
            payload["body"] = json!(body);
        }
        self.send("POST", &url, Some(payload), what)?;
        Ok(())
    }
    /// Every review thread of the pull request, a page at a time.
    fn review_threads(&self) -> Result<Vec<RawReviewThread>> {
        const QUERY: &str = "query($owner:String!,$name:String!,$number:Int!,$cursor:String){
          repository(owner:$owner,name:$name){ pullRequest(number:$number){ reviewThreads(first:100,after:$cursor){
            pageInfo{ hasNextPage endCursor }
            nodes{ id isResolved path line originalLine startLine originalStartLine diffSide
              comments(first:100){ nodes{ databaseId body createdAt author{ login } } } } } } } }";
        let mut raw: Vec<RawReviewThread> = Vec::new();
        let mut variables = self.variables();
        for _ in 0..MAX_PAGES {
            let reply = self.graphql(QUERY, variables.clone(), "reading the threads")?;
            let field = &reply["data"]["repository"]["pullRequest"]["reviewThreads"];
            raw.extend(
                serde_json::from_value::<Vec<RawReviewThread>>(field["nodes"].clone())
                    .unwrap_or_default(),
            );
            match field["pageInfo"]["endCursor"].as_str() {
                Some(cursor) if field["pageInfo"]["hasNextPage"].as_bool() == Some(true) => {
                    variables["cursor"] = json!(cursor);
                }
                _ => break,
            }
        }
        Ok(raw)
    }

    /// The node id of the review thread whose first comment is `comment`.
    fn thread_of_comment(&self, comment: u64) -> Result<String> {
        self.review_threads()?
            .into_iter()
            .find(|thread| {
                thread
                    .comments
                    .as_ref()
                    .and_then(|comments| comments.nodes.first())
                    .and_then(|first| first.database_id)
                    == Some(comment)
            })
            .map(|thread| thread.id)
            .ok_or_else(|| {
                Failure::new(Code::NotFound, format!("no thread holds comment {comment}")).into()
            })
    }

    /// The first comment of the review thread `thread`, which a reply goes
    /// under.
    fn root_of(&self, thread: &str) -> Result<u64> {
        const QUERY: &str = "query($id:ID!){ node(id:$id){ ... on PullRequestReviewThread {
          comments(first:1){ nodes{ databaseId } } } } }";
        let reply = self.graphql(QUERY, json!({ "id": thread }), "finding the thread")?;
        reply["data"]["node"]["comments"]["nodes"][0]["databaseId"]
            .as_u64()
            .ok_or_else(|| {
                Failure::new(
                    Code::NotFound,
                    format!("no thread {thread} on the pull request"),
                )
                .into()
            })
    }

    /// Posts `body` as a comment on the pull request, as GitHub stored it.
    fn post_comment(&self, body: &str) -> Result<RawIssueComment> {
        let url = self.repo_url(&format!("issues/{}/comments", self.number));
        self.send(
            "POST",
            &url,
            Some(json!({ "body": body })),
            "posting the comment",
        )?
        .into_json()
        .context("the comment reply is not the expected JSON")
    }
}

fn login_hint(host: &str) -> String {
    format!("Run `gh auth login --hostname {host}`, or set GITHUB_TOKEN.")
}

/// An issue comment's id, from a thread id of the form `issue:<id>`.
fn issue_comment(thread: &str) -> Option<&str> {
    thread.strip_prefix("issue:")
}

/// A just-posted review comment's id, from a thread id of the form
/// `comment:<id>`. GitHub's REST reply to a new comment does not name its
/// thread, so the thread goes by its first comment until the next read.
fn root_comment(thread: &str) -> Option<u64> {
    thread.strip_prefix("comment:")?.parse().ok()
}

impl Host for GitHub {
    fn threads(&self) -> Result<Threads> {
        let comments: Vec<RawIssueComment> = self.pages(
            &format!("issues/{}/comments", self.number),
            "reading the comments",
        )?;
        Ok(Threads {
            on_lines: line_threads_from(self.review_threads()?),
            on_change: change_threads_from(comments),
        })
    }

    fn standing(&self) -> Result<Standing> {
        let reviews = self.reviews()?;
        let me = self.login()?;
        Ok(standing_from(&reviews, &me))
    }

    fn issues(&self) -> Result<Vec<Issue>> {
        const QUERY: &str = "query($owner:String!,$name:String!,$number:Int!){
          repository(owner:$owner,name:$name){ pullRequest(number:$number){
            closingIssuesReferences(first:50){ nodes{ number title url body } } } } }";
        let reply = self.graphql(QUERY, self.variables(), "reading the linked issues")?;
        let nodes = &reply["data"]["repository"]["pullRequest"]["closingIssuesReferences"]["nodes"];
        Ok(nodes
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|issue| {
                Some(Issue {
                    iid: issue["number"].as_u64()?,
                    title: issue["title"].as_str()?.to_string(),
                    web_url: issue["url"].as_str()?.to_string(),
                    description: issue["body"].as_str().map(str::to_string),
                })
            })
            .collect())
    }

    /// A reply to a line thread goes under its first comment; a reply to a
    /// comment on the pull request is another such comment.
    fn reply(&self, thread: &str, body: &str) -> Result<Note> {
        if issue_comment(thread).is_some() {
            return Ok(note_of(self.post_comment(body)?));
        }
        let root = match root_comment(thread) {
            Some(root) => root,
            None => self.root_of(thread)?,
        };
        let url = self.repo_url(&format!("pulls/{}/comments/{root}/replies", self.number));
        let reply: RawIssueComment = self
            .send("POST", &url, Some(json!({ "body": body })), "replying")?
            .into_json()
            .context("the reply is not the expected JSON")?;
        Ok(note_of(reply))
    }

    fn resolve(&self, thread: &str, resolved: bool) -> Result<()> {
        if issue_comment(thread).is_some() {
            return Err(Failure::new(
                Code::Usage,
                "a comment on the pull request itself cannot be resolved on GitHub",
            )
            .into());
        }
        let thread = match root_comment(thread) {
            Some(root) => self.thread_of_comment(root)?,
            None => thread.to_string(),
        };
        let mutation = if resolved {
            "mutation($id:ID!){ resolveReviewThread(input:{threadId:$id}){ thread{ id } } }"
        } else {
            "mutation($id:ID!){ unresolveReviewThread(input:{threadId:$id}){ thread{ id } } }"
        };
        self.graphql(mutation, json!({ "id": thread }), "resolving the thread")?;
        Ok(())
    }

    fn edit_note(&self, thread: &str, note: u64, body: &str) -> Result<()> {
        let url = if issue_comment(thread).is_some() {
            self.repo_url(&format!("issues/comments/{note}"))
        } else {
            self.repo_url(&format!("pulls/comments/{note}"))
        };
        self.send(
            "PATCH",
            &url,
            Some(json!({ "body": body })),
            "editing the comment",
        )?;
        Ok(())
    }

    /// On GitHub a thread on the change is a plain pull request comment.
    fn start_thread(&self, body: &str) -> Result<Thread> {
        let comment = self.post_comment(body)?;
        change_threads_from(vec![comment])
            .pop()
            .context("GitHub replied with no comment")
    }

    fn comment(&self, body: &str) -> Result<()> {
        self.post_comment(body)?;
        Ok(())
    }

    fn place(&self, file: &FileOnHost, draft: &Draft, refs: &DiffRefs) -> Result<Value, String> {
        placement::place_github(file, draft, refs)
    }

    fn post_draft(
        &self,
        draft: &Draft,
        refs: &DiffRefs,
        position: Value,
    ) -> Result<(String, Option<u64>)> {
        let mut body = position;
        body["body"] = json!(draft.body);
        body["commit_id"] = json!(refs.head_sha);
        let url = self.repo_url(&format!("pulls/{}/comments", self.number));
        let comment: RawIssueComment = self
            .send("POST", &url, Some(body), "posting the comment")?
            .into_json()
            .context("the comment reply is not the expected JSON")?;
        Ok((format!("comment:{}", comment.id), Some(comment.id)))
    }

    fn set_approval(&self, approve: bool) -> Result<()> {
        if approve {
            return self.review("APPROVE", None, "approving");
        }
        self.dismiss_my_latest("APPROVED", "Approval withdrawn.")
    }

    fn set_changes_requested(&self, requested: bool, body: &str) -> Result<()> {
        if requested {
            let body = if body.is_empty() {
                "Requesting changes."
            } else {
                body
            };
            return self.review("REQUEST_CHANGES", Some(body), "requesting changes");
        }
        self.dismiss_my_latest("CHANGES_REQUESTED", "Request for changes withdrawn.")
    }

    // GitHub draws description pictures from their https links directly, so
    // there is nothing to fetch with a login.
    fn uploads(&self) -> Vec<Upload> {
        Vec::new()
    }

    fn upload(&self, key: &str) -> Result<Vec<u8>> {
        Err(Failure::new(
            Code::NotFound,
            format!("{key}: GitHub pictures are drawn from their links; nothing to fetch"),
        )
        .into())
    }
}

#[derive(Deserialize)]
struct RawLogin {
    #[serde(default)]
    login: String,
}

#[derive(Deserialize)]
struct RawThreadComment {
    #[serde(rename = "databaseId")]
    database_id: Option<u64>,
    #[serde(default)]
    body: String,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    author: Option<RawLogin>,
}

#[derive(Deserialize)]
struct RawComments {
    #[serde(default)]
    nodes: Vec<RawThreadComment>,
}

/// On GitHub the path, line and side belong to the thread, not its comments.
#[derive(Deserialize)]
struct RawReviewThread {
    id: String,
    #[serde(rename = "isResolved", default)]
    is_resolved: bool,
    path: Option<String>,
    line: Option<u64>,
    #[serde(rename = "originalLine")]
    original_line: Option<u64>,
    #[serde(rename = "startLine")]
    start_line: Option<u64>,
    #[serde(rename = "originalStartLine")]
    original_start_line: Option<u64>,
    #[serde(rename = "diffSide")]
    diff_side: Option<String>,
    comments: Option<RawComments>,
}

#[derive(Deserialize)]
struct RawIssueComment {
    id: u64,
    #[serde(default)]
    body: String,
    created_at: Option<String>,
    user: Option<RawLogin>,
}

#[derive(Deserialize)]
struct RawReview {
    id: Option<u64>,
    user: Option<RawLogin>,
    state: Option<String>,
}

impl RawReview {
    fn login(&self) -> Option<&str> {
        self.user.as_ref().map(|user| user.login.as_str())
    }
}

/// Line threads from the GraphQL reply. A null line means the thread went
/// stale; it keeps its original line so it still draws.
fn line_threads_from(raw: Vec<RawReviewThread>) -> Vec<Thread> {
    raw.into_iter()
        .filter_map(|thread| {
            let comments = thread
                .comments
                .map(|comments| comments.nodes)
                .unwrap_or_default();
            let first_created = comments.first()?.created_at.clone();
            let path = thread.path?;
            let line = thread.line.or(thread.original_line)?;
            let start = thread
                .start_line
                .or(thread.original_start_line)
                .unwrap_or(line);
            Some(Thread {
                id: thread.id,
                path: Some(path),
                line: Some(line),
                start_line: Some(start.min(line)),
                old_side: thread.diff_side.as_deref() == Some("LEFT"),
                head_sha: None,
                resolved: thread.is_resolved,
                resolvable: true,
                created_at: first_created,
                notes: comments
                    .into_iter()
                    .map(|comment| Note {
                        id: comment.database_id,
                        author: comment
                            .author
                            .map(|author| author.login)
                            .unwrap_or_default(),
                        body: comment.body,
                        created_at: comment.created_at,
                    })
                    .collect(),
            })
        })
        .collect()
}

/// Comments on the pull request as change threads, which GitHub cannot
/// resolve.
fn note_of(comment: RawIssueComment) -> Note {
    Note {
        id: Some(comment.id),
        author: comment.user.map(|user| user.login).unwrap_or_default(),
        body: comment.body,
        created_at: comment.created_at,
    }
}

fn change_threads_from(raw: Vec<RawIssueComment>) -> Vec<Thread> {
    raw.into_iter()
        .map(|comment| Thread {
            id: format!("issue:{}", comment.id),
            created_at: comment.created_at.clone(),
            notes: vec![note_of(comment)],
            ..Thread::default()
        })
        .collect()
}

/// The latest verdict each reviewer left. Pending reviews do not count,
/// and a plain comment does not overturn an earlier verdict.
fn latest_review_states(reviews: &[RawReview]) -> HashMap<String, String> {
    let mut latest: HashMap<String, String> = HashMap::new();
    for review in reviews {
        let (Some(login), Some(state)) = (review.login(), review.state.as_deref()) else {
            continue;
        };
        if login.is_empty() || state == "PENDING" {
            continue;
        }
        if state == "COMMENTED" && latest.get(login).is_some_and(|known| known != "COMMENTED") {
            continue;
        }
        latest.insert(login.to_string(), state.to_string());
    }
    latest
}

fn standing_from(reviews: &[RawReview], me: &str) -> Standing {
    let latest = latest_review_states(reviews);
    // In the order each approver first reviewed, as the host lists them.
    let mut approved_by: Vec<String> = Vec::new();
    for review in reviews {
        if let Some(login) = review.login()
            && latest.get(login).map(String::as_str) == Some("APPROVED")
            && !approved_by.iter().any(|known| known == login)
        {
            approved_by.push(login.to_string());
        }
    }
    let reviewer_state = match latest.get(me).map(String::as_str) {
        Some("APPROVED") => ReviewerState::Approved,
        Some("CHANGES_REQUESTED") => ReviewerState::RequestedChanges,
        Some("COMMENTED") => ReviewerState::Reviewed,
        _ => ReviewerState::Unreviewed,
    };
    Standing {
        // Threads name their authors by login, so the user is too.
        user_name: me.to_string(),
        user_has_approved: reviewer_state == ReviewerState::Approved,
        approved_by,
        reviewer_state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reviews(raw: Value) -> Vec<RawReview> {
        serde_json::from_value(raw).unwrap()
    }

    #[test]
    fn line_threads_read_path_line_and_side_off_the_thread() {
        let raw: Vec<RawReviewThread> = serde_json::from_value(json!([
            {"id": "T_kwR", "isResolved": false, "path": "src/a.ts", "line": 12, "startLine": 10,
             "diffSide": "RIGHT", "comments": {"nodes": [
                {"databaseId": 111, "body": "first", "createdAt": "2026-11-16T10:00:00Z", "author": {"login": "jack"}}]}},
            // A thread on a removed line sits on the old side; a stale line falls back to the original.
            {"id": "T_old", "isResolved": true, "path": "src/b.ts", "line": null, "originalLine": 5,
             "diffSide": "LEFT", "comments": {"nodes": [{"databaseId": 222, "body": "gone", "author": {"login": "amy"}}]}},
        ]))
        .unwrap();
        let threads = line_threads_from(raw);
        assert_eq!(threads.len(), 2);
        assert_eq!(
            (
                threads[0].path.as_deref(),
                threads[0].line,
                threads[0].start_line,
                threads[0].old_side,
                threads[0].resolved
            ),
            (Some("src/a.ts"), Some(12), Some(10), false, false)
        );
        assert_eq!(
            (threads[1].line, threads[1].old_side, threads[1].resolved),
            (Some(5), true, true)
        );
        assert_eq!(threads[0].notes[0].id, Some(111));
    }

    #[test]
    fn pull_request_comments_are_unresolvable_change_threads() {
        let raw: Vec<RawIssueComment> = serde_json::from_value(json!([
            {"id": 900, "body": "looks good overall", "created_at": "2026-11-16T09:00:00Z", "user": {"login": "jack"}}
        ]))
        .unwrap();
        let threads = change_threads_from(raw);
        assert_eq!(threads[0].id, "issue:900");
        assert!(!threads[0].resolvable);
        assert_eq!(threads[0].notes[0].author, "jack");
        assert_eq!(issue_comment(&threads[0].id), Some("900"));
        assert_eq!(issue_comment("T_kwR"), None);
    }

    #[test]
    fn the_newest_verdict_wins_and_a_later_comment_does_not_overturn_it() {
        let states = latest_review_states(&reviews(json!([
            {"user": {"login": "jack"}, "state": "CHANGES_REQUESTED"},
            {"user": {"login": "jack"}, "state": "COMMENTED"},
            {"user": {"login": "amy"}, "state": "APPROVED"},
            {"user": {"login": "sam"}, "state": "PENDING"},
        ])));
        assert_eq!(states["jack"], "CHANGES_REQUESTED");
        assert_eq!(states["amy"], "APPROVED");
        assert!(!states.contains_key("sam"));
    }

    #[test]
    fn standing_reads_who_approved_and_the_users_state() {
        let raw = reviews(json!([
            {"user": {"login": "amy"}, "state": "APPROVED"},
            {"user": {"login": "jack"}, "state": "CHANGES_REQUESTED"},
        ]));
        let jack = standing_from(&raw, "jack");
        assert_eq!(jack.approved_by, ["amy"]);
        assert!(!jack.user_has_approved);
        assert_eq!(jack.reviewer_state, ReviewerState::RequestedChanges);
        let amy = standing_from(&raw, "amy");
        assert!(amy.user_has_approved);
        assert_eq!(amy.reviewer_state, ReviewerState::Approved);
        assert_eq!(
            standing_from(&raw, "nobody").reviewer_state,
            ReviewerState::Unreviewed
        );
    }
}
