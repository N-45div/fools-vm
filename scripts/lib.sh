# Sourced by the scripts here: where things are, and how the VM is reached.
# FOOLS_VM is the ssh destination of the virtax host, such as root@host.example,
# or `here` where the scripts are run on that host itself.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
target=x86_64-unknown-linux-musl
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/fools-target}
binaries=$CARGO_TARGET_DIR/$target/release

on_vm() {
    if [ "${FOOLS_VM:?set FOOLS_VM to the ssh destination of the virtax host, or to here on that host}" = here ]; then
        # As ssh hands them to the shell there: joined by spaces.
        bash -c "$*"
        return
    fi
    ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o ConnectTimeout=60 -o LogLevel=ERROR "$FOOLS_VM" "$@"
}
