#!/usr/bin/env bash
#
# build-zed.sh
#
# Build the Zed app that changewalk drives, from this repository alone.
#
# The review-flow changes live here as a patch series under
# editors/zed-patches/. This script:
#
#   1. Reads the pinned upstream ref from editors/zed-patches/UPSTREAM.
#   2. Clones upstream Zed (zed-industries/zed) at that ref into a build dir
#      outside this repository (reused between runs).
#   3. Applies editors/zed-patches/*.patch on top with `git am`.
#   4. Copies guide/ (the reading-order crate) into the build tree as
#      crates/changewalk_guide. The patches only refer to it, so the logic
#      has one copy: the one in this repository.
#   5. Builds the release bundle with upstream Zed's bundler for this OS
#      (bundle-mac / bundle-linux / bundle-freebsd).
#
# On macOS the result is its own app, "Zed changewalk.app" (bundle ID
# io.github.changewalk.zed, URL scheme zed-changewalk://), installed into
# ~/Applications without admin rights. It sits beside your own Zed: it does
# not replace it, and its auto-updater is off (an update would install stock
# Zed over it). Run this script again to update it.
#
# Prerequisites:
#   - git and a Rust toolchain (rustup/cargo) on PATH.
#   - macOS: Xcode and its Metal toolchain. If the build fails with
#     "missing Metal Toolchain", run once:
#         xcodebuild -downloadComponent MetalToolchain
#   - Linux: upstream's build deps (run script/linux in the build dir once).
#   On macOS the build installs with bundle-mac -i (patch 0004) into
#   ZED_INSTALL_DIR. On Linux/FreeBSD the bundle is written under the build
#   dir and you install it yourself; the path is printed at the end.
#
# Environment overrides:
#   ZED_BUILD_DIR       where to clone/build Zed  (default ~/.cache/changewalk/zed-build)
#   ZED_INSTALL_DIR     macOS: where the app goes (default ~/Applications)
#   ZED_UPSTREAM_URL    upstream Zed remote       (default https://github.com/zed-industries/zed.git)
#   ZED_REFERENCE_REPO  optional local Zed clone, used only to speed the first
#                       clone (unset by default; ZED_FORK_REPO is also read)
#
# Usage:
#   script/build-zed.sh              # build (and, on macOS, install)
#   script/build-zed.sh -- <args>    # forward <args> to the OS bundler instead

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
PATCH_DIR="$REPO_DIR/editors/zed-patches"

UPSTREAM_URL="${ZED_UPSTREAM_URL:-https://github.com/zed-industries/zed.git}"
BUILD_DIR="${ZED_BUILD_DIR:-$HOME/.cache/changewalk/zed-build}"
REFERENCE_REPO="${ZED_REFERENCE_REPO:-${ZED_FORK_REPO:-}}"
# bundle-mac -i reads this (patch 0004); ~/Applications needs no admin rights.
export ZED_INSTALL_DIR="${ZED_INSTALL_DIR:-$HOME/Applications}"

die() { echo "ERROR: $1" >&2; exit 1; }

# --- pick the bundler for this OS ------------------------------------------
# Default args are per-OS: macOS installs with -i (patch 0004); the Linux and
# FreeBSD bundlers take no such flag and just produce a package.
case "$(uname -s)" in
    Darwin)  BUNDLER="script/bundle-mac";     DEFAULT_ARGS=(-i) ;;
    Linux)   BUNDLER="script/bundle-linux";   DEFAULT_ARGS=() ;;
    FreeBSD) BUNDLER="script/bundle-freebsd"; DEFAULT_ARGS=() ;;
    *) die "unsupported OS '$(uname -s)'. Build upstream Zed manually in the
       build dir (on Windows use script/bundle-windows.ps1)." ;;
esac

# Bundler arguments: everything after a literal `--`, else the per-OS default.
# The `[@]+...` guard keeps empty arrays safe under `set -u` on bash 3.2 (macOS).
BUNDLE_ARGS=("${DEFAULT_ARGS[@]+"${DEFAULT_ARGS[@]}"}")
if [ "${1:-}" = "--" ]; then
    shift
    BUNDLE_ARGS=("$@")
fi

command -v git >/dev/null   || die "git not found on PATH."
command -v cargo >/dev/null || die "cargo (Rust toolchain) not found on PATH; install from https://rustup.rs"

