# The reading guide

The guide of a diff is the order to read its files in, the reason for each
file's place, and a few notes on its lines. Each editor makes it itself. So a
diff has a guide when you open it in the editor with no CLI.

The logic is written once, in the `guide/` crate:

```
                 guide/  (Rust, no input or output)
                 prompts · git steps · reply parsing · model rules · cache name
                 · what a changed diff keeps · when to ask again
                    │                                   │
        compiled in │                                   │ built to WebAssembly
                    ▼                                   ▼
   Zed  crates/git_ui/src/review_guide.rs      VS Code and Cursor  src/guide.ts
        runs programs, posts, reads files           runs programs, posts, reads files
```

The CLI has no part in it. It also uses the crate, but only for the rules of
a model call, which its reply and summary drafts share.

## One crate, three editors

| Editor | How it gets the crate |
| --- | --- |
| Zed | `script/build-zed.sh` copies `guide/` into the build tree as `crates/changewalk_guide`. Patch 0020 only refers to it. |
| VS Code, Cursor | `npm run build` runs `cargo build --target wasm32-unknown-unknown` and puts `guide.wasm` beside the bundle. The module imports nothing. |

No editor holds a prompt, a parser, or the order of the steps.

## The exchange

The crate does no input or output. A `Job` tells the editor what to do next,
and the editor reports what came of it:

```
editor                                   Job
  │ step(start)                           │
  │ ────────────────────────────────────► │
  │            run: git merge-base main HEAD
  │ ◄──────────────────────────────────── │
  │ step(ran: code 0, stdout "abc123")    │
  │ ────────────────────────────────────► │
  │            run: git diff --name-status … abc123
  │ ◄──────────────────────────────────── │
  │              …                        │
  │            done: {guide_version, order}
  │ ◄──────────────────────────────────── │
```

What a `Job` asks for (`Next`), and the answer to each (`Event`):

| `Next` | The editor does | `Event` |
| --- | --- | --- |
| `run` | Runs a program (git, or `claude`). With `lines`, reports each output line as it comes. | `line`…, then `ran` |
| `find` | Looks for a program in a list of directories | `found` |
| `post` | Posts to the Anthropic API. Reports each line of a 200 reply as it comes. | `line`…, then `posted` |
| `read` | Reads a cache file | `text` |
| `write` | Writes a cache file | `wrote` |
| `more` | Keeps reporting lines | |
| `done` | Draws the guide. A `warning` says what is missing. `diff` names the diff. | |
| `fail` | Shows the message | |

An editor that cannot do a step reports `failed`. Each answer also has a
`show` list: the order as soon as the model gives it, then each file's notes
as the model writes them.

The whole exchange is JSON, so the WebAssembly side has three calls:
`guide_new`, `guide_step`, `guide_drop` (`guide/src/wasm.rs`).

## The steps

```
commit of the base ─► list files ─► each file's changed lines
      ─► the diff the editor shows a guide of? ── yes ─► done, no guide
      ─► cache hit? ── yes ─► done
             │ no
             ▼
         read the last guide of this review, keep what still holds
      ─► find a model ─► ask for the order ─► show it
                      ─► ask for the notes no file keeps ─► show each file's
                      ─► write the cache, and the last guide ─► done
```

- **Base.** The editor gives what its diff is against: a branch or a commit.
  The guide diffs from the merge base with `HEAD`, so later work on the
  target branch stays out of the prompts.
- **Files.** The diff is against the working tree, which is what the editor
  shows. The editor says if its diff also shows files git does not track.
- **Change.** The title and description go in the prompts when the editor has
  them (from the CLI's hand-off). A reading order in the description decides
  the order of the files it names; the explanations still come from the model.
- **Model.** `ANTHROPIC_API_KEY` first, else the `claude` command, found on
  the `PATH`, then in `~/.local/bin`, `~/.claude/local`, `/opt/homebrew/bin`
  and `/usr/local/bin`. `CHANGEWALK_MODEL` names the model;
  `CHANGEWALK_ORDER_MODEL` and `CHANGEWALK_NOTES_MODEL` name it for one call.
  A model that writes nothing for 180 s is given up.
- **No notes.** If only the notes fail, the order is shown with a warning, and
  the guide is not cached.

## The cache

Every editor reads and writes the same files:

```
<user cache dir>/changewalk/review/guide-<hash>.json    the guide of one diff
<user cache dir>/changewalk/review/last-<hash>.json     the last guide of one review
```

The hash of a `guide-` file is of the guide version and both prompts, so it
names what the model is asked. The same diff and description give the same
file in any editor. A changed prompt, diff or description gives another. This
name is also the `diff` of a `done`.

The hash of a `last-` file is of the guide version, the clone's directory, and
the change's title and description. So it names the review and not the diff,
and it is found when the diff changed. The file holds the guide, and a digest
of what the prompts showed of each file.

This is the CLI's cache directory, so `changewalk --reset-cache` clears the
guides too.

## When the diff changes

A diff can change under an open review: new commits are pulled, or files are
edited. The editor then makes the guide again. The model is asked only for
what the change can have made wrong.

```
diff changes ─► holds still 20 s ─► new job, with the `diff` on screen as `shown`
   same diff                 ─► done, no guide            0 model calls
   a diff with a cached guide ─► done                      0 model calls
   another diff              ─► order of the whole diff    1 call
                               ─► notes of the changed files 1 call, or none
```

| Part of the guide | After a change |
| --- | --- |
| Order | Asked again of the whole diff, with the same prompt as a first guide. The place of a file depends on every other file. |
| Reason and notes of a file | Kept when the prompts show the same of the file as they did for the last guide: the same status, counts, lines and line numbers. |
| Reason and notes that name a file which changed or left the diff | Not kept. What they say of that file may no longer hold. |
| Notes of the other files | Asked again. The notes prompt shows the whole diff and ends with the list of files to write notes for. |

Example: a diff has `a.rs`, `b.rs` and `c.rs`, and `b.rs` gets one more line.
The order is asked for the three files. `a.rs` and `c.rs` keep their reasons
and notes. Notes are asked for `b.rs`. If a note on `c.rs` says "Called from
b.rs", notes are asked for `c.rs` too.

Both requests show the model the whole diff, so no answer is made from less
than a first guide is made from. The saving is the notes the model does not
write again.

**When.** The crate says how long to wait (`REFRESH_QUIET_SECS`,
`REFRESH_LATEST_SECS`): 20 s after the last change, and at the latest 120 s
after the first. Work in progress changes a diff many times, and one guide is
made for the diff at rest. Guides are made one at a time. An editor with no
guide on screen makes none.

| Editor | What tells it the diff changed | What it does with a new order |
| --- | --- | --- |
| Zed | The branch diff's file list, its base, a file's diff, or a save | Sorts the files again in place |
| VS Code, Cursor | A file of the working tree changes (not `.git`) | Redraws the reasons and notes, and offers to open the diff again: a diff tab cannot take a new file list |

A guide that is made again works unseen. If it fails, the editor logs why and
the guide on screen stays.

## The guide's JSON

```json
{"guide_version": 1, "order": [
  {"path": "src/a.rs", "reason": "Retries failed requests up to three times.",
   "notes": [{"line": 41, "text": "Stops after three failures."}]}
]}
```

`guide_version` identifies the rules a guide was made by. A cached guide of
another version is made again.

## Tests

- `cargo test -p changewalk-guide`: the logic, and whole exchanges with a
  scripted editor.
- `editors/vscode/src/test/guide.test.ts`: the WebAssembly build with real git
  and a fake `claude`.
- `review_guide.rs` in patch 0020: the same in Zed.
