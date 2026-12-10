# The engine boundary

The `changewalk` binary is the one engine. Editors render what it gives them
and call it for everything that touches a host, a model, or the review cache.

```
                 hand-off v1 (file)                        changewalk <subcommand> --json [--stream]
changewalk TUI ─────────────────────► Zed / VS Code / Cursor ──────────────────────────────────────► changewalk
   │  writes: change + review                     render only                                          │
   └─ GitLab + GitHub client, tokens, model access, prompts, review cache ◄────────────────────────────┘
```

One place each for:

| Concern | Lives in |
| --- | --- |
| Host auth (`GITLAB_TOKEN`, `GITHUB_TOKEN`/`GH_TOKEN`, else `glab`/`gh` login) | `cli/src/forge.rs` (`token_from_env_or_cli`) |
| GitLab + GitHub review API (threads, replies, verdicts, uploads, placement) | `cli/src/engine/` |
| Model access (`ANTHROPIC_API_KEY`, else the `claude` command), streaming | `cli/src/model.rs` |
| Prompts, excerpts, parsing, review cache | `cli/src/warm.rs`, `cli/src/engine/ask.rs`, `cli/src/*_prompt.txt` |

No editor holds a prompt, a model call, a host client, or a cache key.

## Hand-off v1

The CLI writes a new `$TMPDIR/changewalk/review-<pid>-<time>.json` for each
launch, readable only by the user, so two open reviews never share one, and
opens `<scheme>://…/review?repo=<dir>&base=<ref>&mr=<file>`. The scheme
is `zed-changewalk` for changewalk's Zed (its own app, beside a stock Zed),
and `vscode` or `cursor` for the extension.

```jsonc
{
  "schema": 1,                       // the version handshake, below
  "cli": "/opt/homebrew/bin/changewalk", // ignored: editors find the installed CLI themselves
  "iid": 42, "title": "…", "description": "…", "author": {"name": "…", "username": "…"},
  "source_branch": "feature", "target_branch": "main",
  "web_url": "https://gitlab.example/group/project/-/merge_requests/42",
  "forge": "gitlab",                 // or "github"
  "repo": "/path/to/clone",          // the worktree the branch is checked out in
  "local": false,                    // a branch with no change on the host yet
  "diff_refs": {"base_sha": "…", "head_sha": "…", "start_sha": "…"},
  "review_base_sha": "…",            // the merge base the diff and the notes both use
  "approved_by": [], "user_has_approved": false, "additions": 0, "deletions": 0,
  "review": {"guide_version": 1, "order": [{"path": "src/a.rs", "reason": "…", "notes": [{"line": 3, "text": "…"}]}]}
  // "review" is null when no order is cached and none was made
}
```

The change fields keep GitLab's shape; a pull request is carried in it.

The hand-off is not trusted. Editors run the `changewalk` they find on `PATH`
or in `~/.local/bin`, `~/.cargo/bin`, `/opt/homebrew/bin` or `/usr/local/bin`,
not a path in the file. The engine talks only to the clone's `origin` host,
and refuses a hand-off whose `web_url` is not that change's page. A verdict
names `diff_refs.head_sha`, and is refused when the checkout or the host has
moved past it.

`review` is in every hand-off, for every editor:

- VS Code and Cursor: the CLI makes it at launch when a model is reachable.
- Zed: the cached one only, so the launch does not wait for a model. When it
  is null, Zed runs `changewalk review --stream` and draws the order, then
  each file's notes, as they arrive.

When the CLI launches a Zed that is not running yet, it passes
`ANTHROPIC_API_KEY` to it with `open --env`: Zed runs the CLI as a child, and
a Zed started from the Dock has no shell environment. Nothing else is passed.

`guide_version` identifies the guide generation rules. Zed regenerates guides
from hand-offs without version 1, while keeping the review target. The CLI cache
key includes this version and both prompts so changed instructions take effect.
An author's reading list controls file order only; explanations come from the model.
The comparison starts at the branch's merge base, as in the editor, so later
changes on the target branch do not enter the prompts.

### Version handshake

- An editor reads `schema` first. It accepts only the schemas it knows (now
  `1`). Otherwise it refuses, and says which side to update:
  - no `schema`: "This hand-off was written by an older changewalk CLI.
    Update the CLI, then open the review again."
  - a higher `schema`: "This hand-off uses schema N; this extension (or this
    Zed) reads schema 1." VS Code says to update the extension; Zed says to
    rebuild changewalk's Zed.
- The subcommands read the same file (`--handoff`) and refuse a schema they
  do not know with error code `schema`.
- The editor calls the binary named in `cli`, which is the binary that
  wrote the hand-off. So the subcommand protocol and the hand-off always
  come from one version, and the hand-off's `schema` covers both. A breaking
  change to either bumps `schema`.

### Acknowledgement

A review URL may carry `ack=<file>`. The editor writes that empty file once
it has parsed the URL, so the CLI knows the review was picked up. Both the
extension and Zed write it only when it is an absolute `ack-…` file directly
in a `changewalk` directory, since a URL can come from anywhere.

