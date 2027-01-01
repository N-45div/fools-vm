# Foolscap

**Fork a team of agents mid-work, with the files they share.**

Three agents, each in its own [virtax](https://virtax.dev) machine, work on one
shared folder. You fork all three while they work. The copies are a whole team
again: each remembers what it was doing, they see each other's files, and they see
nothing the first team does from then on. Start the fork twice and you have two
teams going two ways from the same point in the work. If a bad write spoils the team, a search of the folder's
history finds it, and a [capture from before it](#a-team-started-again-from-before-it-was-spoiled) starts the team again. We went up to twelve teams from
one point, and to teams of eight.

**See it with no cluster.** The recorded runs are in the repository. On Linux x86-64, with `tar` and no Rust, take `fools` from [the release](https://github.com/N-45div/fools-vm/releases/tag/v0.1.0):

```sh
chmod +x fools-x86_64-unknown-linux-musl
./fools-x86_64-unknown-linux-musl try                                          # two worlds compared, and the write that spoiled one
./fools-x86_64-unknown-linux-musl tree docs/runs/raw/2026-12-31-twelve-copies.tar.xz
scripts/recount                                                                # the table below, counted again in Python
```

Or build it, with Rust:

```sh
cargo build --release -p fools-host
target/release/fools try
```

```text
             one version of /fools
                     │
 agent 1 ────────────┼──────────────►  the first team goes on, on the main branch
 agent 2 ────────────┼──────────────►
 agent 3 ────────────┤
                     ├─ world 1: agents 1' 2' 3' and their own /fools
                     └─ world 2: agents 1" 2" 3" and their own /fools
```

virtax already forks a machine: its memory and its disk. What it cannot fork is what
machines *share*, because no single machine owns it. A copy that comes back to a
plain shared folder writes into the files of the machine it was copied from. A copy
that gets a private folder has lost its teammates. Foolscap is a shared folder,
`/fools` in every machine, that forks with them.

That is for trying two ways forward from the same half-done work and keeping the better
team, for starting a whole team again from before it went wrong, and for looking into a
copy of a team that misbehaves while the first one works on.

Five words are used below. The folder is kept as one log, and every change to it makes a new
**version**: a place in that log. The log has **branches**: machines you start share the main
one, and a fork gets a new one. The version at which a branch leaves its parent is its
**cut**. A virtax capture is of one machine, so to fork a team Foolscap makes writes to
the folder wait while its machines are captured: that is a **hold**. The copies of a held
team go on one new branch together, one of each machine: a **fleet fork**. Second copies of the
same machines go on a second branch.

## The test

A task is in exactly one place at any moment: in one agent's memory, on the volume
waiting to be read, inside a `write` that the volume has not done yet, or done. Nothing on the
volume says what is in a memory. So if a team is forked, no task is lost and none is
doubled **only if every memory and the volume are copied as of one version**.

[`13-team`](scripts/experiments/13-team.sh) puts that to the test on a real cluster.
Three machines, or eight, hand 1,000 numbered tasks to each other and are forked in the middle
of it. Every copy first writes down what is in its memory, and that is held against
the volume's log. Then the teams work on to the end, and the log is counted:

| How the team was forked | Team of | Copied teams | As copied: tasks nowhere / in two places | At the end: done once / never / more than once |
|---|---|---|---|---|
| **With a fleet fork**, two teams from each of four points | 3 | 8 | **0 / 0** of 8,000 | **8,000 / 0 / 0** |
| **With a fleet fork**, four teams from each of two points | 8 | 8 | **0 / 0** of 8,000 | **8,000 / 0 / 0** |
| **With a fleet fork**, twelve teams from one point | 3 | 12 | **0 / 0** of 12,000 | **12,000 / 0 / 0** |
| One machine after the other, with no hold | 3 | 5 | **130 / 109** of 5,000 | 1,057 / 3,943 / 0 |
| One machine after the other, with no hold | 8 | 2 | **263 / 233** of 2,000 | 312 / 1,688 / 0 |
| With a hold, on a share that does not branch | 3 | 2 | not asked: nothing is cut | 0 / 0 / **2,000** |

The three lower rows are controls, the first of them from two runs added up. They have to fail, or the experiment does, and they show
that the check can tell.

- In the first two of them the captures are a moment apart, and the tasks that moved in that
  moment are lost or doubled. Their last column is no evidence about timing: without a
  fleet fork each copy is alone on a branch of its own and cannot finish the team's work.
- The last row is a run of its own, on a service with branching switched off: one round,
  and at most 3 handoffs for a task instead of 16, because there every
  copy takes every line and the tasks multiply. The copies write into the files of the
  team they were copied from: it is one set of 1,000 tasks, counted here for each of the
  two copies, and the first team's work is spoiled too.

The agents are programs that follow a rule. No model is asked anything, because what is
tested is the volume. What each run printed is in [`docs/runs`](docs/runs/README.md).

**Count it again yourself.** The volume's whole log and every agent's journal, for all the runs in
that table, are in [`docs/runs/raw`](docs/runs/raw) (6 MB). This takes a few seconds and needs
Python 3 and nothing else, no build and no cluster:

```sh
scripts/recount           # the table, counted from the raw logs
scripts/recount --plant   # harms the evidence in memory, five ways: each must be noticed
```

[`scripts/recount`](scripts/recount) shares no code with the check that the runs were held to. It reads
the log byte by byte from its documented form, and comes to the same numbers.

## What else is shown, and what would have shown it wrong

| Claim | How it was tested | Result | The control |
|---|---|---|---|
| A fork has exactly the past its memory knew | [`11-proof`](scripts/experiments/11-proof.sh): 168 forks in 7 rounds. Every append a program was told of, and the end and the hash of every read, are held to the log afterwards | 133,739 appends and 32,652 reads, **0 faults** | One round with branching off: **138,518 faults** |
| An append caught in flight is done once on each side | `fools-host check` reads a copy of the log again from its first byte and looks for every operation's number in all of it | 112 appends were under way at a capture and sent again by the copy: each is there once on each side | Tests that give the checker [a store that tells its records wrong](crates/fools-host/tests/recount_tips.rs), and compare it with [a slow one that tries every possibility](crates/fools-host/tests/recount_oracle.rs) |
| Forks of single machines hold over lost messages, late copies, crashes and restarts | Random runs of up to 40 simulated machines, repeatable from a seed: [`fork.rs`](crates/fools-guest/tests/fork.rs). Fleet forks have seven fixed cases: [`fleet.rs`](crates/fools-guest/tests/fleet.rs) | every branch is exactly what its clients were told | [254 bugs](scripts/mutants) planted in the code, one at a time |
| The service can be killed under working machines, if it has read its log again within 30 s | [`8-restart`](scripts/experiments/8-restart.sh), and a round of `11-proof` and of `13-team` | no failed write. The longest wait for writes was 17 s: 49 busy machines on 4 processors | none |

**What it costs** ([`12-cost`](scripts/experiments/12-cost.sh)): an append that is safe on the disk of
the worker, the server that runs the machines, when it returns takes 1.29 ms at the median,
against 0.63 ms for `write` and `fdatasync` on the machine's own disk. A copy starts in 427 ms,
against 137 ms for a machine without the volume. That was on virtax 0.1.26; one run on 0.1.29 gave
0.91 ms against 0.47, and 416 ms against 299. A hold, in which writes wait, lasted 0.3 to
0.9 s for two machines (`11-proof`). In the runs of the table it lasted 1.1 to 1.3 s for three machines
(6 holds), and 2.6 and 4.4 s for eight.

All of it was measured on one worker: 4 virtual CPUs, 16 GB, itself a virtual machine. The team
forks in the first table ran on virtax 0.1.29. The numbers in the second are from 0.1.26, and
`11-proof`, `10-fleet`, `9-fork`, `8-restart` and `7-share` passed again on 0.1.29.

## Choose a world, or find where one went wrong

Every version of every branch can still be read, so a log can be asked about afterwards. These tools
read a copy of it and change nothing:

```sh
fools-host tree LOG                           # the branches, and which was cut from which
fools-host diff LOG 2 6                       # what each of two worlds did since they parted
fools-host bisect LOG VERSION 2 COMMAND...    # the operation after which COMMAND fails
fools-host export LOG 2@1500 DIR              # the folder as branch 2 had it at version 1500
```

`diff` tells the paths only one world changed from those that both did, and of these the ones that
are not alike. `bisect` runs a test of yours in the folder as it was at one version after
another, and halves what is left. We asked it about the control in the last row of the first table, where the
copies write into the first team's files: which write was the first to hand a task on a second time?

```text
version 519 is where it goes wrong, found in 18 tries of 43075 versions:
  it wrote 34 bytes at byte 5644 of /fools-x4101279/r1/out-3
```

It is the first task that a copy of agent 3 handed on by itself, after the one it was forked in the middle of: its journal has
the same tag as that line. None of the 28 teams copied with a fleet fork has such a write.
[`scripts/worlds`](scripts/worlds) asks this again of the recorded logs, and `fools try` asks the same two questions. Neither needs a cluster.
[This](docs/runs/2027-01-01-worlds.txt) is what `scripts/worlds` printed.

### A team started again from before it was spoiled

[`14-rescue`](scripts/experiments/14-rescue.sh) does the whole of it on a cluster. A team of three is captured twice
while it works. Then another machine empties one agent's file, as a script that rotates logs would. No
call fails, but the others read on from where they were and miss what is written there from then on. Somebody
captures the team a third time, without having noticed. Then it stops, with most of its work undone.

`bisect` gets a test that knows only what a whole team's folder is like, and names the write. The newest
capture from before it is started, and as a control the one from after it:

| Team | Tasks done once | Never |
|---|---|---|
| The spoiled one | 258 | 742 |
| **Started from the capture before the write** | **1,000** | **0** |
| Started from the capture after it | 258 | 742 |

The search took 0.12 s, for 4,030 versions of a small folder, and the team worked again 0.7 s after its start was asked
for. [A second run](docs/runs/2027-01-01-14-rescue-again.txt) came to the same, but for one task: 257 and 743.
[This](docs/runs/2027-01-01-14-rescue.txt) is the first.

Where a test fails, passes and fails again, `bisect` finds one such place, not always the first. It
names the last cut before the fault too: if you kept the points of that fork, you can start the team again
from there.

## How it works

```text
  machine                                        worker
 ┌───────────────────────────────┐              ┌──────────────────────────────────┐
 │ program ── /fools ── FUSE     │   TCP, one   │ fools-host                       │
 │              fools-guest ─────┼─ question ──►│  one thread commits ── one log   │
 │              ▲                │   at a time  │  which machine calls? ask virtax │
 │ virtax's comeback page        │              │  which branch is it on? the log  │
 └───────────────────────────────┘              └──────────────────────────────────┘
```

1. **Every answer carries a version.** The volume is one append-only log with many
   branches, and a version is a place in it. The guest daemon keeps the newest version
   it was told, `seen`, *in its memory*. So when the memory is copied, the copy knows
   precisely how much of the volume it has seen.
2. **The copy finds out by itself.** virtax writes a counter into a page of the machine's
   memory before it lets a copy run. The daemon looks at it before it uses any answer. (That
   page is no published interface of virtax: a page of another version is refused, and then
   the daemon does not mount.) If it has changed, the memory was carried on: the daemon
   introduces itself again to `fools-host`, the service on the worker. It says what it `was`,
   the machine and the branch it was last told it is on, and what it has `seen`. A copy gets a
   branch cut at exactly that version. Nothing guesses; what does not fit the log's own record
   is refused.
   ([`client.rs`](crates/fools-guest/src/client.rs), [`committer.rs`](crates/fools-host/src/committer.rs))
3. **An operation in flight is done once on each side.** Its number is in the copied memory.
   The copy sends it again under that number. If its branch does not have it yet, it is done
   there; if it does, the copy is told what it returned. The original gets its own answer.
4. **A team is forked at one version.** `fools-guest cut` asks `fools-host` to hold the branch
   for as long as the captures take. Writes wait and reads go on. Each captured memory
   carries the cut away with it. The copies that say they have seen exactly that version
   are put on one new branch together, one of each machine; a second copy of a machine begins
   a second branch. If the hold fails, a copy ends up alone, not on a branch
   that its memory contradicts. (`hold` and `join` in
   [`committer.rs`](crates/fools-host/src/committer.rs), `cut` in [`tools.rs`](crates/fools-guest/src/tools.rs))
5. **Who is calling is not the caller's word.** `fools-host` asks virtax which machine has an
   address, and hands that address a random word it must bring back. A message left behind by
   a machine that is gone cannot speak for the next one at its address.

[`docs/service.md`](docs/service.md) has the protocol, every guarantee, everything that is *not*
guaranteed, and the runs that failed with what they taught us. The storage engine's own
promises are in [`DESIGN.md`](crates/fools-store/DESIGN.md).

## Where to look

| | |
|---|---|
| [`crates/fools-store`](crates/fools-store) | The versioned, branchable log. No unsafe code, no network, no virtax |
| [`crates/fools-host`](crates/fools-host) | The service on the worker, and the tools that read a log: `check`, `history` and `handoffs` hold it to what was promised, `tree`, `diff`, `bisect` and `export` show it |
| [`crates/fools-guest`](crates/fools-guest) | The FUSE daemon in each machine, `cut`, and the programs the experiments run |
| [`crates/fools-proto`](crates/fools-proto) | The messages between them, and the agents and witnesses that the experiments run |
| [`scripts/experiments`](scripts/experiments) | 14 experiments on a real cluster; each makes what it needs and removes it again |
| [`fools`](crates/fools-host/src/bin/fools.rs) | Reads a log, or a recorded run, with no cluster: `check`, `tree`, `diff`, `bisect`, `export`, `try` |
| [`scripts/recount`](scripts/recount) | Counts the runs of the table above again from their raw logs, in Python |
| [`scripts/worlds`](scripts/worlds) | Compares two recorded worlds, and finds the write that spoiled one |
| [`scripts/mutants`](scripts/mutants) | Plants known bugs one at a time and reports whether the tests notice |
| [`video`](video/SPEC.md) | The film's source. Its dots are lines of the log of an earlier `13-team` run, on virtax 0.1.26. The video on the site is that film, then `fools try` and a run of `14-rescue` |
| [`site`](site) | The page at [foolscap.dev](https://foolscap.dev), with the film |

If you read one file, read [`committer.rs`](crates/fools-host/src/committer.rs): it is the one
thread that writes, and it decides which branch a machine is on. If you read one test,
read [`fleet.rs`](crates/fools-guest/tests/fleet.rs): the real service and the real client, and
what happens to a team when a hold works, runs out or loses its service. How the check of the
table above is itself checked is in [`handoffs.rs`](crates/fools-host/tests/handoffs.rs), where 300
working teams are copied between any two steps, and in
[`handoffs_planted.rs`](crates/fools-host/tests/handoffs_planted.rs), which plants each fault it must find.

## Try it

The tests need Linux, Rust 1.89 or later, `/dev/fuse` and, for a user other than root,
`fusermount3`. They need no cluster. Without `/dev/fuse` the tests that mount say SKIPPED.

```sh
cargo test --workspace
scripts/mutants --list        # the planted bugs; name some to run them
```

The fleet fork, and the check of the team's work, in a few seconds each:

```sh
cargo test -p fools-guest --test fleet
cargo test -p fools-host --test handoffs --test handoffs_planted
```

On a virtax 0.1.29 cluster (0.1.26 works too) whose worker you are root on. The worker needs `jq`, `skopeo`, a
registry at `127.0.0.1:5000` and a file that puts `vx` on the path and signs it in, named by
`VX_ENV`; where you build you need the Rust target `x86_64-unknown-linux-musl` and `python3`:

```sh
export FOOLS_VM=root@your-worker # or `here`, on the worker itself
scripts/build                    # two static programs
scripts/push                     # makes their images, prints the tables for cluster.toml
virtax-install up cluster.toml   # with those tables in it: makes the service's user
```

On the worker make `/var/lib/fools-host`, give it to the user `virtax-fools-host`, and run `up`
again; [`prepare-host.sh`](infra/agent37-host/prepare-host.sh) is what we ran. Then:

```sh
scripts/experiment 13-team       # forks a working team of three, and checks it
scripts/experiment 13-team 2 4 1000 16 4000 held 8   # a team of eight, four copies of each cut
```

Give the experiments a log of their own (`store` in `cluster.toml`): at the end they read all
of it again, beside the service, and for a long log that takes several GB of memory.

From then on a machine made with `--service fools-guest` has `/fools`, once `/proc/mounts` says
so. Fork it as you would any other: `vx machine capture` makes a point, `vx disk copy` copies
the point's boot disk, and `vx machine create DISK --point POINT` starts the copy. To fork
several as one, start this in a machine on the same branch, with the id of each of them: the
`mch_...` that `vx machine create --json` gives, not the name. It holds the branch until the file
`/tmp/go` is there, or for 20 seconds, which is the most it can be asked for:

```sh
nohup /virtax/services/fools-guest/bin/fools-guest cut 169.254.77.1:7070 20 /tmp/go MACHINE_ID... > /tmp/cut.out &
```

When `/tmp/cut.out` says `held`, capture them all; then `touch /tmp/go` in that machine. The
file must then say `intact=true` and name every machine as `told`. If it does not, some copies
will be alone on a branch of their own: remove `/tmp/go`, start the hold again a second later,
and capture them all again.

To make two teams, start all copies of the first, wait until `ls /fools` has answered in each,
and only then start the second: which copies make a team is decided by the order in which they
reach `fools-host`. [`13-team.sh`](scripts/experiments/13-team.sh) does all of this but the retry: there a
hold that fails is a FAIL.

## What it does not do

- **No merge.** A fork's changes stay on its branch. You choose a world; nothing joins two.
  `fools-host diff` says which files both changed.
- **Only the volume is cut at one version.** A message that one machine sends another over the
  network between their captures is in one memory and not in the other. An agent waiting for
  a model's answer when it is forked has to ask again.
- **Not every file call works.** Locks (`flock`, `fcntl`) and shared `mmap` fail in `/fools`, and so
  do links. Every file is root's.
- **A copy can end up on the main branch**, whatever branch its parent was on: if its daemon
  crashes before `fools-host` has once answered it, or if its parent's never had an answer.
- **A program can start before the folder is there.** What it writes to `/fools` until then goes
  to the machine's own disk, with no error. Wait for the mount.
- **One worker.** The volume belongs to the worker that serves it.
- **Nothing is folded yet.** `fools-host` keeps every version, about 5 kB of memory for each
  commit, and reads its whole log before it serves: 24 s for one of 443 MiB. A machine waits
  30 s for it, and then its programs get errors.
- **Teams of eight, and twelve teams from one point,** are the largest that were tried: 49 and
  43 machines of 256 MiB at once, on one worker of 16 GB.
- **Machines of one volume trust each other**, as they do with every file in it.

The whole list, with numbers, is under "Not guaranteed" in [`docs/service.md`](docs/service.md).

Apache 2.0, see [`LICENSE`](LICENSE). Files under `crates/fools-proto/proto/virtax` are virtax's own,
see the [`NOTICE`](crates/fools-proto/proto/virtax/NOTICE) there. Built for the virtax holiday hackathon,
21 December 2026 to 2 January 2027, with Claude as co-author, as the commits say.
