# 7. Two machines of one network on one volume: what a shell does in one, the
# other has at once, both ways. Every check says PASS or FAIL and what it saw.
# The volume outlives the machines, so all is done in a directory of this run.
failed=0
check() { # WHAT EXPECTED SEEN
    if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: expected [$2], saw [$3]"; failed=$((failed + 1)); fi
}
# Until the volume is mounted in MACHINE; a file operation then waits for the host by itself.
until_mounted() {
    for _ in $(seq 100); do inside "$1" grep -q ' /fools fuse' /proc/mounts 2>/dev/null && return; sleep 0.2; done
    die "no volume in $1"
}
called() { # MACHINE METHOD
    local said; said=$(vx machine call "$1" fools-guest "/fools.guest.Daemon/$2" </dev/null 2>&1)
    jq -r '.text // .' <<<"$said" 2>/dev/null || printf '%s\n' "$said"
}
sum() { inside "$1" md5sum "$2" | cut -d' ' -f1; }

lines=$(wc -l <"$hostlog")
at=/fools/$name makers=()
make_net
make_machine null -- sleep infinity; one=$machine
name=$name-two
make_machine null -- sleep infinity; two=$machine
until_mounted "$one"; until_mounted "$two"
say "one is $one, two is $two"

say "files, both ways"
inside "$one" sh -c "mkdir -p $at/deep/er && echo 'from one' > $at/note"
check "two reads what one wrote" "from one" "$(inside "$two" cat "$at/note")"
inside "$two" sh -c "echo 'and two' >> $at/note"
check "one reads what two appended" "from one and two" "$(inside "$one" cat "$at/note" | xargs)"
inside "$two" mv "$at/note" "$at/deep/er/moved"
check "one sees two's rename" "$at/deep/er/moved" "$(inside "$one" find "$at" -type f)"
inside "$one" truncate -s 4 "$at/deep/er/moved"
check "two sees one's truncate" "from" "$(inside "$two" cat "$at/deep/er/moved")"
inside "$one" rm -r "$at/deep"
check "two sees one's removal" "" "$(inside "$two" ls -A "$at")"
inside "$two" ls "$at/deep"; echo "ls of what is gone exits $?"

say "a file of 20 MB from each"
inside "$one" sh -c "time dd if=/dev/urandom of=$at/big-one bs=1M count=20"
inside "$two" sh -c "time dd if=/dev/urandom of=$at/big-two bs=1M count=20"
check "one's file read in two" "$(sum "$one" "$at/big-one")" "$(sum "$two" "$at/big-one")"
check "two's file read in one" "$(sum "$two" "$at/big-two")" "$(sum "$one" "$at/big-two")"

say "100 rounds of ping and pong: each waits for the other's number before it writes the next"
inside "$one" sh -c "echo 0 > $at/ping; echo 0 > $at/pong"
inside "$two" sh -c "n=1; while [ \$n -le 100 ]; do until [ \"\$(cat $at/ping)\" = \$n ]; do :; done; echo \$n > $at/pong; n=\$((n+1)); done; echo done" >"/tmp/$name.pong" &
ponging=$!
said=$(inside "$one" sh -c "from=\$(cut -d' ' -f1 /proc/uptime); n=1; while [ \$n -le 100 ]; do echo \$n > $at/ping; until [ \"\$(cat $at/pong)\" = \$n ]; do :; done; n=\$((n+1)); done; echo done; echo \"from \$from to \$(cut -d' ' -f1 /proc/uptime) s\" >&2")
wait "$ponging"
check "one came to the end" "done" "$said"
check "two came to the end" "done" "$(cat "/tmp/$name.pong")"; rm -f "/tmp/$name.pong"

say "both make files in one directory at the same time"
inside "$one" mkdir "$at/many"
for it in "$one" "$two"; do inside "$it" sh -c "for n in \$(seq 200); do echo $it > $at/many/$it-\$n; done" & makers[${#makers[@]}]=$!; done
wait "${makers[@]}"
check "one lists all" 400 "$(inside "$one" ls "$at/many" | wc -l)"
check "two lists all" 400 "$(inside "$two" ls "$at/many" | wc -l)"

say "a file that is open in two and removed in one"
inside "$one" sh -c "echo 'still here' > $at/held"
inside "$two" sh -c "exec 3<$at/held; echo open > $at/is-open; until [ ! -e $at/held ]; do :; done; cat <&3" >"/tmp/$name.held" &
holding=$!
inside "$one" sh -c "until [ -e $at/is-open ]; do :; done; rm $at/held"
wait "$holding"
check "two still reads it" "still here" "$(cat "/tmp/$name.held")"; rm -f "/tmp/$name.held"

inside "$one" rm -r "$at"
for it in "$one" "$two"; do
    say "machine $it: volume.machine must be this id, volume.branch 0, and the two sessions differ"
    called "$it" Status
    echo "-- events"; called "$it" Events
done
say "the host service's log since the start: one hello for each machine, unless a connection was lost"
tail -n "+$((lines + 1))" "$hostlog"
say "$([ "$failed" = 0 ] && echo "7-share: ALL PASS" || echo "7-share: $failed FAILED")"
