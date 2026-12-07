#!/usr/bin/env bash
# Fail if a committed binary fixture embeds a machine path.
#
# The Wasm fixtures are built with
#   --remap-path-prefix=$HOME=/build --remap-path-prefix=<checkout>=/extensions
# so a rebuild never carries a contributor's home directory into a published
# crate. This is the check that the recipe was used, and it runs in CI.
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
status=0

while IFS= read -r fixture; do
    for marker in '/home/' '\Users\'; do
        if grep -Faq -- "$marker" "$fixture"; then
            printf 'check-fixtures: %s embeds %s\n' "$fixture" "$marker" >&2
            status=1
        fi
    done
done < <(find "$root/crates" -type f -name '*.wasm' | sort)

if ((status == 0)); then
    printf 'check-fixtures: no committed binary carries a home path\n'
fi
exit "$status"
