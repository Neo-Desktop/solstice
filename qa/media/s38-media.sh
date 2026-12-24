#!/bin/sh
# The media of qa/packs/s38-cpf.pack, fetched into DIR (docs/testing.md, "The System/38's
# media"): the twenty diskettes of the IBM System/38 5381 Service Library, as the ImageDisk
# files of the Internet Archive's item system_38_microcode, and the Control Program Facility
# (5714-SS1) distribution tape, as the SIMH .tap of bitsavers' IBM System/38 directory.  DIR
# holds them as the two magazines, each diskette named by its slot and its volume, so that
# `solstice media MACHINE --diskette load M1 DIR/M1` (and M2) puts them in a System/38's drive
# and `solstice-qa run qa/packs/s38-cpf.pack --media DIR` finds them:
#
#     DIR/M1/01-SLV1A.imd ... DIR/M1/10-SLV1R.imd     magazine 1
#     DIR/M2/01-SLV2A.imd ... DIR/M2/10-SLV2K.imd     magazine 2
#     DIR/5714-SS1_R8M0_Control_Pgm_Facility_3-26-87.tap
#
#     qa/media/s38-media.sh DIR
#
# A file already in DIR at its size is not fetched again.  S38_MEDIA_URL, when set, is a
# directory holding all 21 files under their archives' names (a mirror of your own), and every
# file is fetched from it instead.  Each file's size is checked at the end; the script exits 1
# when one is missing or differs.

set -eu

ARCHIVE=https://archive.org/download/system_38_microcode
BITSAVERS=https://bitsavers.trailing-edge.com/bits/IBM/System_38

# the file in DIR, its name in its archive, its size in bytes, the archive's directory
MEDIA="
M1/01-SLV1A.imd 5381-2_31944_PER17_110388_M1.01_SLV1A.imd 325025 $ARCHIVE
M1/02-SLV1B.imd 5381-2_31944_PER17_110388_M1.02_SLV1B.imd 908835 $ARCHIVE
M1/03-SLV1C.imd 5381-2_31944_PER17_110388_M1.03_SLV1C.imd 1082064 $ARCHIVE
M1/04-SLV1D.imd 5381-2_31944_PER17_110388_M1.04_SLV1D.imd 1101993 $ARCHIVE
M1/05-SLV1E.imd 5381-2_31944_PER17_110388_M1.05_SLV1E.imd 973732 $ARCHIVE
M1/06-SLV1F.imd 5381-2_31944_PER17_110388_M1.06_SLV1F.imd 619098 $ARCHIVE
M1/07-SLV1G.imd 5381-2_31944_PER17_110388_M1.07_SLV1G.imd 568509 $ARCHIVE
M1/08-SLV1H.imd 5381-2_31944_PER17_110388_M1.08_SLV1H.imd 1138274 $ARCHIVE
M1/09-SLV1J.imd 5381-2_31944_PER17_110388_M1.09_SLV1J.imd 416908 $ARCHIVE
M1/10-SLV1R.imd 5381-2_31944_PER17_110388_M1.10_SLV1R.imd 21749 $ARCHIVE
M2/01-SLV2A.imd 5381-2_31944_PER17_110388_M2.01_SLV2A.imd 1146450 $ARCHIVE
M2/02-SLV2B.imd 5381-2_31944_PER17_110388_M2.02_SLV2B.imd 1135719 $ARCHIVE
M2/03-SLV2C.imd 5381-2_31944_PER17_110388_M2.03_SLV2C.imd 1124988 $ARCHIVE
M2/04-SLV2D.imd 5381-2_31944_PER17_110388_M2.04_SLV2D.imd 1147983 $ARCHIVE
M2/05-SLV2E.imd 5381-2_31944_PER17_110388_M2.05_SLV2E.imd 1111702 $ARCHIVE
M2/06-SLV2F.imd 5381-2_31944_PER17_110388_M2.06_SLV2F.imd 1096883 $ARCHIVE
M2/07-SLV2G.imd 5381-2_31944_PER17_110388_M2.07_SLV2G.imd 1139807 $ARCHIVE
M2/08-SLV2H.imd 5381-2_31944_PER17_110388_M2.08_SLV2H.imd 1145428 $ARCHIVE
M2/09-SLV2J.imd 5381-2_31944_PER17_110388_M2.09_SLV2J.imd 1151049 $ARCHIVE
M2/10-SLV2K.imd 5381-2_31944_PER17_110388_M2.10_SLV2K.imd 1149516 $ARCHIVE
5714-SS1_R8M0_Control_Pgm_Facility_3-26-87.tap 5714-SS1_R8M0_Control_Pgm_Facility_3-26-87.tap 39606296 $BITSAVERS
"

if [ $# -ne 1 ]; then
    echo "usage: $0 DIR   (S38_MEDIA_URL=URL $0 DIR: fetched from a mirror of your own)" >&2
    exit 2
fi
dir=$1
mkdir -p "$dir"

# a mirror of your own, as pasted: blank space and slashes at its end dropped
mirror=$(printf %s "${S38_MEDIA_URL:-}" | sed -e 's/[[:space:]]*$//' -e 's:/*$::')

size() {
    if [ -f "$1" ]; then wc -c < "$1" | tr -d ' '; else echo 0; fi
}

echo "$MEDIA" | while read -r name source want from; do
    [ -n "$name" ] || continue
    if [ "$(size "$dir/$name")" = "$want" ]; then
        echo "$name: here already"
        continue
    fi
    mkdir -p "$(dirname "$dir/$name")"
    if [ -n "$mirror" ]; then
        from=$mirror
        echo "$name: fetched from S38_MEDIA_URL"
    else
        echo "$name: fetched from $from"
    fi
    curl --fail --location --retry 3 --silent --show-error -o "$dir/$name.part" "$from/$source"
    mv "$dir/$name.part" "$dir/$name"
done

bad=0
total=0
for name in $(echo "$MEDIA" | awk 'NF { print $1 }'); do
    want=$(echo "$MEDIA" | awk -v n="$name" '$1 == n { print $3 }')
    got=$(size "$dir/$name")
    if [ "$got" != "$want" ]; then
        echo "$name: $got bytes, not $want" >&2
        bad=1
    fi
    total=$((total + got))
done
if [ "$bad" -ne 0 ]; then
    echo "$dir: the media are not all here" >&2
    exit 1
fi
echo "$dir: the 21 media, $total bytes"
