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
                                            shows order, notes, description
                                            reads threads through glab / gh
```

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

The hand-off carries a `schema` field (the format version, now `1`), the `cli`
path of the changewalk binary so the editor can call back into the engine, and
an `ack` file the editor touches once it has opened the review. An editor
refuses a `schema` it does not know, and says which side to update.

The reading order and notes go in the `review` field. Every editor reads them
from the hand-off; an editor that runs no review of its own (VS Code, Cursor)
has them made then, from the order cache or the model, so it never calls a
model directly. **Zed** reads the `review` too, and when there is none it asks
the engine (`changewalk review`) — it no longer reaches the model or the host
itself. The CLI warms the cache on a refresh, so the order shows at once.

A **local branch** has no number. Zed asks the host about a change by its
number, so Zed gets no hand-off file for one: only `repo` and `base`. VS Code
and Cursor get the file, marked `"local": true`, and do not ask the host.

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
| VS Code / Cursor extension | `glab` | `gh` |
| Zed patches | `glab` | none |