[ -f "$PATCH_DIR/UPSTREAM" ] || die "missing $PATCH_DIR/UPSTREAM"
REF="$(tr -d ' \t\r\n' < "$PATCH_DIR/UPSTREAM")"
[ -n "$REF" ] || die "editors/zed-patches/UPSTREAM is empty"

shopt -s nullglob
PATCHES=("$PATCH_DIR"/*.patch)
shopt -u nullglob
[ "${#PATCHES[@]}" -gt 0 ] || die "no patches found in $PATCH_DIR"

echo "==> Upstream ref : $REF"
echo "==> Build dir    : $BUILD_DIR"
echo "==> Patches      : ${#PATCHES[@]}"

# --- 1. make sure the build dir is a clone of upstream ----------------------
if [ ! -d "$BUILD_DIR/.git" ]; then
    echo "==> Cloning upstream Zed into $BUILD_DIR ..."
    mkdir -p "$(dirname "$BUILD_DIR")"
    REF_ARGS=()
    # A local Zed clone, if given, only avoids re-downloading ~400MB;
    # --dissociate copies the objects so the build dir does not depend on it.
    if [ -n "$REFERENCE_REPO" ] && [ -d "$REFERENCE_REPO/.git" ]; then
        REF_ARGS=(--reference-if-able "$REFERENCE_REPO" --dissociate)
    fi
    git clone "${REF_ARGS[@]+"${REF_ARGS[@]}"}" "$UPSTREAM_URL" "$BUILD_DIR"
fi

cd "$BUILD_DIR"

# Point origin at upstream in case ZED_UPSTREAM_URL changed.
git remote set-url origin "$UPSTREAM_URL"

# --- 2. check out the pinned ref, clean ------------------------------------
echo "==> Fetching $REF ..."
# Fetch the ref whether it is a tag, branch, or raw SHA.
git fetch --tags --force origin "+$REF:refs/changewalk/upstream" 2>/dev/null \
    || git fetch --tags --force origin
RESOLVED="$(git rev-parse --verify --quiet refs/changewalk/upstream 2>/dev/null \
    || git rev-parse --verify "$REF")" \
    || die "cannot resolve upstream ref '$REF'"

echo "==> Resetting build tree to $REF ($(git rev-parse --short "$RESOLVED")) ..."
git am --abort 2>/dev/null || true
git checkout --quiet --detach "$RESOLVED"
git reset --hard --quiet "$RESOLVED"
git clean -ffdq

# --- 3. apply the patch series ---------------------------------------------
echo "==> Applying patch series ..."
if ! git am --3way "${PATCHES[@]}"; then
    git am --abort 2>/dev/null || true
    die "patches do not apply cleanly onto '$REF'. Refresh them against this
       ref with script/sync-zed.sh (resolve conflicts, then re-export)."
fi
echo "==> Patches applied. Build tree at $(git rev-parse --short HEAD)."

# --- 4. copy the guide crate in ----------------------------------------------
# Zed compiles the same crate the VS Code and Cursor extension loads as
# WebAssembly. It is copied, not patched in, so it is written once.
GUIDE_DIR="$BUILD_DIR/crates/changewalk_guide"
[ -f "$REPO_DIR/guide/Cargo.toml" ] || die "missing $REPO_DIR/guide (the reading-order crate)"
echo "==> Copying guide/ into crates/changewalk_guide ..."
rm -rf "$GUIDE_DIR"
mkdir -p "$GUIDE_DIR"
cp -R "$REPO_DIR/guide/Cargo.toml" "$REPO_DIR/guide/src" "$REPO_DIR/guide/prompts" "$GUIDE_DIR/"

# --- 5. build + install -----------------------------------------------------
[ -x "$BUNDLER" ] || die "upstream bundler '$BUNDLER' not found in the build dir."
echo "==> Building: $BUNDLER ${BUNDLE_ARGS[*]+${BUNDLE_ARGS[*]}}"
"./$BUNDLER" "${BUNDLE_ARGS[@]+"${BUNDLE_ARGS[@]}"}"

echo "==> Done."
if [ "$(uname -s)" = Darwin ]; then
    echo "    The app is in $ZED_INSTALL_DIR; changewalk opens it with zed-changewalk:// links."
fi
