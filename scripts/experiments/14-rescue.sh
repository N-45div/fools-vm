# 14. A team is spoiled by one bad write, and started again from before it. Three agents hand tasks
# to each other, as in 13-team. While they work:
#
#   the team is captured under a hold twice, and the points are kept;
#   another machine empties the outbox of agent 2, as a script that rotates logs would. No call
#   fails: the others read on from where they were, and never see what agent 2 writes from then on;
#   the team is captured once more, by somebody who has not noticed.
#
# The team comes to a stop with tasks undone. Then `fools-host bisect` is given a copy of the
# volume's log and a test that says only what the folder of a whole team is like: whoever hands a
# task on for the Nth time, or says it is done, was handed it. It must name the write that emptied the
# file. The newest points from before that version are started: that team must do every task
# once. As a control the points from after it are started too, and that team must not.
#
#   experiment 14-rescue [TASKS] [HOPS] [REST]
#
# 1000 tasks, at most 16 handoffs of each and 4000 microseconds of rest after a call, if not said.
tasks=${1:-1000} hops=${2:-16} rest=${3:-4000} team=3
# As in 13-team: an agent stops after about 30 s in which it hears nothing.
patience=$((30000000 / ((team - 1) * (rest + 1000))))
out=$(mktemp -d) work=$(mktemp -d)
mkdir "$out/together"; : >"$out/together/manifest"
base=$name serial=0 dir=$name/r1
# Asked with nothing it says how it is asked, and fails.
[[ $("/proc/$(serving)/exe" bisect 2>&1) == *"bisect LOG VERSION WORLD"* ]] || die "the host service on this worker has no bisect: build and push it first"

make_net
name=$base-h; make_machine null -- sleep infinity; holder=$machine
for _ in $(seq 100); do inside "$holder" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && break; sleep 0.2; done
inside "$holder" mkdir -p "/fools/$dir" || die "the holder cannot make /fools/$dir"
make_team 1
inside "$holder" touch "/fools/$dir/go" || die "the holder cannot reach the volume"
say "a team of $team has $tasks tasks: ${agents[*]}"

versions=() kept=()
# Captures the team, and keeps its points and the version they are of.
keep() {
    take_held
    versions+=("$(sed -n 's/.* at=\([0-9]*\).*/\1/p' <<<"$held")"); kept+=("${taken[*]}")
    echo "capture ${#versions[@]} of the team is of version ${versions[-1]}"
}
# Until agent 1 has done so many hundredths of what it will do: see 13-team.
until_done() { until_entries "${agents[0]}" $((tasks * (hops + 2) / team * $1 / 100)); }
until_done 15; keep
until_done 30; keep
until_done 40
say "another machine empties out-2, which has $(inside "$holder" sh -c "wc -c </fools/$dir/out-2") bytes"
inside "$holder" sh -c ": >/fools/$dir/out-2" || die "the file could not be emptied"
keep

say "the team works on until it stops"
finish r1 no together "${agents[@]}"
for it in "${agents[@]}"; do echo "the agent in $it knew of $(sed -n 's/^end \([0-9]*\) .*/\1/p' "$out/together/$it.journal") tasks done, of $tasks"; done
check "no call of any agent failed" 0 "$(cat "$out/together/"*.journal | grep -c -e '^failed ' -e '^missed ')"

say "what is known is that the folder was good at version ${versions[0]}, and is not now"
cat >"$work/whole" <<'EOF'
cd "$1" 2>/dev/null && ls out-* >/dev/null 2>&1 || exit 0
awk '{ task = $1 + 0; hop = $2 + 0 }
    $4 == "00" { needed[task "," hop]; next }
    { there[task "," hop]; if (hop > 1) needed[task "," (hop - 1)] }
    END { for (one in needed) if (!(one in there)) exit 1 }' out-*
EOF
copy=$work/volume.log
cp "$volumelog" "$copy" || die "no copy of the volume's log"
began=$(date +%s%N)
said=$("/proc/$(serving)/exe" bisect "$copy" "${versions[0]}" 0 sh "$work/whole" "$dir" 2>&1)
echo "$said"; echo "the search took $(ms "$began") ms"
bad=$(sed -n 's/^version \([0-9]*\) is where it goes wrong.*/\1/p' <<<"$said")
check "it names the write that emptied the file" "  it set the size of /$dir/out-2 to 0" "$(grep '^  it ' <<<"$said")"
[ -n "$bad" ] || die "there is no version to go back before"
newest=
for i in "${!versions[@]}"; do [ "${versions[$i]}" -ge "$bad" ] || newest=$i; done
check "the newest capture from before it is the second" 1 "$newest"

say "the second capture is started, and as a control the third"
began=$(date +%s%N)
# Each is a list of points.
start_all r1-rescued ${kept[1]}; rescued=("${made[@]}")
echo "the team of version ${versions[1]} works again after $(ms "$began") ms"
start_all r1-late ${kept[2]}; late=("${made[@]}")
finish r1-rescued yes together "${rescued[@]}"
echo "and has stopped after $(ms "$began") ms"
finish r1-late yes together "${late[@]}"

say "a copy of the volume's log, read again from its first byte"
cp "$volumelog" "$copy" || die "no copy of the volume's log"
recount=$("/proc/$(serving)/exe" check "$copy" 2>&1); sound=$?
tail -n 2 <<<"$recount" | cut -c1-300
check "the recount finds the log sound" 0 "$sound"
"/proc/$(serving)/exe" handoffs "$copy" "$out/together" >"$out/law.txt" 2>&1
grep '^world ' "$out/law.txt" | cut -c1-420
never() { sed -n "s/^world $1: .* done once, \([0-9]*\) never, .*/\1/p" "$out/law.txt"; }
some() { [ "$1" -gt 0 ] 2>/dev/null && echo yes || echo "no: [$1]"; }
check "the spoiled team never did some of its tasks" yes "$(some "$(never r1)")"
check "the team from before the write had every task in one place, and did each once" 1 \
    "$(grep -c "^world r1-rescued: .*, 0 nowhere, 0 in two places; at the end $tasks done once, 0 never, 0 more than once" "$out/law.txt")"
check "and nothing else is wrong with it" 0 "$(grep '^FAULT ' "$out/law.txt" | grep -c -e r1-rescued "${rescued[@]/#/-e}")"
check "the team from after the write never did some of its tasks either" yes "$(some "$(never r1-late)")"
rm -rf "$work" "$out"
say "$([ "$failed" = 0 ] && echo "14-rescue: ALL PASS" || echo "14-rescue: $failed FAILED")"
[ "$failed" = 0 ]
