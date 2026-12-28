# 9. A fork gets a branch of its own, cut where its memory was. A machine appends
# a numbered line to a file of the volume through one open handle, without rest,
# and is captured in the middle of that and forked. Then the host service is
# killed, an idle machine is forked, and the fork's daemon is crashed. At the end a
# copy of the volume's log is read by `fools-host check`: through the store alone,
# without the committer, the wire or the daemons that wrote it. Every check says
# PASS or FAIL and what it saw.
#
# Each line is "N S", S being /sys/kernel/virtax/restored as the writer read it
# just before: "0 booted" in the parent, "1 carried" in a fork. A line lost or
# written twice breaks the count; a line of the parent's after the fork's own
# would be a "booted" after a "carried".
#
#   experiment 9-fork [REST]   the writer rests REST microseconds after each line,
#                              2000 if not said. With 0 it is in a write nearly all
#                              the time, and the capture nearly always finds one
#                              under way.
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
# The daemon's status. `vx machine call` prints the answer as it came, a protobuf message:
# the text is after a tag and a length, so it begins at the first brace.
status() { called "$1" Status | LC_ALL=C sed -n '/{/,$p' | LC_ALL=C sed '1s/^[^{]*//'; }
told() { status "$1" | jq -r ".volume.$2"; } # MACHINE FIELD
serving() { pgrep -f 'files/bin/fools-host' | head -1; }
has() { inside "$1" cat "$2" 2>/dev/null || echo "(not there)"; } # MACHINE FILE
count() { inside "$1" sh -c "wc -l <$2" 2>/dev/null | tr -d ' '; } # MACHINE FILE
# What the lines of MACHINE's file are: "N lines, K before the fork", or what is wrong with them.
lines_of() {
    inside "$1" cat "$at/lines" | awk '
        $1 != NR { print "line " NR " says " $1; bad = 1; exit }
        $3 == "carried" { carried++; next }
        carried { print "line " NR " is the parent'"'"'s, after " carried " of the fork'"'"'s own"; bad = 1; exit }
        END { if (!bad) print NR " lines, " NR - carried " before the fork" }'
}
grows() { local a b; a=$(count "$1" "$at/lines"); sleep 2; b=$(count "$1" "$at/lines"); [ "$b" -gt "$a" ] && echo yes || echo "no: $a then $b"; }
errors() { inside "$1" cat /lines.err 2>/dev/null | wc -l | tr -d ' '; }

logged=$(wc -l <"$hostlog")
base=$name at=/fools/$name
writer="until grep -q ' /fools fuse' /proc/mounts; do usleep 5000; done; mkdir -p $at; exec 3>>$at/lines; i=0
while :; do i=\$((i+1)); read r </sys/kernel/virtax/restored; echo \"\$i \$r\" >&3 || echo \$i >>/lines.err; usleep $rest; done"
make_net
make_machine null -- sh -c "$writer"; one=$machine
name=$base-two
make_machine null -- sleep infinity; two=$machine
until_mounted "$two"; until_there "$one" "$at/lines"
for _ in $(seq 100); do [ "$(count "$one" "$at/lines")" -ge 500 ] && break; sleep 0.2; done
inside "$two" sh -c "echo 'of two, before' > $at/before"

say "the writer $one, which rests $rest us after each line, is captured at about line $(count "$one" "$at/lines"), and forked"
name=$base-a
capture "$one"
inside "$two" sh -c "echo 'of two, after' > $at/after"
inside "$one" sh -c "echo 'of the parent' > $at/of-parent"
fork "$point" "$base-fork"; f=$forked
sleep 4
inside "$f" sh -c "echo 'of the fork' > $at/of-fork"
branch=$(told "$f" branch); origin=$(told "$f" origin.version)
say "the fork is $f, on branch $branch, cut at version $origin"

