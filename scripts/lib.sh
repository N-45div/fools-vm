# Sourced by the scripts here: where things are, and how the VM is reached.
# FOOLS_VM is the ssh destination of the virtax host, such as root@host.example.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
target=x86_64-unknown-linux-musl
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$HOME/fools-target}
binaries=$CARGO_TARGET_DIR/$target/release

on_vm() {
    ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -o ConnectTimeout=60 -o LogLevel=ERROR \
        "${FOOLS_VM:?set FOOLS_VM to the ssh destination of the virtax host}" "$@"
}
