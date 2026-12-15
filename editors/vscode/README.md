# changewalk for VS Code and Cursor

This extension shows a changewalk review in VS Code or Cursor. The `changewalk`
CLI picks the change, checks its branch out and opens the editor. The extension
shows the review, and asks the model for the reading order and notes.

You can also review with no CLI: **changewalk: Review this branch** opens the
branch that is checked out, diffed against the default branch, in reading
order.

One extension serves both editors. Cursor is a fork of VS Code and runs the same
`.vsix`. Only the launch scheme (`vscode://` or `cursor://`, both handled here)
and the registry it is published to are different.

## Install

```sh
code   --install-extension changewalk.changewalk   # VS Code (Marketplace)
cursor --install-extension changewalk.changewalk   # Cursor (Open VSX)
```

Or install a packaged `.vsix` from a release with
`code --install-extension changewalk-<version>.vsix` (or `cursor`).

To build it from source, see [Develop](#develop).

## What it shows

- The change as a multi-file diff, with the files in the model's reading order.
  The description, summary, reading order and notes are beside it.
- The model's notes on their lines, as read-only comment threads.
- The change's own threads on their lines. You can reply, resolve or reopen,
  and edit your own comments. A thread on a removed line is on the left side of
  the diff. Threads on the change itself are under the description.
- Draft comments on any changed line. **changewalk: Post the review, with a
  verdict** posts each draft on the head commit, posts an optional summary, and
  approves or requests changes. If the host cannot place a comment, the
  extension tells you and posts the rest. It does not give a verdict while a
  comment is not placed.
- Approvals, your reviewer standing and related issues.
- **changewalk: Mark the change as reviewed** records the tip commit, so a
  later visit can show only what changed since.

## Hosts

| | GitLab | GitHub |
| --- | --- | --- |
| Talks through | `glab` (`glab auth login`) | `gh` (`gh auth login`) |
| Threads | Reply, resolve, edit | Reply, resolve, edit. A comment on the pull request itself cannot be resolved. |
| Verdict | Approve, request changes | Approve, request changes. Taking one back dismisses your last review of that kind. |
| Related issues | Related issues | Issues the pull request closes |
| Pictures in the description | Project uploads are fetched through `glab` and drawn inline | Drawn from their links |

A [local branch](../../docs/local-branches.md) has no change on the host. It
opens with its commits as the description, and has no threads or verdicts.

## Reading order and notes

The extension asks the model when a review opens: `ANTHROPIC_API_KEY`, else
the `claude` command (Claude Code) signed in. The diff opens as soon as the
files have an order. The notes come in after, a file at a time. A guide is
cached, so the same diff opens at once the next time.

When files of the clone change while the review is open, the extension makes
the guide again after 20 s with no change. Files whose changed lines are the
same keep their notes. The reasons and notes are redrawn in place. If the
files or their order changed, a message offers to open the diff again.

The logic is the [`guide/`](../../guide) crate, which Zed uses too. The
extension loads it as WebAssembly (`out/guide.wasm`) and only does its input
and output (`src/guide.ts`). See
[docs/design/guide.md](../../docs/design/guide.md).

Set `changewalk.readingOrder` to `false` to open reviews without asking a
model.

## How it is launched

The CLI opens:

```
vscode://changewalk.changewalk/review?repo=<clone>&base=<ref>&mr=<hand-off.json>
```

- `repo`: the clone the change is checked out in.
- `base`: what to diff against. The CLI computes it for stacked changes.
- `mr`: the path of the hand-off JSON the CLI wrote (the change in GitLab's
  shape, with a `forge` field).

To open a hand-off by hand, run **changewalk: Open a review from a hand-off
file** from the Command Palette, and give it a hand-off JSON path.

## Develop

The build compiles the guide crate to WebAssembly, so it needs Rust with the
target: `rustup target add wasm32-unknown-unknown`.

```sh
npm ci
npm run build        # or: npm run watch
npm run typecheck
npm test             # unit tests
npm run test:integration   # in a downloaded VS Code
```

Press F5 in VS Code to start an Extension Development Host. `npm run package`
writes a `.vsix` (needs `@vscode/vsce`). Install it with
`code --install-extension changewalk-<version>.vsix` (or `cursor`).

Releases publish to the VS Code Marketplace and Open VSX (for Cursor) from CI
when a version tag is pushed; `npm run publish:ovsx` publishes to Open VSX by
hand (needs `ovsx`).
