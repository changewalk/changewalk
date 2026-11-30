//! The user's own branches that are being worked on and have no change on
//! the host yet, so they can be read in the editor before they are shipped.
//!
//! "Being worked on" is read from git alone: a branch checked out in a
//! worktree, which is how a workspace tool holds each workspace, that has
//! work of the user's and was touched lately. Nothing here knows of any
//! such tool.

use crate::forge::{Author, MergeRequest, Project, git};
use crate::launch;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How many days back a branch counts as worked on, unless
/// `CHANGEWALK_LOCAL_DAYS` says otherwise.
const DEFAULT_DAYS: u64 = 14;
/// `git status` in a large worktree takes a moment, so several run at once.
const WORKERS: usize = 8;
/// How many uncommitted files are looked at for when they last changed.
const MAX_FILES_DATED: usize = 500;
/// How many commit subjects the description lists.
const MAX_SUBJECTS: usize = 30;

/// A worktree of a clone and the branch checked out in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

/// Every worktree of `repo` that has a branch checked out, the main one
/// included. Detached ones and ones whose directory is gone are left out.
pub fn worktrees(repo: &Path) -> Vec<Worktree> {
    let Ok(listing) = git(repo, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    // One block per worktree, with a blank line between them.
    listing
        .split("\n\n")
        .filter_map(|block| {
            let mut path = None;
            let mut branch = None;
            for line in block.lines() {
                if let Some(worktree) = line.strip_prefix("worktree ") {
                    path = Some(PathBuf::from(worktree));
                } else if let Some(name) = line.strip_prefix("branch refs/heads/") {
                    branch = Some(name.to_string());
                }
            }
            let path = path.filter(|path| path.is_dir())?;
            Some(Worktree {
                path,
                branch: branch?,
            })
        })
        .collect()
}

/// The worktree of `repo` that has `branch` checked out, if any.
pub fn worktree_of(repo: &Path, branch: &str) -> Option<PathBuf> {
    worktrees(repo)
        .into_iter()
        .find(|worktree| worktree.branch == branch)
        .map(|worktree| worktree.path)
}

/// How far back a branch counts as worked on, from `CHANGEWALK_LOCAL_DAYS`.
/// None when it is 0, which turns local branches off.
fn window() -> Option<Duration> {
    let days = std::env::var("CHANGEWALK_LOCAL_DAYS")
        .ok()
        .and_then(|days| days.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_DAYS);
    (days > 0).then(|| Duration::from_secs(days * 24 * 60 * 60))
}

/// The project's local branches worth a read, newest first: each is checked
/// out in a worktree, is not the default branch, is not the branch of a
/// change in `on_host`, has work that is not in its base yet, and was
/// worked on within the window. Its base is the default branch, or the
/// branch of the change in `on_host` that it is built on.
pub fn branches(project: &Project, on_host: &HashSet<String>) -> Vec<MergeRequest> {
    let Some(window) = window() else {
        return Vec::new();
    };
    branches_since(project, on_host, now().saturating_sub(window.as_secs()))
}

fn branches_since(project: &Project, on_host: &HashSet<String>, since: u64) -> Vec<MergeRequest> {
    let candidates: Vec<Worktree> = worktrees(&project.repo)
        .into_iter()
        .filter(|worktree| {
            worktree.branch != project.default_branch && !on_host.contains(&worktree.branch)
        })
        .collect();
    let user = User {
        name: git(&project.repo, &["config", "user.name"]).unwrap_or_default(),
        email: git(&project.repo, &["config", "user.email"]).unwrap_or_default(),
    };
    let next = AtomicUsize::new(0);
    let mut rows: Vec<MergeRequest> = thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS.min(candidates.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut found = Vec::new();
                    while let Some(worktree) = candidates.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        found.extend(row(project, worktree, on_host, &user, since));
                    }
                    found
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap_or_default())
            .collect()
    });
    rows.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.source_branch.cmp(&b.source_branch))
    });
    rows
}

/// Who the user is to git in this clone.
struct User {
    name: String,
    email: String,
}

struct Commit {
    email: String,
    /// Seconds since the epoch.
    committed: u64,
    subject: String,
}

