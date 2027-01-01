# Sourced by the shell of the live session (record.py), after common.sh and agents.sh: makes a
# team of three that works, and the few words the session is typed with.
#   capture_team          captures all three machines under one hold
#   start_team NAME       starts a copy of the team from that capture
#   on TEAM COMMAND...    runs COMMAND in the folder, in a machine of that team
team=3 tasks=1000 hops=16 rest=13000
patience=$((30000000 / ((team - 1) * (rest + 1000))))
out=$(mktemp -d) work=$(mktemp -d)
name=team$$ base=team$$ serial=0
dir=$name/work
live=${LIVE:?the directory that record.py watches}
declare -A first_of

# What the live view of a team shows, from inside one of its machines: how many tasks the folder
# says are done exactly once, and the last lines of each agent's file.
view='cd /fools/'$dir'; while :; do printf "\036"; cat out-* 2>/dev/null | awk "\$4 == \"00\" { n[\$1]++ } END { for (t in n) once += n[t] == 1; print once + 0 }"
for f in out-1 out-2 out-3; do printf "\035"; tail -n 9 $f 2>/dev/null; done; printf "\037"; usleep 250000; done'
watch_team() { # NAME MACHINE
    first_of[$1]=$2
    printf '%s' "$view" >"$live/view"
    echo "$1 $2" >>"$live/teams"
}
on() { local who=$1; shift; inside "${first_of[$who]}" sh -c "cd /fools/$dir && $*"; }
capture_team() {
    take_held >"$work/held.txt" 2>/dev/null
    grep -q ^FAIL "$work/held.txt" && { cat "$work/held.txt"; return 1; }
    good=$(sed -n 's/.* at=\([0-9]*\).*/\1/p' <<<"$held") kept=("${taken[@]}")
    echo "3 machines and the folder captured at version $good"
    echo "writes waited $(sed -n 's/.* after=\([0-9]*ms\).*/\1/p' "$work/held.txt")"
}
start_team() { # NAME
    local began; began=$(date +%s%N)
    start_all "$1" "${kept[@]}" 2>/dev/null
    watch_team "$1" "${made[0]}"
    echo "team '$1' works on from version $good, after $(ms "$began") ms"
}

make_net
name=$base-h; make_machine null -- sleep infinity; first_of[outsider]=$machine holder=$machine
for _ in $(seq 100); do inside "$holder" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && break; sleep 0.2; done
inside "$holder" mkdir -p "/fools/$dir"
make_team 1
watch_team first "${agents[0]}"

# What the search is told: in the folder of a whole team, whoever hands a task on for the Nth time,
# or says it is done, was handed it. As in 14-rescue.
cat >/tmp/whole.sh <<EOF
cd "$dir" 2>/dev/null && ls out-* >/dev/null 2>&1 || exit 0
EOF
cat >>/tmp/whole.sh <<'EOF'
awk '{ task = $1 + 0; hop = $2 + 0 }
    $4 == "00" { needed[task "," hop]; next }
    { there[task "," hop]; if (hop > 1) needed[task "," (hop - 1)] }
    END { for (one in needed) if (!(one in there)) exit 1 }' out-*
EOF
cd "$work"
