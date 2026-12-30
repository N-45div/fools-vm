# 11. The proof run. Many forks, in several shapes, and every answer a program
# was given is held to the volume's log afterwards.
#
# In each round two machines are created, and in each a witness runs
# (`fools-guest witness`): it appends numbered, tagged lines to a file of its
# own, reads the other's file, and keeps a journal on the machine's own disk of
# what every call returned. While they write:
#
#   alone   one is captured and WIDE copies are started from the point at once,
#           then the other with half as many;
#   deep    a copy is captured and copied, and its copy again, DEPTH times;
#   fleet   a third machine holds the branch, both are captured, and the two
#           points are started twice: two worlds of two copies;
#   below   a copy of a fleet's world is captured and copied alone;
#   wake    in the second round a copy is hibernated and woken while it writes;
#   kill    in the third round the host service is killed while copies write.
#
# Every witness is then stopped, which makes it read its file whole, and its
# journal is taken out of the machine. At the end a copy of the volume's log is
# recounted (`fools-host check`), and `fools-host history` holds every journal
# to it. The round's machines, points and disks are removed as it ends.
#
#   experiment 11-proof [ROUNDS] [WIDE] [DEPTH] [SHAPES] [REST]
#
# ROUNDS 6, WIDE 8, DEPTH 4 if not said. SHAPES is "all", or "alone" for the
# first shape only. Each witness rests REST microseconds after a line, 3000 if
# not said. OUT names a directory on the host to keep the journals, the manifest
# and the times in.
#
# SHAPES "plain" is the baseline: the first shape only, on the same service
# with branching switched off ("plain": true in its config), so that a copy
# shares the main branch with the machine it is a copy of, as on a file system
# that knows nothing of forks. The cluster's config must have given the service
# that, and an empty log of its own, before: this only looks whether it says so.
# Then the history must NOT be sound.
rounds=${1:-6} wide=${2:-8} depth=${3:-4} shapes=${4:-all} rest=${5:-3000}
failed=0
check() { # WHAT EXPECTED SEEN
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected [$2], saw [$3]"; failed=$((failed + 1)); fi
}
serving() { pgrep -f 'files/bin/fools-host' | head -1; }
ms() { echo $((($(date +%s%N) - $1) / 1000000)); }
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"; : >"$out/manifest"; : >"$out/captures"; : >"$out/starts"
work=$(mktemp -d)