## Subcommands

Every engine subcommand:

- takes `--handoff <file>` (the hand-off v1 file). That names the host, the
  project, the change, and the clone. `--repo <dir>` overrides the clone.
- reads a body, when it needs one, as JSON on stdin, so that newlines,
  quotes and long text survive.
- writes one JSON document to stdout: pretty by default, one line with
  `--json`. Editors always pass `--json`.
- exits 0 on success, 1 on failure with the error JSON below on stdout.

| Subcommand | stdin | stdout |
| --- | --- | --- |
| `review [--cached] [--stream]` | – | `{"review": {"guide_version": 1, "order": [...]} \| null}` (makes one with the model unless `--cached`) |
| `threads` | – | `{"on_lines": [Thread], "on_change": [Thread]}` |
| `standing` | – | `{"user_name": "Ada", "approved_by": ["Bo"], "user_has_approved": false, "reviewer_state": "unreviewed\|reviewed\|requested_changes\|approved"}` |
| `issues` | – | `{"issues": [{"iid": 7, "title": "…", "web_url": "…", "description": "…"}]}` |
| `reply --thread <id>` | `{"body": "…"}` | `{"note": Note}` (as the host stored it) |
| `resolve --thread <id> [--reopen]` | – | `{"ok": true}` |
| `edit-note --thread <id> --note <id>` | `{"body": "…"}` | `{"ok": true}` |
| `start-thread` | `{"body": "…"}` | `{"thread": Thread}` (as the host stored it) |
| `comment` | `{"body": "…"}` | `{"ok": true}` (a plain comment; how a summary is posted) |
| `post` | `{"drafts": [{"id": "d1", "path": "a.rs", "start_line": 3, "line": 4, "body": "…"}]}` | `{"posted": [{"id": "d1", "thread_id": "…", "note_id": 9}], "failed": [{"id": "d2", "error": "…"}]}` |
| `approve [--withdraw]` | – | `{"ok": true}` |
| `request-changes [--withdraw]` | `{"body": "…"}` (optional) | `{"ok": true}` |
| `uploads` | – | `{"uploads": [{"key": "/uploads/<secret>/<name>", "file_name": "…", "cache_name": "…"}]}` (pictures only) |
| `upload --key <key> --out <file>` | – | `{"path": "<file>"}` |
| `ask <reply\|general-reply\|summary> [--stream]` | see below | `{"text": "…"}` |

`user_name` is how the user appears in threads (the name on GitLab, the
login on GitHub), so a drafted reply knows which side it writes for.

`Thread` and `Note`:

```json
{"id": "abc", "path": "src/a.rs", "start_line": 10, "line": 12, "old_side": false,
 "resolved": false, "resolvable": true, "head_sha": "…", "created_at": "…",
 "notes": [{"id": 1, "author": "Ada", "body": "…", "created_at": "…"}]}
```

`path`, `line` and `start_line` are absent on a thread about the change as
a whole; `head_sha` only when the host says. On GitHub a thread id is the
GraphQL node id of a review thread, `issue:<id>` for a comment on the pull
request, or `comment:<id>` for a review comment just posted (GitHub's reply
to a new comment does not name its thread; the next `threads` gives the node
id). The engine finds where each write goes from the id, so editors keep no
routing table.

`post` places each draft on the change's own diff before it posts it: the
line on disk is mapped onto `head_sha`, then looked up in the
`base_sha..head_sha` diff. GitLab gets a position with line codes; GitHub
gets a right-side line. A draft that cannot be placed, or that the host
refuses, is in `failed` with the reason; the rest still post.

A draft on lines the change removed names them as `old_start_line` and
`old_line`, in place of `start_line` and `line`:

```json
{"id": "d2", "path": "a.rs", "old_start_line": 7, "old_line": 8, "body": "…"}
```

These lines count in the old text the editor showed, which it took from
`review_base_sha`. They are mapped onto `base_sha` and go to the old side:
GitLab gets `old_line`, GitHub a left-side line. The fields have names of
their own so that a CLI from before them refuses the draft; it would read a
flag beside `line` as a line of the new file.

`ask` builds the prompt from the CLI's own prompt files and returns the
model's text:

- `reply`: `{"context": "Title…", "path": "a.rs", "code": "…", "own_name": "Ada", "notes": [{"author": "…", "body": "…"}]}`
- `general-reply`: the same without `path` and `code`.
- `summary`: `{"context": "…", "comments": [{"path": "a.rs", "line": 3, "text": "…"}]}`

A local branch (`"local": true`) has no change on a host: the read
subcommands return empty results, and the write subcommands fail with code
`local`.

### Streaming

`review` and `ask` take `--stream`. stdout is then JSON lines, each written
as soon as it is known, and the last line is the same document the
subcommand gives without `--stream`, or the error JSON:

