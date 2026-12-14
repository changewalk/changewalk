# Usage

```sh
changewalk                         # list from the current clone
changewalk ~/Repos/a ~/Repos/b     # list from several clones
changewalk --assignee              # changes assigned to you, not ones you review
changewalk --open 1628             # open one change at once, with no list
```

With no paths, changewalk reads `CHANGEWALK_REPOS` (colon-separated), then the
current directory. GitLab and GitHub clones can be in the same list. Each remote
that names `gitlab` or `github` is read as that host.

The list shows:

- the changes you review (or are assigned, with `--assignee`);
- your own changes, drafts included;
- [your local branches](local-branches.md) that have no change on the host yet.

A stacked change sits under the change it is stacked on. It is diffed against
that branch, not against the default branch.

## Keys

| Key | Action |
| --- | --- |
| `↑` `↓` (or `k` `j`) | Move through the list |
| `Home` `End` (or `G`) | Go to the first or last row |
| `Enter` | Check the branch out and open your editor. The list stays open. |
| `g` (or `o`) | Open the change on its host |
| `r` | Refresh the list |
| `u` `d` (or `PageUp` `PageDown`) | Scroll the description |
| `h` `?` | Open the help menu |
| `q` `Esc` | Quit |

The help menu also changes your settings. `↑` `↓` select the **Host** row
(GitLab, GitHub) or the **Editor** row (Zed, VS Code, Cursor). `←` `→` change
the value. The editor applies on the next `Enter`. The host applies at once and
the list refreshes; it changes only clones whose remote names neither host.
Both choices are saved, as `--onboard` saves them.

## List columns

| Column | Shows |
| --- | --- |
| (mark) | `●` on the change you opened last; the footer says when |
| Title | The title. A draft starts with `Draft ·`. |
| Author | The author's name, or `you` |
| Base | The branch the change is diffed against |
| Diff | Lines added and removed |
| Comments | The number of comments, and how many are yours |
| Approved | `✓ you`, `✓ you +1`, or `✓ 2` |
| Updated | When the host last updated the change |

A change shows its number: `!1628` on GitLab, `#1628` on GitHub. A local branch
shows `local`. The heading follows the host: "Merge requests to review" or
"Pull requests to review".

Each column is as wide as what it holds, and the title takes the rest. In a
narrow window the other columns give way to the title, in this order:

1. Author is cut, to no less than 8 characters.
2. Comments becomes `Cmts`: `12 · 3` in place of `12 · 3 you`.
3. Approved becomes `Appr`: `✓ you` in place of `✓ you +1`.
4. Base is left out.
5. Updated shows the date with no time.

Below the list, the description of the selected change starts with its page,
its branch and base (`ada/reply → main`), and who approved it.

## Refresh

At start, the last list shows at once from the cache. Press `r` to fetch a new
one. On a first run, with nothing in the cache, changewalk fetches at once.

A refresh updates the screen in stages:

1. **Lists.** The changes from the host.
2. **Details.** Approvals and comment counts from the host. A change the host
   has not updated since the last refresh is not asked about again.
3. **Line counts.** From the clone, after `git fetch --prune origin`. A fetch
   from the last two minutes is used again.

## Open a change

`Enter` does this:

1. Gets the change from the host again, in case it was retargeted.
2. Fetches, and checks out the change's branch. If the branch is already
   checked out in another worktree, the review opens in that worktree.
3. Makes a local branch from an earlier review follow the remote, also after a
   rebase, if it is only an old copy of the remote. A branch you committed on
   is left alone, and the footer tells you.
4. Writes a hand-off file and opens the editor. The editor then asks the
   model for the reading order and notes. See
   [how-it-works.md](how-it-works.md).

If the clone has uncommitted changes on another branch, changewalk stops and
asks you to commit or stash them first.