witness() { # DIR W
    echo "until grep -q ' /fools fuse' /proc/mounts; do usleep 5000; done; mkdir -p $1
$service witness $1/lines-$2 /w.journal $1/lines-$((3 - $2)) /w.stop $rest; sleep infinity"
}
# What the manifest says of each machine: its parent, its fleet, and which writer it is a copy of.
declare -A parent_of fleet_of writer_of
note() { parent_of[$1]=$2 fleet_of[$1]=$3 writer_of[$1]=$4; } # MACHINE PARENT FLEET W
lines() { inside "$1" sh -c "wc -l </w.journal" 2>/dev/null | tr -d ' '; }
# Until MACHINE's journal has grown by so many entries: its witness has gone on.
goes_on() { # MACHINE ENTRIES
    local from; from=$(lines "$1")
    for _ in $(seq 150); do [ "$(lines "$1")" -ge $((${from:-0} + $2)) ] 2>/dev/null && return; sleep 0.2; done
    echo "FAIL the witness in $1 does not go on"; failed=$((failed + 1))
}
# take MACHINE: captures it while its witness writes: sets $point, and notes how long it took.
take() {
    local begun; begun=$(date +%s%N)
    capture "$1"
    ms "$begun" >>"$out/captures"
}
# copies POINT PARENT FLEET COUNT: starts so many machines from the point at once: sets $made.
copies() {
    local from=$1 i pids=() it disk
    made=() serial=$((serial + 1))
    for i in $(seq "$4"); do
        (
            copy=$(vx disk copy "$(vx point get "$from" --json | jq -er '.disks[]|select(.name=="boot").disk')" --name "$name-c$serial-$i" --json | jq -er .id) || exit 1
            echo "$copy" >"$work/$BASHPID.disk"
            vx disk wait "$copy" >/dev/null || exit 1
            begun=$(date +%s%N)
            it=$(vx machine create "$copy" --point "$from" --name "$name-c$serial-$i" --net "eth0=$net" --wait --json </dev/null | jq -er .id) || exit 1
            echo "$it $(ms "$begun")" >"$work/$BASHPID.machine"
        ) &
        pids+=($!)
    done
    for i in "${pids[@]}"; do
        wait "$i"
        [ -s "$work/$i.disk" ] && disks=("$(cat "$work/$i.disk")" "${disks[@]}")
        if [ -s "$work/$i.machine" ]; then
            read -r it disk <"$work/$i.machine"
            machines=("$it" "${machines[@]}"); made+=("$it"); echo "$disk" >>"$out/starts"
            note "$it" "$2" "$3" "${writer_of[$2]}"
        else
            echo "FAIL a copy of $2 did not start"; failed=$((failed + 1))
        fi
        rm -f "$work/$i.disk" "$work/$i.machine"
    done
    forks=$((forks + ${#made[@]}))
}
# finish MACHINE...: stops their witnesses, takes their journals, and writes them into the manifest.
finish() {
    local it w
    for it in "$@"; do inside "$it" touch /w.stop >/dev/null 2>&1 & done; wait
    for it in "$@"; do
        for _ in $(seq 200); do inside "$it" tail -n 1 /w.journal 2>/dev/null | grep -q '^end ' && break; sleep 0.2; done
        inside "$it" cat /w.journal >"$out/$it.journal" 2>/dev/null
        tail -n 1 "$out/$it.journal" | grep -q '^end ' || { echo "FAIL the witness in $it did not end"; failed=$((failed + 1)); }
        w=${writer_of[$it]}
        echo "$it ${parent_of[$it]} ${fleet_of[$it]} $dir/lines-$w $dir/lines-$((3 - w))" >>"$out/manifest"
        finished=$((finished + 1))
    done
}
# Stops and removes the machines named, which are finished.
drop() {
    local it
    for it in "$@"; do vx machine stop "$it" --wait >/dev/null 2>&1 </dev/null & done; wait
}
# Removes all that the round made, but the holder and the network.
sweep() {
    local it
    for it in "${machines[@]}"; do [ "$it" = "$holder" ] || vx machine stop "$it" --wait >/dev/null 2>&1 </dev/null & done; wait
    for it in "${machines[@]}"; do [ "$it" = "$holder" ] || try vx machine remove "$it"; done
    for it in "${points[@]}"; do try vx point remove "$it"; done
    for it in "${disks[@]}"; do [ "$it" = "$holder_disk" ] || try vx disk remove "$it"; done
    machines=("$holder") points=() disks=("$holder_disk")
}

if [ "$shapes" = plain ]; then
    said=$(grep -a -A2 '^fools-host serves ' "$hostlog" | tail -n 3 | grep -ac 'gives every machine the main branch')
    [ "$said" = 1 ] || die "the host service does not say it is plain: set \"plain\": true and a log of its own in its config first"
    say "branching is switched off; the volume's log is $volumelog"
fi
logged=$(wc -l <"$hostlog")
base=$name forks=0 serial=0 wanted=0 finished=0 began=$(date +%s)
make_net
name=$base-h; make_machine null -- sleep infinity; holder=$machine holder_disk=${disks[0]}
for _ in $(seq 100); do inside "$holder" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && break; sleep 0.2; done
inside "$holder" ls /fools >/dev/null
say "the proof run: $rounds rounds, $wide copies of a point at once, $depth deep, shapes: $shapes"

for round in $(seq "$rounds"); do
    dir=$base/r$round
    name=$base-r$round-1; make_machine null -- sh -c "$(witness "/fools/$dir" 1)"; one=$machine; note "$one" - - 1
    name=$base-r$round-2; make_machine null -- sh -c "$(witness "/fools/$dir" 2)"; two=$machine; note "$two" - - 2
    name=$base-r$round
    goes_on "$one" 120; goes_on "$two" 20
    say "round $round: the writers are $one and $two"

    # Alone: copies of one point at once, each on a branch of its own.
    take "$one"; copies "$point" "$one" - "$wide"; first=("${made[@]}")
    take "$two"; copies "$point" "$two" - $((wide / 2)); second=("${made[@]}")
    [ "${#first[@]}" -gt 0 ] && [ "${#second[@]}" -gt 0 ] || die "no copy of a writer started"
    wanted=$((wanted + wide + wide / 2))
    for it in "${first[@]}" "${second[@]}"; do goes_on "$it" 8; done
    if [ "$round" = 2 ] && [ "$shapes" = all ]; then
        it=${first[0]}
        vx machine hibernate "$it" --wait >/dev/null 2>&1 </dev/null; slept=$?
        vx machine wake "$it" --wait >/dev/null 2>&1 </dev/null
        check "a copy is hibernated and woken while it writes" "0 0" "$slept $?"
        goes_on "$it" 8
    fi
    if [ "$round" = 3 ] && [ "$shapes" = all ]; then
        old=$(serving); kill -9 "$old"; killed=$(date +%s%N)
        for _ in $(seq 300); do new=$(serving); [ -n "$new" ] && [ "$new" != "$old" ] && break; sleep 0.2; done
        check "the host service is killed while copies write, and started again" "another process" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo "another process" || echo "process [$new]")"
        goes_on "${first[0]}" 8; goes_on "$one" 8
        echo "the witnesses wrote again $(ms "$killed") ms after the kill"
    fi
    deep=${first[$((${#first[@]} - 1))]}
    [ "$shapes" = all ] || { finish "$deep"; drop "$deep"; }
    finish "${first[@]:0:$((${#first[@]} - 1))}" "${second[@]}"
    drop "${first[@]:0:$((${#first[@]} - 1))}" "${second[@]}"

    if [ "$shapes" = all ]; then
        # Deep: a copy of a copy of a copy.
        chain=("$deep")
        for _ in $(seq 2 "$depth"); do
            take "$deep"; copies "$point" "$deep" - 2
            [ "${#made[@]}" -gt 0 ] || die "no copy of a copy started"
            wanted=$((wanted + 2))
            deep=${made[0]}; chain+=("${made[@]}")
            goes_on "$deep" 8
        done
        finish "${chain[@]}"; drop "${chain[@]}"

        # Fleet: both writers at one cut, started twice. The branch that is held is the one the
        # holder's daemon speaks on, which it must do again if the host service was started anew.
        inside "$holder" ls "/fools/$dir" >/dev/null || die "the holder cannot reach the volume"
        inside "$holder" sh -c "rm -f /tmp/go /tmp/cut.out; nohup $service cut 169.254.77.1:7070 20 /tmp/go $one $two >/tmp/cut.out 2>&1 &"
        held=; for _ in $(seq 100); do held=$(inside "$holder" grep '^held ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
        [ -n "$held" ] || die "the branch was not held: $(inside "$holder" cat /tmp/cut.out 2>&1 | tail -2)"
        begun=$(date +%s%N)
        take "$one"; p1=$point; take "$two"; p2=$point
        inside "$holder" touch /tmp/go
        released=; for _ in $(seq 100); do released=$(inside "$holder" grep '^released ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
        echo "the hold lasted about $(ms "$begun") ms"
        check "the fleet's hold was intact when it was released" true "$(sed -n 's/.* intact=\([a-z]*\).*/\1/p' <<<"$released")"
        check "both writers' daemons were told of the cut" "$(printf '%s\n' "$one" "$two" | sort | xargs)" "$(sed -n 's/.* told=\([^ ]*\).*/\1/p' <<<"$released" | tr , '\n' | sort | xargs)"
        fleet=()
        for world in a b; do
            copies "$p1" "$one" "$round$world" 1; fleet+=("${made[@]}")
            copies "$p2" "$two" "$round$world" 1; fleet+=("${made[@]}")
            # A world is whole before the next is started: which copies make a world is decided
            # by the order in which they first speak to the volume.
            for it in "${fleet[@]: -2}"; do goes_on "$it" 12; done
        done
        check "the fleet's two worlds have two copies each" 4 "${#fleet[@]}"
        # Below: a copy of a fleet's copy, alone.
        wanted=$((wanted + 6))
        take "${fleet[0]}"; copies "$point" "${fleet[0]}" - 2; below=("${made[@]}")
        for it in "${below[@]}"; do goes_on "$it" 8; done
        finish "${below[@]}" "${fleet[@]}"
    fi
    goes_on "$one" 8; goes_on "$two" 8
    finish "$one" "$two"
    sweep
    echo "round $round is done: $forks copies so far, $finished journals, $(($(date +%s) - began)) s"
done

say "what was made"
stats() { sort -n "$1" | awk '{ a[NR] = $1 } END { if (NR) print NR " times: least " a[1] " ms, median " a[int((NR + 1) / 2)] " ms, most " a[NR] " ms"; else print "none" }'; }
echo "captures while a witness wrote: $(stats "$out/captures")"
echo "starts of a copy from a point:  $(stats "$out/starts")"
check "every copy that was asked for started, and every witness ended" "$wanted copies, $((wanted + 2 * rounds)) journals" "$forks copies, $(grep -l '^end ' "$out"/*.journal | wc -l) journals"

say "a copy of the volume's log, read again from its first byte"
copy=$work/volume.log
cp "$volumelog" "$copy" || die "no copy of the volume's log"
echo "the log has $(stat -c %s "$copy") bytes"
begun=$(date +%s%N)
recount=$("/proc/$(serving)/exe" check "$copy" 2>&1); sound=$?
tail -n 2 <<<"$recount" | cut -c1-300
echo "the recount took $(ms "$begun") ms"
check "the recount finds the log sound" 0 "$sound"
say "the journals of all witnesses, held to the log"
begun=$(date +%s%N)
history=$("/proc/$(serving)/exe" history "$copy" "$out" 2>&1); sound=$?
grep -c '^FAULT' <<<"$history" | sed 's/$/ faults told/'
grep '^FAULT' <<<"$history" | head -${FAULTS:-12} | cut -c1-260
grep -v '^FAULT' <<<"$history" | cut -c1-400
echo "it took $(ms "$begun") ms"
echo "$history" >"$out/history.txt"
if [ "$shapes" = plain ]; then
    check "the history is NOT sound, as it must be with branching switched off" 1 "$sound"
    check "and it tells of lines of two machines in one file, not of a journal that does not read" "yes 0" "$(grep -q 'faults:.* number [0-9]' <<<"$history" && echo yes || echo no) $(grep -c ' journal: ' <<<"$history")"
else
    check "the history finds no fault" 0 "$sound"
fi
rm -rf "$work"
[ -n "${OUT:-}" ] || rm -rf "$out"
say "the host service's log since the start"
tail -n "+$((logged + 1))" "$hostlog" | grep -E 'STRANDED|FAILED|serves|plain' | cut -c1-200 | tail -8
say "$([ "$failed" = 0 ] && echo "11-proof: ALL PASS" || echo "11-proof: $failed FAILED")"
[ "$failed" = 0 ]
