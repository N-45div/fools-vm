# 12. What it costs. Each number has its control beside it, measured in the same
# run on the same host.
#
#   append    an append to a file of the volume, which is safe when it returns,
#             beside an append with fdatasync to the machine's own disk, and one
#             without, which is not safe;
#   start     starting a copy from a point of a machine with the volume, beside
#             one of a machine without the service at all;
#   memory    what the host service holds in memory, and the log's bytes, for
#             each commit: nothing is compacted, and every version stays;
#   open      how long the log takes to be opened again, by its length: after
#             the host service is killed, programs wait for that.
#
#   experiment 12-cost [APPENDS] [COPIES]     2000 and 5 if not said.
#
# BIG names a longer log on the host that is not being served, for the last part.
appends=${1:-2000} copies=${2:-5}
serving() { pgrep -f 'files/bin/fools-host' | head -1; }
ms() { echo $((($(date +%s%N) - $1) / 1000000)); }
stats() { sort -n | awk '{ a[NR] = $1 } END { if (NR) print NR " times: least " a[1] " ms, median " a[int((NR + 1) / 2)] " ms, most " a[NR] " ms" }'; }
base=$name
make_net

say "append: $appends lines of 28 bytes, one after the other"
name=$base-1; make_machine null -- sleep infinity; with=$machine
for _ in $(seq 100); do inside "$with" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && break; sleep 0.2; done
inside "$with" grep -q ' /fools fuse' /proc/mounts || die "no volume in $with"
inside "$with" mkdir -p "/fools/$base" || die "no directory on the volume"
timed() { # WHAT FILE HOW
    local said; said=$(inside "$with" "$service" appends "$2" "$appends" "$3") || die "the appends to $2"
    echo "$1 ${said#* }"
}
timed "the volume:                 " "/fools/$base/lines" plain
timed "own disk, with fdatasync:   " /cost-sync sync
timed "own disk, not made safe:    " /cost-plain plain

say "start: $copies copies from a point, one after the other"
times=$(mktemp)
started() { # WHAT MACHINE
    local i begun
    capture "$2"; : >"$times"
    for i in $(seq "$copies"); do
        begun=$(date +%s%N); fork "$point" "$base-s$i-${2: -4}"; ms "$begun" >>"$times"
        vx machine stop "$forked" --wait >/dev/null 2>&1 </dev/null
    done
    [ "$(wc -l <"$times")" = "$copies" ] || die "not every copy of $2 started"
    echo "$1 $(stats <"$times")"
}
started "of a machine with the volume:    " "$with"
disk=$(vx disk from-image docker.io/library/busybox:1.37 --name "$base-bare" --json | id_of) || exit 1
disks+=("$disk"); vx disk wait "$disk" >/dev/null
bare=$(vx machine create "$disk" --name "$base-bare" --memory 512M --net "eth0=$net" --wait --json -- sleep infinity | id_of) || exit 1
machines=("$bare" "${machines[@]}")
started "of a machine without the service:" "$bare"
echo "(each time is the disk's copy and the start together, until virtax says the machine runs)"

say "memory and bytes"
copy=$(mktemp -d -p "${TMPDIR:-/tmp}")/volume.log
cp "$volumelog" "$copy" || die "no copy of the volume's log"
exe=/proc/$(serving)/exe
commits=$("$exe" check "$copy" 2>&1 | sed -n 's/.* replays: \([0-9]*\) commits.*/\1/p' | head -1)
[ "${commits:-0}" -gt 0 ] || die "the recount does not say how many commits the log has"
bytes=$(stat -c %s "$copy"); rss=$(awk '/VmRSS/ { print $2 }' "/proc/$(serving)/status")
echo "the log: $bytes bytes for $commits commits, $((bytes / commits)) bytes a commit"
echo "the host service holds $((rss / 1024)) MiB: $((rss * 1024 / commits)) bytes a commit"

say "open: a log cut to a length, and opened"
# BIG names a longer log that is not being served, to be cut in place of this volume's.
if [ -n "${BIG:-}" ]; then cp "$BIG" "$copy" || die "no copy of $BIG"; bytes=$(stat -c %s "$copy"); fi
for part in 25 50 75 100; do
    head -c $((bytes * part / 100)) "$copy" >"$copy.part"
    begun=$(date +%s%N); shown=$("$exe" tree "$copy.part" 2>&1) || die "the log cut to $part of 100 does not open: $(tail -1 <<<"$shown")"; took=$(ms "$begun")
    echo "$((bytes * part / 100 / 1048576)) MiB, $(wc -l <<<"$shown") lines of tree: opened and shown in $took ms"
done
rm -r "$(dirname "$copy")"
inside "$with" rm -r "/fools/$base"
say "12-cost: done"
