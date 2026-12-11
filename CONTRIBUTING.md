# Contributing

Thank you for your help. This page tells you how to build, test and change
changewalk.

## Layout

```
cli/                 Rust TUI: lists changes, checks out, hands off to the editor
editors/vscode/      TypeScript extension for VS Code and Cursor
editors/zed-patches/ Patch series on upstream Zed (GPL-3.0; see its NOTICE)
script/              Scripts that build Zed from the patches
docs/                User docs
```

See [docs/how-it-works.md](docs/how-it-works.md) for how the parts connect.

## Build and test

You need macOS, a stable Rust toolchain (edition 2024), and Node 22 for the
extension.

### CLI

```sh
cargo build --release          # target/release/changewalk
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Some tests call GitHub or a model. They are `#[ignore]` by default. Run them
with `cargo test -- --ignored` when `gh` and `claude` are signed in.

To use your build: `ln -s "$PWD/target/release/changewalk" ~/.local/bin/changewalk`.

### The guide crate

`guide/` makes the reading order and notes. It is the one implementation for
every editor: Zed compiles it in, and the extension loads it as WebAssembly.
It does no input or output, so its tests run a whole guide with a scripted
editor. See [docs/design/guide.md](docs/design/guide.md).

```sh
cargo test -p changewalk-guide
```

To change a prompt or a rule of the reading order, change it here. Then build
the extension and Zed again; neither has a copy to update.

### VS Code and Cursor extension

The build compiles `guide/` to WebAssembly, so it needs the target once:
`rustup target add wasm32-unknown-unknown`.

```sh
cd editors/vscode
npm ci
npm run typecheck
npm test                       # unit tests
npm run test:integration       # in a downloaded VS Code
npm run package                # writes changewalk-<version>.vsix
code --install-extension changewalk-*.vsix
```

### Zed

```sh
script/build-zed.sh
```

See [docs/zed.md](docs/zed.md). A full build takes a long time. To check only
that the patches apply, use `script/check-zed-patches.sh`.

## Zed patches

The Zed changes are commits in a build tree, exported as patches. To change
them:

1. Build once, so the tree exists: `script/build-zed.sh`. The tree is in
   `~/.cache/changewalk/zed-build` (or `ZED_BUILD_DIR`).
2. In the tree, change the code. Then amend the right commit, or add a new
   commit on top. Use `git rebase` there as normal.
3. Export the commits back to this repository:

   ```sh
   script/sync-zed.sh --export "$(cat editors/zed-patches/UPSTREAM)"
   ```

4. Check, build and commit `editors/zed-patches/`.

> **Warning:** `script/build-zed.sh` and `script/sync-zed.sh <ref>` reset the
> build tree to the ref and apply the patches again. Export your changes (step
> 3) before you run them, or the changes are lost.

`crates/changewalk_guide` in the tree is a copy of `guide/` that
`script/build-zed.sh` makes. It is not in a patch: do not commit it in the
tree, and change `guide/` here instead.

To move onto a newer Zed:

```sh
script/sync-zed.sh v1.32.0     # a tag, branch or SHA
```

If the patches apply, the script exports them again and repins `UPSTREAM`. If
they conflict, `git am` stops in the build tree. Fix the conflict there, run
`git am --continue` until the series is applied, then run
`script/sync-zed.sh --export v1.32.0`.

CI checks the patches against the newest Zed release on each run. When it goes
red with no change here, Zed has published a release that conflicts. Run
`script/sync-zed.sh` against that release.

Keep the patch series small. Put logic in the CLI, or in `guide/` for the
reading order, not in Zed or the extension, when you can.

## Style

- **British English** in code, comments and docs ("colour", "licence" as a
  noun, "behaviour").
- **Concise comments.** Say why, not what. Match the style of the code near
  your change.
- **Plain, short sentences** in docs and user messages.
- Run `cargo fmt` and keep clippy clean. CI fails on warnings.
- One topic per commit. Write the subject as what the change does.

## Report a bug or ask for a feature

Use the issue templates. For a bug, include the output of `changewalk doctor`.

## Licence

By contributing, you agree that your contribution is licensed under the
[MIT licence](LICENSE), except changes to `editors/zed-patches/`, which are
licensed under the GPL-3.0-or-later, as Zed is. See
[editors/zed-patches/NOTICE](editors/zed-patches/NOTICE).
