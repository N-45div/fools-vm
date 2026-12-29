# 10. A fleet is forked as one. Two machines each append numbered lines to a
# file of their own, without rest, and each line also says how long the other's
# file was just before. A third machine holds their branch still, both are
# captured one after the other, and the hold is released. Then the two points are
# started: the copies must be on ONE new branch, cut at one version, each with
# its own file whole and the other's as its memory last saw it or longer, and
# they must go on seeing each other and nothing of the machines they came from.
# The points are started a second time, which must give a second such world.
# As a control the two are captured once more with no hold: those copies get a
# branch each, cut at two versions. At the end the host service is killed, and a
# copy of the volume's log is read by `fools-host check` and shown by
# `fools-host tree`. Every check says PASS or FAIL and what it saw.
#
# Each line is "N S restored O": N counts the writer's lines, S and restored are
# /sys/kernel/virtax/restored as it read it just before ("0 booted" in a machine
# that was created, "1 carried" in one started from a point), O is the size of
# the other writer's file as it saw it just before.
#
#   experiment 10-fleet [REST]   each writer rests REST microseconds after a line, 2000 if not said.
rest=${1:-2000}
failed=0
check() { # WHAT EXPECTED SEEN
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected [$2], saw [$3]"; failed=$((failed + 1)); fi
}
until_mounted() {
    for _ in $(seq 100); do inside "$1" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && return; sleep 0.2; done
    die "no volume in $1"
}
called() { # MACHINE METHOD
    local said; said=$(vx machine call "$1" fools-guest "/fools.guest.Daemon/$2" </dev/null 2>&1)
    jq -r '.text // .' <<<"$said" 2>/dev/null || printf '%s\n' "$said"
}
status() { called "$1" Status | LC_ALL=C sed -n '/{/,$p' | LC_ALL=C sed '1s/^[^{]*//'; }
told() { status "$1" | jq -r ".volume.$2"; } # MACHINE FIELD
serving() { pgrep -f 'files/bin/fools-host' | head -1; }
has() { inside "$1" cat "$2" 2>/dev/null || echo "(not there)"; } # MACHINE FILE
count() { inside "$1" sh -c "wc -l <$2" 2>/dev/null | tr -d ' '; } # MACHINE FILE
# What the lines of writer W are as MACHINE has them: "N lines, K before the fork", or what is
# wrong with them. The other's file was never seen shorter than before, nor longer than it is.
lines_of() { # MACHINE W
    local other=$((3 - $2)) size lines
    # First the lines, then the other file's size: it grows, and no line saw it longer than it is after.
    lines=$(inside "$1" cat "$at/lines-$2")
    size=$(inside "$1" sh -c "wc -c <$at/lines-$other" | tr -d ' ')
    awk -v size="$size" '
        $1 != NR { print "line " NR " says " $1; bad = 1; exit }
        $4 < seen { print "line " NR " saw the other file at " $4 " bytes, after " seen; bad = 1; exit }
        $4 > size { print "line " NR " saw the other file at " $4 " bytes, and it has " size; bad = 1; exit }
        { seen = $4 }
        $3 == "carried" { carried++; next }
        carried { print "line " NR " is of the machine it came from, after " carried " of its own"; bad = 1; exit }
        END { if (!bad) print NR " lines, " NR - carried " before the fork" }' <<<"$lines"
}
whole() { grep -Eq '^[0-9]+ lines, [0-9]+ before the fork$' <<<"$1" && echo yes || echo "no: $1"; }
before() { sed -n 's/.* lines, \([0-9]*\) before the fork/\1/p' <<<"$1"; }
grows() { local a b; a=$(count "$1" "$2"); sleep 2; b=$(count "$1" "$2"); [ "$b" -gt "$a" ] && echo yes || echo "no: $a then $b"; } # MACHINE FILE
still() { local a b; a=$(count "$1" "$2"); sleep 2; b=$(count "$1" "$2"); [ "$a" = "$b" ] && [ "$a" -gt 0 ] && echo still || echo "$a then $b"; } # MACHINE FILE
errors() { inside "$1" cat /lines.err 2>/dev/null | wc -l | tr -d ' '; }
writer() { # W
    echo "until grep -q ' /fools fuse' /proc/mounts; do usleep 5000; done; mkdir -p $at; exec 3>>$at/lines-$1; i=0
while :; do i=\$((i+1)); read r </sys/kernel/virtax/restored; o=\$(wc -c <$at/lines-$((3 - $1)) 2>/dev/null); echo \"\$i \$r \${o:-0}\" >&3 || echo \$i >>/lines.err; usleep $rest; done"
}
# Captures both writers, each to a point of its own: sets $p1 and $p2, and says how long each took.
capture_both() { # TAG
    local begun
    name=$base-$1-1; begun=$(date +%s%N); capture "$one"; p1=$point; echo "the capture of one took $((($(date +%s%N) - begun) / 1000000)) ms"
    name=$base-$1-2; begun=$(date +%s%N); capture "$two"; p2=$point; echo "the capture of two took $((($(date +%s%N) - begun) / 1000000)) ms"
}

