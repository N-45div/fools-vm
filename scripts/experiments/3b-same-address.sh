# 3b. A machine is ended without a word and one started from its point is given
# its address, as a rollback does. Its daemon next speaks, 20 s after it opened
# it, on the connection the parent held: does the host take it for the parent's?
make_net
make_machine '{"beat_ms":20000}' -- sleep infinity
until_there "$machine" /fools/hello
address=$(vx machine get "$machine" | grep -o '10\.[0-9.]*' | head -1)
lines=$(wc -l <"$hostlog")
sleep 1
capture "$machine"
vx machine stop "$machine" --force --wait >/dev/null </dev/null
try vx machine remove "$machine"
copy=$(vx disk copy "$(vx point get "$point" --json | jq -er '.disks[0].disk')" --name "$name-again" --json | id_of) || exit 1
disks=("$copy" "${disks[@]}")
vx disk wait "$copy" >/dev/null
forked=$(vx machine create "$copy" --point "$point" --name "$name-again" --net "eth0=$net:$address" --wait --json | id_of) || exit 1
say "parent $machine had $address; $forked now has it"
machines=("$forked")
sleep 24
inside "$forked" cat /fools/events
say "the host service's log since the capture"
tail -n "+$((lines + 1))" "$hostlog"
