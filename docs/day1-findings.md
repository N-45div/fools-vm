# Day 1: what the platform does

**Run again on 0.1.22 and on 0.1.23, both on 2026-12-27: see "What 0.1.22
changed" and "On 0.1.23" at the end. Where those sections differ from the text
below, they are the ones that hold now.**

Measured on 2026-12-25 on virtax 0.1.21, one cluster on one VM of 4 processors
and 16 GB, itself a container (`systemd-detect-virt` says `docker`). Machines
had 512 MiB to 1 GiB. Every result is from a run unless it says "from source",
which means virtax's own source at v0.1.21.

To run one again: `FOOLS_VM=root@HOST scripts/experiment NAME`, with a name from
`scripts/experiments/`. Each removes what it makes.

| Question | Answer |
| --- | --- |
| 1. Is the mount visible? | Yes, to the command and to `exec`. A command can start before it. |
| 2. Does the host know who calls? | Yes, also with no egress. |
| 3. Does it all fork? | Mount, daemon and open handles do. Host connections do not. |
| 4. Can a fork be seen early? | Yes, from the comeback page, before the address changes. |
| 5. Hibernate and wake? | All survives, the host connection too. |
| 6. What does a trip cost? | About 3 us from the daemon's memory, 0.1 to 0.27 ms to the host (medians). |

## 1. Mount visibility: PASS

`scripts/experiment 1-mount`

```
command: saw the mount after 2 looks, uptime 0.73: hello from fools-guest
63 52 0:28 / /fools rw,nosuid,nodev,relatime master:2 - fuse.fools ...   (in exec)
```

The mount is made by the guest service with `mount(2)` and reaches the machine's
command and `vx machine exec` by propagation. User `nobody` can read it.

- The command started before the mount was there. Looking every 5 ms, it saw it
  on the second look.
- When the daemon was made to crash, reads gave `Transport endpoint is not
  connected` for about 1.1 s. Init started it again, it detached the dead mount
  and mounted anew, and both saw the new mount.
- A file open across the crash does not recover (3-fork, last run):

```
16.732889 count 11407: Connection aborted (os error 103)
16.734034 count 11408: Socket not connected (os error 107)
count=13900 errors=2494
```

For the design: a program that needs the volume at its start has to wait for it.
What only the daemon's memory holds is lost in a crash, and so is every open file.

## 2. Identity: PASS

`scripts/experiment 2-identity`, a machine whose network says `out: nothing`:

```
{"n":1,"peer":"10.128.0.2:53734","who":{"id":"mch_49d6...","name":"fools-x14316","from":null},"who_us":274,...}
wget to 1.1.1.1 exits 1
```

The host service passes the caller's address to `WhoIs` and gets the machine.
Most calls took 0.2 to 1 ms, one 17 ms. Asked about an address that is no
machine's, it says `NotFound: no machine on this worker has this address`.

## 3. Fork: PASS for the mount, PARTIAL for identity and connections

`scripts/experiment 3-fork`: five runs, two forks each, from one point.

**What carries on.** The same daemon process, with its memory; no new mount. A
program that wrote and read back through one open handle about every
millisecond had no error in the parent or in any fork. What was written before
the fork is in both; what one fork writes after it, the others do not see.

**Who a fork is.** `WhoIs` gives the fork's own id and name. `from` is there only
for a moment:

```
hook HOOK_AFTER_START_FROM_POINT
who-in-hook mch_73a8... "fools-x10243-a" from=Some("pnt_215b...") after 1259 us, 1 tries
fresh       mch_73a8... "fools-x10243-a" from=None
```

The cluster clears `from` once the machine is running (`cluster/src/apply.rs`,
line 5597, from source). Asked from within the hook, before answering it, the
point was there in all 8 forks where this was tried, on the first try.

**What init says is out of date.** `Configure` is not called again in a fork. When
it is called later, it gives the parent's id. Seen after a config change and after
a crash of the daemon, here in fork `mch_73a8...`:

```
configure machine=mch_faeae9ca2b2a57e51b16 why=WHY_STARTED
```

This confirms the separate report that a fork still holds its parent's machine id.

**The host connection.** One held open across the fork goes silent when the fork
gets a new address: no reset, no error, only our own 3 s limit ended it. A new
connection then works.

