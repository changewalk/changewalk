//! Checking the merge request's branch out and opening it in Zed.

use crate::config::Ide;
use crate::forge::{self, MergeRequest, Project, git};
use crate::local;
use anyhow::{Context as _, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// What a launch did: a line for the picker's status, and the file the
/// editor writes once it has picked the review up, to wait on.
pub struct Launched {
    pub message: String,
    pub ack: Option<Ack>,
}

/// Checks the branch out, hands the merge request to the editor as a file,
/// and opens the diff. Returns a line saying what happened, for the picker's
/// status, since it runs while the picker owns the terminal.
///
/// The git work and the hand-off file are the same for every editor; only
/// the launch URL and whether the model key is passed differ, which [`Ide`]
/// answers.
pub fn open(ide: Ide, merge_request: &MergeRequest, app: &Path) -> Result<Launched> {
    let (merge_request, warning) = if merge_request.local {
        prepare_local(merge_request)?
    } else {
        prepare_hosted(merge_request)?
    };
    let merge_request = &merge_request;

    let (mut query, no_review) = review_query(ide, merge_request)?;
    let ack = Ack::new(ide)?;
    query.push(("ack", ack.file.to_string_lossy().into_owned()));
    let url = ide.review_url(&query);

    let mut open = Command::new("open");
    // Zed runs `changewalk` as a child for the review and its drafts, and a
    // Zed started from the Dock has no shell environment, so the model key
    // reaches that child only by being passed here. A running app keeps the
    // environment it started with, and `open` warns if asked to change it,
    // so skip it then. VS Code and Cursor get the review made at launch.
    if ide.runs_review_in_editor()
        && !editor_is_running(app, ide)
        && let Ok(value) = std::env::var("ANTHROPIC_API_KEY")
    {
        open.arg("--env").arg(format!("ANTHROPIC_API_KEY={value}"));
    }
    let status = open
        .arg("-a")
        .arg(app)
        .arg(&url)
        .status()
        .context("running open")?;
    if !status.success() {
        bail!("could not open {}", app.display());
    }
    let mut message = if merge_request.local {
        format!("opened {} in {}", merge_request.source_branch, ide.name())
    } else {
        format!(
            "opened {} ({}) in {}",
            merge_request.number(),
            merge_request.source_branch,
            ide.name(),
        )
    };
    // TODO(job 1): drop this once the Zed patches talk to GitHub.
    let zed_on_github =
        ide == Ide::Zed && !merge_request.local && merge_request.forge == forge::Forge::Github;
    let zed_on_github = zed_on_github
        .then(|| "threads and verdicts are not yet available in Zed for GitHub".to_string());
    for note in [warning, no_review, zed_on_github].into_iter().flatten() {
        message.push_str(" · ");
        message.push_str(&note);
    }
    Ok(Launched {
        message,
        ack: acknowledges(ide).then_some(ack),
    })
}

/// The file this process runs from, as it was on disk at the start.
///
/// The list stays open for hours, and an update replaces the file under it.
/// The process then still runs the old code, while the editor calls the new
/// CLI, so the two may no longer agree on the hand-off.
pub struct OwnBinary {
    path: PathBuf,
    stamp: Stamp,
}

/// What tells one install of a file from the next: its inode, its size,
/// and when it was written.
type Stamp = (u64, u64, SystemTime);

impl OwnBinary {
    /// None when the process cannot say where it runs from.
    pub fn at_start() -> Option<Self> {
        Self::at(std::env::current_exe().ok()?)
    }

    pub(crate) fn at(path: PathBuf) -> Option<Self> {
        let stamp = stamp(&path)?;
        Some(Self { path, stamp })
    }

    /// Whether another file is now where this process started from.
    pub fn replaced(&self) -> bool {
        stamp(&self.path).is_some_and(|now| now != self.stamp)
    }
}

fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.ino(), metadata.len(), metadata.modified().ok()?))
}

/// How long an editor has to pick a review up: enough for a cold start.
const ACK_TIMEOUT: Duration = Duration::from_secs(8);

/// Whether `ide`'s integration writes the `ack` file, so its silence means
/// the review was not picked up.
///
/// TODO(job 1): Zed's patches do not write it yet. The one-line change is in
/// the `zed://git/review` handler: once it has parsed the URL, write an empty
/// file at the `ack` query parameter (only when its name starts `ack-` and it
/// sits in a `changewalk` directory, as the VS Code extension checks). Then
/// return true for Zed here too.
fn acknowledges(ide: Ide) -> bool {
    match ide {
        Ide::VsCode | Ide::Cursor => true,
        Ide::Zed => false,
    }
}

