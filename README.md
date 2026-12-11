<div align="center">

# changewalk

**Walk a GitLab or GitHub review in Zed, VS Code, or Cursor.**

[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue.svg)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-dea584.svg)](https://www.rust-lang.org)

<!--
  Demo: replace the line below with a GIF of the picker.
  Record with `vhs` (https://github.com/charmbracelet/vhs) or
  `asciinema` + `agg`, and save it to docs/demo.gif.
-->
<!-- ![changewalk picker](docs/demo.gif) -->

</div>

changewalk lists the merge and pull requests you review in your terminal. Pick
one, and its diff opens in your editor in a suggested reading order, with notes
and the description beside the files.

The editor makes the reading order itself. So you can also open a branch
straight in the editor, with no list: `git: branch diff` in changewalk's Zed,
or **changewalk: Review this branch** in VS Code and Cursor.

## Install

```sh
# Install script from the latest release:
curl -LsSf https://github.com/changewalk/changewalk/releases/latest/download/changewalk-installer.sh | sh
# or from source (any commit):
cargo install --git https://github.com/changewalk/changewalk changewalk
```

Then:

```sh
changewalk                      # first run: pick your host and editor
changewalk doctor               # check the editor integration and model access
```

The first run asks which host you review on and which editor you use. It then
offers to install the editor integration, or tells you how:

- **VS Code or Cursor**: the changewalk extension, from the VS Code Marketplace
  or Open VSX, or a packaged `.vsix` from a release.
- **Zed**: a patched Zed, installed as a separate app beside your own Zed with
  `script/build-zed.sh`. See [docs/zed.md](docs/zed.md).

To build from source instead, see [CONTRIBUTING.md](CONTRIBUTING.md).

## First run

```sh
cd ~/Repos/my-project
changewalk
```

Use the arrow keys to move, `Enter` to open a change in your editor, `h` for
help, and `q` to quit. To list from more than one clone, give the paths as
arguments or set `CHANGEWALK_REPOS` (colon-separated). See
[docs/usage.md](docs/usage.md).

## What each editor shows

|                                    | Zed · GitLab | Zed · GitHub | VS Code / Cursor · GitLab | VS Code / Cursor · GitHub |
| ---------------------------------- | :----------: | :----------: | :-----------------------: | :-----------------------: |
| Reading order and notes            | ✓            | ✓            | ✓                         | ✓                         |
| Description                        | ✓            | ✓            | ✓                         | ✓                         |
| Approvals and related issues       | ✓            | ✓            | ✓                         | ✓                         |
| Review threads (read, reply, resolve) | ✓         | ✓            | ✓                         | ✓                         |
| Post comments and a verdict        | ✓            | ✓            | ✓                         | ✓                         |
| [Local branches](docs/local-branches.md) | ✓      | ✓            | ✓                         | ✓                         |

Every editor reaches the host through the changewalk CLI, which handles both
GitLab and GitHub, so the two hosts show the same things. A local branch has
no change on the host, so it has no threads or verdicts in any editor.

## Requirements

- **macOS.** changewalk uses `open`, `pgrep` and macOS app bundles. Other
  systems are not supported yet.
- **Host access.** For GitLab, `glab` logged in (`glab auth login`). For
  GitHub, `gh` logged in (`gh auth login`). The CLI also accepts
  `GITLAB_TOKEN`, or `GITHUB_TOKEN` / `GH_TOKEN`, but the editors use `glab`
  and `gh`.
- **Model access (optional).** For the reading order and notes: an
  `ANTHROPIC_API_KEY`, or the `claude` command (Claude Code) signed in. The
  editor asks the model. Without either, the diff still opens, without a
  suggested order or notes.

## Docs

- [Usage](docs/usage.md): keys, list columns, how a refresh works
- [Local branches](docs/local-branches.md): review your own work before you push a change
- [Configuration](docs/configuration.md): config file, environment variables, reset
- [How it works](docs/how-it-works.md): the hand-off to the editor, the reading order, and how each host is read
- [Zed](docs/zed.md): build Zed with the review patches
- [Troubleshooting](docs/troubleshooting.md): common failures and fixes
- [Contributing](CONTRIBUTING.md)

## Licence

[MIT](LICENSE). The Zed patches in `editors/zed-patches/` change GPL-3.0 Zed
source; see [editors/zed-patches/NOTICE](editors/zed-patches/NOTICE).
