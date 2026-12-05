# Configuration

## The config file

The first run asks two questions and saves the answers in
`~/.config/changewalk/config.json` (or `$XDG_CONFIG_HOME/changewalk/config.json`):

- **Host**: GitLab or GitHub. This is only a default, for a clone whose remote
  names neither host (for example self-hosted GitLab or GitHub Enterprise). A
  remote that contains `gitlab` or `github` is always read as that host. A mixed
  set of clones needs no more setup.
- **Editor**: Zed, VS Code or Cursor, and the app bundle that onboarding found.
  Onboarding looks in `/Applications` and `~/Applications`.

`changewalk --onboard` asks again. The help menu (`h`) also changes both; see
[usage.md](usage.md#keys).

## Command-line options

| Option | Purpose |
| --- | --- |
| `[REPOS]...` | Clones to list from |
| `--assignee` | List changes assigned to you, not ones you review |
| `--open <NUMBER>` | Open this change in the editor, with no list |
| `--warm <NUMBER>` | Write Zed's reading order for this change, then exit |
| `--app <PATH>` | The editor app bundle to open, instead of the saved one |
| `--onboard` | Ask the two questions again, then exit |
| `--reset-config` | Forget the saved host and editor, then exit |
| `--reset-cache` | Clear the cache, then exit |
| `--yes`, `-y` | Answer yes to the reset confirmation |

`--app` is the current name; `--zed-app` still works as a hidden alias.
`changewalk doctor` checks git, the repositories, the host login, the editor
and its integration, and model access (`changewalk doctor --help`).

## Environment variables

| Variable | Purpose |
| --- | --- |
| `CHANGEWALK_REPOS` | Colon-separated clones to list, when no paths are given |
| `CHANGEWALK_APP` | The editor app bundle, the same as `--app` |
| `CHANGEWALK_LOCAL_DAYS` | Days back a local branch counts as worked on (default 14; `0` lists none) |
| `CHANGEWALK_WARM_COUNT` | How many top reviews to write Zed's order for on a refresh (default 5) |
| `CHANGEWALK_ORDER_MODEL` | Model for the reading order (default `claude-sonnet-5-5`) |
| `CHANGEWALK_NOTES_MODEL` | Model for the notes (default `claude-sonnet-5-5`) |
| `ANTHROPIC_API_KEY` | Anthropic API key. Without it, changewalk uses the `claude` command. |
| `GITLAB_TOKEN` | GitLab token, if you do not use `glab`. Sent only to `GITLAB_HOST` (default `gitlab.com`) |
| `GITHUB_TOKEN`, `GH_TOKEN` | GitHub token, if you do not use `gh`. Sent only to `GH_HOST` (default `github.com`) |
| `GITLAB_HOST`, `GH_HOST` | The one host the token above belongs to. Other hosts use `glab` or `gh` |

`CHANGEWALK_APP` replaces the old `ZED_APP`, and `CHANGEWALK_REPOS` replaces
the old `DIFFWALK_REPOS` and `ZED_REVIEW_REPOS`, which are no longer read.

The token variables are for the CLI only. The editor integrations call `glab`
and `gh`, so log those in too.

## Model access

changewalk asks a model for the reading order and notes. It finds one in this
order:

1. `ANTHROPIC_API_KEY` is set: it calls the Anthropic API, billed to that key.
2. The `claude` command (Claude Code) is on the `PATH`: it runs `claude`,
   billed to the account it is signed in with. A subscription or a company
   sign-in needs no key.
3. Neither: no order and no notes. The review still opens.

Zed asks the model itself, in the same order. A key saved in Zed's agent
settings also works. When changewalk starts Zed, it passes `ANTHROPIC_API_KEY`
to it. If Zed is already running, it keeps the environment it started with.

The question thread in Zed needs an agent. Without an API key, add the Claude
agent in Zed's agent panel, or put this in Zed's settings:

```json
"agent_servers": { "claude-acp": { "type": "registry" } }
```

## Start again

```sh
changewalk --reset-config   # forget the host and editor; the next run onboards again
changewalk --reset-cache    # clear cached lists, usernames and the last-opened mark
```

You can give both together. Each lists what it will delete and asks first.
`--yes` answers for you. With no terminal, nothing is deleted unless you pass
`--yes`.

## Files

| Path | Holds |
| --- | --- |
| `~/.config/changewalk/config.json` | Host and editor |
| `~/Library/Caches/changewalk/` | Cached lists, usernames, last-opened mark, fetch stamps |
| `~/Library/Application Support/Zed/review_cache/` | Reading orders for Zed |
| The temporary directory | Hand-off files for the editor |