logged=$(wc -l <"$hostlog")
base=$name at=/fools/$name
make_net
name=$base-1; make_machine null -- sh -c "$(writer 1)"; one=$machine
name=$base-2; make_machine null -- sh -c "$(writer 2)"; two=$machine
name=$base-3; make_machine null -- sleep infinity; three=$machine
until_mounted "$three"; until_there "$one" "$at/lines-1"; until_there "$two" "$at/lines-2"
for _ in $(seq 100); do [ "$(count "$one" "$at/lines-1")" -ge 300 ] && [ "$(count "$two" "$at/lines-2")" -ge 300 ] && break; sleep 0.2; done
say "the writers are $one and $two; $three holds their branch for their captures"
# The branch that is held is the one the asking machine's daemon is on, and a daemon says
# hello when it is first asked something: so the third machine looks at the volume first.
inside "$three" ls "$at" >/dev/null

inside "$three" sh -c "rm -f /tmp/go; nohup $service cut 169.254.77.1:7070 20 /tmp/go $one $two >/tmp/cut.out 2>&1 &"
for _ in $(seq 100); do held=$(inside "$three" grep '^held ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
echo "$held"
at_version=$(sed -n 's/.* at=\([0-9]*\).*/\1/p' <<<"$held")
check "the branch is held" yes "$([ -n "$at_version" ] && echo yes || echo "no: $(inside "$three" cat /tmp/cut.out 2>&1 | tail -2)")"
capture_both fleet
f1=$p1 f2=$p2
inside "$three" touch /tmp/go
for _ in $(seq 100); do released=$(inside "$three" grep '^released ' /tmp/cut.out 2>/dev/null) && break; sleep 0.1; done
echo "$released"
check "the hold was intact when it was released" true "$(sed -n 's/.* intact=\([a-z]*\).*/\1/p' <<<"$released")"
check "both writers' daemons were told of the cut" "$(printf '%s\n' "$one" "$two" | sort | xargs)" "$(sed -n 's/.* told=\([^ ]*\).*/\1/p' <<<"$released" | tr , '\n' | sort | xargs)"
inside "$three" sh -c "echo 'of three, after' > $at/after"
check "the writers write again after the release" "yes yes" "$(grows "$one" "$at/lines-1") $(grows "$two" "$at/lines-2")"

say "the two points are started: the copies"
fork "$f1" "$base-a1"; a1=$forked
fork "$f2" "$base-a2"; a2=$forked
sleep 4
branch=$(told "$a1" branch); origin=$(told "$a1" origin.version)
say "the copies are $a1 and $a2, on branch $branch, cut at version $origin"
check "the copies are on one branch" "$branch" "$(told "$a2" branch)"
check "which is not the main one" yes "$([ "$branch" -gt 0 ] 2>/dev/null && echo yes || echo "no: $branch")"
check "it was cut from the main branch at the version it was held at" "0 $at_version 0 $at_version" "$(told "$a1" origin.branch) $origin $(told "$a2" origin.branch) $(told "$a2" origin.version)"
check "the machines they came from are on the main branch" "0 0" "$(told "$one" branch) $(told "$two" branch)"
check "each copy is told its own id" "$a1 $a2" "$(told "$a1" machine) $(told "$a2" machine)"
check "the copies have nothing a third machine wrote after the cut" "(not there) (not there)" "$(has "$a1" "$at/after") $(has "$a2" "$at/after")"
inside "$a1" sh -c "echo 'of a copy' > $at/of-copy"
check "one copy has what the other writes" "of a copy" "$(has "$a2" "$at/of-copy")"
check "the machines they came from have not" "(not there) (not there)" "$(has "$one" "$at/of-copy") $(has "$two" "$at/of-copy")"
check "each copy sees the other's file grow" "yes yes" "$(grows "$a1" "$at/lines-2") $(grows "$a2" "$at/lines-1")"
sleep 1
for w in 1 2; do
    in_a1=$(lines_of "$a1" $w); in_a2=$(lines_of "$a2" $w); in_main=$(lines_of "$three" $w)
    echo "writer $w: on the copies' branch $in_a1; on the main branch $in_main"
    check "writer $w's lines are whole on the copies' branch: its machine's up to the cut, then its copy's" yes "$(whole "$in_a1")"
    check "and the other copy has the same beginning of them" "$(before "$in_a1")" "$(before "$in_a2")"
    check "its copy wrote lines of its own" yes "$([ "${in_a1%% *}" -gt "$(before "$in_a1")" ] 2>/dev/null && echo yes || echo no)"
    check "writer $w's lines on the main branch are whole, and none is a copy's" yes "$(grep -Eq '^([0-9]+) lines, \1 before the fork$' <<<"$in_main" && echo yes || echo "no: $in_main")"
    check "its machine went on past the cut" yes "$([ "${in_main%% *}" -gt "$(before "$in_a1")" ] 2>/dev/null && echo yes || echo no)"
done
check "no write failed anywhere" "0 0 0 0" "$(errors "$one") $(errors "$two") $(errors "$a1") $(errors "$a2")"
check "no two memories were found with one session" "0 0 0 0" "$(told "$one" collisions) $(told "$two" collisions) $(told "$a1" collisions) $(told "$a2" collisions)"

say "the two points are started a second time: a second world"
fork "$f1" "$base-b1"; b1=$forked
fork "$f2" "$base-b2"; b2=$forked
sleep 4
second=$(told "$b1" branch)
check "the second copies are on one branch" "$second" "$(told "$b2" branch)"
check "which is neither the first copies' nor the main one" yes "$([ "$second" -gt 0 ] 2>/dev/null && [ "$second" != "$branch" ] && echo yes || echo "no: $second")"
check "it was cut at the same version" "$at_version $at_version" "$(told "$b1" origin.version) $(told "$b2" origin.version)"
check "the second copies have nothing of the first" "(not there)" "$(has "$b1" "$at/of-copy")"
for w in 1 2; do
    in_b=$(lines_of "$b1" $w)
    check "writer $w's lines are whole in the second world, with the same beginning" "yes $(before "$(lines_of "$a1" $w)")" "$(whole "$in_b") $(before "$in_b")"
done
check "the first copies still see each other's files grow" "yes yes" "$(grows "$a1" "$at/lines-2") $(grows "$a2" "$at/lines-1")"
for it in "$b1" "$b2"; do vx machine stop "$it" --wait >/dev/null 2>&1 </dev/null; done

say "the control: the same two captures with no hold"
capture_both alone
fork "$p1" "$base-c1"; c1=$forked
fork "$p2" "$base-c2"; c2=$forked
sleep 4
echo "with no hold: one's copy is on branch $(told "$c1" branch), cut at $(told "$c1" origin.version); two's on branch $(told "$c2" branch), cut at $(told "$c2" origin.version)"
check "with no hold each copy is on a branch of its own" yes "$(x=$(told "$c1" branch); y=$(told "$c2" branch); [ "$x" -gt 0 ] 2>/dev/null && [ "$y" -gt 0 ] 2>/dev/null && [ "$x" != "$y" ] && echo yes || echo "no: $x and $y")"
check "and neither has the other's lines growing" "still still" "$(still "$c1" "$at/lines-2") $(still "$c2" "$at/lines-1")"
for it in "$c1" "$c2"; do vx machine stop "$it" --wait >/dev/null 2>&1 </dev/null; done

old=$(serving)
say "the host service, process $old, is killed"
kill -9 "$old"
for _ in $(seq 150); do new=$(serving); [ -n "$new" ] && [ "$new" != "$old" ] && break; sleep 0.2; done
check "the worker started it again, and it opened its log anew" "another process, 1" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo "another process" || echo "process [$new]"), $(opened "$logged")"
sleep 5
check "the copies are on their one branch as before" "$branch $branch" "$(told "$a1" branch) $(told "$a2" branch)"
check "and see each other's files grow again" "yes yes" "$(grows "$a1" "$at/lines-2") $(grows "$a2" "$at/lines-1")"
check "the machines they came from write again on the main branch" "0 0 yes yes" "$(told "$one" branch) $(told "$two" branch) $(grows "$one" "$at/lines-1") $(grows "$two" "$at/lines-2")"
check "no write failed anywhere" "0 0 0 0" "$(errors "$one") $(errors "$two") $(errors "$a1") $(errors "$a2")"

