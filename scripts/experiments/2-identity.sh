# 2. The host service knows which machine calls, with the machine's egress none.
make_net
make_machine 'null' --egress eth0=none -- sleep infinity
until_there "$machine" /fools/hello
say "machine $machine"
vx machine get "$machine" | grep eth0
inside "$machine" cat /fools/host
say "the outside is closed to it"
inside "$machine" wget -T 3 -qO- http://1.1.1.1/ ; echo "wget to 1.1.1.1 exits $?"
say "from the host itself, whose address is no machine's"
exec 3<>/dev/tcp/169.254.77.1/7070 && echo '{"op":"who"}' >&3 && timeout 2 head -1 <&3
