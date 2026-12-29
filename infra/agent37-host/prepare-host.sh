#!/usr/bin/env bash
# Prepare an Agent37 `vm` instance (built from this folder's Dockerfile) so that
# `virtax-install up` can run against it. Run as root on the instance. Safe to
# run again: every step checks whether it is already done.
#
# Why each step exists:
#   1. Agent37 mounts the kernel's modules read-only and points
#      /lib/modules/<kernel> at them. DKMS has to write virtax's host module
#      there, so the symlink is replaced by a writable directory that links
#      back to the read-only tree.
#   2. virtax-install reads the kernel's configuration from
#      /lib/modules/<kernel>/build, which the headers package provides.
#   3. The root filesystem is a small overlay; the instance's real disk is
#      mounted at /root. virtax keeps its pool and state under /var/lib/virtax,
#      so that folder is bound onto the real disk.
#   5. Foolscap's volume has a folder of its own, outside its service's place.
set -euo pipefail

V=$(uname -r)
RO="/.agent37/modules/$V"
D="/lib/modules/$V"

# 1. Writable modules directory.
if [ -L "$D" ]; then
  rm "$D"
  mkdir "$D"
  for entry in "$RO"/* "$RO"/.[!.]*; do
    [ -e "$entry" ] || continue
    name=$(basename "$entry")
    case "$name" in
      modules.*) cp -a "$entry" "$D/$name" ;;
      *) ln -s "$entry" "$D/$name" ;;
    esac
  done
  depmod -a "$V"
  echo "modules: replaced the read-only symlink with a writable directory"
else
  echo "modules: already writable"
fi

# 2. Kernel headers for the running kernel.
if [ ! -e "$D/build/.config" ]; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y --no-install-recommends "linux-headers-$V"
  echo "headers: installed linux-headers-$V"
else
  echo "headers: already present"
fi

# 3. virtax's data on the instance's real disk.
mkdir -p /root/virtax/var /var/lib/virtax
if ! mountpoint -q /var/lib/virtax; then
  mount --bind /root/virtax/var /var/lib/virtax
  echo "data: bound /var/lib/virtax onto /root/virtax/var"
else
  echo "data: already bound"
fi
grep -q ' /var/lib/virtax ' /etc/fstab 2>/dev/null \
  || echo '/root/virtax/var /var/lib/virtax none bind 0 0' >> /etc/fstab

# 4. The BPF filesystem. virtax pins its network programs under /sys/fs/bpf.
#    systemd does not mount it on this image, so after a restart the
#    virtax-single-node service fails with "making /sys/fs/bpf/virtax-single-node:
#    No such file or directory" and every other virtax service waits on it.
if ! mountpoint -q /sys/fs/bpf; then
  mount -t bpf bpffs /sys/fs/bpf
  echo "bpf: mounted /sys/fs/bpf"
else
  echo "bpf: already mounted"
fi
grep -q ' /sys/fs/bpf ' /etc/fstab 2>/dev/null \
  || echo 'bpffs /sys/fs/bpf bpf rw,nosuid,nodev,noexec,relatime,mode=700 0 0' >> /etc/fstab

# 5. A folder of its own for Foolscap's volume. From virtax 0.1.25 a host service
#    can make no new file at the top of its own directory, so the volume's log
#    cannot be made there; cluster.toml names this folder instead:
#      config = { port = 7070, store = "/var/lib/fools-host/volume.log" }
#    It is on the real disk like virtax's data, and owned by the user the worker
#    runs the service as, which exists once `virtax-install up` has run with the
#    service in cluster.toml: run this script once more after that.
mkdir -p /root/fools-data /var/lib/fools-host
if ! mountpoint -q /var/lib/fools-host; then
  mount --bind /root/fools-data /var/lib/fools-host
  echo "volume: bound /var/lib/fools-host onto /root/fools-data"
else
  echo "volume: already bound"
fi
grep -q ' /var/lib/fools-host ' /etc/fstab 2>/dev/null \
  || echo '/root/fools-data /var/lib/fools-host none bind 0 0' >> /etc/fstab
if id virtax-fools-host >/dev/null 2>&1; then
  chown virtax-fools-host:virtax-fools-host /var/lib/fools-host
  chmod 750 /var/lib/fools-host
  echo "volume: /var/lib/fools-host is virtax-fools-host's"
else
  echo "volume: no user virtax-fools-host yet; run this again after virtax-install up"
fi

echo "ready: kernel $V, $(nproc) cpus, $(free -g | awk 'NR==2{print $2}') GiB memory"
