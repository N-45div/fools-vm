# fools-store: design

A store holds one volume. The volume has branches; each branch is a totally
ordered log of filesystem operations, and version `n` is the state after its
first `n` operations. A branch made from parent P at version V has P's log up to
V as its own prefix and continues at V+1.

| File | What it does |
|---|---|
| `src/lib.rs` | The `Store` trait and an example |
| `src/types.rs` | Operations, records, identifiers, limits |
| `src/state.rs` | One version of the volume; applying an operation to it |
| `src/mem.rs` | `MemStore`: branches, versions, operation ids |
| `src/codec.rs` | Log entries to bytes and back |
| `src/log.rs` | `LogStore`: the log file, syncing, recovery |
| `tests/store_contract.rs` | One contract suite, run against both stores |
| `tests/model.rs` | Random histories against an independent, trivial model |
| `tests/crash.rs` | Cut, damaged and killed logs |
| `examples/bench.rs` | Measurements |

## Guarantees

"Both" means `MemStore` and `LogStore`.

1. **Total order (both).** The commits of a branch have versions 1, 2, 3, … with
   no gaps. An operation refused with an error takes no version.
2. **Exact reads (both).** A read at `(branch, seq)` is answered from that
   version or refused. A version beyond the tip, or an unknown branch, is an
   error, including when the parent has a version of that number.
3. **Immutable versions (both).** A read at a given `(branch, seq)` gives the
   same answer for ever.
4. **Isolation (both).** Commits on a parent after the branch point never show
   in the child, and the child's never show in the parent.
5. **Exactly once per branch (both).** An operation id in a branch's history,
   its own records or the inherited prefix, is not executed there again; the
   caller gets the first result and version, marked `duplicate`.
6. **Ids are scoped by the branch point (both).** A child made at V does not
   inherit ids that its parent committed after V. A fork that resends such an
   operation gets it executed on its own branch.
7. **Stable inode numbers (both).** An inode made before the branch point has
   the same number on both sides. A number is never reused within a branch.
8. **Idempotent branching (both).** The same key with the same origin gives the
   same branch; with another origin it is an error.
9. **Durable before acknowledged (`LogStore`, `sync: true`).** When a commit or
   branch returns, it has been synced. After a crash everything acknowledged is
   there. The exception is later damage to the last acknowledged record: it looks
   like a torn write, so it is cut off like one.
10. **All or nothing (`LogStore`).** A batch is one checksummed frame, so after a
    crash it is there completely or not at all.
11. **Damage is not hidden (`LogStore`).** A torn tail is cut off and its size
    reported by `recovery()`. A damaged record with intact ones after it makes
    `open` fail without changing the file.
12. **O(1) branching in volume size (both).** A branch copies a few pointers. It
    does cost O(branch depth) to find an old version in an ancestor, and to
    answer a duplicate whose first execution an ancestor holds: the reply is read
    from the record there (`tail`).

## Not guaranteed

- **Bounded memory or disk.** Nothing is collected: all versions, records and
  unlinked inodes stay in memory, and the log only grows. Opening replays it all.
- **That an unacknowledged operation is absent.** After an I/O error or a crash
  the last frame may or may not be there. The client resends with the same id
  and gets one execution either way.
- **That a refused operation stays refused.** It leaves no record, so a copy of
  it that arrives late can execute then. The service above must fence off old
  connections and sessions.
- **Survival of a disk that lies.** After a failed `fsync` Linux may drop the
  data yet still serve it from cache until reboot; a reopen can then accept a
  frame that is not on disk. Damage to the *last* acknowledged record looks the
  same as a torn write, so it is cut off (and reported) rather than refused.
- **Detecting a reused id.** The same id with a different operation is answered
  as a duplicate of the first. Clients must never reuse ids. In particular, two
  machines writing to the *same* branch need different sessions, also when one
  is a copy of the other.
- **Same number, same file, after a fork.** Each side numbers its new inodes
  from the same point, so equal numbers made after it are unrelated files.
- **Protection from hostile clients.** There is no authentication and no quota.
- **Full POSIX.** No hard links, symlinks, owners, extended attributes, special
  files or `RENAME_NOREPLACE`/`RENAME_EXCHANGE`.

## How this is tested

- **Simulated crashes in random histories** (`tests/model.rs`). While a random
  history runs, the bytes that one call appended to the log are cut short, zeroed
  or garbled, and the log is reopened. *Shows:* the store then equals the model
  as before the call or as after it, at every version of every branch, for single
  commits, batches and `branch`; sending the call again executes every operation
  once. *Does not show:* anything about syncing. The test edits the file, so no
  written byte is ever lost by a disk, and damage is always one suffix of the
  last call.
- **Planted bugs** (`scripts/mutants`). Known bugs are put into a copy of the
  crate one at a time, and the tests are run. *Shows:* the tests notice those
  bugs. *Does not show:* that they would notice others. The bugs that remove a
  real `fsync` survive, as they must: inside one running machine the page cache
  answers for the disk. That a commit syncs before it returns is checked with a
  fake disk only (`src/log.rs`).
- **Depth run** (`examples/bench.rs`). Chains of 1 to 1,000 branches with the same
  operations and the same file. *Shows:* what depth alone costs, on one machine,
  with a warm cache and no fsync. *Does not show:* wide trees, concurrent clients
  or synced commits.

## Decisions

1. **One store is one volume.** Several volumes are several logs.
2. **4 KiB pages.** Every version is kept, so a small write costs at least a page
   per version; 64 KiB pages would make that 16 times dearer. 4 KiB is also the
   guest's page size, so written-back pages fit exactly and need no copy: whole
   pages share the buffer that the log record already holds.
3. **`rpds` for persistent maps**, not `im`: `im` is no longer maintained and is
   under the MPL; `rpds` is MIT. Its red-black tree copies one small node per
   level, which suits one small change per version, and iterates in order.
4. **The applied-id set is part of each version's state.** Guarantee 6 then
   follows from the branch taking the state at V; there is no scoping code that
   could be wrong.
5. **A state per version.** To bound memory, keep one every K versions and
   rebuild the others by applying records to the nearest older one. That goes in
   `mem.rs`, `state_at`. The same states written to disk would shorten replay.
6. **Refused operations are not logged.** They had no effect, so a resend is
   simply tried again and may then succeed.
7. **Time comes with the request** and is stored in the record, so that replay is
   deterministic. Reads do not change access times.
8. **Names are bytes**, as on Linux, and at most 255 of them.
9. **A batch is the group commit.** Writers take `&mut self`; a server collects
   waiting requests and commits them with one sync. The operations in it are
   independent: one refused does not affect the others.
10. **One frame per sync.** Only the last frame can then be unacknowledged, which
    is what lets recovery tell a torn tail from damage to acknowledged data.
    Cutting the log at any damage would silently drop acknowledged commits;
    `Options::salvage` does so on request.
11. **The checksum (CRC-32) covers the frame's file offset**, so a log stored as a
    file inside the volume is not mistaken for frames of the outer one.
12. **Opening syncs the log.** A frame from a process that died before its sync
    is visible after reopening, so it must be durable before anyone builds on it.
13. **A failed write or sync poisons the store.** What reached the disk is
    unknown, so nothing may follow it. Reads still work; reopen to commit. This
    includes a full disk.
14. **Replay checks outcomes.** Each record holds its result and version, and
    opening fails if replaying gives anything else, for example after a change to
    the semantics in `state.rs` without a new format version.
15. **The file is locked while open**, and unlocked explicitly on drop.
