#!/bin/sh
# Wall and processor time of whole decodes on 1, 2 and 4 threads, against opj_decompress on as many.
# Run it with nothing else running:
#
#   crates/jpeg2000/examples/speed.sh [-n RUNS] FILE...
#
# Prints each run and, for each file, program and thread count, the median wall time. OpenJPEG's
# is the "decode time" it prints, which leaves out writing its output.
set -eu
cd "$(dirname "$0")/../../.."
runs=5
if [ "${1:-}" = "-n" ]; then
    runs=$2
    shift 2
fi
[ $# -gt 0 ] || { echo "which files?" >&2; exit 2; }
cargo build --release -q -p rustgis-jpeg2000 --example cost
cost=${CARGO_TARGET_DIR:-target}/release/examples/cost
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
median() { sort -n "$1" | awk '{ v[NR] = $1 } END { print v[int((NR + 1) / 2)] }'; }
for file in "$@"; do
    # Into the page cache, so that the first run isn't slower.
    cat "$file" >/dev/null
    for threads in 1 2 4; do
        : >"$tmp/ours"
        : >"$tmp/opj"
        i=0
        while [ "$i" -lt "$runs" ]; do
            i=$((i + 1))
            # A window past the edges is the whole image.
            ours=$("$cost" "$file" 0 0 2000000000 2000000000 0 "$threads")
            OPJ_NUM_THREADS=$threads opj_decompress -i "$file" -o "$tmp/out.pgx" >"$tmp/log" 2>&1
            opj=$(sed -n 's/^decode time: *\([0-9]*\) ms.*/\1/p' "$tmp/log")
            echo "$ours" | sed 's/.*samples: \([0-9.]*\) s.*/\1/' >>"$tmp/ours"
            awk "BEGIN { print $opj / 1000 }" >>"$tmp/opj"
            echo "  $threads threads: $ours; OpenJPEG $opj ms; load $(cut -d' ' -f1 /proc/loadavg)"
        done
        a=$(median "$tmp/ours")
        b=$(median "$tmp/opj")
        echo "$(basename "$file"), $threads threads, median of $runs: $a s, OpenJPEG $b s, ratio $(awk "BEGIN { printf \"%.2f\", $a / $b }")"
    done
done
