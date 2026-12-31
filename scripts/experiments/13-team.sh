# 13. A working team is forked. A few machines, an agent in each, have tasks to
# do between them and hand them to each other over the volume. The agents are
# programs (`fools-guest agent`): no model is asked anything. Which task an
# agent has is in its memory alone; what it handed on lies on the volume until
# the other has read it. At any moment a task is in one place, and it is to be
# done once.
#
# In each round, while the team works:
#
#   together   one more machine holds the branch, the whole team is captured, all
#              at once, and the points are started WORLDS times: each start is a
#              world with a copy of each, which finishes the team's work by itself;
#   one by one the first control: the team is captured again, one after the
#              other with no hold, as anybody can without a fleet fork, and
#              started once.
#
# In the second round the host service is killed while the worlds work. Every
# team, the first one too, then works until all tasks are done, or until it has
# heard nothing new for a while. Their journals are taken out of the machines,
# and `fools-host handoffs` holds them to a copy of the volume's log: the teams
# copied together must have every task in one place at the cut and done once;
# those copied one by one must have lost some.
#
#   experiment 13-team [ROUNDS] [WORLDS] [TASKS] [HOPS] [REST] [held|plain] [TEAM]
#
# 4 rounds, 2 worlds, 1000 tasks, at most 16 handoffs of each, 4000 microseconds
# of rest after a call, held and a team of 3, if not said. OUT names a directory
# on the host to keep the journals and the drawing of the worlds in.
#
# "plain" is the second control: the same on the service with branching switched
# off ("plain": true in its config, with a log of its own), so that the copies
# work in the directory of the team they are copies of, as on any network share.
# Then tasks must be done twice. Each line for an agent is taken by every copy of
# it, and each hands it on: with 2 worlds a task is three at its next handoff and
# nine at the one after. So say at most 3 or 4 HOPS with it, or it does not end.
rounds=${1:-4} starts=${2:-2} tasks=${3:-1000} hops=${4:-16} rest=${5:-4000} how=${6:-held} team=${7:-3}
# Rounds of looks at the others in which an agent hears nothing before it stops: about 30 s.
patience=$((30000000 / ((team - 1) * (rest + 1000))))
failed=0
check() { # WHAT EXPECTED SEEN
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected [$2], saw [$3]"; failed=$((failed + 1)); fi
}
serving() { pgrep -f 'files/bin/fools-host' | head -1; }
ms() { echo $((($(date +%s%N) - $1) / 1000000)); }
out=${OUT:-$(mktemp -d)}
case $how in held | plain) ;; *) die "held or plain, not $how" ;; esac
[ "$team" -ge 2 ] || die "a team is two agents at least"
# virtax gives a worker's memory out once: with 512M each, one of 16 GB has room for about 30 machines.
[ $((team * (starts + 2) + 1)) -le 24 ] || memory=256M
mkdir -p "$out/together" "$out/apart"; : >"$out/together/manifest"; : >"$out/apart/manifest"
work=$(mktemp -d)