/// The list row for one worktree, or None when it fails a rule.
fn row(
    project: &Project,
    worktree: &Worktree,
    on_host: &HashSet<String>,
    user: &User,
    since: u64,
) -> Option<MergeRequest> {
    let source = format!("refs/heads/{}", worktree.branch);
    // A branch built on the branch of a listed change holds only what it
    // adds to that one, as a stacked change does.
    let target =
        parent_on_host(project, &source, on_host).unwrap_or_else(|| project.default_branch.clone());
    let base = format!("origin/{target}");
    let commits = commits(&project.repo, &base, &source)?;
    let uncommitted = uncommitted_files(&worktree.path)?;

    // A clean branch with no commit of the user's is the work of someone
    // else, checked out to be read.
    if uncommitted.is_empty()
        && !user.email.is_empty()
        && !commits
            .iter()
            .any(|commit| commit.email.eq_ignore_ascii_case(&user.email))
    {
        return None;
    }
    // The cheap rules come first: only a branch worked on lately is asked
    // whether its commits are in its base already.
    let last_commit = commits.iter().map(|commit| commit.committed).max();
    let last_edit = uncommitted
        .iter()
        .take(MAX_FILES_DATED)
        .filter_map(|file| last_changed(&worktree.path.join(file)))
        .max();
    let worked_on = last_commit.max(last_edit)?;
    if worked_on < since {
        return None;
    }
    if uncommitted.is_empty() && !would_change(&project.repo, &base, &source) {
        return None;
    }

    let mut row = MergeRequest {
        title: worktree.branch.clone(),
        description: Some(description(worktree, &target, &commits, uncommitted.len())),
        author: Some(Author {
            name: user.name.clone(),
            username: String::new(),
        }),
        source_branch: worktree.branch.clone(),
        stacked: target != project.default_branch,
        target_branch: target,
        updated_at: rfc3339(worked_on),
        repo: project.repo.clone(),
        forge: project.forge,
        mine: true,
        local: true,
        ..Default::default()
    };
    if let Some((added, removed)) = diff_size(&row, &worktree.path) {
        row.additions = added;
        row.deletions = removed;
    }
    Some(row)
}

/// The branch of a listed change that `source` is built on, if any: one
/// whose tip on the host is in `source` and not in the default branch. Of
/// several, as in a stack, the nearest.
fn parent_on_host(project: &Project, source: &str, on_host: &HashSet<String>) -> Option<String> {
    if on_host.is_empty() {
        return None;
    }
    let repo = &project.repo;
    let contained = git(
        repo,
        &[
            "for-each-ref",
            &format!("--merged={source}"),
            &format!("--no-merged=origin/{}", project.default_branch),
            "--format=%(refname:lstrip=3)",
            "refs/remotes/origin",
        ],
    )
    .ok()?;
    contained
        .lines()
        .filter(|branch| on_host.contains(*branch))
        .filter_map(|branch| {
            let range = format!("origin/{branch}..{source}");
            let ahead: u64 = git(repo, &["rev-list", "--count", &range])
                .ok()?
                .parse()
                .ok()?;
            Some((ahead, branch.to_string()))
        })
        .min()
        .map(|(_, branch)| branch)
}

/// The commits `source` has that `base` does not, newest first, merges left
/// out. None when either cannot be read.
fn commits(repo: &Path, base: &str, source: &str) -> Option<Vec<Commit>> {
    let log = git(
        repo,
        &[
            "log",
            "--no-merges",
            "--format=%ae%x09%ct%x09%s",
            &format!("{base}..{source}"),
        ],
    )
    .ok()?;
    Some(
        log.lines()
            .filter_map(|line| {
                let mut fields = line.splitn(3, '\t');
                Some(Commit {
                    email: fields.next()?.to_string(),
                    committed: fields.next()?.parse().ok()?,
                    subject: fields.next().unwrap_or_default().to_string(),
                })
            })
            .collect(),
    )
}

/// The files with uncommitted changes, untracked ones included. An agent may
/// be at work in the worktree, so no lock is taken that its git would trip
/// on. The status letters end at a fixed column, which is why this does not
/// go through [`git`]: that trims the first entry's leading space away.
fn uncommitted_files(worktree: &Path) -> Option<Vec<PathBuf>> {
    let status = output(
        Command::new("git")
            .args(["--no-optional-locks", "status", "--porcelain", "-z"])
            .current_dir(worktree),
    )?;
    let mut files = Vec::new();
    let mut entries = status.split('\0');
    while let Some(entry) = entries.next() {
        let Some((letters, path)) = entry.split_at_checked(3) else {
            continue;
        };
        // A rename or a copy is followed by the path it came from.
        if letters.contains(['R', 'C']) {
            entries.next();
        }
        files.push(PathBuf::from(path));
    }
    Some(files)
}