**A fork given its parent's address is worse.** `scripts/experiment
3b-same-address` ends the parent by force, removes it and gives its address to a
machine started from its point. The old connection then simply works, and the host
does not see that another machine is speaking:

```
conn 17938 10.128.0.2:35380 CHANGED MARK from Some("sequence=0") to "sequence=1" at n=2
```

Run once. The host noticed only because our own messages carry the page's
`sequence`. While parent and forks ran together, no such line appeared.

**Hooks.** `before-capture` came before the pause; `after-start-from-point` came in
the fork, after the new address (times below).

For the design:

- Use `WhoIs`, never the id in `Configure`.
- Ask for `from` within the hook and store it at once. If the daemon is down at
  that moment the lineage is lost, so record it at the capture as well.
- Do not tie an identity to a connection for its lifetime. Every message should
  carry the `sequence`, and the host should ask `WhoIs` again when it changes.

## 4. Early fork detection: PASS

Same runs. Milliseconds after the page's `time`, which the host writes before the
fork's processors run (from source). Two forks were started at once.

| Fork | first notice, by the page | sysfs seen changed | new address | hook |
| --- | --- | --- | --- | --- |
| run 2, a | 1.9 | 25.6 | 89 | 161 |
| run 2, b | 12.0 | 13.7 | 179 | 269 |
| run 3, a | 12.2 | 10.5 | 79 | 125 |
| run 3, b | before the clock was set | 43.2 | 504 | 647 |
| run 4, a | 6.2 | 24.2 | 111 | 172 |
| run 4, b | before the clock was set | 76.5 | 170 | 240 |
| run 5, a | 1.5 | 22.3 | 100 | 155 |
| run 5, b | before the clock was set | 39.2 | 129 | 215 |

(Run 1 was made before the probes were improved; it gave address 105 and 168, hook
183 and 214.)

- The page can be mapped through `/dev/mem` as root at `0xd0000`.
- `sequence` goes from 0 to 1 in a fork. In three forks the daemon acted on it
  while the wall clock still showed the time of the capture, so the page is ahead
  of sysfs and of the clock.
- These are times at which our threads looked, not times at which the signal was
  there. The looks were up to 438 ms apart, as the machine's processors were busy
  with our own probes.
- They are read from the guest's clock, which was behind the host's by some 13 to
  60 ms in most forks and by about 408 ms in run 3, b. The true times are later by
  about that much.
- **In the parent**, `resumes` went from 0 to 1 at the capture. `sequence` stayed 0
  and sysfs stayed `0 booted`.

For the design: compare `sequence` before each use of the host connection. It is
one read of memory and does not depend on a timer. Between the first notice and the
new address there are some 65 to 500 ms in which the fork has its parent's address
and the host may not be reachable; connections begun then time out. Reads that
need the host must wait through this.

## 5. Hibernate and wake: PASS

`scripts/experiment 5-hibernate`, run twice.

```
hook HOOK_BEFORE_CAPTURE
page ... sequence: 0 -> ... sequence: 1
held mch_1635... from=Some("mch_1635....18f490da0b6510a4") (conn 16838, seen as 10.128.0.2:56340)
hook HOOK_AFTER_WAKE
count=4600 errors=0
```

The mount, the daemon and the open handle survived with no error. Id, name and
address were the same. The held TCP connection survived too: it is `conn 16838`
before and after, over about 6 s of sleep. Longer sleeps were not tried.

`sequence` rises on a wake as it does in a fork, so the page alone cannot tell
them apart. The hook can, and so can `WhoIs`: the id changes only in a fork.

After a wake, and after some captures, new connections with a 20 ms limit missed it
again and again for about 5 s, among others that succeeded. After those 5 s our
probe allows 250 ms, so it is not known whether the slowness ends there.

## 6. Cost of a trip: PASS

`scripts/experiment 6-latency`: 4 KiB reads, 5000 a round, three rounds a size,
no other machine on the cluster. The lowest and highest round of the last run:

| | 1 processor, median | p99 | 2 processors, median | p99 |
| --- | --- | --- | --- | --- |
| FUSE, from the daemon's memory | 3.0-3.5 us | 25-34 us | 19-56 us | 85-310 us |
| FUSE, asking the host | 156-202 us | 3.2-4.2 ms | 255-270 us | 4.7-6.4 ms |
| TCP to the host, no FUSE | 185-215 us | 3.7-4.5 ms | 102-116 us | 0.24-1.4 ms |

An earlier run gave lower medians for reads that ask the host: 101 to 135 us with
one processor, 132 to 200 us with two. The worst single trip was 128 ms.

The daemon counted 5502 more reads for 5500 made, so the kernel's cache answered
none of them.

For the design: the network trip is most of the cost, not FUSE. Reads from memory
are 45 to 60 times cheaper with one processor in this run, so the daemon should
cache and read ahead. With two processors the memory read is slower; the likely
reason is waking the daemon on the other processor, which was not tested.

## Differences from the docs or from what we had taken as known

1. `WhoIs.from` was taken to name the point of a fork. It does so only until the
   machine runs.
2. The machine id in `Configure` is the parent's in a fork, even for a daemon
   started anew in it.
3. A wake raises `sequence` like a fork.
4. `virtax-install up` waits without end in sight if the host has no `python3`.
   `install-node.sh` uses it to read `held.json`, hides the error, shows `?` and
   goes on waiting until its 600 s limit. Installing `python3-minimal` fixed it.

## Worth reporting to virtax

- 2 above: `keep_from` in `guest/init/src/services.rs` does not give a service that
  is already kept the new machine id (from source).
- 4 above: check for `python3` first, or say what is missing.
- A question: could `from`, or the parent's id, stay readable after the start?

## Not tested

- More than one worker, so no move between workers and no fork on another one.
- Forks under load, more than two at once, or of machines with much memory in use.
- The control API as another way to learn a machine's lineage.
- Any real storage: files here live in the daemon's memory.

## What 0.1.22 changed

The cluster was upgraded in place on 2026-12-27 (`virtax-install up` with
0.1.22; no machines were running). Experiments 1, 2, 3, 3b and 5 were run again
once each with the same images as on day 1; 6 was not.

**Fixed upstream ([virtax#2352](https://github.com/boxd-sh/virtax/issues/2352)).**
A fork's guest service is now configured again with the fork's own id, before
the hook:

```
configure machine=mch_0ee1... why=WHY_CONFIG_CHANGED      (the fork's own id)
hook HOOK_AFTER_START_FROM_POINT
who-in-hook mch_0ee1... "fools-x29522-a" from=Some("pnt_9394...") after 7300 us
```

A later config change and a daemon started anew after a crash also get the
fork's id. Differences 2 and the first report under "Worth reporting" no longer
apply.

**The id from `Configure` is still late.** Milliseconds after the page's `time`,
in the three forks of these runs:

| Fork | first notice, by the page | new address | `Configure` with the new id | hook |
| --- | --- | --- | --- | --- |
| 3-fork, a | 20.7 | 69.6 | 119.4 | 131.9 |
| 3-fork, b | 52.8 | 96.1 | 157.2 | 184.0 |
| 3b | 7.0 | same address | 94.2 | 106.7 |

So for some 90 to 160 ms after a fork the daemon runs, serves the mount, and
still holds its parent's id from init. A daemon that named itself by that id
would write as its parent in that time. The design keeps `WhoIs` on the host as
the only source of identity; the page's `sequence` remains the earliest sign of a
fork.

**Unchanged.** The mount, the daemon and open handles carry on in a fork with no
error. `WhoIs.from` names the point within the hook and is cleared after. A held
host connection goes silent in a fork and new ones time out for a moment. A fork
given its parent's address keeps the old connection, and the host learns of it
only from our own `sequence`. A wake raises `sequence`, keeps id, address and the
held connection, and the hook is `after-wake`. A crash of the daemon breaks every
open file.

**For the upgrade itself.** A cluster of one worker upgrades in place only with
no machine running: the worker is drained first and there is no other to take
them. The cluster raises its rules from 10 to 11 an hour after its last node was
changed (07:21 UTC that day), after which it cannot go back to 0.1.21.

## On 0.1.23

The cluster was upgraded in place again the same day, 19:37 UTC
(`virtax-install up` with 0.1.23; no machines were running; the host module of
0.1.22 stayed loaded). Experiments 1, 2, 3, 3b and 5 were run again once each
with the day-1 images; 6 was not. Nothing they measure changed, and the release
notes name no change to host services, guest services, `WhoIs` or the hooks.

The id from `Configure` is as late as on 0.1.22. Milliseconds after the page's
`time`:

| Fork | first notice, by the page | new address | `Configure` with the new id | hook |
| --- | --- | --- | --- | --- |
| 3-fork, a | 17.0 | 53.1 | 80.8 | 98.4 |
| 3-fork, b | 12.2 | 93.9 | 145.2 | 160.7 |
| 3b | 12.5 | same address | 73.8 | 86.5 |

Over the six forks of both versions: 74 to 157 ms.

**One limit that shapes later runs** (from the release notes, not run here).
0.1.23 lets a line of machines, each started from a point of the one before,
pass 63 ([virtax#2398](https://github.com/boxd-sh/virtax/issues/2398)). But 64
such machines that all still run keep the newest from being captured,
hibernated or moved until an older one is gone. A run of many forks must fan out
from few points or stop the machines it is done with.

The cluster raises its rules from 11 to 12 at 20:42 UTC that day, after which it
cannot go back to 0.1.22.

## What remains on the cluster

Since 2026-12-27 the cluster runs the real services, on 0.1.23 (`fools/host:04da6b67cffc`,
`fools/guest:5f6e381fe549`, see `docs/service.md`). Experiments 1 to 6 need the
day-1 images named below: they use the spike's fixed files and probes, which
are gone. As it was left on day 1:

Services `fools-host` (`fools/host:98efcc6e9f8d`, at 169.254.77.1) and
`fools-guest` (`fools/guest:e9be24356be5`, with all three hooks). No machines,
disks, points or networks. The local registry also keeps older images:
`fools/host:fba2294fd39e` and `fools/guest` `7748e098d962`, `3a21048a3c06`,
`c55a4efe6f46`, `e5aeb442aa64`. `python3-minimal` was installed on the VM.
