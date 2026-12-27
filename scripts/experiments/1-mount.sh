# 1. Who sees the mount: the machine's command, started by init maybe before it
# is there, `vx machine exec`, another user; and after the daemon was killed.
make_net
make_machine '{"path":"/fools"}' -- sh -c '
    n=0; until [ -e /fools/hello ]; do n=$((n+1)); usleep 5000; done
    echo "command: saw the mount after $n looks, uptime $(cut -d" " -f1 /proc/uptime): $(cat /fools/hello)"
    echo "written by the command" > /fools/scratch
    grep fools /proc/self/mountinfo
    last=; while :; do now=$(cat /fools/hello 2>&1); [ "$now" = "$last" ] || echo "command: $(cut -d" " -f1 /proc/uptime) $now"; last=$now; usleep 20000; done'
until_there "$machine" /fools/hello
say "the command's own output"; vx machine logs "$machine" </dev/null
say "exec"
inside "$machine" sh -c 'ls -la /fools; cat /fools/scratch; echo "written by exec" > /fools/scratch; cat /fools/scratch; grep fools /proc/self/mountinfo; ls -l /proc/1/ns/mnt /proc/self/ns/mnt'
say "another user"
vx machine exec --no-terminal --user nobody "$machine" -- sh -c 'id -un; cat /fools/hello; echo x > /fools/hello' </dev/null
say "the daemon crashes; init starts it again, and it mounts anew"
crash "$machine"
for _ in 1 2 3 4 5 6 7 8; do inside "$machine" sh -c 'echo "exec: $(cut -d" " -f1 /proc/uptime) $(cat /fools/hello 2>&1)"'; sleep 0.2; done
sleep 2
vx machine logs "$machine" --tail 6 </dev/null
inside "$machine" cat /fools/events
