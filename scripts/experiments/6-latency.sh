# 6. What a read of 4 KiB costs: from the daemon's memory, from the host service
# through the daemon, and from the host service without the mount.
reads() { inside "$machine" grep reads /fools/status; }
make_net
for cpus in 1 2; do
    make_machine 'null' --cpus $cpus -- sleep infinity
    until_there "$machine" /fools/hello
    say "$cpus processors; 5500 reads (500 to warm up), as the daemon counts them"
    reads; inside "$machine" $service bench /fools/block-mem 5000; reads
    for _ in 1 2 3; do
        inside "$machine" $service bench /fools/block-mem 5000
        inside "$machine" $service bench /fools/block-host 5000
        inside "$machine" $service bench-host 169.254.77.1:7070 5000
    done
done
