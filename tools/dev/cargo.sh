#!/usr/bin/env bash
# Run cargo so the machine stays usable while it works.
#
#   tools/dev/cargo.sh test -p planeweaver-core
#   tools/dev/cargo.sh build --release -p pw-desktop
#
# Two rules, both machine-wide:
#
#   * one build at a time: an flock on PLANEWEAVER_BUILD_LOCK (default
#     $TMPDIR/planeweaver-build.lock). A nested cargo started by cargo itself,
#     such as the cargo-run hook that builds the cast sender, is exempt through
#     PLANEWEAVER_LOCK_HELD so it does not deadlock against its parent.
#   * a cap: CARGO_BUILD_JOBS (2 unless already set), nice 15 and idle disk I/O.
#
# The shared target directory is opt-in. A plain clone builds into target/;
# the maintainer's wrapper sets PLANEWEAVER_SHARED_TARGET=1 and
# PLANEWEAVER_BUILD_DIR so every repository reuses one cache.
#
# When PLANEWEAVER_GIT_CONFIG is set, Cargo fetches git dependencies through
# the git CLI with that global config, which is how the placeholder core URL
# resolves to ../core locally without touching a committed manifest.
set -euo pipefail

lock="${PLANEWEAVER_BUILD_LOCK:-${TMPDIR:-/tmp}/planeweaver-build.lock}"
if [[ "${PLANEWEAVER_LOCK_HELD:-0}" != "1" ]] && command -v flock >/dev/null 2>&1; then
    exec 9>"$lock"
    if ! flock -w 600 9; then
        printf 'cargo.sh: another build has held %s for ten minutes\n' "$lock" >&2
        exit 1
    fi
    export PLANEWEAVER_LOCK_HELD=1
fi

if [[ "${PLANEWEAVER_SHARED_TARGET:-0}" == "1" && -n "${PLANEWEAVER_BUILD_DIR:-}" ]]; then
    export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PLANEWEAVER_BUILD_DIR/target-agents}"
fi

if [[ -n "${PLANEWEAVER_GIT_CONFIG:-}" ]]; then
    export GIT_CONFIG_GLOBAL="$PLANEWEAVER_GIT_CONFIG"
    export CARGO_NET_GIT_FETCH_WITH_CLI=true
fi

if ! [[ "${CARGO_BUILD_JOBS:-}" =~ ^[0-9]+$ ]]; then
    export CARGO_BUILD_JOBS=2
fi

if command -v ionice >/dev/null 2>&1; then
    exec nice -n 15 ionice -c 2 -n 7 cargo "$@"
fi
exec nice -n 15 cargo "$@"
