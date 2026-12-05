//! The reading order and notes of a change: the prompts, the file
//! excerpts, the parsing, and the cache, keyed by clone, base, and commit.
//! This is the only place they are made; every editor reads them from the
//! hand-off or from `changewalk review` (see `docs/design/engine.md`).
//!
//! The picker warms the cache for the changes at the top of the list, so
//! opening one shows its reading order at once instead of waiting for the
//! model.

use crate::forge::{MergeRequest, Project, git};
use crate::launch;
use crate::model::{self, ModelAccess};
use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use sha1::{Digest as _, Sha1};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::{Path, PathBuf},
};

const ORDER_EXCERPT_BYTES_PER_FILE: usize = 800;
const ORDER_EXCERPT_BYTES_TOTAL: usize = 16_000;
const MAX_EXCERPT_BYTES_PER_FILE: usize = 6_000;
const MAX_EXCERPT_BYTES_TOTAL: usize = 60_000;
pub(crate) const MAX_CONTEXT_BYTES: usize = 6_000;
const MAX_NOTES_PER_FILE: usize = 3;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Note {
    line: u32,
    text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Entry {
    path: String,
    reason: String,
    notes: Vec<Note>,
}

#[derive(Serialize, Deserialize)]
struct CachedOrder {
    entries: Vec<Entry>,
}

/// Where the reading orders are cached, beside the CLI's other caches, so
/// `--reset-cache` clears them too.
fn cache_dir() -> Option<PathBuf> {
    Some(crate::forge::cache_dir_path()?.join("review"))
}

/// The cache file for a diff of `head_sha` against `base_ref` in the clone
/// at `work_dir`, as the fork names it.
fn cache_file(work_dir: &Path, base_ref: &str, head_sha: &str) -> Option<PathBuf> {
    let key = format!("{}\n{base_ref}\n{head_sha}", work_dir.display());
    let hash = format!("{:x}", Sha1::digest(key.as_bytes()));
    Some(cache_dir()?.join(format!("order-{hash}.json")))
}

/// Writes an order for each of the first `limit` merge requests that are
/// not the user's own and have none cached. Quiet per change, since warming
/// is a nicety, but the first failure is returned as one status line, so a
/// refused key or a signed-out `claude` is not a mystery. With no way to
/// reach a model it does nothing.
pub fn warm_order_cache(
    project: &Project,
    merge_requests: &[MergeRequest],
    limit: usize,
) -> Option<String> {
    let access = ModelAccess::find()?;
    let mut problem = None;
    for merge_request in merge_requests.iter().filter(|mr| !mr.mine).take(limit) {
        if let Err(error) = warm_one(project, merge_request, &access, &mut |_| {}) {
            problem.get_or_insert_with(|| no_order_because(&error));
        }
    }
    problem
}

/// `no reading order: <why>`, one line, for a status.
fn no_order_because(error: &anyhow::Error) -> String {
    let why = format!("{error:#}");
    format!("no reading order: {}", why.lines().next().unwrap_or(&why))
}

/// Warms one merge request by iid, for `changewalk --warm`.
pub fn warm_by_iid(project: &Project, merge_request: &MergeRequest) -> Result<bool> {
    let access = ModelAccess::find()
        .context("no model: set ANTHROPIC_API_KEY, or install and sign in to `claude`")?;
    warm_one(project, merge_request, &access, &mut |_| {})
}

/// Where a change's order lives: the clone it is read in, the base it is
/// diffed against, the tip it is for, and the cache file.
struct OrderTarget {
    repo: PathBuf,
    base_ref: String,
    head_sha: String,
    file: PathBuf,
}

/// The order target of `merge_request`, or None when its branch is not
/// fetched.
fn order_target(project: &Project, merge_request: &MergeRequest) -> Option<OrderTarget> {
    let mut merge_request = merge_request.clone();
    if let Some(worktree) =
        launch::worktree_holding(&merge_request.repo, &merge_request.source_branch)
    {
        merge_request.repo = worktree;
    }
    let repo = merge_request.repo.clone();
    let source = launch::source_ref(&merge_request);
    let head_sha = git(&repo, &["rev-parse", &source]).ok()?;
    merge_request.stacked = merge_request.target_branch != project.default_branch;
    let base_ref = launch::resolved_base(&merge_request, &head_sha).ok()?;
    let file = cache_file(&repo, &base_ref, &head_sha)?;
    Some(OrderTarget {
        repo,
        base_ref,
        head_sha,
        file,
    })
}

/// The reading order and notes, as the hand-off's `review` field: the
/// cached order, made now when `make` is set and a model can be reached.
/// The second half says why there is no order when the making was tried
/// and failed, for the launch message; it is None when there is simply
/// nothing to hand over (an editor that reviews itself, no cache).
pub fn review_for_hand_off(
    merge_request: &MergeRequest,
    make: bool,
) -> (Option<serde_json::Value>, Option<String>) {
    match review(merge_request, make) {
        Ok(review) => (review, None),
        Err(error) => (None, Some(no_order_because(&error))),
    }
}

/// The reading order and notes of `merge_request`, as `changewalk review`
/// gives them: the cached order, else, when `make` is set, one made now.
/// None when there is no order and `make` is not set, or the branch is not
/// fetched. Fails when the model does.
pub fn review(merge_request: &MergeRequest, make: bool) -> Result<Option<serde_json::Value>> {
    review_streaming(merge_request, make, &mut |_| {})
}

/// [`review`], handing each step to `on_event` as it is made: the order
/// as `{"order": […]}` once the model has given it, then each file's notes
/// as `{"notes": {"path": …, "notes": […]}}` as soon as they are written.
/// A cached order gives no steps; it is all there at once.
pub fn review_streaming(
    merge_request: &MergeRequest,
    make: bool,
    on_event: &mut dyn FnMut(serde_json::Value),
) -> Result<Option<serde_json::Value>> {
    let project = Project::discover(&merge_request.repo, merge_request.forge)?;
    if merge_request.local
        && !git(
            &merge_request.repo,
            &["--no-optional-locks", "status", "--porcelain"],
        )?
        .is_empty()
    {
        if !make {
            return Ok(None);
        }
        let Some(target) = order_target(&project, merge_request) else {
            return Ok(None);
        };
        let files = changed_files(&target.repo, &target.base_ref, None)?;
        if files.is_empty() {
            return Ok(None);
        }
        let access = ModelAccess::find().context("no model for the local review")?;
        let entries = make_order(merge_request, &access, &files, on_event)?;
        return Ok(Some(serde_json::json!({ "order": entries })));
    }
    let cached = || -> Option<serde_json::Value> {
        let target = order_target(&project, merge_request)?;
        let text = std::fs::read_to_string(&target.file).ok()?;
        let cached: CachedOrder = serde_json::from_str(&text).ok()?;
        Some(serde_json::json!({ "order": cached.entries }))
    };
    if let Some(review) = cached() {
        return Ok(Some(review));
    }
    if !make {
        return Ok(None);
    }
    let access = ModelAccess::find()
        .context("no model: set ANTHROPIC_API_KEY, or install and sign in to `claude`")?;
    warm_one(&project, merge_request, &access, on_event)?;
    Ok(cached())
}

/// True when an order was written; false when one was already there or
/// the branch is not fetched.
fn warm_one(
    project: &Project,
    merge_request: &MergeRequest,
    access: &ModelAccess,
    on_event: &mut dyn FnMut(serde_json::Value),
) -> Result<bool> {
    let Some(OrderTarget {
        repo,
        base_ref,
        head_sha,
        file,
    }) = order_target(project, merge_request)
    else {
        return Ok(false);
    };
    if file.exists() {
        return Ok(false);
    }

    let files = changed_files(&repo, &base_ref, Some(&head_sha))?;
    if files.is_empty() {
        return Ok(false);
    }
    let entries = make_order(merge_request, access, &files, on_event)?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, serde_json::to_string(&CachedOrder { entries })?)
        .with_context(|| format!("writing {}", file.display()))?;
    Ok(true)
}

