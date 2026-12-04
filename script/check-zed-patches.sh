#!/usr/bin/env bash
#
# check-zed-patches.sh
#
# Verify that the Zed review-flow patch series (editors/zed-patches/*.patch)
# still applies cleanly onto upstream Zed, WITHOUT building Zed.
#
# This is the cheap half of build-zed.sh: fetch upstream, `git am` the series,
# stop. It never compiles anything, so it runs in seconds.
#
# It fetches as little of Zed as possible, fresh each run:
#
#   * --depth 1          one commit, not Zed's multi-GB history.
#   * --filter=blob:none blobs are fetched lazily, only when checked out.
#   * sparse-checkout    only the directories the patches actually touch,
#                        derived automatically from the patch files. So the
#                        blobs that download are just those few crates, not
#                        the whole Zed source tree.
#
# Usage:
#   check-zed-patches.sh                   # apply onto the pinned ref (editors/zed-patches/UPSTREAM)
#   check-zed-patches.sh --latest-release  # apply onto the newest upstream stable release (moving)
#   check-zed-patches.sh <ref>             # apply onto a specific ref (tag/branch)
#
# CI runs the pinned form on every push and pull request (.github/workflows/
# ci.yml), so a red check there is always caused by the change itself. A weekly
# workflow (.github/workflows/zed-latest.yml) runs the --latest-release form, to
# show when a new Zed release needs a refresh with script/sync-zed.sh.
#
# Environment overrides:
#   ZED_BUILD_DIR     where to clone Zed   (default ~/.cache/changewalk/zed-check)
#   ZED_UPSTREAM_URL  upstream Zed remote  (default https://github.com/zed-industries/zed.git)
#
# Exit status: 0 if the whole series applies, non-zero otherwise.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
PATCH_DIR="$REPO_DIR/editors/zed-patches"

UPSTREAM_URL="${ZED_UPSTREAM_URL:-https://github.com/zed-industries/zed.git}"
BUILD_DIR="${ZED_BUILD_DIR:-$HOME/.cache/changewalk/zed-check}"

die() { echo "ERROR: $1" >&2; exit 1; }

command -v git >/dev/null || die "git not found on PATH."

[ -f "$PATCH_DIR/UPSTREAM" ] || die "missing $PATCH_DIR/UPSTREAM"
PINNED="$(tr -d ' \t\r\n' < "$PATCH_DIR/UPSTREAM")"
[ -n "$PINNED" ] || die "editors/zed-patches/UPSTREAM is empty"

# Target ref: --latest-release resolves the newest stable upstream tag at run
# time (a moving target); an explicit ref is used as-is; no argument falls back
# to the pinned ref.
case "${1:-}" in
    --latest-release)
        echo "==> Resolving the latest upstream Zed release ..."
        # Stable releases are tagged vX.Y.Z; the strict pattern drops previews
        # like vX.Y.Z-pre. Version-sort and take the newest.
        REF="$(git ls-remote --tags --refs "$UPSTREAM_URL" 'v*' \
            | sed -E 's#.*refs/tags/##' \
            | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' \
            | sort -V | tail -1)"
        [ -n "$REF" ] || die "could not resolve the latest Zed release tag from $UPSTREAM_URL"
        ;;
    "")
        REF="$PINNED" ;;
    *)
        REF="$1" ;;
esac

shopt -s nullglob
PATCHES=("$PATCH_DIR"/*.patch)
shopt -u nullglob
[ "${#PATCHES[@]}" -gt 0 ] || die "no patches found in $PATCH_DIR"

# --- directories the patches touch -----------------------------------------
# Parse the `diff --git a/<path> b/<path>` headers, take each file's directory,
# and keep the unique set (dropping "." for root-level files, which cone-mode
# sparse-checkout always includes anyway). This is what we ask Zed for, so the
# set stays in step with the patches with zero manual upkeep.
mapfile -t SPARSE_DIRS < <(
    grep -h '^diff --git ' "${PATCHES[@]}" \
        | sed -E 's#^diff --git a/##; s# b/.*##' \
        | xargs -n1 dirname \
        | grep -v '^\.$' \
        | sort -u
)
[ "${#SPARSE_DIRS[@]}" -gt 0 ] || die "could not determine any paths from the patches"

echo "==> Target ref   : $REF"
echo "==> Build dir    : $BUILD_DIR"
echo "==> Patches      : ${#PATCHES[@]}"
echo "==> Sparse dirs  : ${#SPARSE_DIRS[@]} (${SPARSE_DIRS[*]})"

# --- fresh, minimal clone --------------------------------------------------
rm -rf "$BUILD_DIR"
mkdir -p "$BUILD_DIR"
git -C "$BUILD_DIR" init --quiet
# `git am` records commits, so it needs an identity. Set a throwaway one local
# to this build dir, so the script works on a bare CI runner with no global
# git config (the commits are discarded with the dir at the end).
git -C "$BUILD_DIR" config user.email "ci@changewalk.invalid"
git -C "$BUILD_DIR" config user.name "changewalk CI"
git -C "$BUILD_DIR" remote add origin "$UPSTREAM_URL"
# Mark origin as a promisor remote so the blobless fetch below is allowed and
# any missing blob is lazily backfilled on demand.
git -C "$BUILD_DIR" config remote.origin.promisor true
git -C "$BUILD_DIR" config remote.origin.partialclonefilter blob:none
# Restrict the working tree to just the touched directories BEFORE checkout, so
# only those blobs are ever fetched.
git -C "$BUILD_DIR" sparse-checkout init --cone
git -C "$BUILD_DIR" sparse-checkout set "${SPARSE_DIRS[@]}"

echo "==> Fetching $REF (depth 1, blobless) ..."
git -C "$BUILD_DIR" fetch --quiet --depth 1 --filter=blob:none --tags --force \
    origin "$REF" \
    || die "cannot fetch upstream ref '$REF' from $UPSTREAM_URL"

git -C "$BUILD_DIR" checkout --quiet --detach FETCH_HEAD

echo "==> Applying patch series onto $(git -C "$BUILD_DIR" rev-parse --short HEAD) ..."
if git -C "$BUILD_DIR" am --3way "${PATCHES[@]}"; then
    echo "==> OK: all ${#PATCHES[@]} patches apply cleanly onto '$REF'."
    STATUS=0
else
    git -C "$BUILD_DIR" am --abort 2>/dev/null || true
    echo "ERROR: patch series does NOT apply cleanly onto '$REF'." >&2
    echo "       Refresh the series against upstream with script/sync-zed.sh" >&2
    echo "       (resolve the conflicts, then re-export the patches)." >&2
    STATUS=1
fi

rm -rf "$BUILD_DIR"
exit "$STATUS"
