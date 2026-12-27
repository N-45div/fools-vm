# Host image for running virtax on an Agent37 `vm` instance.
#
# virtax-install needs a Debian-family server with systemd as PID 1. The stock
# agent37-ubuntu template boots Agent37's own init, so this image boots systemd
# instead. Build and publish it with:
#
#   npx agent37 templates build . --name virtax-host
#
# Create the instance with "type": "vm". The kernel comes from Agent37, not from
# this image; virtax-install adds the matching headers and dkms itself.
FROM ubuntu:26.04

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      systemd systemd-sysv dbus udev kmod \
      sudo curl ca-certificates gnupg \
      iproute2 iputils-ping nftables iptables \
      e2fsprogs util-linux procps psmisc \
      openssh-client jq less nano \
 && rm -rf /var/lib/apt/lists/*

# Agent37 sets eth0's address before systemd starts and asks that nothing take
# the card over. Keep the kernel's name and MAC, and run no network manager.
RUN mkdir -p /etc/systemd/network \
 && printf '[Match]\nOriginalName=*\n\n[Link]\nNamePolicy=keep kernel\nMACAddressPolicy=none\n' \
      > /etc/systemd/network/00-keep-names.link \
 && systemctl mask systemd-networkd.service systemd-networkd.socket \
      systemd-networkd-wait-online.service

# Boot to a plain multi-user system: no graphical target, no login prompts on
# consoles that do not exist here.
RUN systemctl set-default multi-user.target \
 && systemctl mask getty@tty1.service console-getty.service

STOPSIGNAL SIGRTMIN+3
ENTRYPOINT ["/sbin/init"]
