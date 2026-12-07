#!/usr/bin/env bash
# Delete the local branches whose work is already in the target branch.
#
# Agent lanes leave a branch behind every time they land, and a handful of
# one-off spikes do the same. None of them is needed once `master` holds the
# work, so this removes exactly those and nothing else:
#
#   - only branches fully merged into the target (`master` by default);
#   - never a branch checked out in a worktree, because that is a live lane;
#   - never `-D`: `git branch -d` refuses to drop anything unmerged, so a
#     branch with a commit of its own survives, is reported, and waits for a
#     person to decide.
#
#   tools/dev/prune-branches.sh            # delete what is merged
#   tools/dev/prune-branches.sh --dry-run  # only say what it would delete
#   tools/dev/prune-branches.sh trunk      # a target other than master
#
# It also prunes stale remote-tracking refs when the repository has a remote,
# which only drops references, never a remote branch.
set -euo pipefail

dry_run=0
target="master"

for arg in "$@"; do
    case "$arg" in
        --dry-run | -n) dry_run=1 ;;
        -*) echo "prune-branches: unknown option $arg" >&2; exit 2 ;;
        *) target="$arg" ;;
    esac
done

cd "$(git rev-parse --show-toplevel)"

if ! git rev-parse --verify --quiet "refs/heads/$target" >/dev/null; then
    echo "prune-branches: no branch named $target" >&2
    exit 2
fi

# A branch checked out in a worktree belongs to a lane that is still running.
declare -A live=()
while IFS= read -r branch; do
    [ -n "$branch" ] && live["$branch"]=1
done < <(git worktree list --porcelain | sed -n 's|^branch refs/heads/||p')

deleted=0
unmerged=()
kept_live=()

for branch in $(git for-each-ref --format='%(refname:short)' refs/heads); do
    [ "$branch" = "$target" ] && continue

    if [ -n "${live[$branch]:-}" ]; then
        kept_live+=("$branch")
        continue
    fi

    if ! git merge-base --is-ancestor "$branch" "$target"; then
        unmerged+=("$branch")
        continue
    fi

    if [ "$dry_run" = 1 ]; then
        echo "would delete $branch"
    elif git branch -d "$branch" >/dev/null 2>&1; then
        echo "deleted $branch"
    else
        # Merged but not deletable: say so instead of forcing it.
        echo "kept $branch (git refused to delete it)"
        continue
    fi
    deleted=$((deleted + 1))
done

if [ "$dry_run" = 0 ]; then
    # Remote-tracking refs only; this never touches a remote branch.
    git remote | grep -q . && git remote prune origin >/dev/null 2>&1 || true
fi

echo "$deleted branch(es) $([ "$dry_run" = 1 ] && echo 'to delete' || echo 'deleted')"

if [ ${#kept_live[@]} -gt 0 ]; then
    echo "kept, checked out in a worktree: ${kept_live[*]}"
fi

if [ ${#unmerged[@]} -gt 0 ]; then
    echo "kept, with work of their own:"
    for branch in "${unmerged[@]}"; do
        ahead=$(git rev-list --count "$target..$branch")
        when=$(git log -1 --format='%ad' --date=short "$branch")
        subject=$(git log -1 --format='%s' "$branch")
        echo "  $branch  ($ahead ahead, $when) $subject"
    done
fi
