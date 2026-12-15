# Zed

The Zed review is not a Zed extension, and cannot be one. It adds panels, a
multi-buffer diff, review threads under lines, new actions and a
`zed://git/review?…` URL handler. These change Zed's `editor`, `git_ui` and
`agent_ui` crates, which the extension API does not expose. So the changes are
compiled into the Zed app.

changewalk keeps these changes as a patch series on a pinned upstream Zed:

- `editors/zed-patches/UPSTREAM`: the upstream Zed ref (now `v1.31.0`).
- `editors/zed-patches/NNNN-*.patch`: the changes, in order, from
  `git format-patch`.

There is no separate Zed fork.

## Install

Build the app with `script/build-zed.sh` (see below). On macOS it installs as
**`Zed changewalk.app`** in `~/Applications` — a separate app beside your own
Zed, so your Zed is not replaced. It registers the `zed-changewalk://` URL
scheme and has its auto-updater off (patch 0015).

## Build from the patches

You need:

- `git` and a Rust toolchain (`rustup`, `cargo`) on your `PATH`.
- Xcode and its Metal toolchain. If the build fails with
  "missing Metal Toolchain", run this once:
  `xcodebuild -downloadComponent MetalToolchain`.

Then:

```sh
script/build-zed.sh
```

This script:

1. Reads the ref in `UPSTREAM`.
2. Clones upstream Zed at that ref into `~/.cache/changewalk/zed-build`
   (`ZED_BUILD_DIR` changes it). Later runs use the clone again.
3. Applies the patches with `git am`.
4. Copies `guide/` (the reading-order crate) into the tree as
   `crates/changewalk_guide`. Patch 0020 refers to it.
5. Runs Zed's bundler. On macOS this is `script/bundle-mac -i` (patch 0004 adds
   the `-i` mode). Patch 0015 makes it install as `Zed changewalk.app` in
   `~/Applications`, a separate app beside stock Zed, rather than over it.

To give the bundler other arguments: `script/build-zed.sh -- <args>`.

| Variable | Default | Purpose |
| --- | --- | --- |
| `ZED_BUILD_DIR` | `~/.cache/changewalk/zed-build` | Where to clone and build Zed |
| `ZED_UPSTREAM_URL` | `https://github.com/zed-industries/zed.git` | Upstream Zed remote |
| `ZED_REFERENCE_REPO` | (unset) | A local Zed clone, used only to make the first clone faster (`ZED_FORK_REPO` is also read) |

The scripts also build on Linux and FreeBSD (`bundle-linux`,
`bundle-freebsd`), but the changewalk CLI itself supports only macOS.

## Model access in Zed

Zed asks the model for the reading order and notes itself, when a branch diff
opens: from the changewalk CLI, or with the `git: branch diff` action and no
CLI. The model is reached the same way as on the command line —
`ANTHROPIC_API_KEY`, else the `claude` command (Claude Code) signed in.
changewalk passes `ANTHROPIC_API_KEY` through when it starts Zed; a Zed that is
already running keeps the environment it started with.

When the diff changes while it is open, Zed makes the order again after the
diff has held still for 20 s, and sorts the files again. Files whose changed
lines are the same keep their notes.

The logic is the `guide/` crate of this repository, which the build script
copies into the Zed tree. See [design/guide.md](design/guide.md).

The question thread then needs the Claude agent. Add it in Zed's agent panel,
or put this in Zed's settings:

```json
"agent_servers": { "claude-acp": { "type": "registry" } }
```

## Hosts

Zed reaches the host through the changewalk CLI, which handles both GitLab and
GitHub. So a GitHub pull request shows the same things as a GitLab merge
request: threads, approvals and verdicts included.

## Maintain the patches

See [CONTRIBUTING.md](../CONTRIBUTING.md#zed-patches) for how to change the
patches and move them onto a newer Zed.

## Licence

Zed's editor crates are GPL-3.0-or-later, so the patches carry GPL-3.0 code.
See [editors/zed-patches/NOTICE](../editors/zed-patches/NOTICE).
