# The reading guide

The guide of a diff is the order to read its files in, the reason for each
file's place, and a few notes on its lines. Each editor makes it itself. So a
diff has a guide when you open it in the editor with no CLI.

The logic is written once, in the `guide/` crate:

```
                 guide/  (Rust, no input or output)
                 prompts · git steps · reply parsing · model rules · cache name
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
| `read` | Reads the cache file | `text` |
| `write` | Writes the cache file | `wrote` |
| `more` | Keeps reporting lines | |
| `done` | Draws the guide. A `warning` says what is missing. | |
| `fail` | Shows the message | |

An editor that cannot do a step reports `failed`. Each answer also has a
`show` list: the order as soon as the model gives it, then each file's notes
as the model writes them.

The whole exchange is JSON, so the WebAssembly side has three calls:
`guide_new`, `guide_step`, `guide_drop` (`guide/src/wasm.rs`).

## The steps

```
commit of the base ─► list files ─► each file's changed lines
      ─► cache hit? ── yes ─► done
             │ no
             ▼
         find a model ─► ask for the order ─► show it
                      ─► ask for the notes ─► show each file's as it comes
                      ─► write the cache ─► done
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
<user cache dir>/changewalk/review/guide-<hash>.json
```

The hash is of the guide version and both prompts, so it names what the model
is asked. The same diff and description give the same file in any editor. A
changed prompt, diff or description gives another.

This is the CLI's cache directory, so `changewalk --reset-cache` clears the
guides too.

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
