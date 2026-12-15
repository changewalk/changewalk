# How it works

```
changewalk (terminal)                       editor
─────────────────────                       ──────
list changes from glab/gh or a token
        │ Enter
        ▼
fetch, check the branch out
write hand-off JSON to the temp dir ──────► reads the file
open <scheme>://…/review?repo&base&mr ────► opens the branch diff against base
                                            asks the model for the order and notes
                                            shows order, notes, description
                                            reads threads through the CLI
```

The CLI opens the editor. The editor makes the reading order itself, so the
last four lines also work with no CLI: open the branch diff in Zed
(`git: branch diff`), or run **changewalk: Review this branch** in VS Code or
Cursor.

## The hand-off

On `Enter`, the CLI checks the branch out, writes the change as JSON in the
temporary directory, and opens a review URL in the editor's own scheme:

| Editor | URL |
| --- | --- |
| Zed | `zed://git/review?…` |
| VS Code | `vscode://changewalk.changewalk/review?…` |
| Cursor | `cursor://changewalk.changewalk/review?…` |

The query has three values:

- `repo`: the clone (or worktree) the branch is checked out in.
- `base`: what to diff against, when it is not the default branch's merge base
  (for example, for a stacked change).
- `mr`: the path of the hand-off JSON.

The JSON uses GitLab's shape for both hosts. A pull request fills the same
fields: its number goes in `iid`, and its source and target branches go in the
branch fields. A `forge` field tells the editor which host to ask.

The hand-off carries a `schema` field (the format version, now `2`) and the
`cli` path of the changewalk binary. The URL names an `ack` file the editor
touches once it has opened the review. An editor refuses a `schema` it does
not know, and says which side to update.

## The reading order

Each editor asks the model for the reading order and notes, and caches them.
The logic is one crate, `guide/`: Zed compiles it in, and the VS Code and
Cursor extension loads it as WebAssembly. See
[design/guide.md](design/guide.md).

```
guide/ crate ──► says: run git …, ask the model …, read the cache …
     ▲                         │
     └── editor reports back ◄─┘      (Zed: review_guide.rs · extension: guide.ts)
```

The model gets the change's title and description from the hand-off. With no
hand-off it gets the diff alone.

When the diff changes under an open review, the editor makes the guide again
after the diff has held still for 20 s. The order is asked of the whole diff.
A file whose changed lines are the same keeps its reason and notes.

A **local branch** has no number. Its hand-off is marked `"local": true`, and
the editors do not ask the host about it.

## Reading each host

**GitLab.** One request per role: the merge requests you review (or are
assigned), and the ones you wrote. Then one GraphQL query per project for
approvals, line counts and comment counts.

**GitHub.** GitHub removes you from a pull request's reviewers when you submit
a review. A half-done review is the one most worth listing, so the list comes
from search (`review-requested:`, `reviewed-by:`, `author:`), not from the
reviewers. The bodies come from one listing of the open pull requests, plus one
request for each wanted number that the first hundred did not include.
Approval is the last review of each reviewer, so a `CHANGES_REQUESTED` or
`DISMISSED` after an `APPROVED` takes the approval back.

A GitHub Enterprise host is reached at `https://<host>/api/v3`.

## Who talks to the host

| Part | GitLab | GitHub |
| --- | --- | --- |
| CLI | `glab`'s token, or `GITLAB_TOKEN` | `gh`'s token, or `GITHUB_TOKEN` / `GH_TOKEN` |
| VS Code / Cursor extension | through the CLI | through the CLI |
| Zed patches | through the CLI | through the CLI |
