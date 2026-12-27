# The service: one volume, many machines

`fools-host` runs once on a worker and holds the volume, a `fools-store` log.
`fools-guest` runs in every machine, mounts the volume and asks the host for
everything. This says how they speak and what a program in a machine can count on.
What the store itself guarantees is in `crates/fools-store/DESIGN.md`.

Every machine is on the main branch. A fork is recognised and refused; giving it a
branch of its own is not built yet.

| File | What it does |
|---|---|
| `fools-proto/src/wire.rs`, `codec.rs` | The messages, and their bytes |
| `fools-proto/src/errno.rs` | What each refusal of the store is to a program |
| `fools-host/src/server.rs` | One connection: hello, then questions |
| `fools-host/src/volume.rs` | The store behind a lock; answers reads |
| `fools-host/src/committer.rs` | The one thread that writes, and the sessions |
| `fools-guest/src/link.rs` | One connection, from the daemon's side |
| `fools-guest/src/client.rs` | The volume over such connections: retries, `seen` |
| `fools-guest/src/files.rs` | FUSE to `client.rs` |

## The protocol

TCP, port 7070. A message is its length (`u32`) and a payload of at most 1 MiB of
data and 4 KiB of the rest. The daemon asks, the host answers, one question at a
time on a connection.

| Question | Answer |
|---|---|
| `Hello`: session, `seen` | Who the machine is (id, name, `from`), its branch |
| `Lookup`, `Getattr` | Attributes |
| `Readdir`: directory, where to go on | A page of entries, all pages of one version |
| `Read`: file, offset, size | Bytes |
| `Commit`: number, operation | What it returned, whether it was done before |

- Every question carries the **mark** of the memory it was asked in: the comeback
  page's `sequence`, which rises when a machine is forked or woken.
- Every answer carries a **version**: the one it was read from, the one a commit
  made, or the newest one a refusal was decided on.
- A refusal by the volume ("no such file") is an answer. Any other refusal ends the
  connection: `Fenced`, `MarkChanged`, `OtherMachine`, `Unplaced` (the worker does
  not know the caller), `Protocol`.
- A message that cannot be read is refused and the connection closed.

## Sessions

A daemon picks a random 128-bit **session** when it is configured and keeps it in
memory. So it survives a hibernation, is copied by a fork, and is new after a crash
of the daemon.

At each hello the host asks the worker which machine has the caller's address, and
never answers that from memory.

| The session is | Then |
|---|---|
| unknown | it is bound to this machine, on the main branch |
| bound to this machine | the new connection replaces the old one |
| bound to this machine, by a newer connection | refused, `Fenced`: this hello was held up |
| bound to another machine | refused, `OtherMachine`: this is a fork |

The host keeps the bindings in memory only.

## Fencing

The store keeps no trace of an operation it refused. So this could happen: a
daemon sends "remove x"; the message is held up; the daemon asks again on a new
connection and is told that there is no x; its program is told so and somebody
makes x; the first message arrives and removes it.

Hellos and operations therefore go through one queue, which one thread takes in
order. An operation is let in only if it came on the connection its session is
bound to at that point of the queue. A hello is answered after everything let in
before it is done. So once a daemon has the answer to a hello, nothing it sent on
an older connection can commit.

A fork that is given its parent's address can go on speaking on its parent's
connection. Its mark differs from that of the connection's hello, so it is
refused and must open its own.

## How the daemon asks

- An operation gets its number when it starts and keeps it however often it is
  sent. The host does it once and answers a repetition with the first result.
- When a try fails, by a lost connection, 5 s without an answer or a refusal that
  ends the connection, the daemon opens a new one, says hello and asks again, until
  `wait_ms` (30 s) has passed. Then the program gets `EIO`. If the host refuses the
  daemon as a fork, or for speaking another version, it gets `EIO` at once.
- A connection is not used again once the page's `sequence` has changed. A wait for
  an answer looks at it about every 20 ms.
- `seen` is the highest version any answer has told. It is raised before the answer
  is given on, under the lock that hellos are said under. So at a hello, nothing the
  mount ever returned is of a version above `seen`.

## What a program can count on

1. **One volume.** When a call that changes something has returned, every later call
   on any machine sees the change. Nothing is cached in the daemon, and the kernel is
   told to keep nothing.
2. **One order.** All changes of all machines have versions 1, 2, 3, … without gaps.
3. **Durable when acknowledged.** A write is synced to the host's log before it
   returns. So `fsync` and `flush` have nothing to do.
4. **Once.** A call that returned was done once, or, if it was refused, not at all.
   This holds over lost connections and restarts of the host.
5. **One change, one version.** A create, a rename or a write of up to 1 MiB is
   there completely or not at all. The kernel cuts a larger write into several.
6. **Appends do not collide.** A write of up to 1 MiB to a file opened with
   `O_APPEND` goes where the file ends as it is committed, whatever other machines
   write. The offset the program sees afterwards can be wrong.