/// When the file last changed, in seconds since the epoch. A deleted file
/// has no time of its own, so the directory it left stands in.
fn last_changed(file: &Path) -> Option<u64> {
    let modified = |path: &Path| {
        let modified = std::fs::symlink_metadata(path).ok()?.modified().ok()?;
        Some(modified.duration_since(UNIX_EPOCH).ok()?.as_secs())
    };
    modified(file).or_else(|| modified(file.parent()?))
}

/// Whether merging `source` into `base` would change `base`. A branch that
/// was squash-merged keeps commits `base` does not have, yet has nothing
/// left to ship, and only a trial merge tells. The merge is done in memory;
/// the trees it writes go to a scratch directory, not into the clone.
/// Anything that stops the trial, a conflict included, counts as a change.
fn would_change(repo: &Path, base: &str, source: &str) -> bool {
    static SCRATCH: AtomicUsize = AtomicUsize::new(0);
    let trial = || {
        let base_tree = git(repo, &["rev-parse", &format!("{base}^{{tree}}")]).ok()?;
        let objects = git(
            repo,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )
        .ok()?;
        let scratch = std::env::temp_dir().join("changewalk").join(format!(
            "objects-{}-{}",
            std::process::id(),
            SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&scratch).ok()?;
        let merged = output(
            Command::new("git")
                .args(["merge-tree", "--write-tree", base, source])
                .current_dir(repo)
                .env("GIT_OBJECT_DIRECTORY", &scratch)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects),
        );
        std::fs::remove_dir_all(&scratch).ok();
        Some(merged?.trim() != base_tree)
    };
    trial().unwrap_or(true)
}

/// Lines added and removed against the base the editor will use, with the
/// uncommitted work counted, since the editor shows the working tree.
fn diff_size(row: &MergeRequest, worktree: &Path) -> Option<(u64, u64)> {
    let target = format!("origin/{}", row.target_branch);
    let base = launch::review_base(row)
        .or_else(|| git(worktree, &["merge-base", &target, "HEAD"]).ok())?;
    let numstat = git(
        worktree,
        &["--no-optional-locks", "diff", "--numstat", &base],
    )
    .ok()?;
    launch::count_lines(&numstat)
}

/// What the description pane says of a local branch: where it is, how much
/// is not shipped, and the commits by their subjects.
fn description(
    worktree: &Worktree,
    target: &str,
    commits: &[Commit],
    uncommitted: usize,
) -> String {
    let mut parts = Vec::new();
    if !commits.is_empty() {
        parts.push(format!(
            "{} not in `{target}`",
            counted(commits.len(), "commit")
        ));
    }
    if uncommitted > 0 {
        parts.push(counted(uncommitted, "uncommitted file"));
    }
    let mut text = format!("`{}`\n\n{}\n\n", worktree.path.display(), parts.join(" · "));
    for commit in commits.iter().take(MAX_SUBJECTS) {
        text.push_str(&format!("- {}\n", commit.subject));
    }
    if commits.len() > MAX_SUBJECTS {
        text.push_str(&format!("- and {} more\n", commits.len() - MAX_SUBJECTS));
    }
    text
}