for it in "$one" "$a1"; do
    say "machine $it"
    status "$it" | jq -c '.volume'
    called "$it" Events | grep -E 'attached|held|host-lost|gave-up|host-refuses|hook|who-' | tail -12
done
for it in "$one" "$two" "$a1" "$a2"; do vx machine stop "$it" --wait >/dev/null 2>&1 </dev/null; done
inside "$three" rm -r "$at"

say "a copy of the volume's log, read again from its first byte, and shown as a tree"
copy=$(mktemp -d)/volume.log
cp "$volumelog" "$copy" || die "no copy of the volume's log"
recount=$("/proc/$(serving)/exe" check "$copy" 2>&1); sound=$?
tail -n 3 <<<"$recount"
check "the recount finds the log sound" 0 "$sound"
tree=$("/proc/$(serving)/exe" tree "$copy" 2>&1)
token=$(sed -n 's/.* token=[0-9a-f]\{24\}\([0-9a-f]\{8\}\) .*/\1/p' <<<"$held")
grep -A3 "fleet $token " <<<"$tree"
check "the tree has the fleet's two worlds, each with two members" "2 4" "$(grep -c "fleet $token start" <<<"$tree") $(grep -A2 "fleet $token start" <<<"$tree" | grep -c 'member mch_')"
check "the tree tells of no fault" 0 "$(grep -c '^FAULT' <<<"$tree")"
rm -r "$(dirname "$copy")"
say "the host service's log since the start"
tail -n "+$((logged + 1))" "$hostlog" | grep -E 'holds|hold |fleet|copy of|NOT with|fork of|STRANDED|FAILED|serves' | cut -c1-260
say "$([ "$failed" = 0 ] && echo "10-fleet: ALL PASS" || echo "10-fleet: $failed FAILED")"