check "the host tells the fork its own id" "$f" "$(told "$f" machine)"
volume=$(told "$one" id)
check "the volume has a name, and all three machines are told the same" "$volume $volume" "$(told "$f" id) $(told "$two" id)"
check "the fork has a session of its own, given by the host" yes "$(a=$(told "$one" session); b=$(told "$f" session); [ ${#a} = 32 ] && [ ${#b} = 32 ] && [ "$a" != "$b" ] && echo yes || echo "no: $a and $b")"
check "the parent is on the main branch" 0 "$(told "$one" branch)"
check "the fork is on another" yes "$([ "$branch" -gt 0 ] 2>/dev/null && echo yes || echo "no: $branch")"
check "the fork's branch was cut from the main branch" 0 "$(told "$f" origin.branch)"
check "the parent's branch was cut from nothing" null "$(told "$one" origin)"
check "the fork has what was there before the capture" "of two, before" "$(has "$f" "$at/before")"
check "the fork has nothing a third machine wrote after" "(not there)" "$(has "$f" "$at/after")"
check "the fork has nothing its parent wrote after" "(not there)" "$(has "$f" "$at/of-parent")"
check "the parent has nothing of the fork's" "(not there)" "$(has "$one" "$at/of-fork")"
check "the third machine has nothing of the fork's" "(not there)" "$(has "$two" "$at/of-fork")"
check "the parent has what the third machine wrote after" "of two, after" "$(has "$one" "$at/after")"

say "the lines: every number once and in order, in the parent and in the fork"
parent=$(lines_of "$one"); forked_lines=$(lines_of "$f")
echo "parent: $parent"; echo "fork:   $forked_lines"
check "the parent's lines are whole, and all its own" yes "$(grep -Eq '^([0-9]+) lines, \1 before the fork$' <<<"$parent" && echo yes || echo no)"
check "the fork's lines are whole: the parent's to the cut, then its own" yes "$(grep -Eq '^[0-9]+ lines, [0-9]+ before the fork$' <<<"$forked_lines" && echo yes || echo no)"
cut=$(sed -n 's/.* lines, \([0-9]*\) before the fork/\1/p' <<<"$forked_lines")
check "the fork wrote lines of its own" yes "$([ "${forked_lines%% *}" -gt "${cut:-0}" ] 2>/dev/null && echo yes || echo no)"
check "the parent went on past the cut" yes "$([ "${parent%% *}" -gt "${cut:-0}" ] 2>/dev/null && echo yes || echo no)"
check "the parent still writes" yes "$(grows "$one")"
check "the fork still writes" yes "$(grows "$f")"
check "no write failed in the parent" 0 "$(errors "$one")"
check "no write failed in the fork" 0 "$(errors "$f")"
check "no two memories were found with one session" "0 0 0" "$(told "$one" collisions) $(told "$f" collisions) $(told "$two" collisions)"

old=$(serving)
say "the host service, process $old, is killed"
kill -9 "$old"
for _ in $(seq 150); do new=$(serving); [ -n "$new" ] && [ "$new" != "$old" ] && break; sleep 0.2; done
check "the worker started it again" "another process" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo "another process" || echo "process [$new]")"
sleep 5
check "it opened its log anew" 1 "$(tail -n "+$((logged + 1))" "$hostlog" | grep -c '^fools-host serves ')"
check "the volume has the name it had" "$volume $volume" "$(told "$one" id) $(told "$f" id)"
check "the fork is on its branch as before" "$branch" "$(told "$f" branch)"
check "the parent is on the main branch as before" 0 "$(told "$one" branch)"
check "the fork still has nothing of its parent's" "(not there)" "$(has "$f" "$at/of-parent")"
parent=$(lines_of "$one"); forked_lines=$(lines_of "$f")
echo "parent: $parent"; echo "fork:   $forked_lines"
check "the parent's lines are still whole" yes "$(grep -Eq '^([0-9]+) lines, \1 before the fork$' <<<"$parent" && echo yes || echo no)"
check "the fork's lines are still whole, with the same cut" "$cut" "$(sed -n 's/.* lines, \([0-9]*\) before the fork/\1/p' <<<"$forked_lines")"
check "the parent writes again" yes "$(grows "$one")"
check "the fork writes again" yes "$(grows "$f")"
check "no write failed in the parent" 0 "$(errors "$one")"
check "no write failed in the fork" 0 "$(errors "$f")"

