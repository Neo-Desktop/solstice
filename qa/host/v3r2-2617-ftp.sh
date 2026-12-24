#!/bin/sh
# Run qa/packs/v3r2-2617-ftp.pack with its host side, in a network of their own: a user and
# network namespace with a loopback and the TAP interface sol3 (10.99.3.1/24), so nothing of
# the host's network is touched and no privilege is needed outside it.
#
#   qa/host/v3r2-2617-ftp.sh --media DIR [--results DIR] [--clock instructions] [--keep]
#   qa/host/v3r2-2617-ftp.sh --from RUN/kept [--results DIR] [--clock instructions]   # phase 4 alone
# With --own-code (and --media) the machine's 2617 runs the card's own code, its ROM read from
# the master tape; a kept disk (--from) runs whichever code it was made with.
#
# Needs: ip (iproute2), and unshare (util-linux) or bwrap (bubblewrap); solstice-qa, solstice and
# solstice-ftp-soak on PATH, or SOLSTICE_QA and SOLSTICE_FTP_SOAK naming the first and the last.
# SOAK_MB sizes the file (8): the one setting for a longer soak, since every transfer carries it.
# SOAK_MINUTES is the time of the host's rounds (10); the pack waits three minutes longer for
# them (its `sleep 13m`), and for another length runs from a copy with that wait changed (up to
# about 45: past that the phase's `stall 50m` is the limit).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
if [ "${SOAK_INSIDE:-}" != 1 ]; then
    export SOAK_INSIDE=1
    if unshare -Urnm true 2>/dev/null; then
        exec unshare -Urnm "$0" "$@"
    fi
    exec bwrap --dev-bind / / --unshare-user --unshare-net --uid 0 --gid 0 \
        --cap-add CAP_NET_ADMIN --cap-add CAP_NET_RAW --cap-add CAP_NET_BIND_SERVICE --die-with-parent -- "$0" "$@"
fi

results=qa-results/ftp-soak-$(date +%Y-%m-%dT%H-%M-%S)
clock=wall
args=
from=
own=
while [ $# -gt 0 ]; do
    case $1 in
        --results) results=$2; shift 2 ;;
        --clock) clock=$2; shift 2 ;;
        --media) args="$args --media $2"; shift 2 ;;
        --from) from=$2; shift 2 ;;
        --keep) args="$args --keep"; shift ;;
        --own-code) own=1; shift ;;
        *) echo "usage: $0 --media DIR [--own-code] | --from RUN/kept [--results DIR] [--clock wall|instructions]" >&2; exit 2 ;;
    esac
done
mkdir -p "$results"
pack=$here/../packs/v3r2-2617-ftp.pack
if [ "$clock" = instructions ]; then
    # The same pack on the instruction clock: guest time from the instructions run.  A machine's
    # clock is declared when it is made, so a kept disk gets it in a copy of its declaration.
    sed 's/^clock   wall$/clock   instructions 2026-10-18/' "$pack" > "$results/v3r2-2617-ftp.pack"
    pack=$results/v3r2-2617-ftp.pack
    if [ -n "$from" ]; then
        cp -a --sparse=always "$from" "$results/kept"
        grep -q '^\[clock\]' "$results/kept/full/chassis.toml" && { echo "$from: its declaration has a clock already" >&2; exit 2; }
        printf '\n[clock]\nsource = "instructions"\ntod_start = "2026-10-18"\n' >> "$results/kept/full/chassis.toml"
        from=$results/kept
    fi
fi
if [ -n "$own" ]; then
    # The card on its own code: `init` takes its ROM from the master tape.
    [ -n "$from" ] && { echo "--own-code makes a machine from the media; a kept disk runs the code it was made with" >&2; exit 2; }
    grep -q '^machine .* --ethernet sol3$' "$pack" || { echo "$pack: its machine line is not where it was" >&2; exit 2; }
    sed 's/^\(machine .* --ethernet sol3\)$/\1 --lan-code-from $master/' "$pack" > "$results/v3r2-2617-ftp.pack.new"
    mv "$results/v3r2-2617-ftp.pack.new" "$results/v3r2-2617-ftp.pack"
    pack=$results/v3r2-2617-ftp.pack
fi
minutes=${SOAK_MINUTES:-10}
if [ "$minutes" != 10 ]; then
    # The pack's wait for the host's rounds follows their length.
    grep -q '^    sleep 13m; ' "$pack" || { echo "$pack: its wait for the host's rounds is not where it was" >&2; exit 2; }
    sed "s/^    sleep 13m; /    sleep $((minutes + 3))m; /" "$pack" > "$results/v3r2-2617-ftp.pack.new"
    mv "$results/v3r2-2617-ftp.pack.new" "$results/v3r2-2617-ftp.pack"
    pack=$results/v3r2-2617-ftp.pack
fi
[ -n "$from" ] && args="$args --phases 4 --from $from"

# The namespace's own interfaces under /sys: the machine looks its TAP up there.
mount -t sysfs sysfs /sys
ip link set lo up
ip tuntap add dev sol3 mode tap
ip addr add 10.99.3.1/24 dev sol3
ip link set sol3 up

"${SOLSTICE_FTP_SOAK:-solstice-ftp-soak}" --out "$results/host" --size-mb "${SOAK_MB:-8}" --minutes "$minutes" > "$results/host.out" 2>&1 &
host=$!
set +e
# shellcheck disable=SC2086
"${SOLSTICE_QA:-solstice-qa}" run "$pack" $args --results "$results/qa" > "$results/qa.out" 2>&1
qa=$?
if [ $qa -eq 0 ]; then
    wait $host; hs=$?
else
    # The host side may be done already; if it is still waiting for the guest, it is stopped.
    if [ -f "$results/host/result.txt" ]; then wait $host; hs=$?; else kill $host 2>/dev/null; hs=1; fi
fi
tail -3 "$results/qa.out"
cat "$results/host/result.txt" 2>/dev/null || tail -5 "$results/host.out"
rm -rf "$results/kept"
echo "ftp soak ($clock clock): pack $([ $qa -eq 0 ] && echo PASS || echo FAIL), host side $([ $hs -eq 0 ] && echo PASS || echo FAIL); results in $results"
[ $qa -eq 0 ] && [ $hs -eq 0 ]
