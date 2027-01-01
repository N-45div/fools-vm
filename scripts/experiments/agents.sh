# What 13-team and 14-rescue share: a team of agents, its captures and its copies. They set
# $team, $tasks, $hops, $rest and $patience, $base, $dir, $out, $work, $serial and $holder.
failed=0
check() { # WHAT EXPECTED SEEN
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected [$2], saw [$3]"; failed=$((failed + 1)); fi
}
serving() { pgrep -f 'files/bin/fools-host' | head -1; }
ms() { echo $((($(date +%s%N) - $1) / 1000000)); }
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
# Captures the whole team under one hold of its branch, by the machine $holder: sets $taken, and
# $held, which says at which version.
take_held() {
    local released
    inside "$holder" sh -c "rm -f /tmp/go /tmp/cut.out; nohup $service cut 169.254.77.1:7070 20 /tmp/go ${agents[*]} >/tmp/cut.out 2>&1 &"
    held=; for _ in $(seq 100); do held=$(inside "$holder" grep '^held ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
    [ -n "$held" ] || die "the branch was not held: $(inside "$holder" cat /tmp/cut.out 2>&1 | tail -2)"
    take_all "${agents[@]}"
    inside "$holder" touch /tmp/go
    released=; for _ in $(seq 100); do released=$(inside "$holder" grep '^released ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
    echo "$released" | cut -c1-2000
    check "the hold was intact, and every agent's machine was told of the cut" "true $(printf '%s\n' "${agents[@]}" | sort | xargs)" \
        "$(sed -n 's/.* intact=\([a-z]*\).*/\1/p' <<<"$released") $(sed -n 's/.* told=\([^ ]*\).*/\1/p' <<<"$released" | tr , '\n' | sort | xargs)"
}