say "a machine that has asked nothing for a while is forked: its fork is cut at the capture, not at what it last read"
inside "$one" sh -c "echo 'of the parent, late' > $at/late"
name=$base-b
capture "$two"
fork "$point" "$base-idle-fork"; g=$forked
sleep 4
check "the idle machine's fork is on a branch of its own" yes "$(b=$(told "$g" branch); [ "$b" -gt 0 ] 2>/dev/null && [ "$b" != "$branch" ] && echo yes || echo "no: $b")"
check "it has what was written just before its capture" "of the parent, late" "$(has "$g" "$at/late")"
check "its copy of the growing file stands still" still "$(a=$(count "$g" "$at/lines"); sleep 2; b=$(count "$g" "$at/lines"); [ "$a" = "$b" ] && [ "$a" -gt 0 ] && echo still || echo "$a then $b")"
check "the idle machine itself still sees the file grow" yes "$(grows "$two")"

say "the fork's daemon crashes; the one started in its place has no memory"
crash "$f"
for _ in $(seq 100); do [ "$(has "$f" "$at/of-fork")" = "of the fork" ] && break; sleep 0.2; done
check "it is on the fork's branch" "$branch" "$(told "$f" branch)"
check "it is told where that branch was cut" "$origin" "$(told "$f" origin.version)"
check "it has the fork's files" "of the fork" "$(has "$f" "$at/of-fork")"
check "and nothing of the parent's" "(not there)" "$(has "$f" "$at/of-parent")"
check "the fork's lines are whole, with the same cut" "$cut" "$(lines_of "$f" | sed -n 's/.* lines, \([0-9]*\) before the fork/\1/p')"
echo "the fork's writer, whose open file the crash broke: $(errors "$f") failed writes"

for it in "$one" "$f" "$g"; do
    say "machine $it"
    status "$it" | jq -c '.volume'
    called "$it" Events | grep -E 'attached|host-lost|gave-up|host-refuses|hook|configure'
done
vx machine stop "$one" --wait >/dev/null 2>&1 </dev/null
inside "$two" rm -r "$at"

say "a copy of the volume's log, read again from its first byte"
copy=$(mktemp -d)/volume.log
cp "${hostlog%/log}/store/volume.log" "$copy" || die "no copy of the volume's log"
recount=$("/proc/$(serving)/exe" check "$copy" 2>&1); sound=$?
grep -Ev '^branch [0-9]+ .*: tip [0-9]+, 0 of its own' <<<"$recount" | tail -n 16
check "the recount finds the log sound" 0 "$sound"
check "the recount reads the volume the machines were told" "volume $volume" "$(grep '^volume ' <<<"$recount")"
of_fork=$(grep -E "^branch $branch \"$f\" from branch 0 at version " <<<"$recount")
check "the recount has the fork's branch cut where the fork was told" "$origin" "$(sed -n 's/.* from branch 0 at version \([0-9]*\):.*/\1/p' <<<"$of_fork")"
# One thread writes, so at most one write was under way; the daemon's own questions are no operations.
carried=$(sed -n 's/.*; \([0-9]*\) of its own in sessions from before the cut.*/\1/p' <<<"$of_fork")
check "the fork did at most two operations again that were under way at its capture" yes "$([ "${carried:-9}" -le 2 ] && echo yes || echo "no: $carried")"
echo "under way at the capture and done again by the fork: ${carried:-?}"
rm -r "$(dirname "$copy")"
say "the host service's log since the start"
tail -n "+$((logged + 1))" "$hostlog"
say "$([ "$failed" = 0 ] && echo "9-fork: ALL PASS" || echo "9-fork: $failed FAILED")"