entries() { inside "$1" sh -c "wc -l </team.journal" 2>/dev/null | tr -d ' '; }
until_entries() { # MACHINE COUNT
    for _ in $(seq 300); do [ "$(entries "$1")" -ge "$2" ] 2>/dev/null && return; sleep 0.1; done
    die "the agent in $1 does not get on"
}
# A machine for each agent of round ROUND's team: sets $agents. They begin once the file `go` is there.
make_team() { # ROUND
    local me
    agents=()
    for me in $(seq $team); do
        name=$base-r$1-$me
        make_machine null -- sh -c "until [ -e /fools/$dir/go ]; do usleep 5000; done
$service agent /fools/$dir /team.journal $me $team $tasks $hops $patience $rest >/team.out 2>/team.err; sleep infinity"
        agents+=("$machine")
    done
}
# Captures the machines one after the other: sets $taken, a point for each.
take_each() {
    local it
    taken=()
    for it in "$@"; do name=$base-p$((serial = serial + 1)); capture "$it"; taken+=("$point"); done
}
# Captures the machines all at once: sets $taken, a point for each, in the machines' order.
take_all() {
    local i pids=()
    taken=()
    for i in $(seq $#); do
        (
            vx machine capture "${!i}" --name "$base-p$((serial + i))" --json </dev/null | jq -er .id >"$work/$i.point" || exit 1
            vx point wait "$(cat "$work/$i.point")" >/dev/null && : >"$work/$i.ready"
        ) &
        pids+=($!)
    done
    wait "${pids[@]}"
    serial=$((serial + $#))
    for i in $(seq $#); do [ -s "$work/$i.point" ] && points=("$(cat "$work/$i.point")" "${points[@]}"); done
    for i in $(seq $#); do
        [ -e "$work/$i.ready" ] || die "no point of ${!i}"
        taken+=("$(cat "$work/$i.point")")
        rm -f "$work/$i.point" "$work/$i.ready"
    done
}
# Starts a copy of each agent from its point, all at once: sets $made, in the agents' order.
start_all() { # WORLD POINT...
    local world=$1 i pids=() it; shift
    made=()
    for i in $(seq $#); do
        (
            copy=$(vx disk copy "$(vx point get "${!i}" --json | jq -er '.disks[]|select(.name=="boot").disk')" --name "$base-$world-$i" --json | jq -er .id) || exit 1
            echo "$copy" >"$work/$i.disk"
            vx disk wait "$copy" >/dev/null || exit 1
            vx machine create "$copy" --point "${!i}" --name "$base-$world-$i" --net "eth0=$net" --wait --json </dev/null | jq -er .id >"$work/$i.machine"
        ) &
        pids+=($!)
    done
    wait "${pids[@]}"
    for i in $(seq $#); do
        [ -s "$work/$i.disk" ] && disks=("$(cat "$work/$i.disk")" "${disks[@]}")
        [ -s "$work/$i.machine" ] || die "the copy of agent $i for world $world did not start"
        it=$(cat "$work/$i.machine"); machines=("$it" "${machines[@]}"); made+=("$it")
        rm -f "$work/$i.disk" "$work/$i.machine"
    done
    # A world is whole before the next is started: which copies make a world is decided by the
    # order in which they first speak to the volume.
    for it in "${made[@]}"; do
        for _ in $(seq 300); do inside "$it" grep -q '^again ' /team.journal 2>/dev/null && continue 2; sleep 0.1; done
        die "the agent in the copy $it does not go on"
    done
}
# Waits until the agents of WORLD have stopped, and takes their journals into each DIRECTORY.
finish() { # WORLD PARENTS(yes|no) DIRECTORIES MACHINE...
    local world=$1 copied=$2 into=$3 i it parent to; shift 3
    for i in $(seq $#); do
        it=${!i} parent=-
        [ "$copied" = no ] || parent=${agents[$((i - 1))]}
        for _ in $(seq 600); do inside "$it" tail -n 1 /team.journal 2>/dev/null | grep -q '^end ' && break; sleep 0.3; done
        inside "$it" cat /team.journal >"$work/journal" 2>/dev/null
        tail -n 1 "$work/journal" | grep -q '^end ' || { echo "FAIL the agent in $it did not stop: $(inside "$it" cat /team.err 2>&1 | tail -1)"; failed=$((failed + 1)); }
        for to in $into; do
            cp "$work/journal" "$out/$to/$it.journal"
            echo "$it $parent $world $i $dir" >>"$out/$to/manifest"
        done
    done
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

if [ "$how" = plain ]; then
    [ "$hops" -le 4 ] || die "with branching switched off tasks multiply at every handoff: say at most 4 HOPS"
    said=$(grep -a -A2 '^fools-host serves ' "$hostlog" | tail -n 3 | grep -ac 'gives every machine the main branch')
    [ "$said" = 1 ] || die "the host service does not say it is plain: set \"plain\": true and a log of its own in its config first"
    say "branching is switched off; the volume's log is $volumelog"
fi
logged=$(wc -l <"$hostlog")
base=$name serial=0 began=$(date +%s)
make_net
name=$base-h; make_machine null -- sleep infinity; holder=$machine holder_disk=${disks[0]}
for _ in $(seq 100); do inside "$holder" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && break; sleep 0.2; done
say "a team of $team has $tasks tasks: $rounds rounds, $starts worlds of each cut"

for round in $(seq "$rounds"); do
    dir=$base/r$round
    inside "$holder" mkdir -p "/fools/$dir" || die "the holder cannot make /fools/$dir"
    make_team "$round"
    inside "$holder" touch "/fools/$dir/go" || die "the holder cannot reach the volume"
    # A task is handed on (HOPS + 1) / 2 times at the mean, each time in two journals, and done in
    # one: an agent's journal has about TASKS x (HOPS + 2) / TEAM entries at the end. The captures
    # come after 15, 30, 45 and 60 in a hundred of them, in turn.
    until_entries "${agents[0]}" $((tasks * (hops + 2) / team * (15 + 15 * ((round - 1) % 4)) / 100))
    say "round $round: the agents are in ${agents[*]}"
    [ "$round" != 1 ] || echo "in an agent's machine $(inside "${agents[0]}" cat /team.out)"

    # Together: held at one version, captured, released.
    inside "$holder" sh -c "rm -f /tmp/go /tmp/cut.out; nohup $service cut 169.254.77.1:7070 20 /tmp/go ${agents[*]} >/tmp/cut.out 2>&1 &"
    held=; for _ in $(seq 100); do held=$(inside "$holder" grep '^held ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
    [ -n "$held" ] || die "the branch was not held: $(inside "$holder" cat /tmp/cut.out 2>&1 | tail -2)"
    take_all "${agents[@]}"; together=("${taken[@]}")
    inside "$holder" touch /tmp/go
    released=; for _ in $(seq 100); do released=$(inside "$holder" grep '^released ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
    echo "$released" | cut -c1-2000
    check "the hold was intact, and every agent's machine was told of the cut" "true $(printf '%s\n' "${agents[@]}" | sort | xargs)" \
        "$(sed -n 's/.* intact=\([a-z]*\).*/\1/p' <<<"$released") $(sed -n 's/.* told=\([^ ]*\).*/\1/p' <<<"$released" | tr , '\n' | sort | xargs)"

    # One by one: the first control, a little later. With no branches there is nothing to compare it with.
    if [ "$how" != plain ]; then take_each "${agents[@]}"; apart=("${taken[@]}"); fi

    worlds=()
    for n in $(seq "$starts"); do start_all "r$round-w$n" "${together[@]}"; worlds+=("${made[*]}"); done
    [ "$how" = plain ] || { start_all "r$round-apart" "${apart[@]}"; alone=("${made[@]}"); }
    if [ "$round" = 2 ] && [ "$how" != plain ]; then
        old=$(serving); kill -9 "$old"; killed=$(date +%s%N)
        for _ in $(seq 300); do new=$(serving); [ -n "$new" ] && [ "$new" != "$old" ] && break; sleep 0.2; done
        check "the host service is killed while the worlds work, and started again" yes "$([ -n "$new" ] && [ "$new" != "$old" ] && echo yes || echo "no: [$new]")"
        for _ in $(seq 100); do inside "$holder" ls "/fools/$dir" >/dev/null 2>&1 && break; sleep 0.2; done
        echo "the volume answers again $(ms "$killed") ms after the kill"
    fi

    finish "r$round" no "together apart" "${agents[@]}"
    n=0
    for world in "${worlds[@]}"; do n=$((n + 1)); finish "r$round-w$n" yes together $world; done
    [ "$how" = plain ] || finish "r$round-apart" yes apart "${alone[@]}"
    sweep
    echo "round $round is done: $(($(date +%s) - began)) s"
done

say "a copy of the volume's log, read again from its first byte"
copy=$work/volume.log
cp "$volumelog" "$copy" || die "no copy of the volume's log"
echo "the log has $(stat -c %s "$copy") bytes"
recount=$("/proc/$(serving)/exe" check "$copy" 2>&1); sound=$?
tail -n 2 <<<"$recount" | cut -c1-300
check "the recount finds the log sound" 0 "$sound"
hold_to_law() { # WHICH
    "/proc/$(serving)/exe" handoffs "$copy" "$out/$1" "$out/$1.json" >"$out/$1.txt" 2>&1; sound=$?
    echo "$(grep -c '^FAULT' "$out/$1.txt") faults told"
    grep '^FAULT' "$out/$1.txt" | head -${FAULTS:-8} | cut -c1-260
    grep -v '^FAULT' "$out/$1.txt" | cut -c1-420
}
worst() { grep "^world [^ ]*$1" "$out/$2.txt" | sed -n "s/.* \([0-9]*\) $3\$/\1/p" | sort -n | head -1; } # NAMES WHICH WORDS: the least number
say "the teams copied together, held to the law"
hold_to_law together
if [ "$how" = plain ]; then
    check "with branching switched off the law is broken, as it must be" 1 "$sound"
    check "and in every world tasks were done more than once" yes "$([ "$(worst -w together 'more than once')" -gt 0 ] 2>/dev/null && echo yes || echo no)"
    check "no journal failed to read" 0 "$(grep -c ' journal: ' "$out/together.txt")"
else
    check "every task was in one place as its team was copied, and was done once" 0 "$sound"
    check "there are $((rounds * (starts + 1))) teams, and each did all its tasks" "$((rounds * (starts + 1)))" "$(grep -c "at the end $tasks done once, 0 never, 0 more than once" "$out/together.txt")"
    say "the teams copied one by one, held to the same law"
    hold_to_law apart
    check "copied one by one the law is broken, as it must be" 1 "$sound"
    # What the timing alone does: that each copy is alone on a branch is told as a fault too.
    check "in each such copy tasks were nowhere, or in two places, as it was made" "$rounds" \
        "$(sed -n 's/^world [^ ]*-apart: .* \([0-9]*\) nowhere, \([0-9]*\) in two places.*/\1 \2/p' "$out/apart.txt" | awk '$1 + $2 > 0' | wc -l)"
    check "the teams they were copied from kept it" "$rounds" "$(grep -c "at the end $tasks done once, 0 never, 0 more than once" "$out/apart.txt")"
    check "and each such copy of a team lost tasks" yes "$([ "$(grep -- '-apart:' "$out/apart.txt" | sed -n 's/.* \([0-9]*\) never, .*/\1/p' | sort -n | head -1)" -gt 0 ] 2>/dev/null && echo yes || echo no)"
    check "no journal failed to read" 0 "$(grep -c ' journal: ' "$out/apart.txt")"
    check "and no call failed there either, also not as the host was killed" 0 "$(grep -c ' failed: ' "$out/apart.txt")"
fi
rm -rf "$work"
[ -n "${OUT:-}" ] || rm -rf "$out"
say "the host service's log since the start"
tail -n "+$((logged + 1))" "$hostlog" | grep -E 'STRANDED|FAILED|serves|plain' | cut -c1-200 | tail -8
say "$([ "$failed" = 0 ] && echo "13-team: ALL PASS" || echo "13-team: $failed FAILED")"
[ "$failed" = 0 ]
