# Zed patches

The review flow is not a Zed extension and cannot be one: it adds panels, a
multibuffer diff, review threads under lines, custom actions, and a
`zed://git/review?…` URL handler. Those touch Zed's `editor`, `git_ui`, and
`agent_ui` crates, which the WASM extension API does not expose. So the changes
must be compiled into the Zed app.

Rather than keep a whole Zed fork, this directory holds **only our changes** as
a patch series on top of a pinned upstream Zed. The app is built by cloning
upstream Zed at that ref and applying these patches.

## Files

- `UPSTREAM` — the upstream Zed ref the patches apply onto (a tag such as
  `v1.27.0`, or a branch/SHA).
- `NNNN-*.patch` — the custom commits, in order, from `git format-patch`.

## Prerequisites

- `git` and a Rust toolchain (`rustup`/`cargo`) on your `PATH`.
- **macOS:** Xcode and its Metal toolchain. If the build fails with
  "missing Metal Toolchain", run once: `xcodebuild -downloadComponent MetalToolchain`.
- **Linux:** upstream Zed's build deps — run `script/linux` inside the build
  dir once (`~/.cache/changewalk/zed-build`).

## Build and install the app

```sh
script/build-zed.sh          # clone upstream@UPSTREAM, apply patches, build
```

This clones upstream Zed into `~/.cache/changewalk/zed-build` (override with
`ZED_BUILD_DIR`), applies the patches, and runs upstream's bundler for your OS:

- **macOS** — `script/bundle-mac -i`, which installs **`Zed changewalk.app`**
  into `~/Applications` (no admin rights; set `ZED_INSTALL_DIR` to change it).
  It is its own app beside your own Zed (patch 0014): bundle ID
  `io.github.changewalk.zed`, URL scheme `zed-changewalk://` (it reads
  `zed-changewalk://git/review?…` as `zed://git/review?…`), and its own
  single-instance port, so both can run at once. It shares Zed's settings,
  extensions and database. Its auto-updater is off, because an update would
  install stock Zed over it; run `script/build-zed.sh` again to update it.
- **Linux / FreeBSD** — `script/bundle-linux` / `script/bundle-freebsd`, which
  write a package under the build dir for you to install; the path is printed
  at the end. (Windows: build with `script/bundle-windows.ps1` by hand.)

The build dir is self-contained. Pass bundler flags with
`script/build-zed.sh -- <args>`.

## Check the patches apply (no build)

```sh
script/check-zed-patches.sh                   # onto the pinned ref (UPSTREAM)
script/check-zed-patches.sh --latest-release  # onto the current Zed release (what CI does)
script/check-zed-patches.sh v1.28.0           # onto a specific ref
```

This is the cheap half of the build: it fetches a fresh, minimal slice of Zed
(one commit, and only the crates the patches touch) and runs `git am` to prove
the series still applies. It compiles nothing, so it finishes in seconds.

CI checks the pinned `UPSTREAM` on every push and pull request
(`.github/workflows/ci.yml`), so a red check there comes from the change
itself. A weekly workflow (`.github/workflows/zed-latest.yml`) runs the
`--latest-release` form and opens (or comments on) an issue when a new Zed
release conflicts with the patches. That issue is the signal to refresh the
series with `script/sync-zed.sh` and bump `UPSTREAM`.

## Move onto a newer upstream Zed

```sh
script/sync-zed.sh v1.28.0   # or a branch/SHA, e.g. main
```

If the patches apply cleanly, they are re-exported and `UPSTREAM` is repinned.
If they conflict, the apply pauses in the build dir; resolve it, then:

```sh
cd ~/.cache/changewalk/zed-build
# fix conflicts, then: git am --continue   (repeat until the series is applied)
script/sync-zed.sh --export v1.28.0
```

Afterwards, run `script/build-zed.sh` and commit the updated `editors/zed-patches/`.
