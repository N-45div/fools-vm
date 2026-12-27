# 5. The mount, an open file and the identity across a hibernation and a wake.
make_net
make_machine '{"poll_us":0,"beat_ms":20}' --cpus 2 -- sh -c "until [ -e /fools/hello ]; do usleep 5000; done; exec $service hold /fools/counter /hold.log"
until_there "$machine" /hold.state
sleep 2
before=$(inside "$machine" cat /fools/host); echo "$before"
inside "$machine" cat /hold.state
vx machine hibernate "$machine" --wait || die "hibernate"
echo "phase: $(vx machine get "$machine" --json | jq -r .phase)"
sleep 5
vx machine wake "$machine" --wait || die "wake"
echo "phase: $(vx machine get "$machine" --json | jq -r .phase)"
sleep 6
inside "$machine" cat /fools/host
inside "$machine" sh -c 'cat /hold.state; sleep 1; cat /hold.state; cat /hold.log; cat /sys/kernel/virtax/restored'
inside "$machine" cat /fools/status
inside "$machine" cat /fools/events
