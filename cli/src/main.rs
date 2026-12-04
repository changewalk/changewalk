//! Pick an open merge or pull request you review, and open its diff in your
//! editor — Zed, VS Code, or Cursor — with the change's description beside
//! the files, and in Zed a suggested review order and guiding notes.

mod config;
mod doctor;
mod engine;
mod forge;
mod github;
mod gitlab;
mod launch;
mod local;
mod model;
mod onboarding;
mod picker;
mod warm;

use anyhow::{Context as _, Result};
use clap::Parser;
use forge::{MergeRequest, Project, Role};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

/// Pick a merge or pull request you review and open it in your editor —
/// Zed, VS Code, or Cursor.
///
/// Arrow keys move, Enter checks the branch out and opens the editor while
/// the list stays open, `g` opens the change on GitLab or GitHub, `r`
/// refreshes the list, `u` and `d` scroll the description, `q` quits.
/// Stacked changes sit under the one they are stacked on and are diffed
/// against that branch rather than the default branch.
///
/// Branches of your own that are checked out in a worktree and have no
/// change on the host yet are listed too, in a section of their own, so
/// you can read your work before you ship it. `CHANGEWALK_LOCAL_DAYS` sets how many
/// days back a branch counts as worked on (14), and 0 lists none.
///
/// The first run asks which host you review on and which editor to read
/// reviews in; `--onboard` asks again. `changewalk doctor` checks the setup.
///
/// The other subcommands are the engine the editors call; each answers in
/// JSON (see docs/design/engine.md).
#[derive(Parser)]
#[command(version, subcommand_precedence_over_arg = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    /// List changes assigned to you instead of ones you review.
    #[arg(long)]
    assignee: bool,

    /// Ask again which host and editor to use, then exit.
    #[arg(long)]
    onboard: bool,

    /// Forget the saved host and editor, so the next run onboards afresh,
    /// then exit.
    #[arg(long)]
    reset_config: bool,

    /// Clear the cached lists, usernames, and last-opened marker, so the
    /// next run fetches fresh, then exit.
    #[arg(long)]
    reset_cache: bool,

    /// Answer yes to the reset confirmation, for scripts and pipelines.
    #[arg(long, short = 'y')]
    yes: bool,

    /// The editor app bundle to open. Defaults to the one onboarding found.
    #[arg(long, alias = "zed-app", env = "CHANGEWALK_APP", global = true)]
    app: Option<PathBuf>,

    /// Open this change in your editor straight away, without the list.
    #[arg(long, value_name = "NUMBER")]
    open: Option<u64>,

    /// Write the Zed reading order for this change and exit.
    #[arg(long, value_name = "NUMBER")]
    warm: Option<u64>,

    /// Repositories to list changes from. Defaults to $CHANGEWALK_REPOS
    /// (colon separated), else the current directory.
    repos: Vec<PathBuf>,
}

#[derive(clap::Subcommand)]
enum Command {
    #[command(flatten)]
    Engine(engine::Command),
    /// Check git, the repositories, the host login, the editor and its
    /// changewalk integration, and the model, and say how to fix what is
    /// missing. Exits non-zero when a required check fails.
    Doctor {
        /// Repositories to check. Defaults as for the list.
        repos: Vec<PathBuf>,
    },
}

fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(Command::Engine(command)) = args.command {
        std::process::exit(engine::main(command));
    }
    if let Some(Command::Doctor { repos }) = args.command {
        return doctor::main(repos, args.app);
    }
    // These run before onboarding, so clearing the config does not at once
    // ask to fill it in again.
    if args.reset_config || args.reset_cache {
        return reset(args.reset_config, args.reset_cache, args.yes);
    }
    let config = onboarding::configure(args.onboard, &args.repos, args.app.as_deref())?;
    if args.onboard {
        return Ok(());
    }
    let role = if args.assignee {
        Role::Assignee
    } else {
        Role::Reviewer
    };
    let (projects, skipped) = usable_projects(requested_repos(args.repos)?, config.forge);
    if projects.is_empty() {
        anyhow::bail!("no usable repository:\n  {}", skipped.join("\n  "));
    }
    // Said on stderr, which outlives the picker's screen, and in its status.
    for reason in &skipped {
        eprintln!("skipped {reason}");
    }
    let skipped = (!skipped.is_empty()).then(|| match skipped.as_slice() {
        [one] => format!("skipped {one}"),
        many => format!("skipped {} repositories; see stderr", many.len()),
    });
    let default_branches: HashMap<PathBuf, String> = projects
        .iter()
        .map(|project| (project.repo.clone(), project.default_branch.clone()))
        .collect();

    // The last list shows straight away from the cache; `r` asks the host
    // for a fresh one.
    let cached: Vec<MergeRequest> = projects
        .iter()
        .flat_map(forge::cached_merge_requests)
        .collect();
    let title = projects
        .iter()
        .map(|project| project.path.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let app = args.app.unwrap_or_else(|| config.app());
    if let Some(iid) = args.warm {
        let (project, merge_request) = projects
            .iter()
            .find_map(|project| {
                forge::fetch_merge_request(project, iid)
                    .ok()
                    .map(|mr| (project, mr))
            })
            .with_context(|| format!("no change {iid} in the listed projects"))?;
        let written = warm::warm_by_iid(project, &merge_request)?;
        println!(
            "{}",
            if written {
                "wrote the order"
            } else {
                "an order was already cached, or the branch is not fetched"
            }
        );
        return Ok(());
    }
    if let Some(iid) = args.open {
        let merge_request = cached
            .iter()
            .find(|mr| mr.iid == iid)
            .cloned()
            .or_else(|| {
                projects
                    .iter()
                    .find_map(|project| forge::fetch_merge_request(project, iid).ok())
            })
            .with_context(|| format!("no change {iid} in the listed projects"))?;
        let launched = launch::open(config.ide, &merge_request, &app)?;
        println!("{}", launched.message);
        if let Some(problem) = launched.ack.and_then(launch::Ack::wait) {
            eprintln!("{problem}");
        }
        return Ok(());
    }
    picker::run(
        cached,
        projects,
        role,
        default_branches,
        title,
        config,
        app,
        skipped,
    )
}

