# Troubleshooting

Start with:

```sh
changewalk doctor
```

It checks the host CLIs and their logins, the editor and its integration, and
model access. Each check shows `✓` pass, `✗` fail, `–` skipped, or `!` a
warning, with a one-line fix. Onboarding runs these same checks on the first
run.

## The list is empty or does not load

- **No token.** Run `glab auth login` or `gh auth login`, or set `GITLAB_TOKEN`,
  or `GITHUB_TOKEN` / `GH_TOKEN`.
- **Wrong host for a self-hosted remote.** A remote that names neither
  `gitlab` nor `github` uses the host you chose at onboarding. Change it in the
  help menu (`h`), or run `changewalk --onboard`.
- **Old list.** At start, the list comes from the cache. Press `r` to refresh.
  If the cache seems wrong, run `changewalk --reset-cache`.
- **Repository does not exist.** Check the paths you gave, and
  `CHANGEWALK_REPOS`. Use `:` between paths.

## Enter does nothing, or the wrong editor opens

- **The app was not found.** Onboarding looks in `/Applications` and
  `~/Applications`. Pass `--app <path>` or set `CHANGEWALK_APP`.
- **The extension is not installed** (VS Code, Cursor). The editor opens but
  shows no review. Install the changewalk extension.
- **Zed opens but shows no review.** The Zed you opened has no changewalk
  patches. See [zed.md](zed.md).

## The branch is not checked out

- **"uncommitted changes; commit or stash them first".** The clone has
  uncommitted work on another branch. Commit or stash it, or open the review
  from the worktree that holds that branch.
- **"has diverged … and was left alone".** You committed on your local copy of
  the branch. changewalk does not move it. Reset or rebase it yourself if you
  want the author's version.

## No reading order or notes

- **No model access.** Set `ANTHROPIC_API_KEY`, or install the `claude` command
  and sign in. Run `claude` once in a terminal to check.
- **Zed was already running.** A running Zed keeps the environment it started
  with, so it does not get the key. Quit Zed, then open the review again. Or
  save a key in Zed's agent settings.
- **VS Code or Cursor does not see the key or `claude`.** The extension reads
  the editor's environment. Start the editor again after you change your
  shell profile. Check that `changewalk.readingOrder` is on.
- **An old editor build.** An extension or a Zed from before the editors made
  the order refuses the hand-off and says so. Update the extension, or run
  `script/build-zed.sh` again.

## The question thread in Zed does not answer

Without an API key, the thread needs the Claude agent. Add it in Zed's agent
panel, or put this in Zed's settings:

```json
"agent_servers": { "claude-acp": { "type": "registry" } }
```

## No threads in Zed on GitHub

This is expected. Zed talks to the host only through `glab`. Use VS Code or
Cursor for GitHub threads and verdicts.

## The Zed build fails

- **"missing Metal Toolchain".** Run
  `xcodebuild -downloadComponent MetalToolchain` once.
- **`git am` fails.** The patches do not apply onto the ref in `UPSTREAM`. Run
  `script/check-zed-patches.sh` to see where. See
  [CONTRIBUTING.md](../CONTRIBUTING.md#zed-patches).

## Start again

```sh
changewalk --reset-config --reset-cache
```

The next run asks the onboarding questions again and fetches fresh lists.

## Report a bug

Open an issue with the output of `changewalk doctor`.
