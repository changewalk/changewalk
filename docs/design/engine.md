# The engine boundary

The `changewalk` binary is the engine for the host. Editors call it for
everything that touches GitLab or GitHub, and for the reply and summary
drafts. The reading order is not the engine's: each editor makes it itself,
from one shared crate. See [guide.md](guide.md).

```
                 hand-off (file)                           changewalk <subcommand> --json [--stream]
changewalk TUI ─────────────────────► Zed / VS Code / Cursor ──────────────────────────────────────► changewalk
   │  writes: the change            reading order: guide crate, in the editor                          │
   └─ GitLab + GitHub client, tokens, drafts' prompts ◄────────────────────────────────────────────────┘
```

One place each for:

| Concern | Lives in |
| --- | --- |
| Host auth (`GITLAB_TOKEN`, `GITHUB_TOKEN`/`GH_TOKEN`, else `glab`/`gh` login) | `cli/src/forge.rs` (`token_from_env_or_cli`) |
| GitLab + GitHub review API (threads, replies, verdicts, uploads, placement) | `cli/src/engine/` |
| Reading order and notes: prompts, git steps, parsing, cache name | `guide/` |
| The rules of a model call (which model, the `claude` command line, the API request, reading the stream) | `guide/src/model.rs` |
| The drafts' prompts (reply, general reply, summary) | `cli/src/engine/ask.rs`, `cli/src/*_prompt.txt` |

No editor holds a prompt, a host client, or a cache key of its own.

## The hand-off

The CLI writes a new `$TMPDIR/changewalk/review-<pid>-<time>.json` for each
launch, readable only by the user, so two open reviews never share one, and
opens `<scheme>://…/review?repo=<dir>&base=<ref>&mr=<file>`. The scheme
is `zed-changewalk` for changewalk's Zed (its own app, beside a stock Zed),
and `vscode` or `cursor` for the extension.

```jsonc
{
  "schema": 2,                       // the version handshake, below
  "cli": "/opt/homebrew/bin/changewalk", // ignored: editors find the installed CLI themselves
  "iid": 42, "title": "…", "description": "…", "author": {"name": "…", "username": "…"},
  "source_branch": "feature", "target_branch": "main",
  "web_url": "https://gitlab.example/group/project/-/merge_requests/42",
  "forge": "gitlab",                 // or "github"
  "repo": "/path/to/clone",          // the worktree the branch is checked out in
  "local": false,                    // a branch with no change on the host yet
  "diff_refs": {"base_sha": "…", "head_sha": "…", "start_sha": "…"},
  "review_base_sha": "…",            // the merge base the diff and the notes both use
  "approved_by": [], "user_has_approved": false, "additions": 0, "deletions": 0
}
```

The change fields keep GitLab's shape; a pull request is carried in it.

The hand-off is not trusted. Editors run the `changewalk` they find on `PATH`
or in `~/.local/bin`, `~/.cargo/bin`, `/opt/homebrew/bin` or `/usr/local/bin`,
not a path in the file. The engine talks only to the clone's `origin` host,
and refuses a hand-off whose `web_url` is not that change's page. A verdict
names `diff_refs.head_sha`, and is refused when the checkout or the host has
moved past it.

The hand-off has no reading order. The editor makes it, with the `title` and
`description` from the hand-off in the prompts ([guide.md](guide.md)).

When the CLI launches a Zed that is not running yet, it passes
`ANTHROPIC_API_KEY` to it with `open --env`: a Zed started from the Dock has
no shell environment. Nothing else is passed. VS Code and Cursor read the
shell's environment themselves.

### Version handshake

- Schema 2 has no `review` field and no `review` subcommand. Schema 1 had
  both: the CLI made the reading order.
- An editor reads `schema` first. It accepts only the schemas it knows (now
  `1` and `2`; it does not read a schema 1 `review`). Otherwise it refuses,
  and says which side to update:
  - no `schema`: "This hand-off was written by an older changewalk CLI.
    Update the CLI, then open the review again."
  - a higher `schema`: "This hand-off uses schema N; this extension (or this
    Zed) reads schema 1, 2." VS Code says to update the extension; Zed says
    to rebuild changewalk's Zed.
- The subcommands read the same file (`--handoff`) and refuse a schema they
  do not know with error code `schema`. They read schema 1 too: the change in
  it is the same.
- An editor from before schema 2 refuses a schema 2 hand-off. That is on
  purpose: it would ask for `changewalk review`, which is gone.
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

`ask` takes `--stream`. stdout is then JSON lines, each written as soon as it
is known, and the last line is the same document the subcommand gives
without `--stream`, or the error JSON:

```
$ changewalk ask general-reply --handoff 42.json --stream < context.json
{"delta":"Fair "}
{"delta":"point."}
{"text":"Fair point."}
```

A reader takes each line, acts on `delta`, and stops at the line holding
`text` (done) or `error` (failed).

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

The rules are in `guide/src/model.rs`, for the editors' reading order and the
CLI's drafts alike:

- `ANTHROPIC_API_KEY` first, else the `claude` command (Claude Code) on the
  account it is signed in with.
- `claude` is looked up on the PATH, then in `~/.local/bin`,
  `~/.claude/local`, `/opt/homebrew/bin`, and `/usr/local/bin`, because an
  editor started from the Dock has a short PATH.
- One default model, `claude-sonnet-5-5`. `CHANGEWALK_MODEL` overrides it;
  `CHANGEWALK_ORDER_MODEL` and `CHANGEWALK_NOTES_MODEL` override the two
  calls of the reading order.
- Every reply streams: the API's server-sent events, or `claude`'s
  `stream-json`. One timeout: a model that writes nothing for 180 s is
  given up.
- A `claude` that fails says why from its stderr; "unknown option" adds a
  hint to run `claude update`, a sign-in problem a hint to sign in.

Who runs the call differs: `cli/src/model.rs` for the drafts, each editor for
the reading order.

The engine subcommands also add those usual install directories to their
own PATH, so `git`, `glab` and `gh` are found when an editor launched from
the Dock runs them.

## VS Code and Cursor

The extension's `ReviewBackend` (`editors/vscode/src/backend.ts`) is one
class that runs `<installed cli> <subcommand> --handoff <file> --json`
(`engine.ts`). It keeps what is rendering: the diff, the comment threads,
the description panel, and the picture cache on disk. `guide.ts` makes the
reading order.

**changewalk: Review this branch** opens the checked-out branch with no CLI
and no hand-off: its diff against the default branch, as a local branch.

## Zed

Zed is changewalk's own app (scheme `zed-changewalk`, patch 0015):

- It reads the hand-off (refusing an unknown `schema`) and shows the change.
- Every host call runs the CLI: `threads`, `standing`, `issues`, `reply`,
  `resolve`, `edit-note`, `start-thread`, `comment`, `post`, `approve`,
  `request-changes`, `uploads`, `upload`. So GitHub pull requests can be
  reviewed in Zed too (`crates/git_ui/src/review_host.rs`).
- The reply, general reply and summary drafts run `changewalk ask --stream`
  and fill their boxes as the model writes.
- The reading order is made in Zed (`review_guide.rs`, patch 0020): the order
  lands first, then each file's notes as the model writes them. The branch
  diff action (`git: branch diff`) asks for one too, with no CLI.
- Its `git/review` URL handler writes the `ack` file.

## The guide cache

The editors cache each guide in the CLI's cache directory, at
`<user cache dir>/changewalk/review/guide-<hash>.json`, so
`changewalk --reset-cache` clears it too. See [guide.md](guide.md#the-cache).
