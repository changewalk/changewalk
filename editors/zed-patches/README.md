# Zed patches (maintainer note)

This directory holds the changewalk review for Zed, as a `git format-patch`
series on upstream Zed:

- `UPSTREAM`: the upstream Zed ref the patches apply onto.
- `NNNN-*.patch`: the changes, in order.

There is no Zed fork. The scripts clone upstream Zed and apply these patches.

| Task | Command |
| --- | --- |
| Build and install the app | `script/build-zed.sh` |
| Check the patches apply onto `UPSTREAM` (no build) | `script/check-zed-patches.sh` |
| Check onto the newest Zed release (as CI does) | `script/check-zed-patches.sh --latest-release` |
| Move onto a newer Zed and repin `UPSTREAM` | `script/sync-zed.sh <ref>` |

CI (`.github/workflows/ci.yml`, job `zed`) checks the series against the
**newest** Zed release on each run. A green commit can go red when Zed
publishes a release, with no change here. That is the signal to run
`script/sync-zed.sh`. The build still uses the pinned `UPSTREAM`.

See [docs/zed.md](../../docs/zed.md) for users, and
[CONTRIBUTING.md](../../CONTRIBUTING.md#zed-patches) for the full workflow.

Licence: see [NOTICE](NOTICE).
