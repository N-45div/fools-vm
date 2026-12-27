# 3 and 4. A machine with a file of the mount held open and in use is captured
# and forked twice; what the daemon saw in the parent and in each fork. Its two
# processors let the watch look without rest while the rest runs on the other.
make_net
make_machine '{"poll_us":0,"beat_ms":20}' --cpus 2 -- sh -c "until [ -e /fools/hello ]; do usleep 5000; done; exec $service hold /fools/counter /hold.log"
until_there "$machine" /hold.state
sleep 3
inside "$machine" sh -c 'echo "written before the fork" > /fools/scratch; cat /hold.state'
lines=$(wc -l <"$hostlog")
say "parent $machine is captured"
capture "$machine"
sleep 2
fork "$point" "$name-a"; one=$forked
fork "$point" "$name-b"; two=$forked
sleep 6
for it in "$machine" "$one" "$two"; do
    say "machine $it"
    vx machine get "$it" | grep -E 'Name|eth0'
    inside "$it" cat /hold.state
    sleep 1
    inside "$it" sh -c 'cat /hold.state; cat /hold.log; cat /fools/scratch; grep fools /proc/self/mountinfo; cat /fools/host; cat /sys/kernel/virtax/restored'
    inside "$it" cat /fools/status
    echo "-- events"; inside "$it" cat /fools/events
done
say "writes in one are not seen in another"
inside "$one" sh -c 'echo "of fork a" > /fools/scratch'; for it in "$machine" "$one" "$two"; do inside "$it" cat /fools/scratch; done
say "a new config for the other fork: the machine id init gives with it"
vx machine services "$two" fools-guest --config 'fools-guest={"poll_us":0,"beat_ms":21}' </dev/null; sleep 2
inside "$two" sh -c 'grep configure /fools/events'
say "the daemon of a fork crashes: the machine id init gives its successor"
crash "$one"; sleep 3
inside "$one" cat /fools/events; inside "$one" cat /fools/host; inside "$one" sh -c 'grep -v "round before" /hold.log; cat /hold.state'
say "the host service's log since the capture"
tail -n "+$((lines + 1))" "$hostlog"
