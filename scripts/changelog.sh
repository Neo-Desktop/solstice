#!/bin/sh
# Prints the entries in changelog.d/ gathered by section, in the changelog's order, for a release
# to put under its heading in CHANGELOG.md. --check only reports a file whose sections are not
# the changelog's.
set -eu
dir=$(dirname "$0")/../changelog.d
order='Highlights|Releases and models|Processor|Debugger and tools|Clock, panel and service processor|Bus, workstations and storage|OS/400 V2|System/38|Storage|Platforms|Build|Fixes|Testing'
check=0
[ "${1-}" = --check ] && check=1
set -- "$dir"/*.md
bad=0
for f in "$@"; do
    [ "$(basename "$f")" = README.md ] && continue
    awk -v order="$order" -v f="$f" '
        BEGIN { n = split(order, o, "|"); for (i = 1; i <= n; i++) ok[o[i]] = 1 }
        NR == 1 && !/^### / { print f ": the first line is not a ### heading"; bad = 1 }
        /^### / { s = substr($0, 5); if (!(s in ok)) { print f ": unknown section: " s; bad = 1 } }
        END { exit bad }' "$f" || bad=1
done
[ "$check" = 1 ] && exit "$bad"
[ "$bad" = 0 ] || exit 1
echo "$order" | tr '|' '\n' | while read -r section; do
    body=$(for f in "$@"; do
        [ "$(basename "$f")" = README.md ] && continue
        awk -v s="### $section" '
            /^### / { on = ($0 == s); next }
            on && /./ { while (blank > 0 && seen) { print ""; blank-- }; blank = 0; seen = 1; print; next }
            on { blank++ }' "$f"
    done)
    [ -n "$body" ] || continue
    printf '### %s\n\n%s\n\n' "$section" "$body"
done
