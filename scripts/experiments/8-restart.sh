# 8. The host service is killed while a machine writes without rest. The worker
# starts it again; it opens its log anew. What was acknowledged is there, and the
# writer goes on through one open handle with no error. Every check says PASS or
# FAIL and what it saw.
failed=0
check() { # WHAT EXPECTED SEEN
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected [$2], saw [$3]"; failed=$((failed + 1)); fi
}
until_mounted() {
    for _ in $(seq 100); do inside "$1" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && return; sleep 0.2; done
    die "no volume in $1"
}
count_of() { inside "$1" cat /hold.state | sed 's/count=\([0-9]*\) .*/\1/'; }
errors_of() { inside "$1" cat /hold.state | sed 's/.*errors=//'; }
serving() { pgrep -f 'files/bin/fools-host' | head -1; }

lines=$(wc -l <"$hostlog")
at=/fools/$name
make_net
# The command starts before the mount is there: a directory made then would be on the machine's own disk.
make_machine null -- sh -c "until grep -q ' /fools fuse' /proc/mounts; do usleep 5000; done; mkdir -p $at && exec $service hold $at/counter /hold.log"; one=$machine
name=$name-two
make_machine null -- sleep infinity; two=$machine
until_mounted "$two"; until_there "$one" /hold.state
sleep 2
inside "$two" sh -c "echo 'before the kill' > $at/note"
before=$(count_of "$one")
old=$(serving)
say "the host service, process $old, is killed at count $before of the writer"
kill -9 "$old"
for _ in $(seq 150); do new=$(serving); [ -n "$new" ] && [ "$new" != "$old" ] && break; sleep 0.2; done
check "the worker started it again" "another process" "$([ -n "$new" ] && [ "$new" != "$old" ] && echo "another process" || echo "process [$new]")"
check "it opened its log anew" 1 "$(opened "$lines")"
sleep 5
after=$(count_of "$one")
say "the writer in $one: count $before before, $after after"
check "the writer went on" "yes" "$([ "$after" -gt "$before" ] && echo yes || echo no)"
check "the writer saw no error" "0" "$(errors_of "$one")"
inside "$one" cat /hold.log
check "two still has what it wrote before" "before the kill" "$(inside "$two" cat "$at/note")"
inside "$two" sh -c "echo 'after it' >> $at/note"
check "one reads what two wrote after" "before the kill after it" "$(inside "$one" cat "$at/note" | xargs)"
read=$(inside "$two" cat "$at/counter")
check "two reads a count the writer has reached" "yes" "$([ "$((10#$read))" -ge "$after" ] && echo yes || echo "no: $read")"

for it in "$one" "$two"; do
    say "machine $it: the events say when the host was lost and that it attached again"
    # The answer is printed as it came, a protobuf message and no JSON: the lines are in it as they are.
    vx machine call "$it" fools-guest /fools.guest.Daemon/Events </dev/null 2>&1 | grep -aE 'attached|host-lost|gave-up|host-refuses'
done
vx machine stop "$one" --wait >/dev/null 2>&1 </dev/null
inside "$two" rm -r "$at"
say "the host service's log since the start: it must say how many commits it found when it opened the log again"
tail -n "+$((lines + 1))" "$hostlog"
say "$([ "$failed" = 0 ] && echo "8-restart: ALL PASS" || echo "8-restart: $failed FAILED")"
