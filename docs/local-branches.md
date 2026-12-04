# Local branches

changewalk lists a branch you work on before it has a merge or pull request. The
row shows `local`. You can read your own work in the editor before you ship it.
Nothing is pushed and no draft is opened.

Local branches have their own section, `Local branches`, below the changes from
the host. With no local branches, the list has no headings.

## Which branches are listed

changewalk reads only git. A branch is listed when all of these are true:

1. It is checked out in a worktree (the clone's own worktree counts). A
   workspace tool that gives each workspace a worktree needs nothing more.
2. It is not the default branch.
3. No listed change uses it as its branch. (That change is its row.)
4. It has work that is not shipped: uncommitted files, or commits that would
   change its base if merged. A branch that was squash-merged has none.
5. It was worked on in the last 14 days, by its newest commit or its newest
   uncommitted edit. `CHANGEWALK_LOCAL_DAYS` changes the 14. `0` lists none.

A clean branch with no commit by you (by `git config user.email`) is taken as
someone else's branch, and is not listed.

## Opening one

`Enter` opens the branch in the worktree that holds it, as it is. Nothing is
fetched, checked out or moved. Uncommitted work is part of the diff.

A branch built on the branch of a listed change is diffed against that change.
The Base column names it. `g` does nothing, because there is no page to open.

| Editor | Shows |
| --- | --- |
| Zed | The diff in reading order, with notes. No description pane. |
| VS Code, Cursor | The diff, with the branch's commits as the description. |

No editor shows threads or verdicts for a local branch, because there is no
change on the host to hold them.