/// Forgets the saved configuration and clears the cache, as asked. Each is
/// a deletion, so the user is told what will go and asked to confirm first,
/// unless `yes` was passed or there is nothing to delete.
fn reset(reset_config: bool, reset_cache: bool, yes: bool) -> Result<()> {
    let config_path = reset_config
        .then(config::Config::path)
        .flatten()
        .filter(|path| path.exists());
    let cache_path = reset_cache
        .then(forge::cache_dir_path)
        .flatten()
        .filter(|path| path.exists());

    if config_path.is_none() && cache_path.is_none() {
        if reset_config {
            println!("no saved host and editor to forget");
        }
        if reset_cache {
            println!("no cache to clear");
        }
        return Ok(());
    }

    // Name what is about to go before asking, so the answer is informed.
    println!("This will delete:");
    if let Some(path) = &config_path {
        println!("  the saved host and editor  {}", path.display());
    }
    if let Some(path) = &cache_path {
        println!("  the cached lists and marks {}", path.display());
    }
    if !yes && !confirm("Delete these? [y/N] ")? {
        println!("left everything as it is");
        return Ok(());
    }

    if config_path.is_some()
        && let Some(path) = config::Config::reset()?
    {
        println!("forgot the saved host and editor ({})", path.display());
    }
    if cache_path.is_some()
        && let Some(dir) = forge::reset_cache()?
    {
        println!("cleared the cache ({})", dir.display());
    }
    Ok(())
}

/// Asks `prompt` and reads a yes. A `y` or `yes`, in any case, is yes;
/// anything else, Enter included, is no. With no terminal to ask in, the
/// answer is no, so a pipeline never deletes without `--yes`.
fn confirm(prompt: &str) -> Result<bool> {
    use std::io::{IsTerminal as _, Write as _};
    if !std::io::stdin().is_terminal() {
        println!("not a terminal; pass --yes to confirm");
        return Ok(false);
    }
    print!("{prompt}");
    std::io::stdout().flush().context("writing the prompt")?;
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .context("reading the answer")?;
    let answer = answer.trim().to_ascii_lowercase();
    Ok(answer == "y" || answer == "yes")
}

/// The repositories asked for: the arguments, else `$CHANGEWALK_REPOS`,
/// else the current directory, as given. Whether each is usable is
/// [`usable_projects`]' question.
pub fn requested_repos(args: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    Ok(if !args.is_empty() {
        args
    } else if let Some(configured) = std::env::var_os("CHANGEWALK_REPOS") {
        configured
            .to_string_lossy()
            .split(':')
            .filter(|path| !path.is_empty())
            .map(expand_home)
            .collect()
    } else {
        vec![std::env::current_dir().context("reading the current directory")?]
    })
}

/// The project behind each repository that has one, and a reason for each
/// that does not: gone, or with no usable `origin`. One bad entry in
/// `CHANGEWALK_REPOS` should not stop the others being listed.
fn usable_projects(repos: Vec<PathBuf>, fallback: forge::Forge) -> (Vec<Project>, Vec<String>) {
    let mut projects = Vec::new();
    let mut skipped = Vec::new();
    for repo in repos {
        let project = repo
            .canonicalize()
            .with_context(|| format!("{} does not exist", repo.display()))
            .and_then(|repo| Project::discover(&repo, fallback));
        match project {
            Ok(project) => projects.push(project),
            // The outer context names the repository; the root says why.
            Err(error) => skipped.push(match error.chain().nth(1) {
                Some(cause) => format!("{error}: {}", first_line(&cause.to_string())),
                None => error.to_string(),
            }),
        }
    }
    (projects, skipped)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

pub fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => Path::new(path).to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Repositories still parse as the list's arguments beside the engine's
    /// subcommands, which take a hand-off instead.
    #[test]
    fn repositories_and_subcommands_parse_apart() {
        let args = Args::try_parse_from(["changewalk", "/some/repo", "other"]).unwrap();
        assert!(args.command.is_none());
        assert_eq!(
            args.repos,
            [PathBuf::from("/some/repo"), PathBuf::from("other")]
        );

        let args = Args::try_parse_from(["changewalk", "threads", "--handoff", "f.json"]).unwrap();
        assert!(matches!(args.command, Some(Command::Engine(_))));
        assert!(args.repos.is_empty());
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "git {args:?}");
    }

    /// A missing repository and one with no origin are skipped with a
    /// reason each; the good one is still listed.
    #[test]
    fn unusable_repositories_are_skipped_with_a_reason() {
        let dir = std::env::temp_dir().join(format!("changewalk-repos-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let good = dir.join("good");
        let bare = dir.join("no-origin");
        for repo in [&good, &bare] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "-q"]);
        }
        git(
            &good,
            &["remote", "add", "origin", "git@gitlab.com:group/good.git"],
        );

        let (projects, skipped) = usable_projects(
            vec![dir.join("gone"), bare.clone(), good.clone()],
            forge::Forge::Gitlab,
        );
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].path, "group/good");
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        assert!(skipped[0].contains("gone does not exist"), "{skipped:?}");
        assert!(skipped[1].contains("has no origin remote"), "{skipped:?}");

        std::fs::remove_dir_all(&dir).ok();
    }
}
