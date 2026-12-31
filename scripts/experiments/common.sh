# Runs on the virtax host, before each experiment's own part: makes things and
# removes them again when the script ends.
set -uo pipefail
. "$VX_ENV"
name=fools-x$$
service=/virtax/services/fools-guest/bin/fools-guest
hostlog=/var/lib/virtax/services/host/fools-host/log
# The volume's log: where the service's config says, else beside the config as the service itself has it.
volumelog=$(jq -r '.store // "store/volume.log"' "${hostlog%/log}/config.json" 2>/dev/null)
case $volumelog in /*) ;; *) volumelog=${hostlog%/log}/${volumelog:-store/volume.log} ;; esac
machines=() points=() disks=() net=

say() { printf '\n== %s\n' "$*"; }
die() { echo "FAILED: $*" >&2; exit 1; }
id_of() { jq -er .id || die "no id in the answer"; }
inside() { local m=$1; shift; vx machine exec --no-terminal --timeout 60s "$m" -- "$@" </dev/null; }

# How often the host service has opened its log since its own log had LINES lines; waits up to a
# minute for the first time. It reads its whole log before it serves, the longer the log the longer.
opened() { # LINES
    local n=0
    for _ in $(seq 300); do n=$(tail -n "+$(($1 + 1))" "$hostlog" | grep -ac '^fools-host serves '); [ "$n" -gt 0 ] && break; sleep 0.2; done
    echo "$n"
}

crash() { vx machine call "$1" fools-guest /fools.guest.Daemon/Crash </dev/null 2>&1 | tail -1; }

clean() {
    if [ -n "$KEEP" ]; then say "KEEP: left are ${machines[*]} ${points[*]} ${disks[*]} $net"; return; fi
    say "removing what was made"
    local it
    for it in "${machines[@]}"; do vx machine stop "$it" --wait >/dev/null 2>&1 </dev/null; done
    for it in "${machines[@]}"; do try vx machine remove "$it"; done
    for it in "${points[@]}"; do try vx point remove "$it"; done
    for it in "${disks[@]}"; do try vx disk remove "$it"; done
    [ -z "$net" ] || try vx network remove "$net"
    echo "left: $(vx machine list --json | jq '.machines|length') machines, $(vx disk list --json | jq '.disks|length') disks, $(vx point list --json | jq '.points|length') points, $(vx network list --json | jq '.networks|length') networks"
}
# Again for a while: a disk or a network is let go a moment after its machine.
try() {
    local said
    for _ in $(seq 40); do said=$("$@" 2>&1 </dev/null) && return; sleep 0.5; done
    echo "could not: $*: $said"
}
trap clean EXIT

make_net() { net=$(vx network create --name "$name" --json | id_of) || exit 1; }

# make_machine CONFIG [vx FLAGS...] -- COMMAND...: sets $machine once it runs. It has $memory, or 512M.
make_machine() {
    local config=$1 flags=() disk; shift
    while [ "$1" != -- ]; do flags+=("$1"); shift; done; shift
    disk=$(vx disk from-image docker.io/library/busybox:1.37 --name "$name-boot" --json | id_of) || exit 1
    disks+=("$disk")
    vx disk wait "$disk" >/dev/null || die "the boot disk"
    machine=$(vx machine create "$disk" --name "$name" --memory "${memory:-512M}" --net "eth0=$net" --service fools-guest \
        --config "fools-guest=$config" "${flags[@]}" --wait --json -- "$@" | id_of) || exit 1
    machines=("$machine" "${machines[@]}")
}

# capture MACHINE: sets $point once it is ready.
capture() {
    point=$(vx machine capture "$1" --name "$name-point" --json | id_of) || exit 1
    points=("$point" "${points[@]}")
    vx point wait "$point" >/dev/null || die "the point"
}

# fork POINT NAME [vx FLAGS...]: sets $forked once it runs. Each fork has its own
# copy of exactly the point's boot disk: virtax does not refuse another disk.
fork() {
    local from=$1 called=$2 copy; shift 2
    copy=$(vx disk copy "$(vx point get "$from" --json | jq -er '.disks[]|select(.name=="boot").disk')" --name "$called" --json | id_of) || exit 1
    disks=("$copy" "${disks[@]}")
    vx disk wait "$copy" >/dev/null || die "the copy"
    forked=$(vx machine create "$copy" --point "$from" --name "$called" --net "eth0=$net" "$@" --wait --json | id_of) || exit 1
    machines=("$forked" "${machines[@]}")
}

# Until `cat FILE` works in MACHINE.
until_there() {
    for _ in $(seq 100); do inside "$1" cat "$2" >/dev/null 2>&1 && return; sleep 0.2; done
    die "no $2 in $1"
}
