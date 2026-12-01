<div align="center">

# changewalk

**Walk a GitLab or GitHub review in Zed, VS Code, or Cursor.**

[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-dea584.svg)](https://www.rust-lang.org)

<!--
  Demo: replace the line below with a GIF of the picker.
  Record with `vhs` (https://github.com/charmbracelet/vhs) or
  `asciinema` + `agg`, and save it to docs/demo.gif.
-->
<!-- ![changewalk picker](docs/demo.gif) -->

</div>

Pick a merge or pull request you review, and its diff opens in your editor with
the description beside the files. GitLab and GitHub both work, and a clone of
each can sit in the same list.

Zed shows the most: a model-suggested reading order, guiding notes, and the
review threads under their lines. VS Code and Cursor open the change as an
ordered multi-file diff with its description for now, and the rest is on the way.

## Features

- Review GitLab **merge requests** and GitHub **pull requests** from one list,
  with a clone of each host mixed in.
- In **Zed**, a **model-suggested reading order** and guiding notes, so a change
  opens in order at once.
- **Approvals, diff line counts, and comment counts** shown in the list, with
  the approvers named in the description pane.
- **Stacked changes** sit under the one they are stacked on, and are diffed
  against that branch rather than the default branch.
- Your **own changes**, drafts included, listed alongside the ones you review.
- Your **local branches** that have no change on the host yet, so you can read
  your own work before you ship it (see [Local branches](#local-branches)).
- Each host keeps its own words: a GitLab list is headed "Merge requests to
  review" and numbered `!1628`, a GitHub one "Pull requests to review" and
  `#1628`.

## Quickstart

```
cargo build --release
ln -s "$PWD/target/release/changewalk" ~/.local/bin/changewalk

changewalk ~/Repos/my-project
```

The first run asks two questions and stores the answers (see
[Configuration](#configuration)). Set `CHANGEWALK_REPOS` to a colon-separated
list of repositories to list from any directory. Pass `--assignee` to list
changes assigned to you instead of ones you review.

## Keybindings

| Key | Action |
| --- | --- |
| `↑` `↓` | Move through the list |
| `Enter` | Check the branch out and open your editor (the list stays open) |
| `g` | Open the change on its host |
| `r` | Refresh the list |
| `u` `d` | Scroll the description |
| `h` `?` | Open the help menu, which also switches host and editor |
| `q` | Quit |

The help menu (`h` or `?`) is the settings switcher too: `↑` `↓` moves
between the **Host** (GitLab, GitHub) and **Editor** (Zed, VS Code, Cursor)
rows, and `←` `→` changes the chosen one, each in its own colour. The editor
takes effect on the next `Enter`; the host re-reads each clone's remote and
refreshes, which only changes a self-hosted remote that names neither host.
Both choices are saved, the same as `--onboard`.

A refresh also runs `git fetch --prune origin` in each clone, so the branches
your editor diffs against are current. On Enter a local branch left from an
earlier review follows the remote, even after the author rebases, as long as
it is only an old copy of the remote; one you have committed on is left alone
and the footer says so. The change most recently opened is marked
with `●`, and the footer says when. The Approved column shows `✓ you`,
`✓ you +1`, or `✓ 2`. The Diff column shows lines added and removed, and
Comments the number of comments with how many are yours. A draft is marked
`Draft ·` before its title, and a change you authored reads `you`. A local
branch reads `local` where a change has its number.

A refresh updates the screen in stages: the lists first, then approvals and
counts from the host, then line counts from the clone after a `git fetch`.
Changes the host has not updated since the last refresh are not asked about
again, and a fetch from the last two minutes is reused. Last, with a model
in reach (see below) and Zed as the editor, the reading order of the top
five changes you review is written to Zed's cache, so opening one shows its
order at once; `CHANGEWALK_WARM_COUNT` overrides how many, and
`CHANGEWALK_ORDER_MODEL` and `CHANGEWALK_NOTES_MODEL` choose the models.

The CLI reaches a model in one of two ways. With `ANTHROPIC_API_KEY` set it
calls the Anthropic API, billed to that key. Without the key it runs the
`claude` command (Claude Code) when that is on the `PATH`, billed to the
account `claude` is signed in with, so a subscription or a company sign-in
needs no key. Zed does the same for what it asks a model itself.

The last list shows at once from a cache and only changes when you press `r`,
except on a first run with nothing cached, when it fetches straight away.

## Local branches

A branch you are working on is listed before it has a merge or pull request,
marked `local`, so you can read your own work in the editor before you ship
it. Nothing is pushed and no draft is opened. The branches have a section of
their own, headed `Local branches`, below the changes from the host; with no
such branch the list has no headings.

Which branches count is read from git alone. A branch is listed when all of
these are true:

1. It is checked out in a worktree, the clone's own included. A workspace tool
   that gives each workspace a worktree needs nothing more.
2. It is not the default branch.
3. No listed change has it as its branch; that change is its row.
4. It has work that is not shipped: uncommitted files, or commits that would
   change its base if merged. A branch that was squash-merged has none.
5. It was worked on in the last 14 days, by its newest commit or its newest
   uncommitted edit. `CHANGEWALK_LOCAL_DAYS` changes the 14, and 0 lists none.

A clean branch with no commit of yours (by `git config user.email`) is taken
for someone else's and left out.

Enter opens the branch in the worktree that holds it, as it is: nothing is
fetched, checked out, or moved, and uncommitted work is part of the diff. A
branch built on the branch of a listed change is diffed against that change,
which its Base column names. `g` does nothing, since there is no page to open.

In Zed the diff opens in reading order with notes, without a description
pane. VS Code and Cursor show the branch's commits as its description, with
no threads and no verdict to give, since there is no change on the host to
hold them.

## Requirements

- For GitLab: `glab`, logged in (`glab auth login`), or a `GITLAB_TOKEN` in the
  environment.
- For GitHub: `gh`, logged in (`gh auth login`), or a `GITHUB_TOKEN` or
  `GH_TOKEN` in the environment. A GitHub Enterprise host is reached at
  `https://<host>/api/v3`.
- One of the editors below, installed as an app bundle. Onboarding finds it
  under `~/Applications` and `/Applications`; `--app` (or `ZED_APP`) overrides
  what it found.
- With Zed, a model for the reading order and notes: an `ANTHROPIC_API_KEY` in
  the shell, passed to Zed when it is launched, or a key saved in Zed's agent
  settings. Without a key, the CLI and Zed both ask through the `claude`
  command (Claude Code), on the account it is signed in with. The thread you
  ask questions in then needs the Claude agent: add it in Zed's agent panel,
  or put `"agent_servers": { "claude-acp": { "type": "registry" } }` in
  Zed's settings.

## Editors

A review opens in **Zed**, **VS Code**, or **Cursor**. Onboarding asks which,
and `changewalk --onboard` asks again; `--app` or the saved app-bundle path
overrides the one onboarding found.

Zed shows the whole review: the diff in reading order, guiding notes, the
description, and the review threads under their lines. Threads on the merge
request itself, with no line, show under the description, where you can start
one too. VS Code and Cursor show
an ordered multi-file diff with the description beside it; the reading order,
notes, and threads are on their way to them from the CLI.

### Zed

The review changes live in a fork, not in upstream Zed:

- Repository: `git@github.com:changewalk/zed.git`
- Branch: `git-diff-branch-view`, rebased onto upstream Zed each week.

The fork is a sibling of this repository, as `../zed`. Build and install the app
from it:

```
git clone git@github.com:changewalk/zed.git ../zed
cd ../zed
git checkout git-diff-branch-view
script/bundle-mac -i   # installs to /Applications/Zed.app
```

### VS Code and Cursor

One extension serves both, since Cursor is a fork of VS Code. Build and install
it from this repository:

```
cd editors/vscode
npm install
npm run package                                # writes changewalk-<version>.vsix
code   --install-extension changewalk-*.vsix   # VS Code
cursor --install-extension changewalk-*.vsix   # Cursor
```

See [`editors/vscode/README.md`](editors/vscode/README.md) for more.

## Configuration

The first run asks two questions: which host you review on, and which editor to
read reviews in. The answers go in `~/.config/changewalk/config.json`;
`changewalk --onboard` asks again.

The host you pick is only the assumption for a clone whose remote names neither
host, as a self-hosted GitLab or a GitHub Enterprise install does not. A remote
that says `gitlab` or `github` is read as that host whichever you picked, so a
mixed set of clones needs no further thought.

The editor you pick — Zed, VS Code, or Cursor — is stored too, with the app
bundle onboarding found. `--app` (or `ZED_APP`) overrides the bundle, and
`--onboard` changes the editor. See [Editors](#editors) for what each shows.

### Environment

| Variable | Purpose |
| --- | --- |
| `CHANGEWALK_REPOS` | Colon-separated repositories to list from any directory |
| `ANTHROPIC_API_KEY` | Model key for the reading order and notes; passed to Zed on launch. Without it the CLI uses the `claude` command |
| `CHANGEWALK_WARM_COUNT` | How many top reviews to warm Zed's order cache for (default 5) |
| `CHANGEWALK_ORDER_MODEL` | Model for the reading order |
| `CHANGEWALK_NOTES_MODEL` | Model for the guiding notes |
| `CHANGEWALK_LOCAL_DAYS` | How many days back a local branch counts as worked on (default 14; 0 lists none) |
| `ZED_APP` | Path to the editor app bundle, same as `--app` (overrides onboarding) |
| `GITLAB_TOKEN` | GitLab token, if not using `glab` |
| `GITHUB_TOKEN` / `GH_TOKEN` | GitHub token, if not using `gh` |

### Starting over

`changewalk --reset-config` forgets the host and editor so the next run
onboards afresh, and `changewalk --reset-cache` clears the cached lists,
usernames, and last-opened marker so the next run fetches fresh. The two are
independent and can be given together. Each lists what it will delete and asks
before doing it; `--yes` (or `-y`) answers for you, and with no terminal to ask
in nothing is deleted unless `--yes` is passed.

## How it works

### Handing over to the editor

On Enter the tool fetches every remote branch, checks the change's branch out,
writes the change as JSON under the temporary directory, and opens a review URL
under the editor's own scheme — `zed://git/review?…`,
`vscode://changewalk.changewalk/review?…`, or `cursor://…` — with the clone, the
base, and the JSON file as its query. The editor opens the branch diff against
the base and shows the change from the file; Zed also asks the model for an
order and notes once the files have loaded.

The file is written in GitLab's shape: a pull request goes in the same fields,
its number as the `iid`, its source and target branches as the branches. The
editor needs to know nothing about which host the change came from.

A local branch has no number, and Zed asks the host about the change it is
handed by its number, so Zed gets no file for one: only the worktree and the
base. VS Code and Cursor get the file, marked `"local": true`, and ask the
host nothing about it.

### Reading each host

GitLab answers in one request per role — the merge requests you review or are
assigned, and the ones you authored — and one GraphQL query per project for
approvals, line counts, and comment counts.

GitHub needs a little more care. It drops you from a pull request's reviewers
the moment you submit a review, and a review half-done is exactly the one worth
listing, so which pull requests to show comes from search (`review-requested:`,
`reviewed-by:`, `author:`) rather than from the reviewers on the pull request.
The bodies then come from one listing of the open pull requests, with a single
request for any wanted number the first hundred did not reach. Approval is not
a flag either but the last of a reviewer's reviews, so a `CHANGES_REQUESTED` or
`DISMISSED` after an `APPROVED` takes it back.

## Licence

[MIT](LICENSE)