/// A file the editor writes when it picks a review up. `open` succeeds as
/// soon as macOS has passed the URL on, whether or not anything handled it;
/// this is how the CLI finds out.
pub struct Ack {
    file: PathBuf,
    ide: Ide,
}

impl Ack {
    /// A fresh path, in the directory the hand-off goes in, with nothing
    /// there yet.
    fn new(ide: Ide) -> Result<Self> {
        let dir = std::env::temp_dir().join("changewalk");
        std::fs::create_dir_all(&dir).context("creating the temporary directory")?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let file = dir.join(format!("ack-{}-{nanos}", std::process::id()));
        std::fs::remove_file(&file).ok();
        Ok(Self { file, ide })
    }

    /// Waits for the editor to write the file. None when it did; else what
    /// to tell the user. Blocks, so run it off the UI thread.
    pub fn wait(self) -> Option<String> {
        self.wait_for(ACK_TIMEOUT)
    }

    fn wait_for(self, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.file.exists() {
                std::fs::remove_file(&self.file).ok();
                return None;
            }
            if Instant::now() >= deadline {
                return Some(self.unanswered());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn unanswered(&self) -> String {
        let what = match self.ide {
            Ide::Zed => "is this the changewalk build of Zed?",
            Ide::VsCode | Ide::Cursor => "is the changewalk extension installed?",
        };
        format!(
            "could not confirm {} opened the review; {what} Run `changewalk doctor`",
            self.ide.name()
        )
    }
}

/// The review URL's query, and why the editor gets no reading order when
/// it was due one.
type ReviewQuery = (Vec<(&'static str, String)>, Option<String>);

/// What the review URL tells the editor: the clone to open, the base to
/// diff against when it is not the default branch's merge base, and the
/// file that holds the change.
fn review_query(ide: Ide, merge_request: &MergeRequest) -> Result<ReviewQuery> {
    let mut query = vec![("repo", merge_request.repo.to_string_lossy().into_owned())];
    let mut change = merge_request.clone();
    // No merge base (unrelated histories) leaves the editor to pick its own.
    if let Ok(base) = resolved_base(&change, "HEAD") {
        change.review_base_sha = Some(base.clone());
        query.push(("base", base));
    }
    let (review, no_review) =
        crate::warm::review_for_hand_off(&change, !ide.runs_review_in_editor());
    let file = write_merge_request_file(&change, review)?;
    query.push(("mr", file.to_string_lossy().into_owned()));
    Ok((query, no_review))
}

/// The change as the host has it now, with its branch checked out, and a
/// warning when something about that is worth saying.
fn prepare_hosted(merge_request: &MergeRequest) -> Result<(MergeRequest, Option<String>)> {
    // The list may be hours old. A parent change merging retargets this one
    // and deletes the branch it was diffed against, so ask the host for the
    // change as it is now before checking anything out.
    let fresh = Project::discover(&merge_request.repo, merge_request.forge)
        .and_then(|project| forge::fetch_merge_request(&project, merge_request.iid));
    let (mut merge_request, mut warning) = match fresh {
        Ok(fresh) => {
            let mut fresh = fresh;
            fresh.depth = merge_request.depth;
            (fresh, None)
        }
        Err(error) => (
            merge_request.clone(),
            Some(format!(
                "using the cached {}: {error:#}",
                merge_request.forge.noun()
            )),
        ),
    };
    if let Some(checkout_warning) = check_out(&mut merge_request)? {
        warning.get_or_insert(checkout_warning);
    }
    Ok((merge_request, warning))
}

/// A local branch, pointed at the worktree that holds it. The host knows
/// nothing of it and the branch is the user's work in progress, so nothing
/// is fetched, checked out, or moved: the editor opens the worktree as it
/// is.
fn prepare_local(merge_request: &MergeRequest) -> Result<(MergeRequest, Option<String>)> {
    let branch = &merge_request.source_branch;
    let worktree = local::worktree_of(&merge_request.repo, branch)
        .with_context(|| format!("{branch} is not checked out in a worktree any more"))?;
    let mut merge_request = merge_request.clone();
    merge_request.repo = worktree;
    let uncommitted = git(
        &merge_request.repo,
        &["--no-optional-locks", "status", "--porcelain"],
    )?
    .lines()
    .count();
    let warning = (uncommitted > 0).then(|| {
        format!(
            "the diff includes {}",
            local::counted(uncommitted, "uncommitted file")
        )
    });
    Ok((merge_request, warning))
}

/// What Zed should diff the branch against, when not simply the default
/// branch's merge base.
///
/// A branch stacked on another keeps that one's commits. Once the parent is
/// squash-merged, those commits are in the target under new hashes, so a
/// merge-base diff shows them again. GitLab shows only the commits the
/// target does not have; `git cherry` finds the same set by patch, and the
/// base is the parent of the oldest such commit. A stacked merge request
/// whose target could not be fetched falls back to GitLab's base commit.
pub fn review_base(merge_request: &MergeRequest) -> Option<String> {
    let repo = &merge_request.repo;
    let target = format!("origin/{}", merge_request.target_branch);
    let source = source_ref(merge_request);
    if let Ok(cherry) = git(repo, &["cherry", &target, &source]) {
        // Oldest first; `-` marks a commit the target already has.
        let marks: Vec<(bool, &str)> = cherry
            .lines()
            .filter_map(|line| {
                let (mark, sha) = line.split_once(' ')?;
                Some((mark == "+", sha.trim()))
            })
            .collect();
        let first_new = marks.iter().position(|(new, _)| *new);
        let already_merged_below = first_new.is_some_and(|index| index > 0);
        let contiguous = first_new.is_some_and(|index| marks[index..].iter().all(|(new, _)| *new));
        if already_merged_below && contiguous {
            let parent = format!("{}^", marks[first_new?].1);
            if let Ok(sha) = git(repo, &["rev-parse", &parent]) {
                return Some(sha);
            }
        }
        if !merge_request.stacked {
            return None;
        }
        return Some(target);
    }
    if !merge_request.stacked {
        return None;
    }
    Some(
        merge_request
            .diff_refs
            .as_ref()
            .map(|refs| refs.base_sha.clone())
            .unwrap_or(target),
    )
}

pub fn resolved_base(change: &MergeRequest, head: &str) -> Result<String> {
    if let Some(base) = &change.review_base_sha {
        return Ok(base.clone());
    }
    let target = review_base(change).unwrap_or_else(|| format!("origin/{}", change.target_branch));
    git(&change.repo, &["merge-base", &target, head])
}

/// The branch as the review reads it: the host's copy of a change's
/// branch, but the user's own copy of a local branch, which may not be
/// pushed.
pub fn source_ref(merge_request: &MergeRequest) -> String {
    if merge_request.local {
        format!("refs/heads/{}", merge_request.source_branch)
    } else if let Some(refs) = &merge_request.diff_refs {
        refs.head_sha.clone()
    } else {
        format!("origin/{}", merge_request.source_branch)
    }
}

/// Lines added and removed in the diff Zed will show, counted from the
/// clone with the same base as the launch uses, so the list agrees with
/// the review. None when the branches are not fetched yet.
pub fn local_diff_size(merge_request: &MergeRequest) -> Option<(u64, u64)> {
    let repo = &merge_request.repo;
    let source = source_ref(merge_request);
    let range = match review_base(merge_request) {
        Some(base) => format!("{base}..{source}"),
        None => format!("origin/{}...{source}", merge_request.target_branch),
    };
    count_lines(&git(repo, &["diff", "--numstat", &range]).ok()?)
}

/// The lines added and removed that `git diff --numstat` printed, summed.
pub fn count_lines(numstat: &str) -> Option<(u64, u64)> {
    let mut added = 0;
    let mut removed = 0;
    for line in numstat.lines() {
        let mut fields = line.split('\t');
        // Binary files show as `-`, which counts as nothing.
        added += fields.next()?.parse::<u64>().unwrap_or(0);
        removed += fields.next()?.parse::<u64>().unwrap_or(0);
    }
    Some((added, removed))
}

/// The other worktree of `repo` that has `branch` checked out, if any.
pub fn worktree_holding(repo: &Path, branch: &str) -> Option<PathBuf> {
    let found = local::worktree_of(repo, branch)?;
    let same = std::fs::canonicalize(&found).ok() == std::fs::canonicalize(repo).ok();
    (!same).then_some(found)
}

/// Fetches the branch, and its base for a stacked merge request, in one round
/// trip, then checks it out or fast-forwards it if it is already local. A
/// local branch that cannot fast-forward is kept as it is, with a warning.
fn check_out(merge_request: &mut MergeRequest) -> Result<Option<String>> {
    let change_ref = match merge_request.forge {
        forge::Forge::Github => format!("refs/pull/{}/head", merge_request.iid),
        forge::Forge::Gitlab => format!("refs/merge-requests/{}/head", merge_request.iid),
    };
    let fetched = format!("refs/changewalk/{}/head", merge_request.iid);
    let repo = &merge_request.repo;
    git(
        repo,
        &[
            "fetch",
            "--prune",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
            &format!("+{change_ref}:{fetched}"),
        ],
    )?;
    let head = git(repo, &["rev-parse", &fetched])?;
    if let Some(refs) = &merge_request.diff_refs
        && refs.head_sha != head
    {
        bail!("the change moved during checkout; reopen the review");
    }
    if let Ok(project) = Project::discover(repo, merge_request.forge) {
        forge::mark_git_fetched(&project);
    }
    let source = merge_request.source_branch.as_str();
    let remote = format!("refs/remotes/origin/{source}");
    if git(repo, &["rev-parse", "--verify", &remote]).ok().as_ref() != Some(&head) {
        if !git(repo, &["status", "--porcelain"])?.is_empty() {
            bail!(
                "the working tree has uncommitted changes; commit or stash them before opening the fork"
            );
        }
        git(repo, &["checkout", "--detach", &head])?;
        return Ok(None);
    }
    if let Some(worktree) = worktree_holding(repo, source) {
        merge_request.repo = worktree;
    }
    let repo = &merge_request.repo;
    let current = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    // A dirty tree is fine when the branch is already the one checked out,
    // as in the user's own worktree: the diff then shows their work in
    // progress, which is said so it is not mistaken for the merge request's
    // diff. Switching branches over a dirty tree is not fine.
    let dirty_files = git(repo, &["status", "--porcelain"])?.lines().count();
    let mut warning = None;
    if dirty_files > 0 {
        if current != source {
            bail!(
                "the working tree at {} has uncommitted changes; commit or stash them first",
                repo.display()
            );
        }
        warning = Some(format!(
            "{dirty_files} uncommitted file{} in {}; the diff includes them, so it differs from {}",
            if dirty_files == 1 { "" } else { "s" },
            repo.display(),
            merge_request.forge.name()
        ));
    }
    let local_exists = git(
        repo,
        &["show-ref", "--verify", &format!("refs/heads/{source}")],
    )
    .is_ok();
    if !local_exists {
        git(repo, &["checkout", "--track", "-b", source, &remote])?;
    } else {
        if current != source {
            git(repo, &["checkout", source])?;
        }
        if git(repo, &["merge", "--ff-only", &remote]).is_err() {
            // The branches have diverged, as they do once the author
            // rebases. A local branch that sits where the remote once was
            // is an old copy of it and holds no work of the user's, so it
            // is moved to the remote; a dirty tree is not reset over.
            if dirty_files == 0 && remote_was_at(repo, &remote, &git(repo, &["rev-parse", "HEAD"])?)
            {
                git(repo, &["reset", "-q", "--hard", &head])?;
                return Ok(Some(format!("{source} was reset to {remote}")));
            }
            return Ok(Some(format!(
                "{source} has diverged from {remote} and was left alone; verdicts are refused until it matches"
            )));
        }
    }
    // A local branch ahead of the change opens as it is; the engine refuses a
    // verdict while HEAD is not the reviewed commit.
    if git(repo, &["rev-parse", "HEAD"])? != head {
        warning.get_or_insert(format!(
            "{source} differs from {remote}; verdicts are refused until it matches"
        ));
    }
    Ok(warning)
}

/// Whether the remote-tracking branch has pointed at `sha` at some fetch,
/// by its reflog. False when the reflog has expired, which errs on the
/// side of leaving the local branch alone.
fn remote_was_at(repo: &Path, remote: &str, sha: &str) -> bool {
    git(repo, &["reflog", "show", "--format=%H", remote])
        .is_ok_and(|log| log.lines().any(|line| line == sha))
}

/// Writes the hand-off: the change as JSON for the editor to show above
/// the diff, which saves the editor two round trips to the host. See
/// `docs/design/engine.md`. The change's shape is GitLab's, which is what
/// the Zed fork reads; a pull request is written in the same shape. Beside
/// it go the hand-off's `schema`, the `cli` the editor calls back, and the
/// `review`, null when there is none.
fn write_merge_request_file(
    merge_request: &MergeRequest,
    review: Option<serde_json::Value>,
) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("changewalk");
    std::fs::create_dir_all(&dir).context("creating the temporary directory")?;
    use std::os::unix::fs::OpenOptionsExt as _;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let file = dir.join(format!("review-{}-{stamp}.json", std::process::id()));
    let output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)?;
    serde_json::to_writer(
        output,
        &crate::engine::handoff::to_value(merge_request, review)?,
    )?;
    Ok(file)
}

/// Whether the editor's app is already running, so a launch does not try to
/// change the environment of a live process. Only Zed asks, and only Zed
/// takes the model key, so the executable is Zed's; a new editor that runs
/// the review itself would add its own executable name here.
fn editor_is_running(app: &Path, ide: Ide) -> bool {
    let executable = match ide {
        Ide::Zed => app.join("Contents/MacOS/zed"),
        Ide::VsCode | Ide::Cursor => return false,
    };
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    Command::new("pgrep")
        .arg("-f")
        .arg(executable)
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sh(repo: &Path, args: &[&str]) -> String {
        git(repo, args).unwrap_or_else(|error| panic!("git {args:?}: {error:#}"))
    }

    fn commit(repo: &Path, file: &str, text: &str, message: &str) -> String {
        fs::write(repo.join(file), text).unwrap();
        sh(repo, &["add", "."]);
        sh(repo, &["commit", "-q", "-m", message]);
        sh(repo, &["rev-parse", "HEAD"])
    }

    fn merge_request(repo: &Path, source: &str, target: &str) -> MergeRequest {
        MergeRequest {
            iid: 1,
            title: String::new(),
            description: None,
            author: None,
            source_branch: source.into(),
            target_branch: target.into(),
            updated_at: String::new(),
            web_url: String::new(),
            repo: repo.to_path_buf(),
            forge: crate::forge::Forge::Gitlab,
            depth: 0,
            stacked: target != "main",
            approved_by: Vec::new(),
            user_has_approved: false,
            additions: 0,
            deletions: 0,
            comment_count: 0,
            my_comment_count: 0,
            diff_refs: None,
            draft: false,
            mine: false,
            local: false,
            review_base_sha: None,
            counted_sha: None,
            details_current: false,
        }
    }

    /// A stack of two branches whose lower one is squash-merged into main:
    /// the upper branch should be diffed from its own first commit, not
    /// from the merge base, which would show the merged work again.
    #[test]
    fn a_squash_merged_parent_moves_the_base_up_to_the_branches_own_commits() {
        let dir = std::env::temp_dir().join(format!("changewalk-base-{}", std::process::id()));
        let remote = dir.join("remote.git");
        let repo = dir.join("clone");
        fs::create_dir_all(&remote).unwrap();
        sh(&remote, &["init", "-q", "--bare", "-b", "main"]);
        sh(&dir, &["clone", "-q", remote.to_str().unwrap(), "clone"]);
        sh(&repo, &["config", "user.email", "t@example.com"]);
        sh(&repo, &["config", "user.name", "Test"]);
        sh(&repo, &["checkout", "-q", "-b", "main"]);
        commit(&repo, "a.txt", "base\n", "base");
        sh(&repo, &["checkout", "-q", "-b", "parent"]);
        commit(&repo, "b.txt", "parent work\n", "parent work");
        sh(&repo, &["checkout", "-q", "-b", "child"]);
        let child_commit = commit(&repo, "c.txt", "child work\n", "child work");
        // Squash-merge the parent into main, as GitLab does.
        sh(&repo, &["checkout", "-q", "main"]);
        sh(&repo, &["merge", "-q", "--squash", "parent"]);
        sh(&repo, &["commit", "-q", "-m", "parent squashed"]);
        sh(&repo, &["push", "-q", "origin", "main", "child", "parent"]);

        let base = review_base(&merge_request(&repo, "child", "main")).unwrap();
        assert_eq!(base, sh(&repo, &["rev-parse", &format!("{child_commit}^")]));

        // With nothing merged below it, a branch on main needs no base.
        sh(&repo, &["checkout", "-q", "-b", "plain", "main"]);
        commit(&repo, "d.txt", "plain\n", "plain");
        sh(&repo, &["push", "-q", "origin", "plain"]);
        assert_eq!(review_base(&merge_request(&repo, "plain", "main")), None);

        fs::remove_dir_all(&dir).ok();
    }

    /// A local branch opens in the worktree that holds it, as it is: not
    /// pushed, not checked out again, with its uncommitted work reported.
    #[test]
    fn a_local_branch_opens_in_its_worktree_untouched() {
        let dir = std::env::temp_dir().join(format!("changewalk-local-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let remote = dir.join("remote.git");
        fs::create_dir_all(&remote).unwrap();
        let dir = dir.canonicalize().unwrap();
        let repo = dir.join("clone");
        let worktree = dir.join("work");
        sh(&remote, &["init", "-q", "--bare", "-b", "main"]);
        sh(&dir, &["clone", "-q", remote.to_str().unwrap(), "clone"]);
        sh(&repo, &["config", "user.email", "t@example.com"]);
        sh(&repo, &["config", "user.name", "Test"]);
        sh(&repo, &["checkout", "-q", "-b", "main"]);
        commit(&repo, "a.txt", "base\n", "base");
        sh(&repo, &["push", "-q", "origin", "main"]);
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature/work",
                worktree.to_str().unwrap(),
            ],
        );
        let tip = commit(&worktree, "b.txt", "work\n", "work");
        fs::write(worktree.join("b.txt"), "work\nmore\n").unwrap();

        let mut local = merge_request(&repo, "feature/work", "main");
        local.iid = 0;
        local.local = true;
        let (prepared, warning) = prepare_local(&local).unwrap();
        assert_eq!(prepared.repo, worktree);
        assert_eq!(
            warning.as_deref(),
            Some("the diff includes 1 uncommitted file")
        );
        // Nothing moved: the main clone is still on main, the branch is
        // where it was, and the edit is still there.
        assert_eq!(sh(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
        assert_eq!(sh(&worktree, &["rev-parse", "HEAD"]), tip);
        assert_eq!(
            fs::read_to_string(worktree.join("b.txt")).unwrap(),
            "work\nmore\n"
        );
        // The branch was never pushed, and still has a base and a size.
        assert_eq!(review_base(&prepared), None);
        assert_eq!(local_diff_size(&prepared), Some((1, 0)));

        let keys = |ide| -> Vec<&str> {
            review_query(ide, &prepared)
                .unwrap()
                .0
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        };
        assert_eq!(keys(Ide::Zed), ["repo", "base", "mr"]);
        assert_eq!(keys(Ide::VsCode), ["repo", "base", "mr"]);
        let (query, _) = review_query(Ide::Cursor, &prepared).unwrap();
        assert_ne!(
            query[2].1,
            review_query(Ide::Zed, &prepared).unwrap().0[2].1
        );
        let written: MergeRequest =
            serde_json::from_str(&fs::read_to_string(&query[2].1).unwrap()).unwrap();
        assert!(written.local);

        // Once the worktree is gone there is nothing to open.
        sh(
            &repo,
            &["worktree", "remove", "--force", worktree.to_str().unwrap()],
        );
        let error = prepare_local(&local).unwrap_err();
        assert!(
            format!("{error:#}").contains("not checked out"),
            "{error:#}"
        );

        fs::remove_dir_all(&dir).ok();
    }

    /// A list left open across an update sees that its file was replaced,
    /// whether the new one was moved into place or written over the old.
    #[test]
    fn a_replaced_binary_is_noticed() {
        let dir = std::env::temp_dir().join(format!("changewalk-binary-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("changewalk");
        fs::write(&file, "old").unwrap();
        let binary = OwnBinary::at(file.clone()).unwrap();
        assert!(!binary.replaced());

        let next = dir.join("changewalk.new");
        fs::write(&next, "new").unwrap();
        fs::rename(&next, &file).unwrap();
        assert!(binary.replaced());

        let binary = OwnBinary::at(file.clone()).unwrap();
        assert!(!binary.replaced());
        fs::write(&file, "newer").unwrap();
        assert!(binary.replaced());

        // Between the old file going and the new one landing, nothing is known.
        fs::remove_file(&file).unwrap();
        assert!(!binary.replaced());
        assert!(OwnBinary::at(file).is_none());

        fs::remove_dir_all(&dir).ok();
    }

    /// The editor's acknowledgement is seen when it comes, and its absence
    /// is reported with what to check.
    #[test]
    fn an_unacknowledged_launch_says_what_to_check() {
        let ack = Ack::new(Ide::VsCode).unwrap();
        fs::write(&ack.file, "").unwrap();
        let file = ack.file.clone();
        assert_eq!(ack.wait_for(Duration::from_millis(10)), None);
        assert!(!file.exists());

        let problem = Ack::new(Ide::Cursor)
            .unwrap()
            .wait_for(Duration::from_millis(10))
            .unwrap();
        assert!(problem.contains("Cursor"), "{problem}");
        assert!(problem.contains("changewalk doctor"), "{problem}");
    }

    /// A local branch left over from an earlier review follows the remote
    /// after the author rebases, since it is only an old copy of it. One
    /// the user has committed on is left where it is.
    #[test]
    fn a_stale_review_branch_follows_a_rebased_remote() {
        let dir = std::env::temp_dir().join(format!("changewalk-stale-{}", std::process::id()));
        let remote = dir.join("remote.git");
        let author = dir.join("author");
        let repo = dir.join("clone");
        fs::create_dir_all(&remote).unwrap();
        sh(&remote, &["init", "-q", "--bare", "-b", "main"]);
        for clone in ["author", "clone"] {
            sh(&dir, &["clone", "-q", remote.to_str().unwrap(), clone]);
            sh(&dir.join(clone), &["config", "user.email", "t@example.com"]);
            sh(&dir.join(clone), &["config", "user.name", "Test"]);
        }
        sh(&author, &["checkout", "-q", "-b", "main"]);
        commit(&author, "a.txt", "base\n", "base");
        sh(&author, &["checkout", "-q", "-b", "topic"]);
        commit(&author, "b.txt", "work\n", "work");
        sh(&author, &["push", "-q", "origin", "main", "topic"]);

        // First review: the clone gets a local topic at the remote's tip.
        sh(&repo, &["fetch", "-q", "origin"]);
        sh(&repo, &["checkout", "-q", "main"]);
        let mut mr = merge_request(&repo, "topic", "main");
        let publish = || {
            sh(
                &author,
                &[
                    "push",
                    "-q",
                    "--force",
                    "origin",
                    "topic:refs/merge-requests/1/head",
                ],
            )
        };
        publish();
        assert_eq!(check_out(&mut mr).unwrap(), None);
        let first_tip = sh(&repo, &["rev-parse", "HEAD"]);

        // The author rewrites the branch, so the clone's copy diverges.
        sh(
            &author,
            &["commit", "-q", "--amend", "-m", "work, reworded"],
        );
        sh(&author, &["push", "-q", "--force", "origin", "topic"]);
        publish();
        let rewritten = sh(&author, &["rev-parse", "HEAD"]);

        let warning = check_out(&mut mr).unwrap().unwrap();
        assert!(warning.contains("was reset"), "{warning}");
        assert_eq!(sh(&repo, &["rev-parse", "HEAD"]), rewritten);
        assert_ne!(first_tip, rewritten);

        // A commit of the user's own on the branch is not thrown away.
        let own = commit(&repo, "c.txt", "mine\n", "mine");
        sh(
            &author,
            &["commit", "-q", "--amend", "-m", "work, reworded twice"],
        );
        sh(&author, &["push", "-q", "--force", "origin", "topic"]);
        publish();
        let warning = check_out(&mut mr).unwrap().unwrap();
        assert!(warning.contains("left alone"), "{warning}");
        assert_eq!(sh(&repo, &["rev-parse", "HEAD"]), own);

        // A fork can name its branch main while origin/main points elsewhere.
        mr.source_branch = "main".into();
        let main = sh(&repo, &["rev-parse", "main"]);
        check_out(&mut mr).unwrap();
        assert_eq!(
            sh(&repo, &["rev-parse", "HEAD"]),
            sh(&author, &["rev-parse", "topic"])
        );
        assert_eq!(sh(&repo, &["rev-parse", "main"]), main);
        assert_eq!(sh(&repo, &["rev-parse", "topic"]), own);

        fs::remove_dir_all(&dir).ok();
    }
}