```
$ changewalk review --handoff 42.json --stream
{"guide_version":1,"order":[{"path":"b.rs","reason":"Retries failed requests up to three times.","notes":[]},{"path":"a.rs","reason":"…","notes":[]}]}
{"notes":{"path":"a.rs","notes":[{"line":1,"text":"…"}]}}
{"notes":{"path":"b.rs","notes":[{"line":4,"text":"…"}]}}
{"review":{"guide_version":1,"order":[…every entry with its notes…]}}

$ changewalk ask general-reply --handoff 42.json --stream < context.json
{"delta":"Fair "}
{"delta":"point."}
{"text":"Fair point."}
```

A reader takes each line, acts on `order`, `notes` or `delta`, and stops at
the line holding `review` or `text` (done) or `error` (failed). A cached
order streams nothing but the last line.

### Errors

```json
{"error": {"code": "auth", "message": "no GitLab token for gitlab.example", "hint": "Run `glab auth login`, or set GITLAB_TOKEN."}}
```

`code` is for the editor to act on; `message` and `hint` are for people.

| `code` | When |
| --- | --- |
| `usage` | bad arguments or stdin |
| `handoff` | the hand-off file is missing or is not JSON |
| `schema` | the hand-off's schema is not one this binary reads |
| `local` | a write on a local branch, which has no change on the host |
| `auth` | no token, or the host refused it (401, 403) |
| `not_found` | the host has no such change, thread, or upload (404) |
| `host` | any other refusal by the host (4xx/5xx) |
| `network` | the host or the model could not be reached |
| `git` | a git command failed |
| `model_unavailable` | no `ANTHROPIC_API_KEY` and no `claude` command |
| `model` | the model replied with an error, or with nothing usable |
| `internal` | anything else |

## Model access

One module, `cli/src/model.rs`:

- `ANTHROPIC_API_KEY` first, else the `claude` command (Claude Code) on the
  account it is signed in with.
- `claude` is looked up on the PATH, then in `~/.local/bin`,
  `~/.claude/local`, `/opt/homebrew/bin`, and `/usr/local/bin`, because an
  editor started from the Dock runs the CLI with a short PATH.
- One default model, `claude-sonnet-5-5`. `CHANGEWALK_MODEL` overrides it;
  `CHANGEWALK_ORDER_MODEL` and `CHANGEWALK_NOTES_MODEL` still override the
  two review calls.
- Every reply streams: the API's server-sent events, or `claude`'s
  `stream-json`. One timeout: a model that writes nothing for 180 s is
  given up.
- A `claude` that fails says why from its stderr; "unknown option" adds a
  hint to run `claude update`, a sign-in problem a hint to sign in.

The engine subcommands also add those usual install directories to their
own PATH, so `git`, `glab` and `gh` are found when an editor launched from
the Dock runs them.

## VS Code and Cursor

The extension's `ReviewBackend` (`editors/vscode/src/backend.ts`) is one
class that runs `<hand-off cli> <subcommand> --handoff <file> --json`
(`engine.ts`). It keeps what is rendering: the diff, the comment threads,
the description panel, and the picture cache on disk.

## Zed

Zed is changewalk's own app ("Zed changewalk.app", scheme `zed-changewalk`,
patch 0015). Patch 0014 makes it a view of the engine:

- It reads the hand-off (refusing an unknown `schema`), keeps the `cli` it
  names, and applies `review` once the diff's files have loaded. With no
  `review`, it runs `changewalk review --stream`: the order lands first,
  then each file's notes as the model writes them.
- Every host call runs the CLI: `threads`, `standing`, `issues`, `reply`,
  `resolve`, `edit-note`, `start-thread`, `comment`, `post`, `approve`,
  `request-changes`, `uploads`, `upload`. So GitHub pull requests can be
  reviewed in Zed too. `crates/git_ui/src/gitlab_review.rs` became
  `review_host.rs`, a client of the CLI.
- The reply, general reply and summary drafts run `changewalk ask --stream`
  and fill their boxes as the model writes.
- Its `git/review` URL handler writes the `ack` file.

What it removed from the earlier patches: the five prompt files and their
builders, the excerpts and parsing in `review_order.rs` (which keeps only
the order types, reading the CLI's JSON, and the note links), the order
cache in `review_cache.rs` (which keeps the last-reviewed commit and the
picture cache), patch 0013's `review_model.rs` (Zed's own providers and the
`claude` command), `glab`, comment placement, and the upload parsing.
Patch 0013's change to the agent panel stays: it is Zed's own chat agent,
not the review.

The series is 15 patches: 0001–0013 as before, 0014 the engine change,
0015 the separate app. Folding 0014 into the earlier patches would shrink
the series but touches every one of them; it is left as one patch on top.

## The review cache

The CLI caches each reading order at
`<user cache dir>/changewalk/review/order-<sha1(work_dir\nbase\nhead)>.json`,
beside its other caches, so `changewalk --reset-cache` clears it too. No
editor reads it.