7. **A stable listing.** An open directory lists what it held when it was read from
   its start.
8. **Removed files stay readable** for whoever has them open, on any machine.

## Not guaranteed

- **That a call that failed with `EIO` did nothing.** If no answer came in time, the
  operation may have been done, or may still be until the daemon's next hello. The
  same goes for a failed write to the host's log.
- **Locks between machines.** `flock` and `fcntl` locks fail with `ENOLCK`. The
  kernel would otherwise grant locks that no other machine sees.
- **Shared writable mappings.** Files are opened for direct I/O, so `mmap` with
  `MAP_SHARED` fails with `ENODEV`. `MAP_PRIVATE` works. Tried once by hand on Linux
  6.18; no test covers it.
- **Recognising a fork after a restart of the host.** The bindings are gone then. A
  fork that says hello before its parent does is taken for the owner of the session.
  Its new operations can carry numbers its parent has used, and are then answered as
  repetitions without being done.
- **Speed over many files at once in one machine.** A daemon has one connection and
  one question on it at a time.
- **Reads during a sync.** The store is locked while a batch is synced; reads wait.
- **Owners.** The volume has none. Every file shows as the daemon's user's (root in a
  machine). `chown` to that user does nothing; any other is `EPERM`.
- **True sizes in `df`.** It says 1 TiB, all free.
- **Symbolic and hard links, extended attributes, special files, rename flags.**
  `EPERM`, `EPERM`, `EOPNOTSUPP`, `EPERM`, `EINVAL`.
- **Protection from a hostile machine.** Whoever the worker calls a machine may read
  and write everything.

## Decisions

1. **One thread commits.** It takes all that waits, up to 512 operations and the
   store's limit on a batch, and syncs once for all. While it syncs, the next batch
   gathers. No sync runs on the async runtime's threads.
2. **The host sets all times**, also "now" in a `touch`. A machine's clock jumps in a
   fork. It also finds the end of the file for an append: the kernel knows only the
   size it last heard of, and a file that stays open is not looked up again. Two
   appends to one file go into two batches.
3. **A commit's answer has the attributes** of the inode made or changed, read at the
   commit's own version. The kernel needs them, and a second question could be
   answered from a later version.
4. **A create that loses a race** to another machine, without `O_EXCL`, answers
   `ESTALE`. The kernel then looks the name up again and opens the file that is there,
   with its usual checks.
5. **Connections that are silent for an hour are closed.** One whose machine left it
   in a fork would otherwise stay for ever. A daemon just opens another.
6. **A failed write to the log** makes every later change fail with `EIO` until
   `fools-host` is started again; reads still work.

## How this is tested

- **Machines in one process** (`fools-guest/tests/share.rs`). The real server on a
  real log, and clients that call from 127.0.0.2, 127.0.0.3 and so on, which a
  stand-in for the worker knows as machines. *Shows:* sharing; the late copy above
  refused; an answer lost after its commit, and an operation in flight when the host
  ends, done once; random operations over a proxy that drops one message in four,
  and over restarts, leaving a log that is exactly what the clients were told; 16
  writers sharing syncs. *Does not show:* anything about real networks or virtax.
- **Two real mounts** (`fools-guest/tests/guest_process.rs`). Two `fools-guest`
  processes and shell commands. *Shows:* what a shell does in one mount, the other
  has; two logs kept open for appending lose no line; a lost race to create a file
  fails for nobody. *Does not show:* mounts as root in a machine.
- **The host killed** (`fools-host/tests/host_process.rs`), a simulated crash.
  *Shows:* what was acknowledged is there after a new start. *Does not show:*
  anything about syncing: the kernel lives on and has the data.
- **The bytes** (`fools-proto/tests/codec.rs`). Every message comes back as it was;
  cut, changed and random bytes give an error or a message, never a panic.
- **On a cluster** (`scripts/experiments/7-share.sh`, `8-restart.sh`; virtax 0.1.22,
  one worker, run once each on 2026-12-27). *Shows:* two machines share files both
  ways through a shell: create, append, rename, truncate, remove, a 20 MB file from
  each with the same checksum on the other, 100 rounds of ping and pong, 400 files
  made in one directory by both at once, a removed file still read through an open
  handle. With `fools-host` killed under a machine that writes about 300 times a
  second, the worker started it again, the log was opened with exactly as many
  commits as the writer had `seen`, and the writer went on after 2.2 s with no
  error. *Does not show:* a fork (refused for now), more than two machines, a
  worker that loses its disk or its kernel. Both were run once more on virtax
  0.1.23 the same day and every check passed again. After the upgrade and two
  changes of the service's image the log opened with 8273 commits and no torn end;
  its count before the upgrade was not written down, so that it lost none is not
  shown.

A machine's command can start before the mount is there. What it writes to the
mount's path then goes to the machine's own disk; wait for the mount first (see
`8-restart.sh`).