/// `1 commit` or `3 commits`.
pub fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// What a command printed, untrimmed, or None when it failed.
fn output(command: &mut Command) -> Option<String> {
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Seconds since the epoch as the hosts write a time, so a local branch
/// sorts among their changes.
fn rfc3339(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::Forge;
    use std::fs;

    fn sh(repo: &Path, args: &[&str]) -> String {
        git(repo, args).unwrap_or_else(|error| panic!("git {args:?}: {error:#}"))
    }

    fn commit(repo: &Path, file: &str, text: &str, message: &str) {
        fs::write(repo.join(file), text).unwrap();
        sh(repo, &["add", "."]);
        sh(repo, &["commit", "-q", "-m", message]);
    }

    /// A clone of a bare remote with one commit on `main`, as the user
    /// `me@example.com`. Returns the directory that holds both.
    fn clone(name: &str) -> (PathBuf, Project) {
        let dir = std::env::temp_dir().join(format!("changewalk-{name}-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        let remote = dir.join("remote.git");
        fs::create_dir_all(&remote).unwrap();
        // The temporary directory is a symlink on macOS, and git prints
        // worktree paths resolved.
        let dir = dir.canonicalize().unwrap();
        let repo = dir.join("clone");
        sh(&remote, &["init", "-q", "--bare", "-b", "main"]);
        sh(&dir, &["clone", "-q", remote.to_str().unwrap(), "clone"]);
        sh(&repo, &["config", "user.email", "me@example.com"]);
        sh(&repo, &["config", "user.name", "Me"]);
        sh(&repo, &["checkout", "-q", "-b", "main"]);
        commit(&repo, "a.txt", "base\n", "base");
        sh(&repo, &["push", "-q", "origin", "main"]);
        let project = Project {
            repo: repo.clone(),
            forge: Forge::Gitlab,
            host: "gitlab.example.com".into(),
            path: "group/project".into(),
            default_branch: "main".into(),
        };
        (dir, project)
    }

    /// Adds a worktree beside the clone with `branch` checked out, new from
    /// `main`.
    fn add_worktree(dir: &Path, project: &Project, branch: &str) -> PathBuf {
        let path = dir.join(branch);
        sh(
            &project.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                branch,
                path.to_str().unwrap(),
                "main",
            ],
        );
        path
    }

    fn names(rows: &[MergeRequest]) -> Vec<&str> {
        rows.iter().map(|row| row.source_branch.as_str()).collect()
    }

    /// Only a branch in a worktree, with work of the user's that is not
    /// shipped, is listed; the default branch, a branch already on the
    /// host, an untouched one, and one with no worktree are not.
    #[test]
    fn only_worktree_branches_with_unshipped_work_of_the_users_are_listed() {
        let (dir, project) = clone("local-rules");
        // Committed work, one commit.
        let committed = add_worktree(&dir, &project, "committed");
        commit(&committed, "b.txt", "one\ntwo\n", "feat: add b");
        // Only uncommitted work: one edit and one new file.
        let edited = add_worktree(&dir, &project, "edited");
        fs::write(edited.join("a.txt"), "base\nmore\n").unwrap();
        fs::write(edited.join("new.txt"), "new\n").unwrap();
        // A worktree with nothing done in it.
        add_worktree(&dir, &project, "untouched");
        // A branch that already has a change on the host.
        let listed = add_worktree(&dir, &project, "on-host");
        commit(&listed, "c.txt", "c\n", "c");
        // A branch with work but no worktree.
        sh(&project.repo, &["branch", "no-worktree", "committed"]);

        let on_host = HashSet::from(["on-host".to_string()]);
        let rows = branches_since(&project, &on_host, 0);
        assert_eq!(names(&rows).len(), 2, "{:?}", names(&rows));
        let row = |name: &str| rows.iter().find(|row| row.source_branch == name).unwrap();

        let committed_row = row("committed");
        assert!(committed_row.local && committed_row.mine);
        assert_eq!(committed_row.number(), "local");
        assert_eq!(committed_row.target_branch, "main");
        assert_eq!(committed_row.repo, project.repo);
        assert_eq!((committed_row.additions, committed_row.deletions), (2, 0));
        let text = committed_row.description.as_deref().unwrap();
        assert!(text.contains("1 commit not in `main`"), "{text}");
        assert!(text.contains("- feat: add b"), "{text}");
        assert!(text.contains(committed.to_str().unwrap()), "{text}");

        let edited_row = row("edited");
        assert_eq!((edited_row.additions, edited_row.deletions), (1, 0));
        let text = edited_row.description.as_deref().unwrap();
        assert!(text.contains("2 uncommitted files"), "{text}");
        assert!(!text.contains("not in `main`"), "{text}");

        // Each row is told from the others, with no number to go by.
        assert_ne!(committed_row.id(), edited_row.id());

        fs::remove_dir_all(&dir).ok();
    }

    /// Someone else's commits alone do not make a row, but they do not hide
    /// the user's own work on top of them.
    #[test]
    fn a_branch_of_someone_elses_is_listed_only_once_the_user_works_on_it() {
        let (dir, project) = clone("local-theirs");
        let theirs = add_worktree(&dir, &project, "theirs");
        fs::write(theirs.join("b.txt"), "b\n").unwrap();
        sh(&theirs, &["add", "."]);
        sh(
            &theirs,
            &[
                "-c",
                "user.email=them@example.com",
                "commit",
                "-q",
                "-m",
                "their work",
            ],
        );
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), 0)),
            [""; 0]
        );

        commit(&theirs, "c.txt", "c\n", "my work on top");
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), 0)),
            ["theirs"]
        );

        fs::remove_dir_all(&dir).ok();
    }

    /// A branch is dropped once nothing in it is newer than the window, and
    /// an edit to an uncommitted file brings it back.
    #[test]
    fn a_branch_not_worked_on_lately_is_left_out() {
        let (dir, project) = clone("local-window");
        let old = add_worktree(&dir, &project, "old");
        commit(&old, "b.txt", "b\n", "b");

        let after_the_commit = now() + 60;
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), now() - 60)),
            ["old"]
        );
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), after_the_commit)),
            [""; 0]
        );

        // An edit dated after the cut-off counts as work, with no commit.
        let file = old.join("b.txt");
        fs::write(&file, "b\nedited\n").unwrap();
        let later = SystemTime::now() + Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), after_the_commit)),
            ["old"]
        );

        fs::remove_dir_all(&dir).ok();
    }

    /// A squash merge leaves the branch with commits the default branch
    /// does not have, but nothing left to ship, so it is not listed; and
    /// the trial merge that finds this out writes nothing into the clone.
    #[test]
    fn a_squash_merged_branch_is_left_out() {
        let (dir, project) = clone("local-squashed");
        let shipped = add_worktree(&dir, &project, "shipped");
        commit(&shipped, "b.txt", "b\n", "b one");
        commit(&shipped, "b.txt", "b\nmore\n", "b two");
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), 0)),
            ["shipped"]
        );

        sh(&project.repo, &["merge", "-q", "--squash", "shipped"]);
        sh(&project.repo, &["commit", "-q", "-m", "b, squashed"]);
        // Main moves on after the merge, as it does.
        commit(&project.repo, "z.txt", "z\n", "z");
        sh(&project.repo, &["push", "-q", "origin", "main"]);
        let objects_before = sh(&project.repo, &["count-objects"]);
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), 0)),
            [""; 0]
        );
        assert_eq!(sh(&project.repo, &["count-objects"]), objects_before);

        // New work on the same branch brings it back.
        fs::write(shipped.join("b.txt"), "b\nmore\nagain\n").unwrap();
        assert_eq!(
            names(&branches_since(&project, &HashSet::new(), 0)),
            ["shipped"]
        );

        fs::remove_dir_all(&dir).ok();
    }

    /// A branch built on the branch of a listed change is a stacked one:
    /// it targets that branch and counts only its own work, and with no
    /// work of its own it is not listed.
    #[test]
    fn a_branch_built_on_a_listed_change_is_stacked_on_it() {
        let (dir, project) = clone("local-stacked");
        let parent = add_worktree(&dir, &project, "parent");
        commit(&parent, "b.txt", "one\ntwo\nthree\n", "parent work");
        sh(&parent, &["push", "-q", "origin", "parent"]);
        let child = dir.join("child");
        sh(
            &project.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "child",
                child.to_str().unwrap(),
                "parent",
            ],
        );
        let on_host = HashSet::from(["parent".to_string()]);
        assert_eq!(names(&branches_since(&project, &on_host, 0)), [""; 0]);

        commit(&child, "c.txt", "child\n", "child work");
        let rows = branches_since(&project, &on_host, 0);
        assert_eq!(names(&rows), ["child"]);
        assert_eq!(rows[0].target_branch, "parent");
        assert!(rows[0].stacked);
        assert_eq!((rows[0].additions, rows[0].deletions), (1, 0));
        let text = rows[0].description.as_deref().unwrap();
        assert!(text.contains("1 commit not in `parent`"), "{text}");
        assert!(!text.contains("parent work"), "{text}");
        assert_eq!(
            launch::review_base(&rows[0]).as_deref(),
            Some("origin/parent")
        );

        // With no change listed for the parent, the branch holds both.
        let rows = branches_since(&project, &HashSet::new(), 0);
        assert_eq!(rows[0].target_branch, "main");
        assert_eq!((rows[0].additions, rows[0].deletions), (4, 0));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn worktrees_are_read_with_their_branches_and_detached_ones_left_out() {
        let (dir, project) = clone("local-worktrees");
        let topic = add_worktree(&dir, &project, "topic");
        let detached = dir.join("detached");
        sh(
            &project.repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                detached.to_str().unwrap(),
            ],
        );
        assert_eq!(
            worktrees(&project.repo),
            vec![
                Worktree {
                    path: project.repo.clone(),
                    branch: "main".into()
                },
                Worktree {
                    path: topic.clone(),
                    branch: "topic".into()
                },
            ]
        );
        assert_eq!(worktree_of(&project.repo, "topic"), Some(topic));
        assert_eq!(
            worktree_of(&project.repo, "main"),
            Some(project.repo.clone())
        );
        assert_eq!(worktree_of(&project.repo, "absent"), None);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn times_are_written_as_the_hosts_write_them() {
        assert_eq!(rfc3339(1_792_404_000), "2026-10-19T10:00:00Z");
        assert_eq!(counted(1, "commit"), "1 commit");
        assert_eq!(counted(3, "commit"), "3 commits");
    }
}