fn make_order(
    merge_request: &MergeRequest,
    access: &ModelAccess,
    files: &[ChangedFile],
    on_event: &mut dyn FnMut(serde_json::Value),
) -> Result<Vec<Entry>> {
    let known: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let context = format!(
        "Title: {}\nDescription:\n{}\n",
        merge_request.title,
        merge_request.description.as_deref().unwrap_or("").trim()
    );
    let pinned = order_from_description(merge_request.description.as_deref().unwrap_or(""), &known);

    let order_model = model::model_from(Some("CHANGEWALK_ORDER_MODEL"));
    let notes_model = model::model_from(Some("CHANGEWALK_NOTES_MODEL"));
    let order_reply = model::ask(
        access,
        &order_model,
        &build_prompt(
            include_str!("review_order_prompt.txt"),
            &context,
            files,
            ORDER_EXCERPT_BYTES_PER_FILE,
            ORDER_EXCERPT_BYTES_TOTAL,
        ),
    )?;
    let order_entries = parse_entries(&order_reply, &known)?;
    if order_entries.is_empty() {
        bail!("the order reply names no file from this diff");
    }
    let mut entries = order_entries
        .into_iter()
        .map(|(path, raw)| Entry {
            path,
            reason: raw.reason.trim().to_string(),
            notes: notes_of(raw),
        })
        .collect::<Vec<_>>();
    entries = with_pinned_first(entries, &pinned);
    on_event(serde_json::json!({ "order": entries }));

    // Each file's notes go out as soon as the model has written them, so
    // the first files of the order are annotated while the rest come.
    let mut stream = NotesStream::default();
    let notes_reply = model::ask_streaming(
        access,
        &notes_model,
        &build_prompt(
            include_str!("review_notes_prompt.txt"),
            &context,
            files,
            MAX_EXCERPT_BYTES_PER_FILE,
            MAX_EXCERPT_BYTES_TOTAL,
        ),
        &mut |chunk| {
            for (path, notes) in stream.push(chunk, &known) {
                on_event(serde_json::json!({ "notes": { "path": path, "notes": notes } }));
            }
        },
    )?;
    // Notes are the smaller half: an order without them still saves the
    // wait, so a bad notes reply is reported but does not stop the write.
    let mut notes: HashMap<String, Vec<Note>> = match parse_entries(&notes_reply, &known) {
        Ok(entries) => entries
            .into_iter()
            .map(|(path, raw)| (path, notes_of(raw)))
            .collect(),
        Err(error) => {
            eprintln!("notes for {}: {error:#}", merge_request.number());
            HashMap::new()
        }
    };
    for entry in &mut entries {
        entry.notes = notes.remove(&entry.path).unwrap_or_default();
    }

    Ok(entries)
}

/// One changed file as the prompts describe it.
struct ChangedFile {
    path: String,
    status: &'static str,
    added_lines: usize,
    removed_lines: usize,
    /// `-` and `+` lines, the added ones numbered, capped per file.
    excerpt: String,
}

/// The files `base_ref..head_sha` changes, in path order, with their
/// changed lines as the fork's prompts show them.
fn changed_files(repo: &Path, base: &str, head: Option<&str>) -> Result<Vec<ChangedFile>> {
    let range = head.map_or_else(|| base.to_string(), |sha| format!("{base}..{sha}"));
    let statuses = git(
        repo,
        &["diff", "--name-status", "-z", "--no-renames", &range, "--"],
    )?;
    let mut fields = statuses.split_terminator('\0');
    let mut paths = Vec::new();
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        paths.push((status, path.to_owned()));
    }
    if head.is_none() {
        let untracked = std::process::Command::new("git")
            .args(["ls-files", "--others", "--exclude-standard", "-z"])
            .current_dir(repo)
            .output()?;
        anyhow::ensure!(untracked.status.success(), "listing untracked files failed");
        for path in String::from_utf8(untracked.stdout)?.split_terminator('\0') {
            paths.push(("?", path.to_owned()));
        }
    }
    let mut files = Vec::new();
    for (status, path) in paths {
        let patch = if status == "?" {
            if repo.join(&path).is_dir() {
                continue;
            }
            let output = std::process::Command::new("git")
                .current_dir(repo)
                .args([
                    "diff",
                    "--no-index",
                    "--no-ext-diff",
                    "-U0",
                    "--",
                    "/dev/null",
                    &path,
                ])
                .output()?;
            anyhow::ensure!(
                matches!(output.status.code(), Some(0 | 1)),
                "reading {path} failed"
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        } else {
            git(
                repo,
                &[
                    "--literal-pathspecs",
                    "diff",
                    "--no-ext-diff",
                    "-U0",
                    &range,
                    "--",
                    &path,
                ],
            )?
        };
        let status = match status {
            "A" | "?" => "added",
            "D" => "deleted",
            "U" => "conflicted",
            _ => "modified",
        };
        let (excerpt, added_lines, removed_lines) = excerpt_of(&patch);
        files.push(ChangedFile {
            path,
            status,
            added_lines,
            removed_lines,
            excerpt,
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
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

fn build_prompt(
    template: &str,
    context: &str,
    files: &[ChangedFile],
    per_file_budget: usize,
    total_budget: usize,
) -> String {
    let mut prompt = template.to_string();
    let context = context.trim();
    if !context.is_empty() {
        let context = truncate_to_lines(context, MAX_CONTEXT_BYTES);
        write!(prompt, "\nAbout the merge request:\n{context}\n").ok();
    }
    writeln!(prompt, "\nChanged files ({}):", files.len()).ok();
    let mut budget = total_budget;
    for file in files {
        writeln!(
            prompt,
            "\n### {} ({}, +{} -{})",
            file.path, file.status, file.added_lines, file.removed_lines
        )
        .ok();
        if budget == 0 || file.excerpt.is_empty() {
            continue;
        }
        let excerpt = truncate_to_lines(&file.excerpt, budget.min(per_file_budget));
        budget = budget.saturating_sub(excerpt.len());
        writeln!(prompt, "```diff\n{excerpt}\n```").ok();
    }
    prompt
}

pub(crate) fn truncate_to_lines(text: &str, max_bytes: usize) -> &str {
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

#[derive(Deserialize)]
struct RawEntry {
    path: String,
    #[serde(default)]
    reason: String,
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

fn parse_entries(text: &str, known: &[String]) -> Result<Vec<(String, RawEntry)>> {
    let preview: String = text.chars().take(160).collect();
    let start = text
        .find('[')
        .with_context(|| format!("the reply has no JSON array: {preview:?}"))?;
    let end = text
        .rfind(']')
        .with_context(|| format!("the reply has no JSON array: {preview:?}"))?;
    if end < start {
        bail!("the reply has no JSON array");
    }
    let raw: Vec<RawEntry> = serde_json::from_str(&strip_trailing_commas(&text[start..=end]))
        .context("the reply is not a JSON array")?;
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
        bail!("the reply names no file from this diff: {preview:?}");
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
struct NotesStream {
    buffer: String,
    /// Where the next unread object can start.
    offset: usize,
    in_array: bool,
    seen: HashSet<String>,
}

impl NotesStream {
    /// Adds `chunk` and returns the files whose notes are now complete.
    fn push(&mut self, chunk: &str, known: &[String]) -> Vec<(String, Vec<Note>)> {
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

fn notes_of(entry: RawEntry) -> Vec<Note> {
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

/// `pinned` first, in their order, then the rest; a pinned reason wins
/// unless empty.
fn with_pinned_first(entries: Vec<Entry>, pinned: &[Entry]) -> Vec<Entry> {
    let mut ordered: Vec<Entry> = pinned
        .iter()
        .map(|pin| {
            let from_model = entries.iter().find(|entry| entry.path == pin.path);
            Entry {
                path: pin.path.clone(),
                reason: if pin.reason.is_empty() {
                    from_model
                        .map(|entry| entry.reason.clone())
                        .unwrap_or_default()
                } else {
                    pin.reason.clone()
                },
                notes: from_model
                    .map(|entry| entry.notes.clone())
                    .unwrap_or_default(),
            }
        })
        .collect();
    ordered.extend(
        entries
            .into_iter()
            .filter(|entry| !pinned.iter().any(|pin| pin.path == entry.path)),
    );
    ordered
}

/// Everything from here down is the fork's reading of a "review order"
/// in a merge request description, ported as is.
fn order_from_description(description: &str, known: &[String]) -> Vec<Entry> {
    let Some(section) = order_section(description) else {
        return Vec::new();
    };
    // Each backtick token that names a file starts an entry; the text up to
    // the next such token is the author's reason for it.
    let mut entries: Vec<Entry> = Vec::new();
    let mut reason = String::new();
    let mut rest = section;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let token = &after[..end];
        let between = &rest[..start];
        match resolve_path(token, known) {
            Some(path) if !entries.iter().any(|entry| entry.path == path) => {
                if let Some(last) = entries.last_mut() {
                    reason.push_str(between);
                    last.reason = clean_reason(&reason);
                }
                reason.clear();
                entries.push(Entry {
                    path,
                    reason: String::new(),
                    notes: Vec::new(),
                });
            }
            _ => {
                reason.push_str(between);
                reason.push_str(token);
            }
        }
        rest = &after[end + 1..];
    }
    if let Some(last) = entries.last_mut() {
        reason.push_str(rest);
        last.reason = clean_reason(&reason);
    }
    entries
}

fn order_section(description: &str) -> Option<&str> {
    let lower = description.to_ascii_lowercase();
    let start = [
        "review order",
        "reading order",
        "read in this order",
        "suggested order",
    ]
    .iter()
    .filter_map(|phrase| lower.find(phrase))
    .min()?;
    let section = &description[start..];
    // A paragraph ends at a blank line. A heading such as "## Review order"
    // names no file itself, so the blank line after it does not end the
    // section; the list below it does.
    let mut end = section.len();
    let mut seen_text_line = false;
    let mut offset = 0;
    for line in section.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if seen_text_line {
                end = offset;
                break;
            }
        } else if offset > 0 && trimmed.starts_with('#') {
            end = offset;
            break;
        } else if offset > 0 || trimmed.contains('`') {
            seen_text_line = true;
        }
        offset += line.len();
    }
    Some(&section[..end])
}

fn resolve_path(token: &str, known: &[String]) -> Option<String> {
    let token = token.trim().trim_start_matches("./");
    if token.is_empty() || !token.contains('.') {
        return None;
    }
    let matches: Vec<&String> = if let Some((prefix, suffix)) = token.split_once("...") {
        known
            .iter()
            .filter(|path| {
                let path = path.as_str();
                path.starts_with(prefix.trim_end_matches('/'))
                    && path.ends_with(suffix.trim_start_matches('/'))
            })
            .collect()
    } else {
        let exact: Vec<&String> = known.iter().filter(|path| path.as_str() == token).collect();
        if !exact.is_empty() {
            exact
        } else {
            known
                .iter()
                .filter(|path| {
                    let path = path.as_str();
                    path.ends_with(token) && path[..path.len() - token.len()].ends_with('/')
                })
                .collect()
        }
    };
    match matches.as_slice() {
        [path] => Some((*path).clone()),
        _ => None,
    }
}

fn clean_reason(text: &str) -> String {
    let joined = text.replace('→', " ").replace("->", " ");
    let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = joined
        .trim_matches(|c: char| c.is_whitespace() || "(),.:;-–".contains(c))
        .to_string();
    const MAX_CHARS: usize = 100;
    if cleaned.chars().count() > MAX_CHARS {
        let cut: String = cleaned.chars().take(MAX_CHARS).collect();
        format!("{}…", cut.trim_end())
    } else {
        cleaned
    }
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
    fn truncation_never_splits_a_character() {
        let text = "first line\nsecond — dash\nthird";
        // Byte 19 is inside the em dash.
        let cut = truncate_to_lines(text, 19);
        assert_eq!(cut, "first line");
        assert_eq!(truncate_to_lines("short", 100), "short");
    }

    #[test]
    fn trailing_commas_are_forgiven_outside_strings() {
        let fixed = strip_trailing_commas("[{\"a\": \"x, ]\", \"b\": 1,}, ]");
        assert_eq!(fixed, "[{\"a\": \"x, ]\", \"b\": 1} ]");
        assert!(serde_json::from_str::<serde_json::Value>(&fixed).is_ok());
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
    fn the_description_order_pins_files_first() {
        let known = vec![
            "docs/a.md".to_string(),
            "src/b.rs".to_string(),
            "src/c.rs".to_string(),
        ];
        let pinned = order_from_description(
            "**Review order:** `src/b.rs` (the change) → `a.md`.",
            &known,
        );
        assert_eq!(
            pinned.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["src/b.rs", "docs/a.md"]
        );
        assert_eq!(pinned[0].reason, "the change");
        let model = vec![
            Entry {
                path: "src/c.rs".into(),
                reason: "c".into(),
                notes: Vec::new(),
            },
            Entry {
                path: "src/b.rs".into(),
                reason: "b".into(),
                notes: Vec::new(),
            },
            Entry {
                path: "docs/a.md".into(),
                reason: "a".into(),
                notes: Vec::new(),
            },
        ];
        let ordered = with_pinned_first(model, &pinned);
        assert_eq!(
            ordered.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["src/b.rs", "docs/a.md", "src/c.rs"]
        );
        assert_eq!(ordered[1].reason, "a");
    }
}
